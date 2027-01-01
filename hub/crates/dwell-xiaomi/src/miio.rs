//! 小米 Wi-Fi 设备局域网 miIO 直连（UDP 54321）。
//!
//! 适用于内置 Wi-Fi 的米家设备（如 `lemesh.light.*`、`babai.switch.*`、`cuco.plug.*`）：
//! 设备在局域网内直接监听 UDP 54321，只要拿到设备 token 就能不经过云服务读写属性。
//! Mesh / Zigbee / 蓝牙子设备没有独立 IP 与 token，仍须通过中枢网关或云端。
//!
//! 协议依据 python-miio 的 `miioprotocol.py` 实现：
//! - hello：32 字节固定包，响应 32 字节头（magic 0x2131、总长度、device_id、设备时间戳、校验和）；
//! - 命令：`>HHIII` 16 字节头 + md5(头 + token + 密文) 校验和 + AES-128-CBC(PKCS7) 密文；
//!   key = md5(token)，iv = md5(key + token)，明文为 JSON 加一个 `\0` 结束符。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use md5::{Digest, Md5};
use serde_json::{json, Value};
use tokio::net::UdpSocket;
use tokio::sync::Mutex;

type Aes128CbcEnc = cbc::Encryptor<aes::Aes128>;
type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;

const MAGIC: u16 = 0x2131;
const PORT: u16 = 54321;
const HANDSHAKE_TTL: Duration = Duration::from_secs(30);
const IO_TIMEOUT: Duration = Duration::from_millis(1200);
const FAIL_BACKOFF: Duration = Duration::from_secs(30);
const HELLO: [u8; 32] = [
    0x21, 0x31, 0x00, 0x20, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
];

/// miIO 调用错误（一律为面向日志/前端可读的短句）。
#[derive(Debug, Clone, thiserror::Error)]
pub enum MiioError {
    #[error("设备不可达：{0}")]
    Io(String),
    #[error("设备响应无法解析：{0}")]
    Protocol(String),
    #[error("设备拒绝：{0}")]
    Device(String),
}

fn md5_bytes(parts: &[&[u8]]) -> [u8; 16] {
    let mut h = Md5::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().into()
}

/// 派生 AES-128-CBC 的 key 与 iv。
pub(crate) fn cipher_params(token: &[u8; 16]) -> ([u8; 16], [u8; 16]) {
    let key = md5_bytes(&[token]);
    let iv = md5_bytes(&[&key, token]);
    (key, iv)
}

/// 按 miIO 规则加密：JSON 明文追加 `\0` 后 PKCS7 填充。
pub(crate) fn encrypt_payload(token: &[u8; 16], plaintext: &[u8]) -> Vec<u8> {
    let (key, iv) = cipher_params(token);
    let mut buf = Vec::with_capacity(plaintext.len() + 1 + 16);
    buf.extend_from_slice(plaintext);
    buf.push(0);
    let n = buf.len();
    buf.resize(n + 16, 0);
    let enc = Aes128CbcEnc::new(&key.into(), &iv.into());
    let ct = enc.encrypt_padded_mut::<Pkcs7>(&mut buf, n).expect("buffer has spare block");
    ct.to_vec()
}

/// 解密并去掉 PKCS7 填充与结尾的 `\0`。
pub(crate) fn decrypt_payload(token: &[u8; 16], ciphertext: &[u8]) -> Result<Vec<u8>, MiioError> {
    if ciphertext.is_empty() || ciphertext.len() % 16 != 0 {
        return Err(MiioError::Protocol("密文长度不是 16 的倍数".into()));
    }
    let (key, iv) = cipher_params(token);
    let dec = Aes128CbcDec::new(&key.into(), &iv.into());
    let mut buf = ciphertext.to_vec();
    let pt = dec
        .decrypt_padded_mut::<Pkcs7>(&mut buf)
        .map_err(|_| MiioError::Protocol("解密失败（token 不匹配或数据损坏）".into()))?;
    let mut out = pt.to_vec();
    while out.last() == Some(&0) {
        out.pop();
    }
    Ok(out)
}

/// 解析 32 字节响应头；返回 (总长度, device_id, 设备时间戳, 校验和)。
fn parse_header(pkt: &[u8]) -> Result<(usize, u32, u32, [u8; 16]), MiioError> {
    if pkt.len() < 32 {
        return Err(MiioError::Protocol("响应过短".into()));
    }
    let magic = u16::from_be_bytes([pkt[0], pkt[1]]);
    if magic != MAGIC {
        return Err(MiioError::Protocol(format!("响应魔数不正确（{magic:#06x}）")));
    }
    let len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    if len < 32 || len > 8192 {
        return Err(MiioError::Protocol(format!("响应长度异常（{len}）")));
    }
    let device_id = u32::from_be_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]);
    let ts = u32::from_be_bytes([pkt[12], pkt[13], pkt[14], pkt[15]]);
    let mut sum = [0u8; 16];
    sum.copy_from_slice(&pkt[16..32]);
    Ok((len, device_id, ts, sum))
}

struct State {
    socket: Option<Arc<UdpSocket>>,
    device_id: u32,
    ts: u32,
    next_id: u32,
    handshaked_at: Option<Instant>,
    /// 握手失败后的冷却截止时间，避免对离线设备反复等待超时。
    failed_until: Option<Instant>,
}

/// 一台设备的 miIO 客户端。内部串行化请求，避免 UDP 响应串包。
pub struct MiioClient {
    ip: std::net::IpAddr,
    port: u16,
    token: [u8; 16],
    did: String,
    state: Mutex<State>,
}

impl MiioClient {
    /// 由云端下发的设备 IP 与 32 位十六进制 token 构造；token 无效时返回 `None`。
    pub fn new(ip: &str, token_hex: &str, did: &str) -> Option<Arc<Self>> {
        // 只支持 IPv4：米家云端给蓝牙/Thread 设备的 IPv6 地址无法走 miIO UDP。
        let ip = ip.parse::<std::net::Ipv4Addr>().ok().map(std::net::IpAddr::V4)?;
        let token = parse_token(token_hex)?;
        let did = did.to_string();
        Some(Arc::new(Self {
            ip,
            port: PORT,
            token,
            did,
            state: Mutex::new(State { socket: None, device_id: 0, ts: 0, next_id: 1, handshaked_at: None, failed_until: None }),
        }))
    }

    #[cfg(test)]
    fn with_port(ip: &str, port: u16, token_hex: &str, did: &str) -> Option<Arc<Self>> {
        let mut c = Self::new(ip, token_hex, did)?;
        // 构造后尚未共享，直接改端口。
        let inner = Arc::get_mut(&mut c).expect("unique");
        inner.port = port;
        Some(c)
    }

    async fn ensure_handshake(&self, st: &mut State) -> Result<Arc<UdpSocket>, MiioError> {
        let fresh = st.handshaked_at.is_some_and(|t| t.elapsed() < HANDSHAKE_TTL);
        if let (Some(sock), true) = (&st.socket, fresh) {
            return Ok(sock.clone());
        }
        if st.failed_until.is_some_and(|t| Instant::now() < t) {
            return Err(MiioError::Io("设备最近不可达，稍后重试".into()));
        }
        let sock = Arc::new(
            UdpSocket::bind("0.0.0.0:0")
                .await
                .map_err(|e| MiioError::Io(format!("无法创建本地 UDP 套接字：{e}")))?,
        );
        sock.connect((self.ip, self.port))
            .await
            .map_err(|e| MiioError::Io(format!("无法连接设备 {}：{e}", self.ip)))?;
        let mut buf = [0u8; 1024];
        let mut last_err = String::from("设备没有响应");
        for _ in 0..2 {
            sock.send(&HELLO).await.map_err(|e| MiioError::Io(format!("发送握手包失败：{e}")))?;
            let n = match tokio::time::timeout(IO_TIMEOUT, sock.recv(&mut buf)).await {
                Ok(Ok(n)) => n,
                Ok(Err(e)) => {
                    last_err = format!("接收响应失败：{e}");
                    continue;
                }
                Err(_) => {
                    last_err = "等待响应超时".into();
                    continue;
                }
            };
            let (len, device_id, ts, _sum) = match parse_header(&buf[..n]) {
                Ok(h) => h,
                Err(e) => {
                    last_err = e.to_string();
                    continue;
                }
            };
            if len != 32 || n < 32 {
                last_err = "握手响应格式不正确".into();
                continue;
            }
            // 设备对 hello 的响应校验和固定为全 0xFF（不携带 token 校验），
            // token 是否正确由后续命令响应的校验和与解密结果验证。
            if device_id == 0 || device_id == u32::MAX {
                last_err = "握手响应未包含设备号".into();
                continue;
            }
            st.device_id = device_id;
            st.ts = ts;
            st.socket = Some(sock.clone());
            st.handshaked_at = Some(Instant::now());
            st.failed_until = None;
            return Ok(sock);
        }
        st.failed_until = Some(Instant::now() + FAIL_BACKOFF);
        Err(MiioError::Io(last_err))
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, MiioError> {
        let mut st = self.state.lock().await;
        let sock = self.ensure_handshake(&mut st).await?;
        let id = st.next_id;
        st.next_id = st.next_id.wrapping_add(1).max(1);
        st.ts = st.ts.wrapping_add(1);
        let plain = serde_json::to_vec(&json!({ "id": id, "method": method, "params": params }))
            .map_err(|e| MiioError::Protocol(e.to_string()))?;
        let ct = encrypt_payload(&self.token, &plain);
        let total = 32 + ct.len();
        let mut pkt = Vec::with_capacity(total);
        pkt.extend_from_slice(&MAGIC.to_be_bytes());
        pkt.extend_from_slice(&(total as u16).to_be_bytes());
        pkt.extend_from_slice(&0u32.to_be_bytes());
        pkt.extend_from_slice(&st.device_id.to_be_bytes());
        pkt.extend_from_slice(&st.ts.to_be_bytes());
        let sum = md5_bytes(&[&pkt[..16], &self.token, &ct]);
        pkt.extend_from_slice(&sum);
        pkt.extend_from_slice(&ct);
        sock.send(&pkt).await.map_err(|e| MiioError::Io(format!("发送命令失败：{e}")))?;
        let mut buf = [0u8; 8192];
        let deadline = Instant::now() + IO_TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                st.failed_until = Some(Instant::now() + FAIL_BACKOFF);
                return Err(MiioError::Io("等待设备响应超时".into()));
            }
            let n = match tokio::time::timeout(left, sock.recv(&mut buf)).await {
                Ok(Ok(n)) => n,
                Ok(Err(e)) => {
                    st.failed_until = Some(Instant::now() + FAIL_BACKOFF);
                    return Err(MiioError::Io(format!("接收响应失败：{e}")));
                }
                Err(_) => {
                    st.failed_until = Some(Instant::now() + FAIL_BACKOFF);
                    return Err(MiioError::Io("等待设备响应超时".into()));
                }
            };
            let (len, _device_id, ts, sum) = match parse_header(&buf[..n]) {
                Ok(h) => h,
                Err(_) => continue,
            };
            if len == 32 {
                // 设备主动发来的 hello/心跳，忽略。
                continue;
            }
            if len > n {
                continue;
            }
            let body = &buf[32..len];
            let expect = md5_bytes(&[&buf[..16], &self.token, body]);
            if sum != expect {
                continue;
            }
            let pt = decrypt_payload(&self.token, body)?;
            let v: Value = serde_json::from_slice(&pt)
                .map_err(|e| MiioError::Protocol(format!("响应 JSON 无法解析：{e}")))?;
            if v.get("id").and_then(Value::as_u64) != Some(id as u64) {
                continue;
            }
            // 设备时间戳随响应推进，下一条命令再 +1。
            if ts > st.ts {
                st.ts = ts;
            }
            return Ok(v);
        }
    }

    /// 读取一个属性；返回属性值（不含 code 包装）。
    pub async fn get_property(&self, siid: u32, piid: u32) -> Result<Value, MiioError> {
        let v = self
            .request("get_properties", json!([{ "did": self.did, "siid": siid, "piid": piid }]))
            .await?;
        let item = v
            .get("result")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .ok_or_else(|| MiioError::Protocol("响应缺少 result".into()))?;
        let code = item.get("code").and_then(Value::as_i64).unwrap_or(0);
        if code != 0 {
            return Err(MiioError::Device(format!("读取属性失败（code {code}）")));
        }
        item.get("value").cloned().ok_or_else(|| MiioError::Protocol("响应缺少 value".into()))
    }

    /// 写入一个属性；成功返回 `Ok(())`。
    pub async fn set_property(&self, siid: u32, piid: u32, value: &Value) -> Result<(), MiioError> {
        let v = self
            .request("set_properties", json!([{ "did": self.did, "siid": siid, "piid": piid, "value": value }]))
            .await?;
        let item = v
            .get("result")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .ok_or_else(|| MiioError::Protocol("响应缺少 result".into()))?;
        let code = item.get("code").and_then(Value::as_i64).unwrap_or(0);
        if code != 0 {
            return Err(MiioError::Device(format!("写入属性失败（code {code}）")));
        }
        Ok(())
    }
}

/// 解析 32 位十六进制 token（允许大写与分隔符）。
pub fn parse_token(s: &str) -> Option<[u8; 16]> {
    let clean: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if clean.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for i in 0..16 {
        out[i] = u8::from_str_radix(&clean[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// 云端设备 seed 需要的直连信息。
#[derive(Debug, Clone, Default)]
pub struct MiioSeed {
    pub ip: Option<String>,
    pub token: Option<String>,
}

/// 为云端设备列表建立 miIO 客户端表（键为 did）。缺 IP 或缺 token 的设备跳过。
pub fn build_clients(seeds: &HashMap<String, MiioSeed>) -> HashMap<String, Arc<MiioClient>> {
    let mut out = HashMap::new();
    for (did, seed) in seeds {
        if let (Some(ip), Some(token)) = (&seed.ip, &seed.token) {
            if let Some(c) = MiioClient::new(ip, token, did) {
                out.insert(did.clone(), c);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN_HEX: &str = "00112233445566778899aabbccddeeff";

    #[test]
    fn token_parsing_accepts_hex_and_rejects_short() {
        assert_eq!(parse_token(TOKEN_HEX).unwrap()[0], 0x00);
        assert_eq!(parse_token("00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF").unwrap()[15], 0xff);
        assert!(parse_token("abcd").is_none());
        assert!(parse_token("zz112233445566778899aabbccddeeff").is_none());
    }

    #[test]
    fn cipher_roundtrip_and_params_match_protocol() {
        let token = parse_token(TOKEN_HEX).unwrap();
        let (key, iv) = cipher_params(&token);
        assert_eq!(key, md5_bytes(&[&token]));
        assert_eq!(iv, md5_bytes(&[&key, &token]));
        let plain = br#"{"id":1,"method":"get_properties","params":[]}"#;
        let ct = encrypt_payload(&token, plain);
        assert!(ct.len() % 16 == 0 && ct.len() > plain.len());
        let pt = decrypt_payload(&token, &ct).unwrap();
        assert_eq!(pt, plain);
        let wrong = parse_token("ffeeddccbbaa99887766554433221100").unwrap();
        assert!(decrypt_payload(&wrong, &ct).is_err());
    }

    #[test]
    fn header_roundtrip() {
        let mut pkt = vec![0u8; 32];
        pkt[0..2].copy_from_slice(&MAGIC.to_be_bytes());
        pkt[2..4].copy_from_slice(&32u16.to_be_bytes());
        pkt[8..12].copy_from_slice(&12345u32.to_be_bytes());
        pkt[12..16].copy_from_slice(&67890u32.to_be_bytes());
        let (len, did, ts, _) = parse_header(&pkt).unwrap();
        assert_eq!((len, did, ts), (32, 12345, 67890));
        assert!(parse_header(&pkt[..20]).is_err());
    }

    /// 回环 UDP 假设备：验证握手校验、命令加密、响应解密与结果解析。
    #[tokio::test]
    async fn roundtrip_against_local_udp_device() {
        let token = parse_token(TOKEN_HEX).unwrap();
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        let srv = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            let (n, peer) = server.recv_from(&mut buf).await.unwrap();
            assert_eq!(n, 32);
            assert_eq!(&buf[..4], &[0x21, 0x31, 0x00, 0x20]);
            // hello 响应：device_id 0x01020304，ts 1000，校验 md5(头 + token)
            let mut h = vec![0u8; 32];
            h[0..2].copy_from_slice(&MAGIC.to_be_bytes());
            h[2..4].copy_from_slice(&32u16.to_be_bytes());
            h[8..12].copy_from_slice(&0x01020304u32.to_be_bytes());
            h[12..16].copy_from_slice(&1000u32.to_be_bytes());
            h[16..32].fill(0xff);
            server.send_to(&h, peer).await.unwrap();
            // 命令
            let (n, _) = server.recv_from(&mut buf).await.unwrap();
            let (len, did, ts, sum) = parse_header(&buf[..n]).unwrap();
            assert_eq!((len, did, ts), (n, 0x01020304, 1001));
            let body = &buf[32..n];
            assert_eq!(sum, md5_bytes(&[&buf[..16], &token, body]));
            let req: Value = serde_json::from_slice(&decrypt_payload(&token, body).unwrap()).unwrap();
            assert_eq!(req["method"], "get_properties");
            let resp_plain = serde_json::to_vec(&json!({
                "id": req["id"], "result": [{ "did": "1234", "siid": 2, "piid": 1, "code": 0, "value": true }]
            }))
            .unwrap();
            let ct = encrypt_payload(&token, &resp_plain);
            let total = 32 + ct.len();
            let mut p = Vec::new();
            p.extend_from_slice(&MAGIC.to_be_bytes());
            p.extend_from_slice(&(total as u16).to_be_bytes());
            p.extend_from_slice(&0u32.to_be_bytes());
            p.extend_from_slice(&0x01020304u32.to_be_bytes());
            p.extend_from_slice(&1001u32.to_be_bytes());
            let s = md5_bytes(&[&p[..16], &token, &ct]);
            p.extend_from_slice(&s);
            p.extend_from_slice(&ct);
            server.send_to(&p, peer).await.unwrap();
        });
        let client = MiioClient::with_port("127.0.0.1", port, TOKEN_HEX, "1234").unwrap();
        let v = client.get_property(2, 1).await.unwrap();
        assert_eq!(v, json!(true));
        srv.await.unwrap();
    }
}
