//! 小米云 MIoT 属性读写兜底。
//!
//! 用于 `specV2Access=false` 的设备（如 `lumi.acpartner.mcn02` 空调伴侣）：
//! 中枢网关拒绝代发 `proxy/rpcReq`，改走小米云 `/app/v2/miotspec/prop/{get,set}`。
//! 协议参考 `xiaomi_home/miot/miot_cloud.py` 与 `miot_client.py`（成功码 `rc in [0, 1]`）。

use std::sync::RwLock;
use std::time::Duration;

use serde_json::{json, Value};

use dwell_core::AdapterError;

use crate::adapter::{map_error_code, parse_code};

/// 可被续期任务热更新的访问令牌。
#[derive(Debug, Clone)]
pub struct CloudToken {
    access_token: String,
    refresh_token: String,
}

impl CloudToken {
    pub fn new(access_token: impl Into<String>, refresh_token: impl Into<String>) -> Self {
        Self {
            access_token: access_token.into(),
            refresh_token: refresh_token.into(),
        }
    }
}

/// 小米云兜底客户端配置。
#[derive(Debug, Clone)]
pub struct XiaomiCloudConfig {
    pub api_base: String,
    pub client_id: String,
    pub token: std::sync::Arc<RwLock<CloudToken>>,
}

impl XiaomiCloudConfig {
    pub fn new(
        api_base: impl Into<String>,
        client_id: impl Into<String>,
        access_token: impl Into<String>,
        refresh_token: impl Into<String>,
    ) -> Self {
        Self {
            api_base: api_base.into(),
            client_id: client_id.into(),
            token: std::sync::Arc::new(RwLock::new(CloudToken::new(access_token, refresh_token))),
        }
    }
}

#[derive(Clone)]
pub struct CloudClient {
    http: reqwest::Client,
    api_base: String,
    client_id: String,
    token: std::sync::Arc<RwLock<CloudToken>>,
}

impl std::fmt::Debug for CloudClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudClient")
            .field("api_base", &self.api_base)
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

impl CloudClient {
    pub fn new(cfg: &XiaomiCloudConfig, timeout: Duration) -> Result<Self, AdapterError> {
        let http = reqwest::Client::builder()
            .timeout(if timeout.is_zero() { Duration::from_secs(10) } else { timeout })
            .build()
            .map_err(|e| AdapterError::Other(format!("build cloud http client: {e}")))?;
        Ok(Self {
            http,
            api_base: cfg.api_base.trim_end_matches('/').to_string(),
            client_id: cfg.client_id.clone(),
            token: cfg.token.clone(),
        })
    }

    /// 续期任务刷新令牌后热更新，无需重启适配器。
    pub fn update_token(&self, access_token: impl Into<String>, refresh_token: Option<String>) {
        let mut t = self.token.write().unwrap_or_else(|p| p.into_inner());
        t.access_token = access_token.into();
        if let Some(r) = refresh_token.filter(|s| !s.is_empty()) {
            t.refresh_token = r;
        }
    }

    fn access_token(&self) -> String {
        self.token.read().unwrap_or_else(|p| p.into_inner()).access_token.clone()
    }

    async fn post(&self, path: &str, body: Value) -> Result<Value, AdapterError> {
        let token = self.access_token();
        if token.is_empty() {
            return Err(AdapterError::Auth("xiaomi cloud access token is empty".to_string()));
        }
        let url = format!("{}{}", self.api_base, path);
        let resp = self
            .http
            .post(&url)
            .header("X-Client-BizId", "haapi")
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer{token}"))
            .header("X-Client-AppId", &self.client_id)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    AdapterError::Timeout(format!("xiaomi cloud {path}: {e}"))
                } else {
                    AdapterError::Other(format!("xiaomi cloud {path}: {e}"))
                }
            })?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| AdapterError::Other(format!("xiaomi cloud {path} body: {e}")))?;
        if status.as_u16() == 401 {
            return Err(AdapterError::Auth(format!("xiaomi cloud {path} unauthorized (401)")));
        }
        if !status.is_success() {
            return Err(AdapterError::Other(format!("xiaomi cloud {path} http {status}")));
        }
        let v: Value = serde_json::from_str(&text)
            .map_err(|e| AdapterError::Protocol(format!("xiaomi cloud {path} invalid json: {e}")))?;
        let code = v.get("code").and_then(parse_code);
        if code != Some(0) {
            let msg = v.get("message").and_then(Value::as_str).unwrap_or("(no message)");
            return Err(AdapterError::Other(format!(
                "xiaomi cloud {path} rejected: code {code:?} {msg}"
            )));
        }
        Ok(v)
    }

    /// 读取单个属性；云端未返回 `value`（设备离线/不支持）时返回 `Ok(None)`。
    pub async fn get_prop(&self, did: &str, siid: u32, piid: u32) -> Result<Option<Value>, AdapterError> {
        let resp = self
            .post(
                "/app/v2/miotspec/prop/get",
                json!({ "datasource": 1, "params": [{ "did": did, "siid": siid, "piid": piid }] }),
            )
            .await?;
        let arr = resp
            .get("result")
            .and_then(Value::as_array)
            .ok_or_else(|| AdapterError::Protocol("xiaomi cloud prop/get missing result array".to_string()))?;
        let item = arr
            .iter()
            .find(|r| {
                r.get("did").and_then(Value::as_str) == Some(did)
                    && r.get("siid").and_then(parse_code) == Some(siid as i64)
                    && r.get("piid").and_then(parse_code) == Some(piid as i64)
            })
            .or_else(|| arr.first());
        match item.and_then(|r| r.get("value")) {
            Some(v) if !v.is_null() => Ok(Some(v.clone())),
            _ => Ok(None),
        }
    }

    /// 写单个属性。云端 `result[0].code in [0,1]` 视为成功。
    pub async fn set_prop(&self, did: &str, siid: u32, piid: u32, value: Value) -> Result<(), AdapterError> {
        let resp = self
            .post(
                "/app/v2/miotspec/prop/set",
                json!({ "params": [{ "did": did, "siid": siid, "piid": piid, "value": value }] }),
            )
            .await?;
        let arr = resp
            .get("result")
            .and_then(Value::as_array)
            .ok_or_else(|| AdapterError::Protocol("xiaomi cloud prop/set missing result array".to_string()))?;
        let first = arr.first().ok_or_else(|| AdapterError::Protocol("xiaomi cloud prop/set empty result".to_string()))?;
        let code = first.get("code").and_then(parse_code).ok_or_else(|| {
            AdapterError::Protocol(format!("xiaomi cloud prop/set result missing code: {first}"))
        })?;
        if code == 0 || code == 1 {
            Ok(())
        } else {
            Err(map_error_code(Some(code), &format!("xiaomi cloud set {did} {siid}.{piid}")))
        }
    }
}
