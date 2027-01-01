//! 美的美居（MeijuCloud，国内）账号协议，参考 `wuwentao/midea-lan` 的 `midealan/cloud.py`。
//!
//! 仅移植「账号登录 → 家庭/设备列表 → getToken 取本地 token/key」这条链路；
//! 不含 TLS 证书设备（udp_version≥4）、海外 SmartHome/TSmartLife、Lua/透明通道。
//! 请求签名：`HMAC-SHA256(hmac_key, iot_key + body + random)`，响应 AES 会话密钥用于解密设备 SN（本模块不需要 SN）。
//! **未经真实美居账号验证**，仅以本地模拟服务做离线互操作测试。

#[cfg(test)]
use aes::cipher::BlockEncrypt;
use aes::cipher::{BlockDecrypt, KeyInit};
use base64::Engine as _;
use md5::{Digest as _, Md5};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::Sha256;

use crate::{now_unix, utc_components, AccountError};

const APP_ID: &str = "900";
const APP_KEY: &str = "46579c15";
const LOGIN_KEY: &str = "ad0ee21d48a64bf49f4fb583ab76e799";
const IOT_KEY: &str = "prod_secret123@muc";
const HMAC_KEY: &str = "PROD_VnoClJI9aikS8dyy";
const FIXED_KEY: &[u8; 16] = b"96c7acdfdb8af79a";
const DEFAULT_BASE: &str = "https://mp-prod.smartmidea.net/mas/v5/app/proxy?alias=";

type Aes128 = aes::Aes128;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MideaHome {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MideaBoundDevice {
    /// 十进制 applianceCode。
    pub appliance_id: String,
    pub name: String,
    /// `ac` / `e2` / `e3`，对应现有适配器的 `MideaKind`。
    pub kind: String,
    pub model: Option<String>,
    pub online: bool,
    pub token_hex: String,
    pub key_hex: String,
}

#[derive(Debug, Clone)]
pub struct MideaCloudClient {
    base_url: String,
    account: String,
    password: String,
    http: reqwest::Client,
    device_id: String,
    access_token: Option<String>,
    session_key: Option<[u8; 16]>,
}

impl MideaCloudClient {
    pub fn new(account: impl Into<String>, password: impl Into<String>) -> Self {
        Self::with_base_url(DEFAULT_BASE, account, password)
    }

    /// 覆盖 API 基地址（测试用）。末尾应保留 `?alias=`。
    pub fn with_base_url(
        base_url: impl Into<String>,
        account: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        let account = account.into();
        Self {
            base_url: base_url.into(),
            device_id: midea_device_id(&account),
            account,
            password: password.into(),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(20))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            access_token: None,
            session_key: None,
        }
    }

    pub fn is_logged_in(&self) -> bool {
        self.access_token.is_some()
    }

    /// 登录并保存 accessToken 与会话 AES key。
    pub async fn login(&mut self) -> Result<(), AccountError> {
        let login_id = self.login_id().await?;
        let stamp = midea_stamp(now_unix());
        let pwd = &self.password;
        let iot_data = json!({
            "clientType": 1,
            "deviceId": self.device_id,
            "iampwd": midea_iam_password(pwd),
            "iotAppId": APP_ID,
            "loginAccount": self.account,
            "password": midea_encrypt_password(&login_id, pwd),
            "reqId": crate::random_req_id(),
            "stamp": stamp,
        });
        let payload = json!({
            "iotData": iot_data,
            "data": {"appKey": APP_KEY, "deviceId": self.device_id, "platform": 2},
            "timestamp": stamp,
            "stamp": stamp,
        });
        let data = self.api_request("/mj/user/login", payload).await?;
        let token = data
            .get("mdata")
            .and_then(|m| m.get("accessToken"))
            .and_then(Value::as_str)
            .ok_or_else(|| AccountError::InvalidResponse("美居登录响应缺少 accessToken".into()))?;
        let enc_key = data
            .get("key")
            .and_then(Value::as_str)
            .ok_or_else(|| AccountError::InvalidResponse("美居登录响应缺少会话 key".into()))?;
        let key_bytes = aes_decrypt_hex(FIXED_KEY, enc_key)?;
        let session: [u8; 16] = key_bytes
            .as_slice()
            .try_into()
            .map_err(|_| AccountError::InvalidResponse("美居会话 key 长度不是 16 字节".into()))?;
        self.access_token = Some(token.to_string());
        self.session_key = Some(session);
        Ok(())
    }

    async fn login_id(&self) -> Result<String, AccountError> {
        let mut data = self.general_data();
        data.insert("loginAccount".into(), Value::String(self.account.clone()));
        let resp = self
            .api_request("/v1/user/login/id/get", Value::Object(data))
            .await?;
        resp.get("loginId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| AccountError::InvalidResponse("美居登录响应缺少 loginId".into()))
    }

    pub async fn homes(&self) -> Result<Vec<MideaHome>, AccountError> {
        let data = self
            .api_request("/v1/homegroup/list/get", json!({}))
            .await?;
        let list = data
            .get("homeList")
            .and_then(Value::as_array)
            .ok_or_else(|| AccountError::InvalidResponse("美居家庭列表格式异常".into()))?;
        Ok(list
            .iter()
            .filter_map(|h| {
                let id = scalar_string(h.get("homegroupId")?)?;
                let name = h
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("我的家")
                    .to_string();
                Some(MideaHome { id, name })
            })
            .collect())
    }

    /// 某家庭下的空调/热水器（只返回现有适配器支持的 `ac/e2/e3`）。
    pub async fn appliances(&self, home_id: &str) -> Result<Vec<MideaAppliance>, AccountError> {
        let data = self
            .api_request(
                "/v1/appliance/home/list/get",
                json!({"homegroupId": home_id}),
            )
            .await?;
        let homes = data
            .get("homeList")
            .and_then(Value::as_array)
            .ok_or_else(|| AccountError::InvalidResponse("美居设备列表格式异常".into()))?;
        let mut out = Vec::new();
        for home in homes {
            let Some(rooms) = home.get("roomList").and_then(Value::as_array) else {
                continue;
            };
            for room in rooms {
                let Some(apps) = room.get("applianceList").and_then(Value::as_array) else {
                    continue;
                };
                for a in apps {
                    if let Some(app) = parse_appliance(a, home_id) {
                        out.push(app);
                    }
                }
            }
        }
        Ok(out)
    }

    /// 获取单台设备的本地 token/key（按参考实现优先 v2，再回退 v1）。
    pub async fn cloud_keys(
        &self,
        appliance_id: &str,
        homes: &[MideaHome],
    ) -> Result<(String, String), AccountError> {
        let id: u64 = appliance_id
            .parse()
            .map_err(|_| AccountError::InvalidResponse("applianceCode 非十进制整数".into()))?;
        let methods = derive_udp_ids(id);
        let mut collected: std::collections::BTreeMap<u8, (String, String)> =
            std::collections::BTreeMap::new();
        let mut primary = false;
        for home in homes {
            for (udp_id, method) in &methods {
                let mut data = self.general_data();
                data.insert("homegroupId".into(), Value::String(home.id.clone()));
                data.insert("udpid".into(), Value::String(udp_id.clone()));
                data.insert("applianceCodes".into(), json!([appliance_id]));
                if let Ok(resp) = self
                    .api_request("/v2/iot/secure/getToken", Value::Object(data))
                    .await
                {
                    if let Some(pair) = pick_token(&resp, udp_id) {
                        if *method == 1 || *method == 2 {
                            primary = true;
                        }
                        collected.insert(*method, pair);
                    }
                }
            }
            if primary {
                break;
            }
        }
        if !primary {
            for (udp_id, method) in &methods {
                if collected.contains_key(method) {
                    continue;
                }
                let mut data = self.general_data();
                data.insert("udpid".into(), Value::String(udp_id.clone()));
                data.insert(
                    "applianceCodes".into(),
                    Value::String(appliance_id.to_string()),
                );
                if let Ok(resp) = self
                    .api_request("/v1/iot/secure/getToken", Value::Object(data))
                    .await
                {
                    if let Some(pair) = pick_token(&resp, udp_id) {
                        collected.insert(*method, pair);
                    }
                }
            }
        }
        for method in [1u8, 2u8, 0u8] {
            if let Some(pair) = collected.get(&method) {
                return Ok(pair.clone());
            }
        }
        Err(AccountError::Login(
            "美居云端没有返回该设备的 token/key（设备可能仅支持 TLS 云端通道或未绑定家庭）".into(),
        ))
    }

    /// 登录后遍历家庭与设备，拉取每台支持的设备的本地密钥。
    pub async fn bind_all(&mut self) -> Result<Vec<MideaBoundDevice>, AccountError> {
        if !self.is_logged_in() {
            self.login().await?;
        }
        let homes = self.homes().await?;
        let mut out = Vec::new();
        for home in &homes {
            for app in self.appliances(&home.id).await? {
                let (token_hex, key_hex) = self.cloud_keys(&app.appliance_id, &homes).await?;
                out.push(MideaBoundDevice {
                    appliance_id: app.appliance_id,
                    name: app.name,
                    kind: app.kind,
                    model: app.model,
                    online: app.online,
                    token_hex,
                    key_hex,
                });
            }
        }
        Ok(out)
    }

    fn general_data(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("src".into(), json!(APP_ID));
        m.insert("format".into(), json!("2"));
        m.insert("stamp".into(), json!(midea_stamp(now_unix())));
        m.insert("platformId".into(), json!("1"));
        m.insert("deviceId".into(), json!(self.device_id));
        m.insert("reqId".into(), json!(crate::random_req_id()));
        m.insert("uid".into(), Value::Null);
        m.insert("clientType".into(), json!("1"));
        m.insert("appId".into(), json!(APP_ID));
        m.insert("language".into(), json!("en_US"));
        m
    }

    async fn api_request(&self, endpoint: &str, mut data: Value) -> Result<Value, AccountError> {
        let obj = data
            .as_object_mut()
            .ok_or_else(|| AccountError::InvalidResponse("请求体不是对象".into()))?;
        if !obj.contains_key("reqId") {
            obj.insert("reqId".into(), json!(crate::random_req_id()));
        }
        if !obj.contains_key("stamp") {
            obj.insert("stamp".into(), json!(midea_stamp(now_unix())));
        }
        let dump = serde_json::to_string(&data).map_err(|e| AccountError::Crypto(e.to_string()))?;
        let random = now_unix().to_string();
        let sign = midea_sign(&dump, &random);
        let mut req = self
            .http
            .post(format!("{}{endpoint}", self.base_url))
            .header("content-type", "application/json; charset=utf-8")
            .header("secretVersion", "1")
            .header("sign", sign)
            .header("random", random)
            .body(dump);
        if let Some(token) = &self.access_token {
            req = req.header("accessToken", token);
        }
        let resp = req.send().await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(AccountError::Http(status.as_u16()));
        }
        let envelope: Value = resp.json().await?;
        let code = envelope
            .get("code")
            .and_then(|v| {
                v.as_i64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            })
            .ok_or_else(|| AccountError::InvalidResponse("美居响应缺少 code".into()))?;
        if code != 0 {
            let msg = envelope.get("msg").and_then(Value::as_str).unwrap_or("");
            return Err(if endpoint.contains("login") {
                AccountError::Login(format!("美居登录被拒绝（code={code}）：{msg}"))
            } else {
                AccountError::InvalidResponse(format!("美居接口 {endpoint} 返回 code={code} {msg}"))
            });
        }
        envelope
            .get("data")
            .filter(|d| d.is_object())
            .cloned()
            .ok_or_else(|| AccountError::InvalidResponse("美居响应 data 不是对象".into()))
    }
}

#[derive(Debug, Clone)]
pub struct MideaAppliance {
    pub appliance_id: String,
    pub name: String,
    pub kind: String,
    pub model: Option<String>,
    pub online: bool,
}

fn parse_appliance(v: &Value, _home_id: &str) -> Option<MideaAppliance> {
    let appliance_id = scalar_string(v.get("applianceCode")?)?;
    let type_text = match v.get("type")? {
        Value::String(s) => s
            .trim()
            .trim_start_matches("0x")
            .trim_start_matches("0X")
            .to_string(),
        Value::Number(n) => format!("{:X}", n.as_u64()?),
        _ => return None,
    };
    let type_code = u64::from_str_radix(&type_text, 16).ok()?;
    let kind = match type_code {
        0xAC => "ac",
        0xE2 => "e2",
        0xE3 => "e3",
        _ => return None,
    };
    let name = v
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("美的设备 {appliance_id}"));
    let model = v
        .get("productModel")
        .or_else(|| v.get("modelNumber"))
        .and_then(scalar_string)
        .filter(|s| !s.is_empty() && s != "0");
    Some(MideaAppliance {
        appliance_id,
        name,
        kind: kind.to_string(),
        model,
        online: v.get("onlineStatus").and_then(Value::as_str) == Some("1"),
    })
}

fn scalar_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn pick_token(resp: &Value, udp_id: &str) -> Option<(String, String)> {
    let list = resp.get("tokenlist")?.as_array()?;
    let mut result = None;
    for item in list {
        if item.get("udpId").and_then(Value::as_str) != Some(udp_id) {
            continue;
        }
        let Some(token) = item.get("token").and_then(Value::as_str) else {
            continue;
        };
        let Some(key) = item.get("key").and_then(Value::as_str) else {
            continue;
        };
        let token = token.to_ascii_lowercase();
        let key = key.to_ascii_lowercase();
        if is_hex_pair(&token, &key) {
            result = Some((token, key));
        }
    }
    result
}

fn is_hex_pair(a: &str, b: &str) -> bool {
    let ok =
        |s: &str| !s.is_empty() && s.len() % 2 == 0 && s.bytes().all(|c| c.is_ascii_hexdigit());
    ok(a) && ok(b)
}

/// 参考 `CloudSecurity.get_udp_id`：sha256(设备 ID 字节) 前后半异或取前 16 字节。
pub(crate) fn derive_udp_ids(appliance_id: u64) -> Vec<(String, u8)> {
    let mut methods: Vec<(String, u8)> = Vec::new();
    let mut push = |bytes: Vec<u8>, method: u8| {
        let digest = Sha256::digest(&bytes);
        let mut out = [0u8; 16];
        for i in 0..16 {
            out[i] = digest[i] ^ digest[i + 16];
        }
        let id = hex::encode(out);
        if !methods.iter().any(|(existing, _)| existing == &id) {
            methods.push((id, method));
        }
    };
    // 1 = BIG：to_bytes(6, "big")（取 8 字节大端的低 6 字节）。
    push(appliance_id.to_be_bytes()[2..].to_vec(), 1);
    // 2 = LITTLE：to_bytes(6, "little")。
    push(appliance_id.to_le_bytes()[..6].to_vec(), 2);
    // 0 = REVERSED_BIG：reversed(to_bytes(8, "big"))。
    let mut rev = appliance_id.to_be_bytes();
    rev.reverse();
    push(rev.to_vec(), 0);
    methods
}

fn midea_device_id(account: &str) -> String {
    let digest = Sha256::digest(format!("Hello, {account}!").as_bytes());
    hex::encode(&digest[..8])
}

fn midea_stamp(secs: i64) -> String {
    let (y, mo, d, h, mi, s) = utc_components(secs);
    format!("{y:04}{mo:02}{d:02}{h:02}{mi:02}{s:02}")
}

fn sha256_hex(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

fn midea_encrypt_password(login_id: &str, password: &str) -> String {
    let inner = sha256_hex(&format!("{login_id}{}{LOGIN_KEY}", sha256_hex(password)));
    // 参考实现是 SHA256(login_id + sha256hex(password) + login_key) 的十六进制；上面已计算。
    inner
}

fn midea_iam_password(password: &str) -> String {
    let first = hex::encode(Md5::digest(password.as_bytes()));
    hex::encode(Md5::digest(first.as_bytes()))
}

fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        let d = Sha256::digest(key);
        k[..32].copy_from_slice(&d);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.iter().map(|b| b ^ 0x36).collect::<Vec<u8>>());
    inner.update(msg);
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(k.iter().map(|b| b ^ 0x5c).collect::<Vec<u8>>());
    outer.update(inner_digest);
    hex::encode(outer.finalize())
}

/// 请求签名：`HMAC-SHA256(hmac_key, iot_key + body + random)`。
pub(crate) fn midea_sign(dump: &str, random: &str) -> String {
    let msg = format!("{IOT_KEY}{dump}{random}");
    hmac_sha256_hex(HMAC_KEY.as_bytes(), msg.as_bytes())
}

#[cfg(test)]
fn aes_encrypt_ecb(key: &[u8; 16], plain: &[u8]) -> Vec<u8> {
    let pad = 16 - (plain.len() % 16);
    let mut buf = plain.to_vec();
    buf.extend(std::iter::repeat_n(pad as u8, pad));
    let cipher = Aes128::new(key.into());
    for chunk in buf.chunks_exact_mut(16) {
        cipher.encrypt_block(aes::Block::from_mut_slice(chunk));
    }
    buf
}

fn aes_decrypt_ecb(key: &[u8; 16], cipher: &[u8]) -> Result<Vec<u8>, AccountError> {
    if cipher.is_empty() || cipher.len() % 16 != 0 {
        return Err(AccountError::Crypto("AES 密文长度非法".into()));
    }
    let mut buf = cipher.to_vec();
    let aes = Aes128::new(key.into());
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

fn aes_decrypt_hex(key: &[u8; 16], hex_cipher: &str) -> Result<Vec<u8>, AccountError> {
    let raw = hex::decode(hex_cipher.trim())
        .or_else(|_| base64::engine::general_purpose::STANDARD.decode(hex_cipher.trim()))
        .map_err(|_| AccountError::Crypto("会话 key 不是合法十六进制/base64".into()))?;
    aes_decrypt_ecb(key, &raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_id_and_passwords_match_reference_formulas() {
        assert_eq!(midea_device_id("10000000000").len(), 16);
        let p = midea_iam_password("hunter2");
        assert_eq!(p, {
            let first = format!("{:x}", Md5::digest(b"hunter2"));
            format!("{:x}", Md5::digest(first.as_bytes()))
        });
        let enc = midea_encrypt_password("login-1", "hunter2");
        assert_eq!(enc.len(), 64);
        // 与参考实现的分步 SHA256 公式一致（手工展开）。
        let h1 = sha256_hex("hunter2");
        assert_eq!(enc, sha256_hex(&format!("login-1{h1}{LOGIN_KEY}")));
    }

    #[test]
    fn udp_id_derivation_is_deterministic_and_deduplicated() {
        let ids = derive_udp_ids(151234567890123);
        assert_eq!(ids.len(), 3);
        assert!(ids.iter().all(|(id, _)| id.len() == 32));
        assert_eq!(ids[0].1, 1);
        assert_eq!(ids[1].1, 2);
        assert_eq!(ids[2].1, 0);
        let again = derive_udp_ids(151234567890123);
        assert_eq!(ids, again);
    }

    #[test]
    fn aes_roundtrip() {
        let key = *b"0123456789abcdef";
        let ct = aes_encrypt_ecb(&key, b"session-key-16!!");
        assert_eq!(ct.len() % 16, 0);
        let pt = aes_decrypt_ecb(&key, &ct).unwrap();
        assert_eq!(pt, b"session-key-16!!");
        assert!(aes_decrypt_ecb(&key, &[0u8; 8]).is_err());
    }

    #[test]
    fn parses_supported_appliance_types_only() {
        let ac = json!({"applianceCode": 151234567890123u64, "name": "客厅空调", "type": "0xAC",
            "productModel": "KFR-35", "onlineStatus": "1"});
        let parsed = parse_appliance(&ac, "1").unwrap();
        assert_eq!(parsed.kind, "ac");
        assert!(parsed.online);
        let washer = json!({"applianceCode": 1, "type": "0xDA"});
        assert!(parse_appliance(&washer, "1").is_none());
    }
}
