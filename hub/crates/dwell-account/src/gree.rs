//! 格力云账号协议（参考 `hass-gree/gree-climate` 的 `aiogree/cloud_api.py`）。
//!
//! 流程：AES-128-ECB(PKCS7) 加密 JSON 请求 → POST `enRes` → Base64 解码并解密 JSON。
//! 登录拿到 `uid/token` 后依次查家庭与设备，设备条目里的 `key` 即本地 UDP 控制密钥。
//! **未经真实格力账号验证**；仅用本地模拟服务按参考算法做了离线互操作测试。

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use base64::Engine as _;
use md5::{Digest as _, Md5};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tracing::debug;

use crate::{now_unix, utc_components, AccountError};

const APP_ID: &str = "4920681951525131286";
const APP_HASH: &str = "0fa513124aa97781d1f3f40d61ca1a89";
const AES_KEY: &[u8; 16] = b"#G$&^jgfujy6ujxt";
const GAEN1: &str = "5ac2bdf935bcca70";

/// 格力云区域。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum GreeRegion {
    Au,
    Cn,
    As,
    Eu,
    In,
    La,
    Me,
    Us,
    Ru,
    Sa,
}

impl GreeRegion {
    pub fn parse(text: &str) -> Result<Self, AccountError> {
        match text.trim().to_ascii_uppercase().as_str() {
            "AU" => Ok(Self::Au),
            "CN" => Ok(Self::Cn),
            "AS" => Ok(Self::As),
            "EU" => Ok(Self::Eu),
            "IN" => Ok(Self::In),
            "LA" => Ok(Self::La),
            "ME" => Ok(Self::Me),
            "US" => Ok(Self::Us),
            "RU" => Ok(Self::Ru),
            "SA" => Ok(Self::Sa),
            other => Err(AccountError::Unsupported(format!("格力区域 {other}"))),
        }
    }

    pub fn base_url(self) -> &'static str {
        match self {
            Self::Au => "https://augrih.gree.com",
            Self::Cn => "https://grih.gree.com",
            Self::As => "https://hkgrih.gree.com",
            Self::Eu => "https://eugrih.gree.com",
            Self::In => "https://ingrih.gree.com",
            Self::La => "https://lagrih.gree.com",
            Self::Me => "https://megrih.gree.com",
            Self::Us => "https://nagrih.gree.com",
            Self::Ru => "https://rugrih.gree.com",
            Self::Sa => "https://sagrih.gree.com",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GreeCredentials {
    pub user_id: String,
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GreeHome {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GreeDevice {
    /// 12 位小写十六进制 MAC。
    pub mac: String,
    pub pmac: String,
    pub name: String,
    /// 云端返回的原始本地控制密钥（保留大小写）：常见为 16 个 ASCII 字符，直接作为 AES-128 密钥字节。
    pub key: String,
    pub model: Option<String>,
    pub home_id: String,
}

#[derive(Debug, Clone)]
pub struct GreeClient {
    base_url: String,
    username: String,
    password: String,
    http: reqwest::Client,
    creds: Option<GreeCredentials>,
}

impl GreeClient {
    pub fn new(
        region: GreeRegion,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        Self::with_base_url(region.base_url(), username, password)
    }

    /// 覆盖云地址（测试或自建代理用）。
    pub fn with_base_url(
        base_url: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            username: username.into(),
            password: password.into(),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(20))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            creds: None,
        }
    }

    pub fn credentials(&self) -> Option<&GreeCredentials> {
        self.creds.as_ref()
    }

    pub async fn login(&mut self) -> Result<GreeCredentials, AccountError> {
        let secs = now_unix();
        let t = gree_time(secs);
        let password = gree_password_hash(&self.password, &t);
        let body = prepare_body_at(
            json!({"psw": password, "t": t, "user": self.username}),
            &["user", "psw", "t"],
            secs,
        );
        let data = self.send("/App/UserLoginV2", &body).await?;
        if let Some(code) = data.get("r").and_then(Value::as_i64) {
            if code != 200 {
                let msg = data
                    .get("msg")
                    .and_then(Value::as_str)
                    .unwrap_or("未知错误");
                return Err(AccountError::Login(format!(
                    "格力账号登录被拒绝（r={code}）：{msg}"
                )));
            }
        }
        let (uid, token) = extract_login(&data)
            .ok_or_else(|| AccountError::InvalidResponse("格力登录响应缺少 uid/token".into()))?;
        let creds = GreeCredentials {
            user_id: uid,
            token,
        };
        self.creds = Some(creds.clone());
        Ok(creds)
    }

    fn creds(&self) -> Result<&GreeCredentials, AccountError> {
        self.creds
            .as_ref()
            .ok_or_else(|| AccountError::Login("尚未登录格力云".into()))
    }

    pub async fn homes(&self) -> Result<Vec<GreeHome>, AccountError> {
        let c = self.creds()?;
        let body = prepare_body_at(
            json!({"token": c.token, "uid": c.user_id}),
            &["token", "uid"],
            now_unix(),
        );
        let data = self.send("/App/GetHomes", &body).await?;
        let list = data
            .get("home")
            .and_then(Value::as_array)
            .ok_or_else(|| AccountError::InvalidResponse("格力家庭列表格式异常".into()))?;
        Ok(list
            .iter()
            .filter_map(|h| {
                let id = scalar_to_string(h.get("id")?)?;
                let name = h
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("我的家")
                    .trim()
                    .to_string();
                Some(GreeHome { id, name })
            })
            .collect())
    }

    pub async fn devices(&self, home_id: &str) -> Result<Vec<GreeDevice>, AccountError> {
        let c = self.creds()?;
        let home_value: Value = home_id
            .parse::<i64>()
            .map(Value::from)
            .unwrap_or_else(|_| Value::from(home_id));
        let body = prepare_body_at(
            json!({"token": c.token, "homeId": home_value, "uid": c.user_id}),
            &["token", "uid", "homeId"],
            now_unix(),
        );
        let data = self.send("/App/GetDevsInRoomsOfHomeV2", &body).await?;
        let rooms = data
            .get("rooms")
            .and_then(Value::as_array)
            .ok_or_else(|| AccountError::InvalidResponse("格力设备列表格式异常".into()))?;
        let mut out = Vec::new();
        let mut raw_count = 0usize;
        for room in rooms {
            let Some(devs) = room.get("devs").and_then(Value::as_array) else {
                continue;
            };
            for d in devs {
                raw_count += 1;
                // 只记录诊断所需的非敏感元数据，绝不输出 key 内容。
                let key_len = d.get("key").and_then(Value::as_str).map(|s| s.trim().len());
                let mac_len = d
                    .get("mac")
                    .and_then(Value::as_str)
                    .map(|s| normalize_mac(s).len());
                debug!(
                    home_id,
                    mac_len,
                    key_len,
                    model = ?d.get("prodModel").or_else(|| d.get("model")),
                    name = ?d.get("name"),
                    parsed = parse_device(d, home_id).is_some(),
                    fields = ?d.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()),
                    "gree cloud device entry"
                );
                if let Some(dev) = parse_device(d, home_id) {
                    out.push(dev);
                }
            }
        }
        debug!(home_id, raw_count, parsed = out.len(), "gree cloud device list parsed");
        Ok(out)
    }

    /// 遍历账号下所有家庭并去重（同 MAC 只保留第一条）。
    pub async fn all_devices(&self) -> Result<Vec<GreeDevice>, AccountError> {
        let homes = self.homes().await?;
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for h in homes {
            for d in self.devices(&h.id).await? {
                if seen.insert(d.mac.clone()) {
                    out.push(d);
                }
            }
        }
        Ok(out)
    }

    async fn send(&self, endpoint: &str, body: &Value) -> Result<Value, AccountError> {
        let text = serde_json::to_string(body).map_err(|e| AccountError::Crypto(e.to_string()))?;
        let cipher = gree_encrypt(&text)?;
        let form = base64::engine::general_purpose::STANDARD.encode(cipher);
        let resp = self
            .http
            .post(format!("{}{endpoint}", self.base_url))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("Gaen1", GAEN1)
            .header("Charset", "utf-8")
            .body(form)
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(AccountError::Http(status.as_u16()));
        }
        let envelope: Value = resp.json().await?;
        let en_res = envelope
            .get("enRes")
            .and_then(Value::as_str)
            .ok_or_else(|| AccountError::InvalidResponse("格力响应缺少 enRes".into()))?;
        let raw = base64::engine::general_purpose::STANDARD
            .decode(en_res.trim())
            .map_err(|e| AccountError::Crypto(format!("enRes base64: {e}")))?;
        let plain = gree_decrypt(&raw)?;
        serde_json::from_slice(&plain)
            .map_err(|e| AccountError::InvalidResponse(format!("格力明文 JSON: {e}")))
    }
}

fn parse_device(v: &Value, home_id: &str) -> Option<GreeDevice> {
    let mac_raw = v.get("mac")?.as_str()?;
    let mac = normalize_mac(mac_raw);
    if mac.len() != 12 {
        return None;
    }
    let key = v.get("key").and_then(Value::as_str)?.trim().to_string();
    if decode_cloud_key(&key).is_none() {
        return None;
    }
    let name = v
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("格力空调 {}", &mac[mac.len() - 4..]));
    let model = v
        .get("prodModel")
        .or_else(|| v.get("model"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some(GreeDevice {
        mac,
        pmac: v
            .get("pmac")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        name,
        key,
        model,
        home_id: home_id.to_string(),
    })
}

/// 把格力云返回的 `key` 转成格力本地协议使用的 16 字节 AES-128 密钥。
///
/// 真机云端返回的是 **16 个 ASCII 字符**（例如 `s5h0vcJrYgN0D5S9`），这些字符的 ASCII 字节就是密钥本身，
/// 不能按十六进制解码（那样只有 8 字节，且大小写必须原样保留）。同时兼容旧格式：32 位十六进制字符串按字节解码。
pub fn decode_cloud_key(raw: &str) -> Option<Vec<u8>> {
    let s = raw.trim();
    let bytes = s.as_bytes();
    if bytes.len() == 32 && bytes.iter().all(|b| b.is_ascii_hexdigit()) {
        let mut out = Vec::with_capacity(16);
        for pair in bytes.chunks_exact(2) {
            let hi = (pair[0] as char).to_digit(16)?;
            let lo = (pair[1] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
        }
        return Some(out);
    }
    if bytes.len() == 16 {
        return Some(bytes.to_vec());
    }
    None
}

fn normalize_mac(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_hexdigit())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn scalar_to_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn extract_login(data: &Value) -> Option<(String, String)> {
    let obj = if data.get("uid").is_some() {
        data
    } else {
        data.get("data")?
    };
    let uid = scalar_to_string(obj.get("uid")?)?;
    let token = obj.get("token")?.as_str()?.to_string();
    if uid.is_empty() || token.is_empty() {
        return None;
    }
    Some((uid, token))
}

fn md5_hex(text: &str) -> String {
    hex::encode(Md5::digest(text.as_bytes()))
}

/// UTC `YYYY-MM-DD HH:MM:SS`。
pub(crate) fn gree_time(secs: i64) -> String {
    let (y, mo, d, h, mi, s) = utc_components(secs);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

/// 参考实现：`h = md5(md5(password) + password); psw = md5(h + t)`。
pub(crate) fn gree_password_hash(password: &str, t: &str) -> String {
    let h = md5_hex(&format!("{}{}", md5_hex(password), password));
    md5_hex(&format!("{h}{t}"))
}

/// 参考实现 `_prepare_body`：附加 `api.{appId,r,t,vc}` 与 `datVc`。
pub(crate) fn prepare_body_at(payload: Value, hash_props: &[&str], secs: i64) -> Value {
    let t = gree_time(secs);
    let vc = md5_hex(&format!("{APP_ID}_{APP_HASH}_{t}_{secs}"));
    let props = hash_props
        .iter()
        .map(|p| {
            payload
                .get(*p)
                .map(scalar_to_string)
                .unwrap_or(None)
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join("_");
    let dat_vc = md5_hex(&format!("{APP_HASH}_{props}"));
    let mut out = Map::new();
    out.insert(
        "api".into(),
        json!({"appId": APP_ID, "r": secs, "t": t, "vc": vc}),
    );
    out.insert("datVc".into(), Value::String(dat_vc));
    if let Value::Object(payload) = payload {
        for (k, v) in payload {
            out.insert(k, v);
        }
    }
    Value::Object(out)
}

pub(crate) fn gree_encrypt(plain: &str) -> Result<Vec<u8>, AccountError> {
    let pad = 16 - (plain.len() % 16);
    let mut buf = plain.as_bytes().to_vec();
    buf.extend(std::iter::repeat_n(pad as u8, pad));
    let cipher = aes::Aes128::new(AES_KEY.into());
    for chunk in buf.chunks_exact_mut(16) {
        cipher.encrypt_block(aes::Block::from_mut_slice(chunk));
    }
    Ok(buf)
}

pub(crate) fn gree_decrypt(cipher: &[u8]) -> Result<Vec<u8>, AccountError> {
    if cipher.is_empty() || cipher.len() % 16 != 0 {
        return Err(AccountError::Crypto("AES 密文长度非法".into()));
    }
    let mut buf = cipher.to_vec();
    let aes = aes::Aes128::new(AES_KEY.into());
    for chunk in buf.chunks_exact_mut(16) {
        aes.decrypt_block(aes::Block::from_mut_slice(chunk));
    }
    let pad = *buf.last().unwrap_or(&0) as usize;
    if pad == 0
        || pad > 16
        || buf.len() < pad
        || !buf[buf.len() - pad..].iter().all(|b| *b as usize == pad)
    {
        return Err(AccountError::Crypto("AES 解密失败：PKCS7 填充非法".into()));
    }
    buf.truncate(buf.len() - pad);
    Ok(buf)
}

/// 测试辅助：把明文 JSON 加密为格力云 `{"enRes": "..."}` 响应信封。
/// 仅在启用 `test-support` feature 时编译，不用于生产路径。
#[cfg(feature = "test-support")]
pub fn mock_envelope_for_test(plain: &serde_json::Value) -> String {
    use base64::Engine as _;
    let cipher = gree_encrypt(&plain.to_string()).expect("encrypt mock response");
    serde_json::json!({
        "enRes": base64::engine::general_purpose::STANDARD.encode(cipher)
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_and_signature_match_reference_vectors() {
        let t = gree_time(1_767_323_045);
        assert_eq!(t, "2026-01-02 03:04:05");
        let psw = gree_password_hash("hunter2", &t);
        assert_eq!(psw, "2fb1019bdffe54849865bad94b8c47fa");
        let body = prepare_body_at(
            json!({"psw": psw, "t": t, "user": "13800000000"}),
            &["user", "psw", "t"],
            1_767_323_045,
        );
        assert_eq!(body["api"]["vc"], "2321631fdbe1838e7d906125cbfbdd97");
        assert_eq!(body["datVc"], "4d2d673e53e7bbfc0253446b8c310857");
        assert_eq!(body["api"]["appId"], APP_ID);
    }

    #[test]
    fn aes_roundtrip_and_padding_rejection() {
        let ct = gree_encrypt(r#"{"t":"test"}"#).unwrap();
        assert_eq!(ct.len() % 16, 0);
        assert_eq!(gree_decrypt(&ct).unwrap(), br#"{"t":"test"}"#);
        assert!(gree_decrypt(&[0u8; 15]).is_err());
        assert!(gree_decrypt(&[0u8; 16]).is_err());
    }

    #[test]
    fn parses_nested_and_flat_login_shapes() {
        let a = json!({"uid": 7, "token": "t1"});
        assert_eq!(extract_login(&a), Some(("7".into(), "t1".into())));
        let b = json!({"data": {"uid": "8", "token": "t2"}});
        assert_eq!(extract_login(&b), Some(("8".into(), "t2".into())));
        assert!(extract_login(&json!({"data": {"uid": 8}})).is_none());
    }

    #[test]
    fn accepts_real_16_char_cloud_key_and_preserves_case() {
        // 真机云端返回：key 为 16 个 ASCII 字符，prodModel 为空字符串。
        let d = json!({
            "mac": "AABBCCDDEEFF",
            "name": "空调",
            "key": "s5h0vcJrYgN0D5S9",
            "prodModel": ""
        });
        let dev = parse_device(&d, "22548048").expect("16 字符密钥不应再被过滤");
        assert_eq!(dev.mac, "aabbccddeeff");
        assert_eq!(dev.name, "空调");
        assert_eq!(dev.key, "s5h0vcJrYgN0D5S9", "大小写必须原样保留");
        assert_eq!(dev.model, None, "空型号应视为未知");
        assert_eq!(decode_cloud_key(&dev.key).unwrap(), b"s5h0vcJrYgN0D5S9");
        // 旧格式 32 位十六进制仍兼容。
        assert_eq!(decode_cloud_key(&"0a".repeat(16)).unwrap(), vec![0x0a; 16]);
        assert!(decode_cloud_key("too-short").is_none());
        assert!(parse_device(&json!({"mac": "aabbccddeeff", "key": ""}), "1").is_none());
    }
}
