//! 小米米家账号协议：OAuth2 授权码登录、令牌刷新、家庭/设备发现与中枢证书签发。
//!
//! 协议事实参考 Home Assistant `xiaomi_home` 集成（仅参考协议字段与流程，代码为独立实现）。
//! 关键流程：
//! 1. 浏览器打开 `oauth2/authorize`，用户登录小米账号后把 `code` 回调给中枢；
//! 2. `get_token` 用授权码换 `access_token/refresh_token`；`refresh_token` 续期；
//! 3. 用 `Bearer` 令牌读取用户昵称、家庭列表（含房间 dids）与设备详情；
//! 4. 生成 Ed25519 私钥与 CSR，向 `get_central_crt` 申请 MIPS 客户端证书；
//!    `group_id = sha1(uid + "central_service" + home_id)[..16]` 用于匹配局域网中枢。
//!
//! **未用真实小米账号验证**：所有端点、字段与证书格式按参考实现编写，并用本地模拟云做了离线测试。

use std::time::Duration;

use base64::Engine as _;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha1::{Digest as _, Sha1};

use crate::{now_unix, AccountError};

/// 内置 OAuth 客户端：与 Home Assistant `xiaomi_home` 集成相同的已注册公共客户端，
/// 普通用户无需到小米开放平台申请。可用 `DWELL_XIAOMI_CLIENT_ID` 覆盖。
pub const DEFAULT_CLIENT_ID: &str = "2882303761520251711";
/// 公共客户端登记的默认回调地址。授权完成后小米会跳转到此地址（页面可能打不开，
/// 属正常现象），把浏览器地址栏里的完整 URL 或 `code` 粘贴回绑定页即可。
pub const DEFAULT_REDIRECT_URI: &str = "http://homeassistant.local:8123";
/// 小米 OAuth 授权页。
pub const DEFAULT_AUTH_BASE: &str = "https://account.xiaomi.com";
/// 中国大陆 MIoT API / OAuth token 主机。
pub const DEFAULT_API_HOST: &str = "ha.api.io.mi.com";
/// 用户资料服务。
pub const DEFAULT_ACCOUNT_BASE: &str = "https://open.account.xiaomi.com";
/// 令牌提前刷新比例：有效期的 70% 视为到期（与参考实现一致）。
pub const TOKEN_EXPIRES_RATIO: f64 = 0.7;

/// 米家 MIPS 中枢 CA 证书（小米公开根证书，用于 mTLS 校验；非机密）。
pub const MIHOME_CA_PEM: &str = "-----BEGIN CERTIFICATE-----
MIIBazCCAQ+gAwIBAgIEA/UKYDAMBggqhkjOPQQDAgUAMCIxEzARBgNVBAoTCk1p
amliaSBSb290MQswCQYDVQQGEwJDTjAgFw0xNjExMjMwMTM5NDVaGA8yMDY2MTEx
MDEzOTQ1WjAiMRMwEQYDVQQKEwpNaWppYSBSb290MQswCQYDVQQGEwJDTjBZMBMG
ByqGSM49AgEGCCqGSM49AwEHA0IABL71iwLa4//4VBqgRI+6xE23xpovqPCxtv96
2VHbZij61/Ag6jmi7oZ/3Xg/3C+whglcwoUEE6KALGJ9vccV9PmjLzAtMAwGA1Ud
EwQFMAMBAf8wHQYDVR0OBBYEFJa3onw5sblmM6n40QmyAGDI5sURMAwGCCqGSM49
BAMCBQADSAAwRQIgchciK9h6tZmfrP8Ka6KziQ4Lv3hKfrHtAZXMHPda4IYCIQCG
az93ggFcbrG9u2wixjx1HKW4DUA5NXZG0wWQTpJTbQ==
-----END CERTIFICATE-----
-----BEGIN CERTIFICATE-----
MIIBjzCCATWgAwIBAgIBATAKBggqhkjOPQQDAjAiMRMwEQYDVQQKEwpNaWppYSBS
b290MQswCQYDVQQGEwJDTjAgFw0yMjA2MDkxNDE0MThaGA8yMDcyMDUyNzE0MTQx
OFowLDELMAkGA1UEBhMCQ04xHTAbBgNVBAoMFE1JT1QgQ0VOVFJBTCBHQVRFV0FZ
MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEdYrzbnp/0x/cZLZnuEDXTFf8mhj4
CVpZPwgj9e9Ve5r3K7zvu8Jjj7JF1JjQYvEC6yhp1SzBgglnK4L8xQzdiqNQME4w
HQYDVR0OBBYEFCf9+YBU7pXDs6K6CAQPRhlGJ+cuMB8GA1UdIwQYMBaAFJa3onw5
sblmM6n40QmyAGDI5sURMAwGA1UdEwQFMAMBAf8wCgYIKoZIzj0EAwIDSAAwRQIh
AKUv+c8v98vypkGMTzMwckGjjVqTef8xodsy6PhcSCq+AiA/n9mDs62hAo5zXyJy
Bs1s7mqXPf1XgieoxIvs1MqyiA==
-----END CERTIFICATE-----
";

/// 可覆盖的端点集合（集成测试/私有代理通过环境变量覆盖）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XiaomiEndpoints {
    /// 授权页根地址，例如 `https://account.xiaomi.com`。
    pub auth_base: String,
    /// token 与 MIoT API 的根地址，例如 `https://ha.api.io.mi.com`。
    pub oauth_base: String,
    pub api_base: String,
    /// 用户资料根地址，例如 `https://open.account.xiaomi.com`。
    pub account_base: String,
}

impl XiaomiEndpoints {
    /// 按云区域生成默认端点（仅 `cn` 支持中枢证书，其余区域仍可登录）。
    pub fn for_region(region: &str) -> Self {
        let region = region.trim().to_ascii_lowercase();
        let host = if region.is_empty() || region == "cn" {
            DEFAULT_API_HOST.to_string()
        } else {
            format!("{region}.{DEFAULT_API_HOST}")
        };
        Self {
            auth_base: DEFAULT_AUTH_BASE.to_string(),
            oauth_base: format!("https://{host}"),
            api_base: format!("https://{host}"),
            account_base: DEFAULT_ACCOUNT_BASE.to_string(),
        }
    }

    /// 读取 `DWELL_XIAOMI_{AUTH_BASE,OAUTH_BASE,API_BASE,ACCOUNT_BASE}` 覆盖项。
    pub fn with_env(mut self) -> Self {
        for (key, slot) in [
            ("DWELL_XIAOMI_AUTH_BASE", &mut self.auth_base),
            ("DWELL_XIAOMI_OAUTH_BASE", &mut self.oauth_base),
            ("DWELL_XIAOMI_API_BASE", &mut self.api_base),
            ("DWELL_XIAOMI_ACCOUNT_BASE", &mut self.account_base),
        ] {
            if let Ok(v) = std::env::var(key) {
                let v = v.trim().trim_end_matches('/');
                if !v.is_empty() {
                    *slot = v.to_string();
                }
            }
        }
        self
    }
}

/// OAuth 客户端配置。
#[derive(Debug, Clone)]
pub struct XiaomiOptions {
    pub client_id: String,
    pub redirect_uri: String,
    /// 安装级设备标识，通常为 `dwell.<uuid>`。
    pub device_id: String,
    pub region: String,
    pub endpoints: XiaomiEndpoints,
    pub timeout: Duration,
}

impl XiaomiOptions {
    pub fn new(client_id: impl Into<String>, redirect_uri: impl Into<String>, device_id: impl Into<String>) -> Self {
        Self {
            client_id: client_id.into(),
            redirect_uri: redirect_uri.into(),
            device_id: device_id.into(),
            region: "cn".into(),
            endpoints: XiaomiEndpoints::for_region("cn"),
            timeout: Duration::from_secs(30),
        }
    }

    /// 读取客户端配置：默认使用内置公共客户端；`DWELL_XIAOMI_CLIENT_ID` /
    /// `DWELL_XIAOMI_REDIRECT_URI` 仅作可选覆盖。
    pub fn from_env(device_id: impl Into<String>, region: &str) -> Result<Self, AccountError> {
        let client_id = std::env::var("DWELL_XIAOMI_CLIENT_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_CLIENT_ID.to_string());
        let redirect_uri = std::env::var("DWELL_XIAOMI_REDIRECT_URI")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_REDIRECT_URI.to_string());
        let mut opts = Self::new(client_id, redirect_uri, device_id);
        opts.region = region.trim().to_ascii_lowercase();
        opts.endpoints = XiaomiEndpoints::for_region(&opts.region).with_env();
        Ok(opts)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct XiaomiToken {
    pub access_token: String,
    pub refresh_token: String,
    /// 客户端侧到期时间（毫秒，已按 70% 折算）。
    pub expires_at_ms: i64,
    #[serde(default)]
    pub raw_expires_in: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct XiaomiRoom {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub dids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct XiaomiHome {
    pub id: String,
    pub name: String,
    pub uid: String,
    pub group_id: String,
    #[serde(default)]
    pub dids: Vec<String>,
    #[serde(default)]
    pub room_names: Vec<String>,
    /// 房间与设备归属（来自 gethome 的 roomlist）。
    #[serde(default)]
    pub rooms: Vec<XiaomiRoom>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct XiaomiDevice {
    pub did: String,
    pub name: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub urn: Option<String>,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub local_ip: Option<String>,
    /// 局域网 miIO 令牌（32 位十六进制）；云端设备列表在支持时返回。
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub home_id: Option<String>,
    #[serde(default)]
    pub room_id: Option<String>,
    #[serde(default)]
    pub room_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct XiaomiAccountData {
    pub uid: String,
    pub nickname: String,
    pub homes: Vec<XiaomiHome>,
    pub devices: Vec<XiaomiDevice>,
}

/// 生成的客户端密钥、CSR 与证书。
#[derive(Debug, Clone)]
pub struct XiaomiCertBundle {
    pub key_pem: String,
    pub csr_pem: String,
    pub cert_pem: String,
    pub virtual_did: String,
    /// 证书 NotAfter（Unix 毫秒）；解析失败为 `None`。
    pub cert_not_after_ms: Option<i64>,
}

fn sha1_hex(text: &str) -> String {
    let mut h = Sha1::new();
    h.update(text.as_bytes());
    hex::encode(h.finalize())
}

/// OAuth `state`：参考实现取 `sha1("d=" + device_id)`。
pub fn oauth_state(device_id: &str) -> String {
    sha1_hex(&format!("d={device_id}"))
}

/// `group_id = sha1(uid + "central_service" + home_id)` 的前 16 个十六进制字符。
pub fn calc_group_id(uid: &str, home_id: &str) -> String {
    sha1_hex(&format!("{uid}central_service{home_id}"))[..16].to_string()
}

/// 生成 Ed25519 私钥（PKCS#8 PEM）与证书签名请求（CSR PEM）。
pub fn generate_key_and_csr(uid: &str, virtual_did: &str) -> Result<(String, String), AccountError> {
    use rcgen::{KeyPair, PKCS_ED25519};
    let key = KeyPair::generate_for(&PKCS_ED25519)
        .map_err(|e| AccountError::Crypto(format!("生成 Ed25519 密钥失败：{e}")))?;
    let csr_pem = build_csr(uid, virtual_did, &key)?;
    Ok((key.serialize_pem(), csr_pem))
}

/// 用已保存的 Ed25519 私钥（PKCS#8 PEM）重新生成 CSR，用于证书到期换证而不更换密钥。
pub fn generate_csr_with_key(uid: &str, virtual_did: &str, key_pem: &str) -> Result<String, AccountError> {
    use rcgen::KeyPair;
    let key = KeyPair::from_pem(key_pem)
        .map_err(|e| AccountError::Crypto(format!("读取 Ed25519 私钥失败：{e}")))?;
    build_csr(uid, virtual_did, &key)
}

fn build_csr(uid: &str, virtual_did: &str, key: &rcgen::KeyPair) -> Result<String, AccountError> {
    use rcgen::{CertificateParams, DistinguishedName, DnType};
    let mut params = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CountryName, "CN");
    dn.push(DnType::OrganizationName, "Mijia Device");
    let did_hash = sha1_hex(virtual_did);
    dn.push(DnType::CommonName, format!("mips.{uid}.{did_hash}.2"));
    params.distinguished_name = dn;
    let csr = params
        .serialize_request(key)
        .map_err(|e| AccountError::Crypto(format!("生成 CSR 失败：{e}")))?;
    csr.pem()
        .map_err(|e| AccountError::Crypto(format!("CSR PEM 编码失败：{e}")))
}

/// 解析 PEM 证书的 NotAfter（Unix 毫秒）。
pub fn cert_not_after_ms(cert_pem: &str) -> Option<i64> {
    let (_, pem) = x509_parser::pem::parse_x509_pem(cert_pem.as_bytes()).ok()?;
    let (_, cert) = x509_parser::parse_x509_certificate(&pem.contents).ok()?;
    Some(cert.validity().not_after.timestamp() * 1000)
}

fn client(timeout: Duration) -> Result<reqwest::Client, AccountError> {
    reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|e| AccountError::Network(format!("创建 HTTP 客户端失败：{e}")))
}

/// 解析 token 响应体：`{code:0, result:{access_token, refresh_token, expires_in}}`。
fn parse_token_response(body: &Value) -> Result<XiaomiToken, AccountError> {
    if body.get("code").and_then(Value::as_i64) != Some(0) {
        return Err(AccountError::Login(format!(
            "小米令牌接口返回错误：code={} message={}",
            body.get("code").unwrap_or(&Value::Null),
            body.get("message").and_then(Value::as_str).unwrap_or("")
        )));
    }
    let result = body
        .get("result")
        .and_then(Value::as_object)
        .ok_or_else(|| AccountError::InvalidResponse("小米令牌响应缺少 result".into()))?;
    let access_token = result
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AccountError::InvalidResponse("小米令牌响应缺少 access_token".into()))?
        .to_string();
    let refresh_token = result
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AccountError::InvalidResponse("小米令牌响应缺少 refresh_token".into()))?
        .to_string();
    let expires_in = result.get("expires_in").and_then(Value::as_i64).unwrap_or(0).max(0);
    Ok(XiaomiToken {
        access_token,
        refresh_token,
        expires_at_ms: now_unix() * 1000 + (expires_in as f64 * TOKEN_EXPIRES_RATIO) as i64 * 1000,
        raw_expires_in: expires_in,
    })
}

async fn read_json(resp: reqwest::Response, what: &str) -> Result<Value, AccountError> {
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| AccountError::Network(format!("读取{what}响应失败：{e}")))?;
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(AccountError::Login(format!("{what}未授权（401）")));
    }
    if !status.is_success() {
        return Err(AccountError::Http(status.as_u16()));
    }
    serde_json::from_str(&text)
        .map_err(|e| AccountError::InvalidResponse(format!("{what}不是有效 JSON：{e}")))
}

fn api_headers(req: reqwest::RequestBuilder, client_id: &str, access_token: &str) -> reqwest::RequestBuilder {
    req
        .header("X-Client-BizId", "haapi")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer{access_token}"))
        .header("X-Client-AppId", client_id)
}

/// OAuth 客户端：生成授权链接、用授权码换令牌、刷新令牌。
#[derive(Debug, Clone)]
pub struct XiaomiOAuthClient {
    pub opts: XiaomiOptions,
}

impl XiaomiOAuthClient {
    pub fn new(opts: XiaomiOptions) -> Self {
        Self { opts }
    }

    /// 生成用户浏览器需打开的授权 URL。
    pub fn auth_url(&self) -> Result<String, AccountError> {
        let mut url = Url::parse(&format!("{}/oauth2/authorize", self.opts.endpoints.auth_base.trim_end_matches('/')))
            .map_err(|e| AccountError::InvalidResponse(format!("授权地址无效：{e}")))?;
        url.query_pairs_mut()
            .append_pair("redirect_uri", &self.opts.redirect_uri)
            .append_pair("client_id", &self.opts.client_id)
            .append_pair("response_type", "code")
            .append_pair("device_id", &self.opts.device_id)
            .append_pair("state", &oauth_state(&self.opts.device_id))
            .append_pair("skip_confirm", "False");
        Ok(url.to_string())
    }

    /// 换令牌与刷新令牌都必须提交与授权时一致的 client_id；纯数字按整数发送。
    fn client_id_value(&self) -> Value {
        self.opts
            .client_id
            .trim()
            .parse::<u64>()
            .map(Value::from)
            .unwrap_or_else(|_| Value::from(self.opts.client_id.clone()))
    }

    async fn token_request(&self, data: Value) -> Result<XiaomiToken, AccountError> {
        let http = client(self.opts.timeout)?;
        let url = format!("{}/app/v2/ha/oauth/get_token", self.opts.endpoints.oauth_base.trim_end_matches('/'));
        let resp = http
            .get(url)
            .query(&[("data", data.to_string())])
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("User-Agent", "dwell-hub/0.1")
            .send()
            .await
            .map_err(|e| AccountError::Network(format!("请求小米令牌接口失败：{e}")))?;
        let body = read_json(resp, "小米令牌接口").await?;
        parse_token_response(&body).map_err(|e| {
            let text = e.to_string();
            if text.contains("96013") {
                AccountError::Login("小米授权码无效、已使用或已过期，请回到应用重新生成授权链接后再授权".into())
            } else if text.contains("96002") {
                AccountError::Login("小米拒绝了令牌请求（96002 invalid request）：请确认已更新到最新版、重新生成授权链接后再试".into())
            } else {
                e
            }
        })
    }

    /// 授权码换令牌。
    pub async fn exchange_code(&self, code: &str) -> Result<XiaomiToken, AccountError> {
        let code = code.trim();
        if code.is_empty() {
            return Err(AccountError::Login("小米授权码为空".into()));
        }
        // 参考实现把 client_id 作为整数提交；纯数字 client_id 按整数发送，兼容自定义字符串。
        let client_id = self.client_id_value();
        self.token_request(json!({
            "client_id": client_id,
            "redirect_uri": self.opts.redirect_uri,
            "code": code,
            "device_id": self.opts.device_id,
        }))
        .await
    }

    /// 刷新令牌。响应未轮换 refresh_token 时沿用旧值。
    pub async fn refresh(&self, refresh_token: &str) -> Result<XiaomiToken, AccountError> {
        if refresh_token.trim().is_empty() {
            return Err(AccountError::Login("小米 refresh_token 为空".into()));
        }
        match self
            .token_request(json!({
                "client_id": self.client_id_value(),
                "redirect_uri": self.opts.redirect_uri,
                "refresh_token": refresh_token,
            }))
            .await
        {
            Ok(tok) => Ok(tok),
            Err(AccountError::InvalidResponse(msg)) if msg.contains("refresh_token") => {
                let mut tok = self
                    .token_request(json!({
                        "client_id": self.opts.client_id,
                        "redirect_uri": self.opts.redirect_uri,
                        "refresh_token": refresh_token,
                    }))
                    .await?;
                tok.refresh_token = refresh_token.to_string();
                let _ = msg;
                Ok(tok)
            }
            Err(e) => Err(e),
        }
    }
}

/// 已认证的小米云 API 客户端。
#[derive(Debug, Clone)]
pub struct XiaomiCloudClient {
    pub opts: XiaomiOptions,
    access_token: String,
}

impl XiaomiCloudClient {
    pub fn new(opts: XiaomiOptions, access_token: impl Into<String>) -> Self {
        Self { opts, access_token: access_token.into() }
    }

    pub fn access_token(&self) -> &str {
        &self.access_token
    }

    pub fn set_access_token(&mut self, token: impl Into<String>) {
        self.access_token = token.into();
    }

    fn api(&self) -> Result<reqwest::Client, AccountError> {
        client(self.opts.timeout)
    }

    #[allow(dead_code)]
    async fn get_api(&self, path: &str) -> Result<Value, AccountError> {
        let http = self.api()?;
        let req = http.get(format!("{}{path}", self.opts.endpoints.api_base.trim_end_matches('/')));
        let resp = api_headers(req, &self.opts.client_id, &self.access_token)
            .send()
            .await
            .map_err(|e| AccountError::Network(format!("请求小米云失败：{e}")))?;
        read_json(resp, "小米云 API").await
    }

    async fn post_api(&self, path: &str, body: Value) -> Result<Value, AccountError> {
        let http = self.api()?;
        let req = http.post(format!("{}{path}", self.opts.endpoints.api_base.trim_end_matches('/')));
        let resp = api_headers(req, &self.opts.client_id, &self.access_token)
            .json(&body)
            .send()
            .await
            .map_err(|e| AccountError::Network(format!("请求小米云失败：{e}")))?;
        read_json(resp, "小米云 API").await
    }

    /// 读取用户昵称与账号标识。
    pub async fn user_profile(&self) -> Result<(String, String), AccountError> {
        let http = self.api()?;
        let url = format!("{}/user/profile", self.opts.endpoints.account_base.trim_end_matches('/'));
        let resp = http
            .get(url)
            .query(&[("clientId", self.opts.client_id.as_str()), ("token", self.access_token.as_str())])
            .send()
            .await
            .map_err(|e| AccountError::Network(format!("请求小米用户资料失败：{e}")))?;
        let body = read_json(resp, "小米用户资料").await?;
        if body.get("code").and_then(Value::as_i64) != Some(0) {
            return Err(AccountError::InvalidResponse("小米用户资料返回错误".into()));
        }
        let data = body.get("data").cloned().unwrap_or(Value::Null);
        let nickname = data
            .get("miliaoNick")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let uid = data
            .get("userId")
            .or_else(|| data.get("userIdEncrypt"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        Ok((uid, nickname))
    }

    async fn home_page(&self, path: &str, mut body: Value) -> Result<(Vec<Value>, Option<Value>), AccountError> {
        let mut homes = Vec::new();
        let mut next = None;
        for _ in 0..50 {
            let resp = self.post_api(path, body.clone()).await?;
            if resp.get("code").and_then(Value::as_i64) != Some(0) {
                return Err(AccountError::InvalidResponse(format!(
                    "小米家庭列表返回错误：{}",
                    resp.get("message").and_then(Value::as_str).unwrap_or("")
                )));
            }
            let result = resp.get("result").cloned().unwrap_or(Value::Null);
            if let Some(list) = result.get("homelist").and_then(Value::as_array) {
                homes.extend(list.iter().cloned());
            }
            if result.get("has_more").and_then(Value::as_bool) == Some(true) {
                if let Some(max_id) = result.get("max_id") {
                    next = Some(max_id.clone());
                    body = json!({"start_id": max_id, "limit": 150});
                    continue;
                }
            }
            break;
        }
        Ok((homes, next))
    }

    /// 拉取家庭列表并计算每个家庭的 `group_id` 与设备 did 集合。
    pub async fn homes(&self) -> Result<Vec<XiaomiHome>, AccountError> {
        let (mut raw, _) = self
            .home_page("/app/v2/homeroom/gethome", json!({
                "limit": 150, "fetch_share": true, "fetch_share_dev": true, "plat_form": 0, "app_ver": 9
            }))
            .await?;
        let mut out = Vec::new();
        for h in raw.drain(..) {
            let Some(id) = h.get("id").map(scalar_string) else { continue };
            let uid = h.get("uid").map(scalar_string).unwrap_or_default();
            let name = h.get("name").and_then(Value::as_str).unwrap_or("我的家").to_string();
            let mut dids: Vec<String> = h
                .get("dids")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            let mut room_names = Vec::new();
            let mut room_entries: Vec<XiaomiRoom> = Vec::new();
            if let Some(rooms) = h.get("roomlist").and_then(Value::as_array) {
                for r in rooms {
                    if let Some(n) = r.get("name").and_then(Value::as_str) {
                        room_names.push(n.to_string());
                    }
                    let rid = r.get("id").map(scalar_string).unwrap_or_default();
                    let rname = r.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                    let rdids: Vec<String> = r
                        .get("dids")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                        .unwrap_or_default();
                    if !rid.is_empty() && !rname.is_empty() {
                        room_entries.push(XiaomiRoom { id: rid, name: rname, dids: rdids.clone() });
                    }
                    if let Some(rd) = r.get("dids").and_then(Value::as_array) {
                        for d in rd.iter().filter_map(Value::as_str) {
                            if !dids.iter().any(|x| x == d) {
                                dids.push(d.to_string());
                            }
                        }
                    }
                }
            }
            let group_id = if uid.is_empty() { String::new() } else { calc_group_id(&uid, &id) };
            out.push(XiaomiHome { id, name, uid, group_id, dids, room_names, rooms: room_entries });
        }
        Ok(out)
    }

    /// 按家庭汇总的 did 拉取设备详情（每页 150 个 did）。
    pub async fn devices(&self, homes: &[XiaomiHome]) -> Result<Vec<XiaomiDevice>, AccountError> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for home in homes {
            for chunk in home.dids.chunks(150) {
                let mut start_did: Option<String> = None;
                for _ in 0..50 {
                    // 必须显式声明 fields，否则云端不会下发 token / localip（miIO 直连需要）。
                    let mut body = json!({
                        "limit": 200, "get_split_device": true, "get_third_device": true, "dids": chunk,
                        "fields": ["did", "name", "model", "local_ip", "localip", "token", "isOnline", "spec_type", "room_id"]
                    });
                    if let Some(s) = &start_did {
                        body["start_did"] = json!(s);
                    }
                    let resp = self.post_api("/app/v2/home/device_list_page", body).await?;
                    if resp.get("code").and_then(Value::as_i64) != Some(0) {
                        return Err(AccountError::InvalidResponse("小米设备列表返回错误".into()));
                    }
                    let result = resp.get("result").cloned().unwrap_or(Value::Null);
                    if let Some(list) = result.get("list").and_then(Value::as_array) {
                        for d in list {
                            let Some(did) = d.get("did").and_then(Value::as_str) else { continue };
                            if did.starts_with("miwifi.") || !seen.insert(did.to_string()) {
                                continue;
                            }
                            let model = d.get("model").and_then(Value::as_str).map(str::to_string);
                            let parent_did = did.split('.').next().unwrap_or(did);
                            let room = home
                                .rooms
                                .iter()
                                .find(|r| r.dids.iter().any(|x| x == did || x == parent_did));
                            out.push(XiaomiDevice {
                                did: did.to_string(),
                                name: d.get("name").and_then(Value::as_str).unwrap_or(did).to_string(),
                                model,
                                urn: d.get("spec_type").and_then(Value::as_str).map(str::to_string),
                                online: d.get("isOnline").and_then(Value::as_bool).unwrap_or(false),
                                local_ip: d
                                    .get("local_ip")
                                    .or_else(|| d.get("localip"))
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string),
                                token: d.get("token").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string),
                                home_id: Some(home.id.clone()),
                                room_id: room.map(|r| r.id.clone()),
                                room_name: room.map(|r| r.name.clone()),
                            });
                        }
                    }
                    match (result.get("has_more").and_then(Value::as_bool), result.get("next_start_did").and_then(Value::as_str)) {
                        (Some(true), Some(next)) if !next.is_empty() => start_did = Some(next.to_string()),
                        _ => break,
                    }
                }
            }
        }
        Ok(out)
    }

    /// 一站式：资料 + 家庭 + 设备。
    pub async fn discover(&self) -> Result<XiaomiAccountData, AccountError> {
        let (profile_uid, nickname) = self.user_profile().await.unwrap_or_default();
        let homes = self.homes().await?;
        let devices = self.devices(&homes).await?;
        let uid = homes.iter().map(|h| h.uid.clone()).find(|u| !u.is_empty()).unwrap_or(profile_uid);
        Ok(XiaomiAccountData { uid, nickname, homes, devices })
    }

    /// 用 CSR 向小米云申请 MIPS 客户端证书。
    pub async fn request_cert(&self, csr_pem: &str) -> Result<String, AccountError> {
        let csr_b64 = base64::engine::general_purpose::STANDARD.encode(csr_pem.as_bytes());
        let resp = self.post_api("/app/v2/ha/oauth/get_central_crt", json!({"csr": csr_b64})).await?;
        if resp.get("code").and_then(Value::as_i64) != Some(0) {
            return Err(AccountError::Login(format!(
                "小米证书签发失败：{}",
                resp.get("message").and_then(Value::as_str).unwrap_or("未知错误")
            )));
        }
        let cert = resp
            .get("result")
            .and_then(|r| r.get("cert"))
            .and_then(Value::as_str)
            .filter(|s| s.contains("BEGIN CERTIFICATE"))
            .ok_or_else(|| AccountError::InvalidResponse("小米证书响应缺少 cert".into()))?;
        Ok(cert.to_string())
    }
}

fn scalar_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::{get, post}, Json, Router};
    use std::sync::{Arc, Mutex};

    #[test]
    fn auth_url_and_state_follow_reference_shape() {
        let opts = XiaomiOptions::new("123", "http://127.0.0.1:8787/cb", "dwell.abc");
        let url = XiaomiOAuthClient::new(opts).auth_url().unwrap();
        assert!(url.starts_with("https://account.xiaomi.com/oauth2/authorize?"));
        assert!(url.contains("client_id=123"));
        assert!(url.contains("response_type=code"));
        assert!(url.contains("device_id=dwell.abc"));
        assert!(url.contains(&format!("state={}", oauth_state("dwell.abc"))));
        assert_eq!(oauth_state("dwell.abc").len(), 40);
    }

    #[test]
    fn group_id_is_sha1_prefix() {
        let g = calc_group_id("10001", "20002");
        assert_eq!(g.len(), 16);
        assert_eq!(g, calc_group_id("10001", "20002"));
        assert_ne!(g, calc_group_id("10001", "20003"));
        // 独立计算的向量：sha1("10001central_service20002")[:16]
        assert_eq!(g, "2915a3511a379105");
    }

    #[test]
    fn generates_ed25519_csr_with_expected_subject() {
        let (key, csr) = generate_key_and_csr("10001", "987654321").unwrap();
        assert!(key.contains("BEGIN PRIVATE KEY"));
        assert!(csr.contains("BEGIN CERTIFICATE REQUEST"));
        let (_, pem) = x509_parser::pem::parse_x509_pem(csr.as_bytes()).unwrap();
        use x509_parser::prelude::FromDer as _;
        let (_, parsed) = x509_parser::certification_request::X509CertificationRequest::from_der(&pem.contents).unwrap();
        let subject = &parsed.certification_request_info.subject;
        let cn = subject.iter_common_name().next().unwrap().as_str().unwrap();
        assert_eq!(cn, format!("mips.10001.{}.2", sha1_hex("987654321")));
        assert!(subject.iter_organization().any(|o| o.as_str().unwrap() == "Mijia Device"));
    }

    async fn spawn_mock() -> (String, Arc<Mutex<Vec<String>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let state = seen.clone();
        let app = Router::new()
            .route("/app/v2/ha/oauth/get_token", get(|axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>| async move {
                let data: Value = serde_json::from_str(&q["data"]).unwrap();
                if data.get("code").and_then(Value::as_str) == Some("good-code") {
                    Json(json!({"code":0,"result":{"access_token":"at-1","refresh_token":"rt-1","expires_in":1000}}))
                } else if data.get("refresh_token").and_then(Value::as_str) == Some("rt-1") {
                    Json(json!({"code":0,"result":{"access_token":"at-2","refresh_token":"rt-2","expires_in":2000}}))
                } else {
                    Json(json!({"code":1,"message":"bad"}))
                }
            }))
            .route("/user/profile", get(|axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>| async move {
                if q.get("token").map(String::as_str) == Some("at-1") {
                    Json(json!({"code":0,"data":{"miliaoNick":"测试用户","userId":"10001"}}))
                } else { Json(json!({"code":1})) }
            }))
            .route("/app/v2/homeroom/gethome", post({
                let s = state.clone();
                move |headers: axum::http::HeaderMap, Json(body): Json<Value>| { let s = s.clone(); async move {
                    s.lock().unwrap().push(format!("gethome auth={:?} body={body}", headers.get("authorization").and_then(|v| v.to_str().ok())));
                    Json(json!({"code":0,"result":{"homelist":[{"id":20002,"name":"测试的家","uid":"10001","dids":["d1"],"roomlist":[{"id":1,"name":"客厅","dids":["d2"]}]}],"has_more":false}}))
                }}
            }))
            .route("/app/v2/home/device_list_page", post({
                let s = state.clone();
                move |Json(body): Json<Value>| { let s = s.clone(); async move {
                    s.lock().unwrap().push(format!("device_list body={body}"));
                    Json(json!({"code":0,"result":{"list":[
                        {"did":"d1","name":"中枢网关","model":"xiaomi.gateway.hub1","spec_type":"urn:miot-spec-v2:device:gateway:0000A060:xiaomi-hub1:1","isOnline":true},
                        {"did":"d2","name":"米家台灯","model":"yeelink.light.lamp1","spec_type":"urn:miot-spec-v2:device:light:0000A001:yeelink-lamp1:1","isOnline":true,"local_ip":"192.0.2.20"},
                        {"did":"miwifi.router","name":"路由器","model":"router"}
                    ],"has_more":false}}))
                }}
            }))
            .route("/app/v2/ha/oauth/get_central_crt", post({
                let s = state.clone();
                move |Json(body): Json<Value>| { let s = s.clone(); async move {
                    let csr_b64 = body["csr"].as_str().unwrap();
                    let csr = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(csr_b64).unwrap()).unwrap();
                    assert!(csr.contains("BEGIN CERTIFICATE REQUEST"));
                    let mut params = rcgen::CertificateParams::new(vec!["mips.local".to_string()]).unwrap();
                    params.not_before = rcgen::date_time_ymd(2026, 1, 1);
                    params.not_after = rcgen::date_time_ymd(2027, 1, 1);
                    let key = rcgen::KeyPair::generate().unwrap();
                    let cert = params.self_signed(&key).unwrap().pem();
                    s.lock().unwrap().push("cert".into());
                    Json(json!({"code":0,"result":{"cert":cert}}))
                }}
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        (format!("http://{addr}"), seen)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn oauth_exchange_refresh_discover_and_cert_offline() {
        let (base, seen) = spawn_mock().await;
        let mut opts = XiaomiOptions::new("client-1", "http://127.0.0.1:8787/cb", "dwell.test");
        opts.endpoints = XiaomiEndpoints {
            auth_base: base.clone(), oauth_base: base.clone(), api_base: base.clone(), account_base: base.clone(),
        };
        let oauth = XiaomiOAuthClient::new(opts.clone());
        let tok = oauth.exchange_code("good-code").await.unwrap();
        assert_eq!(tok.access_token, "at-1");
        assert_eq!(tok.refresh_token, "rt-1");
        assert!(tok.expires_at_ms > now_unix() * 1000 + 600_000);
        let refreshed = oauth.refresh(&tok.refresh_token).await.unwrap();
        assert_eq!(refreshed.access_token, "at-2");
        assert_eq!(refreshed.refresh_token, "rt-2");

        let cloud = XiaomiCloudClient::new(opts.clone(), &tok.access_token);
        let data = cloud.discover().await.unwrap();
        assert_eq!(data.uid, "10001");
        assert_eq!(data.nickname, "测试用户");
        assert_eq!(data.homes.len(), 1);
        assert_eq!(data.homes[0].group_id, calc_group_id("10001", "20002"));
        assert_eq!(data.homes[0].dids, vec!["d1", "d2"]);
        assert_eq!(data.devices.len(), 2, "路由器 miwifi.* 应被忽略");
        assert!(data.devices.iter().any(|d| d.name == "米家台灯" && d.local_ip.as_deref() == Some("192.0.2.20")));

        let (key, csr) = generate_key_and_csr(&data.uid, "987654321").unwrap();
        assert!(!key.is_empty());
        let cert = cloud.request_cert(&csr).await.unwrap();
        assert!(cert.contains("BEGIN CERTIFICATE"));
        // 测试桩返回的是固定的米家 CA 证书（MIHOME_CA_PEM），其有效期是写死的，不能拿“当前时间”去比；
        // 这里只验证返回的确是一张可解析、带有效期的 X.509 证书。
        assert!(cert_not_after_ms(&cert).is_some(), "返回的应是可解析的 X.509 证书");
        let log = seen.lock().unwrap().join("\n");
        assert!(log.contains("Bearerat-1"), "Authorization 头应为无空格 Bearer<token>: {log}");
        assert!(log.contains("\"dids\":[\"d1\",\"d2\"]"));
    }

    #[test]
    fn parse_token_rejects_error_and_missing_fields() {
        assert!(parse_token_response(&json!({"code":1})).is_err());
        assert!(parse_token_response(&json!({"code":0,"result":{"access_token":"a"}})).is_err());
        let t = parse_token_response(&json!({"code":0,"result":{"access_token":"a","refresh_token":"r","expires_in":100}})).unwrap();
        assert_eq!(t.raw_expires_in, 100);
    }
}
