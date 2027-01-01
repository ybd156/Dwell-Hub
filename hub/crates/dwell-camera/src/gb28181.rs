//! GB/T 28181（国标）平台侧：内置 SIP 服务（UDP）+ 点播 + PS/RTP 收流。
//!
//! 角色：中枢 = 平台（SIP 服务器，ID 形如 `{域编码}2000000001`），摄像头 = 下级设备。
//! - 设备向本机 SIP 端口 REGISTER：先回 401 下发 nonce，校验 Digest 后记录注册地址；
//! - 设备 MESSAGE Keepalive / Catalog / DeviceInfo：回 200 并把应答转给等待中的查询；
//! - 平台侧：MESSAGE 查询目录与设备信息；INVITE（SDP: PS/90000）点播，RTP 负载按 PS 解复用成 H.264；
//! - BYE 结束点播。
//!
//! 未实现：录像回放、语音对讲、报警订阅、设备主动发起的 INVITE。

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::time::{timeout, Instant};

use crate::auth::{digest_response, parse_params, random_hex};
use crate::onvif::{find_tags, text_of};
use crate::ps::{PsDemuxer, PsFrame};
use crate::{CameraError, GbChannel, Result};

const USER_AGENT: &str = "DwellHub-GB28181";

// ---------------------------------------------------------------------------
// SIP 消息解析
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct SipMessage {
    pub start_line: String,
    /// 头名统一小写（紧凑形式已展开）。
    pub headers: Vec<(String, String)>,
    pub body: String,
}

fn canon_header(name: &str) -> String {
    let n = name.trim().to_ascii_lowercase();
    match n.as_str() {
        "v" => "via".into(),
        "f" => "from".into(),
        "t" => "to".into(),
        "i" => "call-id".into(),
        "m" => "contact".into(),
        "l" => "content-length".into(),
        "c" => "content-type".into(),
        "s" => "subject".into(),
        "k" => "supported".into(),
        other => other.to_string(),
    }
}

impl SipMessage {
    pub fn parse(data: &[u8]) -> Option<Self> {
        let sep = data
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|p| (p, 4))
            .or_else(|| data.windows(2).position(|w| w == b"\n\n").map(|p| (p, 2)))
            .or_else(|| {
                // 宽容：个别设备发的报文缺少结尾空行，整段当头部解析
                let head = String::from_utf8_lossy(data);
                let upper = head.to_ascii_uppercase();
                if upper.starts_with("SIP/2.0") || upper.contains(" SIP/2.0") {
                    Some((data.len(), 0))
                } else {
                    None
                }
            })?;
        let head = String::from_utf8_lossy(&data[..sep.0]).to_string();
        let body = String::from_utf8_lossy(&data[sep.0 + sep.1..]).to_string();
        let mut lines: Vec<String> = Vec::new();
        for raw in head.split('\n') {
            let line = raw.trim_end_matches('\r').to_string();
            if line.is_empty() {
                continue;
            }
            if (line.starts_with(' ') || line.starts_with('\t')) && !lines.is_empty() {
                let last = lines.last_mut().unwrap();
                last.push(' ');
                last.push_str(line.trim());
            } else {
                lines.push(line);
            }
        }
        let start_line = lines.first()?.clone();
        let upper = start_line.to_ascii_uppercase();
        if !upper.starts_with("SIP/2.0") && !upper.contains(" SIP/2.0") {
            return None;
        }
        let mut headers = Vec::new();
        for line in lines.iter().skip(1) {
            if let Some((k, v)) = line.split_once(':') {
                headers.push((canon_header(k), v.trim().to_string()));
            }
        }
        Some(SipMessage { start_line, headers, body })
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        let n = canon_header(name);
        self.headers.iter().find(|(k, _)| *k == n).map(|(_, v)| v.as_str())
    }

    pub fn headers_all(&self, name: &str) -> Vec<&str> {
        let n = canon_header(name);
        self.headers.iter().filter(|(k, _)| *k == n).map(|(_, v)| v.as_str()).collect()
    }

    pub fn is_response(&self) -> bool {
        self.start_line.to_ascii_uppercase().starts_with("SIP/2.0")
    }

    pub fn status(&self) -> Option<u16> {
        if !self.is_response() {
            return None;
        }
        self.start_line.split_whitespace().nth(1)?.parse().ok()
    }

    pub fn method(&self) -> Option<String> {
        if self.is_response() {
            return None;
        }
        self.start_line.split_whitespace().next().map(|s| s.to_string())
    }

    /// (序号, 方法)
    pub fn cseq(&self) -> Option<(u32, String)> {
        let v = self.header("cseq")?;
        let mut it = v.split_whitespace();
        let num = it.next()?.parse().ok()?;
        let method = it.next().unwrap_or("").to_ascii_uppercase();
        Some((num, method))
    }
}

/// 从 `From` / `To` 头里取 SIP 用户（`<sip:user@host>` 的 user 部分）。
pub fn sip_uri_user(header: &str) -> Option<String> {
    let lower = header.to_ascii_lowercase();
    let idx = lower.find("sip:")?;
    let rest = &header[idx + 4..];
    let end = rest.find(['@', '>', ';', ':']).unwrap_or(rest.len());
    let user = rest[..end].trim();
    if user.is_empty() { None } else { Some(user.to_string()) }
}

fn reason_of(status: u16) -> &'static str {
    match status {
        100 => "Trying",
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        481 => "Call/Transaction Does Not Exist",
        486 => "Busy Here",
        488 => "Not Acceptable Here",
        500 => "Server Internal Error",
        _ => "OK",
    }
}

/// 针对请求构造响应（复制 Via / From / To / Call-ID / CSeq）。
pub fn build_response(
    req: &SipMessage,
    status: u16,
    extra: &[(&str, String)],
    body: &str,
    content_type: &str,
) -> String {
    let mut s = format!("SIP/2.0 {status} {}\r\n", reason_of(status));
    for v in req.headers_all("via") {
        s.push_str(&format!("Via: {v}\r\n"));
    }
    if let Some(v) = req.header("from") {
        s.push_str(&format!("From: {v}\r\n"));
    }
    if let Some(v) = req.header("to") {
        let mut to = v.to_string();
        if status > 100 && !to.contains(";tag=") && !to.contains(";TAG=") {
            to.push_str(&format!(";tag={}", random_hex(4)));
        }
        s.push_str(&format!("To: {to}\r\n"));
    }
    if let Some(v) = req.header("call-id") {
        s.push_str(&format!("Call-ID: {v}\r\n"));
    }
    if let Some(v) = req.header("cseq") {
        s.push_str(&format!("CSeq: {v}\r\n"));
    }
    for (k, v) in extra {
        s.push_str(&format!("{k}: {v}\r\n"));
    }
    s.push_str(&format!("User-Agent: {USER_AGENT}\r\n"));
    if !body.is_empty() {
        s.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    s.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    s.push_str(body);
    s
}

fn resp_key(call_id: &str, cseq: u32, method: &str) -> String {
    format!("resp|{call_id}|{cseq}|{}", method.to_ascii_uppercase())
}

fn msg_key(device_id: &str) -> String {
    format!("msg|{device_id}")
}

// ---------------------------------------------------------------------------
// 平台配置与注册表
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct PlatformConfig {
    /// 本机（平台）对设备可达的 IP；None 自动探测。
    pub local_ip: Option<String>,
    /// SIP 监听端口，0 表示随机（测试用），设备端一般配 5060。
    pub port: u16,
    /// 10 位域编码。
    pub domain: String,
    /// 20 位平台编码。
    pub platform_id: String,
}

impl PlatformConfig {
    /// 由域编码推导默认平台编码：`{域编码}2000000001`。
    pub fn for_domain(domain: &str, local_ip: Option<String>, port: u16) -> Self {
        let domain = domain.trim().to_string();
        Self {
            platform_id: format!("{domain}2000000001"),
            domain,
            local_ip,
            port,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DeviceEntry {
    pub addr: SocketAddr,
    pub contact: String,
    pub expires: u32,
    pub registered_at: Instant,
    pub last_seen: Instant,
}

/// 探测本机与目标通信时使用的 IP。
pub async fn detect_local_ip(target: &str) -> String {
    if let Ok(addrs) = tokio::net::lookup_host((target, 5060)).await {
        if let Some(a) = addrs.into_iter().next() {
            if !a.ip().is_unspecified() {
                return a.ip().to_string();
            }
        }
    }
    if let Ok(s) = UdpSocket::bind("0.0.0.0:0").await {
        if s.connect("8.8.8.8:80").await.is_ok() {
            if let Ok(a) = s.local_addr() {
                return a.ip().to_string();
            }
        }
    }
    "127.0.0.1".to_string()
}

/// 国标设备上报的报警通知（Alarm）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GbAlarm {
    /// 报警来源通道（Notify 里的 DeviceID）；缺省为上报设备自身
    pub channel: Option<String>,
    /// true=报警发生（移动侦测等）；false=报警解除
    pub active: bool,
    /// 设备上报的报警时间（解析失败则取本机收到时刻），Unix 毫秒
    pub ts_ms: i64,
}

pub struct GbPlatform {
    sock: Arc<UdpSocket>,
    pub local_ip: String,
    pub port: u16,
    pub platform_id: String,
    pub domain: String,
    tag: String,
    /// device_id → 注册密码
    creds: RwLock<HashMap<String, String>>,
    devices: Mutex<HashMap<String, DeviceEntry>>,
    /// device_id → 最近一次下发的 nonce
    nonces: Mutex<HashMap<String, String>>,
    /// 等待中的事务：resp|call-id|cseq|method 或 msg|device_id
    pending: Mutex<HashMap<String, mpsc::UnboundedSender<SipMessage>>>,
    call_seq: AtomicU32,
    cseq: AtomicU32,
    /// 收到的报警通知：(上报设备编码, 报警)
    alarms: Mutex<Vec<(String, GbAlarm)>>,
}

impl GbPlatform {
    /// 启动内置 SIP 服务（UDP）。同一进程通常只起一个实例。
    pub async fn start(cfg: PlatformConfig) -> Result<Arc<Self>> {
        let local_ip = match cfg.local_ip.as_deref().map(|s| s.trim()).filter(|s| !s.is_empty()) {
            Some(ip) => ip.to_string(),
            None => detect_local_ip(&cfg.domain).await,
        };
        let sock = UdpSocket::bind((local_ip.as_str(), cfg.port)).await.map_err(|e| {
            CameraError::Connect(format!("绑定 GB28181 SIP 端口 {local_ip}:{} 失败：{e}", cfg.port))
        })?;
        let port = sock.local_addr().map_err(|e| CameraError::IoStr(e.to_string()))?.port();
        let sock = Arc::new(sock);
        let platform = Arc::new(Self {
            sock: sock.clone(),
            local_ip,
            port,
            platform_id: cfg.platform_id,
            domain: cfg.domain,
            tag: random_hex(4),
            creds: RwLock::new(HashMap::new()),
            devices: Mutex::new(HashMap::new()),
            nonces: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            call_seq: AtomicU32::new(1),
            cseq: AtomicU32::new(1),
            alarms: Mutex::new(Vec::new()),
        });
        let p = platform.clone();
        tokio::spawn(async move { p.run().await });
        Ok(platform)
    }

    /// 更新允许注册的设备与密码（device_id, password）。
    pub fn set_credentials(&self, creds: &[(String, String)]) {
        let mut map = self.creds.write().unwrap();
        map.clear();
        for (id, pw) in creds {
            map.insert(id.trim().to_string(), pw.clone());
        }
    }

    pub fn is_registered(&self, device_id: &str) -> bool {
        self.devices.lock().unwrap().contains_key(device_id.trim())
    }

    /// 取走某台设备待处理的报警通知（供摄像头事件监控轮询）。
    pub fn take_alarms(&self, device_id: &str) -> Vec<GbAlarm> {
        let mut q = self.alarms.lock().unwrap();
        let mut out = Vec::new();
        q.retain(|(id, a)| {
            if id == device_id {
                out.push(a.clone());
                false
            } else {
                true
            }
        });
        out
    }

    pub fn registered(&self, device_id: &str) -> Option<DeviceEntry> {
        self.devices.lock().unwrap().get(device_id.trim()).cloned()
    }

    pub fn registered_devices(&self) -> Vec<(String, DeviceEntry)> {
        self.devices.lock().unwrap().iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    /// 等设备注册（设备可能刚重启还在注册途中）。
    pub async fn wait_registered(&self, device_id: &str, wait: Duration) -> Option<DeviceEntry> {
        let deadline = Instant::now() + wait;
        loop {
            if let Some(e) = self.registered(device_id) {
                return Some(e);
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            tokio::time::sleep((deadline - now).min(Duration::from_millis(100))).await;
        }
    }

    fn next_call_id(&self) -> String {
        let n = self.call_seq.fetch_add(1, Ordering::Relaxed);
        format!("{}@{}", n, self.local_ip)
    }

    fn next_cseq(&self) -> u32 {
        self.cseq.fetch_add(1, Ordering::Relaxed)
    }

    async fn send_raw(&self, addr: SocketAddr, data: &str) -> Result<()> {
        self.sock
            .send_to(data.as_bytes(), addr)
            .await
            .map(|_| ())
            .map_err(|e| CameraError::Connect(format!("发送 SIP 到 {addr} 失败：{e}")))
    }

    #[allow(clippy::too_many_arguments)]
    fn build_request(
        &self,
        method: &str,
        uri: &str,
        to: &str,
        call_id: &str,
        cseq: u32,
        extra: &[(&str, String)],
        content_type: &str,
        body: &str,
    ) -> String {
        let mut s = format!("{method} {uri} SIP/2.0\r\n");
        s.push_str(&format!(
            "Via: SIP/2.0/UDP {}:{};rport;branch=z9hG4bK{}\r\n",
            self.local_ip,
            self.port,
            random_hex(6)
        ));
        s.push_str(&format!("From: <sip:{}@{}>;tag={}\r\n", self.platform_id, self.domain, self.tag));
        s.push_str(&format!("To: {to}\r\n"));
        s.push_str(&format!("Call-ID: {call_id}\r\n"));
        s.push_str(&format!("CSeq: {cseq} {method}\r\n"));
        s.push_str(&format!(
            "Contact: <sip:{}@{}:{}>\r\n",
            self.platform_id, self.local_ip, self.port
        ));
        s.push_str("Max-Forwards: 70\r\n");
        s.push_str(&format!("User-Agent: {USER_AGENT}\r\n"));
        for (k, v) in extra {
            s.push_str(&format!("{k}: {v}\r\n"));
        }
        if !body.is_empty() {
            s.push_str(&format!("Content-Type: {content_type}\r\n"));
        }
        s.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
        s.push_str(body);
        s
    }

    async fn run(self: Arc<Self>) {
        let mut buf = vec![0u8; 65536];
        loop {
            let (n, src) = match self.sock.recv_from(&mut buf).await {
                Ok(v) => v,
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    continue;
                }
            };
            let Some(msg) = SipMessage::parse(&buf[..n]) else { continue };
            if msg.is_response() {
                self.route_response(&msg);
            } else if let Some(resp) = self.handle_request(&msg, src) {
                let _ = self.sock.send_to(resp.as_bytes(), src).await;
            }
        }
    }

    fn route_response(&self, msg: &SipMessage) {
        let (Some(call_id), Some((cseq, method))) = (msg.header("call-id"), msg.cseq()) else { return };
        let key = resp_key(call_id, cseq, &method);
        if let Some(tx) = self.pending.lock().unwrap().get(&key) {
            let _ = tx.send(msg.clone());
        }
    }

    /// 处理设备发来的请求，返回要回给它的响应（ACK 返回 None）。
    fn handle_request(&self, msg: &SipMessage, src: SocketAddr) -> Option<String> {
        let method = msg.method()?;
        match method.as_str() {
            "ACK" => None,
            "REGISTER" => Some(self.handle_register(msg, src)),
            "MESSAGE" | "NOTIFY" | "INFO" | "OPTIONS" | "BYE" => {
                let device_id = msg.header("from").and_then(sip_uri_user);
                if let Some(id) = &device_id {
                    if let Some(d) = self.devices.lock().unwrap().get_mut(id) {
                        d.last_seen = Instant::now();
                        // 源地址变了（NAT 重绑定）就跟随
                        if d.addr != src {
                            d.addr = src;
                        }
                    }
                }
                if method == "MESSAGE" {
                    if let Some(id) = &device_id {
                        if msg.body.contains("CmdType>Alarm<") || msg.body.contains("CmdType>AlarmNotify<") {
                            if let Some(alarm) = parse_alarm(&msg.body, id) {
                                let mut q = self.alarms.lock().unwrap();
                                q.push((id.clone(), alarm));
                                if q.len() > 256 {
                                    let drop_n = q.len() - 256;
                                    q.drain(..drop_n);
                                }
                            }
                        }
                        let key = msg_key(id);
                        if let Some(tx) = self.pending.lock().unwrap().get(&key) {
                            let _ = tx.send(msg.clone());
                        }
                    }
                }
                Some(build_response(msg, 200, &[], "", ""))
            }
            "INVITE" => Some(build_response(msg, 488, &[], "", "")),
            _ => Some(build_response(msg, 405, &[], "", "")),
        }
    }

    fn handle_register(&self, msg: &SipMessage, src: SocketAddr) -> String {
        let Some(device_id) = msg.header("from").and_then(sip_uri_user) else {
            return build_response(msg, 400, &[], "", "");
        };
        let known = self.creds.read().unwrap().contains_key(&device_id);
        let expires: u32 = msg
            .header("expires")
            .and_then(|v| v.trim().parse().ok())
            .or_else(|| {
                msg.header("contact").and_then(|c| {
                    c.split(';').find_map(|p| p.trim().strip_prefix("expires=").and_then(|v| v.parse().ok()))
                })
            })
            .unwrap_or(3600);

        let Some(auth) = msg.header("authorization") else {
            // 第一次 REGISTER：下发 nonce 要求鉴权
            let nonce = random_hex(8);
            self.nonces.lock().unwrap().insert(device_id.clone(), nonce.clone());
            let challenge = format!("Digest realm=\"{}\", nonce=\"{}\", algorithm=MD5", self.domain, nonce);
            return build_response(msg, 401, &[("WWW-Authenticate", challenge)], "", "");
        };
        if !known {
            return build_response(msg, 403, &[], "", "");
        }
        let a = auth.trim();
        let rest = match a.get(..6) {
            Some(p) if p.eq_ignore_ascii_case("digest") => a[6..].trim(),
            _ => return build_response(msg, 400, &[], "", ""),
        };
        let p = parse_params(rest);
        let username = p.get("username").cloned().unwrap_or_default();
        let realm = p.get("realm").cloned().unwrap_or_default();
        let nonce = p.get("nonce").cloned().unwrap_or_default();
        let uri_d = p.get("uri").cloned().unwrap_or_default();
        let response = p.get("response").cloned().unwrap_or_default();
        let qop = p.get("qop").cloned();
        let nc = p.get("nc").cloned().unwrap_or_default();
        let cnonce = p.get("cnonce").cloned().unwrap_or_default();

        let expected_nonce = self.nonces.lock().unwrap().get(&device_id).cloned();
        if expected_nonce.as_deref() != Some(nonce.as_str()) {
            let fresh = random_hex(8);
            self.nonces.lock().unwrap().insert(device_id.clone(), fresh.clone());
            let challenge = format!("Digest realm=\"{}\", nonce=\"{}\", algorithm=MD5", self.domain, fresh);
            return build_response(msg, 401, &[("WWW-Authenticate", challenge)], "", "");
        }
        let password = self.creds.read().unwrap().get(&device_id).cloned().unwrap_or_default();
        let expected = digest_response(
            &username,
            &password,
            &realm,
            &nonce,
            "REGISTER",
            &uri_d,
            qop.as_deref(),
            &nc,
            &cnonce,
        );
        if !expected.eq_ignore_ascii_case(&response) || username != device_id {
            return build_response(msg, 403, &[], "", "");
        }
        if expires == 0 {
            self.devices.lock().unwrap().remove(&device_id);
            return build_response(msg, 200, &[("Expires", "0".to_string())], "", "");
        }
        let entry = DeviceEntry {
            addr: src,
            contact: msg.header("contact").unwrap_or("").to_string(),
            expires,
            registered_at: Instant::now(),
            last_seen: Instant::now(),
        };
        self.devices.lock().unwrap().insert(device_id.clone(), entry);
        build_response(msg, 200, &[("Expires", expires.to_string()), ("Date", "1970-01-01T00:00:00".to_string())], "", "")
    }

    /// 发送一个事务性请求并等待最终响应（跳过 100 Trying）。
    async fn transact(
        &self,
        addr: SocketAddr,
        call_id: &str,
        cseq: u32,
        method: &str,
        req: &str,
        wait: Duration,
    ) -> Result<Option<SipMessage>> {
        let key = resp_key(call_id, cseq, method);
        let (tx, mut rx) = mpsc::unbounded_channel();
        self.pending.lock().unwrap().insert(key.clone(), tx);
        let send_res = self.send_raw(addr, req).await;
        let mut out = None;
        if send_res.is_ok() {
            let deadline = Instant::now() + wait;
            loop {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                match timeout(deadline - now, rx.recv()).await {
                    Ok(Some(m)) => {
                        if m.status() == Some(100) {
                            continue;
                        }
                        out = Some(m);
                        break;
                    }
                    _ => break,
                }
            }
        }
        self.pending.lock().unwrap().remove(&key);
        send_res?;
        Ok(out)
    }

    /// 发 MANSCDP 查询并等设备发来的应答 MESSAGE。
    async fn query(&self, device_id: &str, cmd: &str, sn: u32) -> Result<Option<SipMessage>> {
        let Some(entry) = self.registered(device_id) else {
            return Err(CameraError::Connect(format!(
                "GB28181 设备 {device_id} 尚未注册到本机平台（{}:{}）",
                self.local_ip, self.port
            )));
        };
        let key = msg_key(device_id);
        let (tx, mut rx) = mpsc::unbounded_channel();
        self.pending.lock().unwrap().insert(key.clone(), tx);
        let call_id = self.next_call_id();
        let cseq = self.next_cseq();
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"GB2312\"?>\r\n<Query>\r\n<CmdType>{cmd}</CmdType>\r\n<SN>{sn}</SN>\r\n<DeviceID>{device_id}</DeviceID>\r\n</Query>\r\n"
        );
        let uri = format!("sip:{device_id}@{}", self.domain);
        let to = format!("<sip:{device_id}@{}>", self.domain);
        let req = self.build_request("MESSAGE", &uri, &to, &call_id, cseq, &[], "Application/MANSCDP+xml", &xml);
        let send_res = self.send_raw(entry.addr, &req).await;
        let mut out = None;
        if send_res.is_ok() {
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                match timeout(deadline - now, rx.recv()).await {
                    Ok(Some(m)) => {
                        if m.body.contains("<Response>") {
                            out = Some(m);
                            break;
                        }
                    }
                    _ => break,
                }
            }
        }
        self.pending.lock().unwrap().remove(&key);
        send_res?;
        Ok(out)
    }

    /// 查询设备信息 + 目录。设备需已注册（最多等 `wait_reg`）。
    pub async fn probe(&self, device_id: &str, wait_reg: Duration) -> Result<GbProbe> {
        let device_id = device_id.trim();
        if self.wait_registered(device_id, wait_reg).await.is_none() {
            return Err(CameraError::Connect(format!(
                "GB28181 设备 {device_id} 尚未注册到平台 {}:{}（请把设备 SIP 服务器指向本机、端口 {}、域 {}，并核对设备编码/密码）",
                self.local_ip, self.port, self.port, self.domain
            )));
        }
        let info = self.query(device_id, "DeviceInfo", 2).await.ok().flatten().map(|m| parse_device_info(&m.body));
        let channels = self
            .query(device_id, "Catalog", 1)
            .await
            .ok()
            .flatten()
            .map(|m| parse_catalog(&m.body))
            .unwrap_or_default();
        let info = info.unwrap_or_default();
        Ok(GbProbe {
            device_id: device_id.to_string(),
            manufacturer: info.manufacturer,
            model: info.model,
            firmware: info.firmware,
            channels,
        })
    }

    /// 点播实时流：向设备发 INVITE，返回收流句柄。
    pub async fn open_stream(
        self: &Arc<Self>,
        device_id: &str,
        channel_id: &str,
        local_rtp_port: u16,
    ) -> Result<GbStream> {
        let device_id = device_id.trim();
        let channel_id = channel_id.trim().to_string();
        let Some(entry) = self.registered(device_id) else {
            return Err(CameraError::Connect(format!(
                "GB28181 设备 {device_id} 尚未注册到本机平台（{}:{}）",
                self.local_ip, self.port
            )));
        };
        let rtp = UdpSocket::bind((self.local_ip.as_str(), local_rtp_port))
            .await
            .map_err(|e| CameraError::Connect(format!("绑定本地 RTP 端口失败：{e}")))?;
        let rtp_port = rtp.local_addr().map_err(|e| CameraError::IoStr(e.to_string()))?.port();

        let digits: String = channel_id.chars().filter(|c| c.is_ascii_digit()).collect();
        let prefix: String = digits.chars().take(10).collect();
        let seq: u32 = 1 + (rand::random::<u32>() % 9998);
        let ssrc = format!("{:0>10}{:04}", prefix, seq);

        let sdp = format!(
            "v=0\r\no={} 0 0 IN IP4 {}\r\ns=Play\r\nc=IN IP4 {}\r\nt=0 0\r\nm=video {} RTP/AVP 96\r\na=recvonly\r\na=rtpmap:96 PS/90000\r\ny={}\r\nf=v/2/4/1/1/1/1/1/1\r\n",
            self.platform_id, self.local_ip, self.local_ip, rtp_port, ssrc
        );
        let uri = format!("sip:{channel_id}@{}", self.domain);
        let to = format!("<sip:{channel_id}@{}>", self.domain);
        let call_id = self.next_call_id();
        let mut cseq = self.next_cseq();
        let extra = vec![("Subject", format!("{channel_id}:{ssrc},{}:0", self.platform_id))];
        let mut final_resp: Option<SipMessage> = None;
        for _attempt in 0..2 {
            let req = self.build_request("INVITE", &uri, &to, &call_id, cseq, &extra, "APPLICATION/SDP", &sdp);
            let resp = self.transact(entry.addr, &call_id, cseq, "INVITE", &req, Duration::from_secs(6)).await?;
            let Some(resp) = resp else {
                cseq = self.next_cseq();
                continue;
            };
            let code = resp.status().unwrap_or(0);
            let to_r = resp.header("to").unwrap_or(&to).to_string();
            // 任何最终响应都要 ACK
            let ack = self.build_request("ACK", &uri, &to_r, &call_id, cseq, &[], "", "");
            let _ = self.send_raw(entry.addr, &ack).await;
            if (200..300).contains(&code) {
                final_resp = Some(resp);
                break;
            }
            if code == 401 || code == 407 {
                return Err(CameraError::Auth("设备要求平台对 INVITE 鉴权（当前未配置平台密码）".into()));
            }
            return Err(CameraError::Protocol(format!("GB28181 点播被拒绝：{}", resp.start_line)));
        }
        let Some(resp) = final_resp else {
            return Err(CameraError::Connect("GB28181 点播超时：设备没有应答 INVITE".into()));
        };
        let media = parse_sdp_answer(&resp.body);
        let remote_ip = media.ip.clone().unwrap_or_else(|| entry.addr.ip().to_string());
        let remote_rtp = if media.port > 0 {
            remote_ip.parse::<std::net::IpAddr>().ok().map(|ip| SocketAddr::new(ip, media.port))
        } else {
            None
        };
        let remote_target = resp
            .header("contact")
            .unwrap_or("")
            .split('>')
            .next()
            .unwrap_or("")
            .trim()
            .trim_start_matches('<')
            .to_string();
        Ok(GbStream {
            platform: self.clone(),
            device_id: device_id.to_string(),
            channel_id,
            rtp,
            ssrc,
            remote_rtp,
            uri,
            to_header: resp.header("to").unwrap_or(&to).to_string(),
            remote_target,
            call_id,
            cseq: cseq + 1,
            demux: PsDemuxer::new(),
            pending: VecDeque::new(),
            last_rtp: None,
        })
    }
}

// ---------------------------------------------------------------------------
// MANSCDP XML
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GbDeviceInfo {
    pub name: Option<String>,
    pub manufacturer: Option<String>,
    pub model: Option<String>,
    pub firmware: Option<String>,
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|v| !v.trim().is_empty())
}

pub fn parse_catalog(xml: &str) -> Vec<GbChannel> {
    let mut out = Vec::new();
    for list in find_tags(xml, "DeviceList") {
        for item in find_tags(&list.inner, "Item") {
            let id = text_of(&item.inner, "DeviceID").unwrap_or_default().trim().to_string();
            if id.is_empty() {
                continue;
            }
            let name = non_empty(text_of(&item.inner, "Name")).unwrap_or_else(|| id.clone());
            let online = text_of(&item.inner, "Status")
                .map(|s| s.trim().eq_ignore_ascii_case("ON"))
                .unwrap_or(true);
            out.push(GbChannel {
                id,
                name,
                online,
                manufacturer: non_empty(text_of(&item.inner, "Manufacturer")),
                model: non_empty(text_of(&item.inner, "Model")),
            });
        }
    }
    out
}

pub fn parse_device_info(xml: &str) -> GbDeviceInfo {
    GbDeviceInfo {
        name: non_empty(text_of(xml, "DeviceName")),
        manufacturer: non_empty(text_of(xml, "Manufacturer")),
        model: non_empty(text_of(xml, "Model")),
        firmware: non_empty(text_of(xml, "Firmware")),
    }
}

// ---------------------------------------------------------------------------
// 探测结果
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct GbProbe {
    pub device_id: String,
    pub manufacturer: Option<String>,
    pub model: Option<String>,
    pub firmware: Option<String>,
    pub channels: Vec<GbChannel>,
}

impl GbProbe {
    /// 去掉目录里设备自身那条（有的设备会把 SIP 设备节点也放进目录）。
    pub fn channels_without_device(&self) -> Vec<GbChannel> {
        let others: Vec<GbChannel> = self.channels.iter().filter(|c| c.id != self.device_id).cloned().collect();
        if others.is_empty() {
            self.channels.clone()
        } else {
            others
        }
    }
}

// ---------------------------------------------------------------------------
// 实时流（RTP/PS → H.264 访问单元）
// ---------------------------------------------------------------------------

/// 取 RTP 负载（跳过 CSRC、扩展头、填充）。
pub fn rtp_payload(pkt: &[u8]) -> &[u8] {
    if pkt.len() < 12 || pkt[0] >> 6 != 2 {
        return &[];
    }
    let cc = (pkt[0] & 0x0f) as usize;
    let has_ext = pkt[0] & 0x10 != 0;
    let has_pad = pkt[0] & 0x20 != 0;
    let mut off = 12 + 4 * cc;
    if has_ext {
        if pkt.len() < off + 4 {
            return &[];
        }
        let words = u16::from_be_bytes([pkt[off + 2], pkt[off + 3]]) as usize;
        off += 4 + 4 * words;
    }
    let mut end = pkt.len();
    if has_pad {
        let pad = *pkt.last().unwrap_or(&0) as usize;
        if pad > end {
            return &[];
        }
        end -= pad;
    }
    if off >= end {
        &[]
    } else {
        &pkt[off..end]
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SdpMedia {
    pub ip: Option<String>,
    pub port: u16,
    pub ssrc: Option<String>,
    pub rtpmap: Option<String>,
}

/// 从 SDP 应答里取视频媒体地址（m=video 端口、c=IN IP4、y=SSRC）。
pub fn parse_sdp_answer(sdp: &str) -> SdpMedia {
    let mut out = SdpMedia::default();
    let mut session_ip: Option<String> = None;
    let mut in_video = false;
    let mut video_ip: Option<String> = None;
    let mut got_video = false;
    for line in sdp.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("c=") {
            let ip = rest.split_whitespace().last().map(|s| s.to_string());
            if in_video && !video_ip.is_some() {
                video_ip = ip;
            } else if !in_video && session_ip.is_none() {
                session_ip = ip;
            }
        } else if let Some(rest) = line.strip_prefix("m=") {
            let mut it = rest.split_whitespace();
            let kind = it.next().unwrap_or("");
            let port = it.next().and_then(|p| p.parse::<u16>().ok()).unwrap_or(0);
            if kind == "video" && !got_video {
                in_video = true;
                got_video = true;
                out.port = port;
            } else {
                in_video = false;
            }
        } else if in_video {
            if let Some(rest) = line.strip_prefix("y=") {
                out.ssrc = Some(rest.trim().to_string());
            } else if let Some(rest) = line.strip_prefix("a=rtpmap:") {
                if out.rtpmap.is_none() {
                    out.rtpmap = Some(rest.trim().to_string());
                }
            }
        }
    }
    out.ip = video_ip.or(session_ip);
    out
}

/// 一次国标点播的收流句柄。
pub struct GbStream {
    platform: Arc<GbPlatform>,
    pub device_id: String,
    pub channel_id: String,
    rtp: UdpSocket,
    pub ssrc: String,
    pub remote_rtp: Option<SocketAddr>,
    uri: String,
    to_header: String,
    remote_target: String,
    call_id: String,
    cseq: u32,
    demux: PsDemuxer,
    pending: VecDeque<PsFrame>,
    pub last_rtp: Option<Instant>,
}

impl GbStream {
    /// 取下一条 H.264 访问单元（Annex-B）；超过 `idle` 没有 RTP 则报错。
    pub async fn next_au(&mut self, idle: Duration) -> Result<Vec<u8>> {
        loop {
            if let Some(f) = self.pending.pop_front() {
                return Ok(f.data);
            }
            let mut buf = vec![0u8; 65536];
            match timeout(idle, self.rtp.recv_from(&mut buf)).await {
                Err(_) => {
                    return Err(CameraError::Connect("GB28181 实时流超时：未收到 RTP 数据".into()));
                }
                Ok(Err(e)) => return Err(CameraError::IoStr(format!("接收 RTP 失败：{e}"))),
                Ok(Ok((n, _from))) => {
                    let pkt = &buf[..n];
                    if n < 12 || pkt[0] >> 6 != 2 {
                        continue;
                    }
                    let payload = rtp_payload(pkt);
                    if payload.is_empty() {
                        continue;
                    }
                    let frames = self.demux.push(payload);
                    self.last_rtp = Some(Instant::now());
                    self.pending.extend(frames);
                }
            }
        }
    }

    /// BYE 结束点播（设备保持注册）。
    pub async fn teardown(&mut self) {
        let target = if self.remote_target.is_empty() {
            self.uri.clone()
        } else {
            self.remote_target.clone()
        };
        let cseq = self.cseq;
        let req = self.platform.build_request("BYE", &target, &self.to_header, &self.call_id, cseq, &[], "", "");
        if let Some(entry) = self.platform.registered(&self.device_id) {
            let _ = self
                .platform
                .transact(entry.addr, &self.call_id, cseq, "BYE", &req, Duration::from_millis(1200))
                .await;
        }
    }
}

/// 解析国标 Alarm 通知正文。AlarmTime 形如 `2026-01-01T12:00:00`（设备本地时间，按 UTC+8 换算）。
fn parse_alarm(body: &str, device_id: &str) -> Option<GbAlarm> {
    if !(body.contains("CmdType>Alarm<") || body.contains("CmdType>AlarmNotify<")) {
        return None;
    }
    let channel = text_of(body, "DeviceID").filter(|s| !s.trim().is_empty());
    let ts_ms = text_of(body, "AlarmTime")
        .and_then(|t| parse_alarm_time(&t))
        .unwrap_or_else(crate::now_ms);
    // AlarmStatus 非 0 视为报警解除（个别设备用 0=发生/1=解除，未上报时按发生处理）
    let active = text_of(body, "AlarmStatus").map(|v| v.trim() == "0" || v.trim().is_empty()).unwrap_or(true);
    let _ = device_id;
    Some(GbAlarm { channel: channel.map(|c| c.trim().to_string()), active, ts_ms })
}

/// `YYYY-MM-DDTHH:MM:SS`（北京时间）→ Unix 毫秒。
fn parse_alarm_time(t: &str) -> Option<i64> {
    let t = t.trim();
    let b = t.as_bytes();
    if b.len() < 19 { return None; }
    let num = |a: usize, z: usize| t.get(a..z)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, s) = (num(0, 4)?, num(5, 7)?, num(8, 10)?, num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    // days_from_civil (Howard Hinnant)
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = if y2 >= 0 { y2 } else { y2 - 399 } / 400;
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + h * 3600 + mi * 60 + s - 8 * 3600;
    Some(secs * 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_response_and_headers() {
        let raw = b"SIP/2.0 200 OK\r\nVia: SIP/2.0/UDP 192.0.2.10:5060;rport;branch=z9hG4bK1\r\nFrom: <sip:34020000002000000001@3402000000>;tag=abc\r\nTo: <sip:34020000001320000001@3402000000>;tag=xyz\r\nCall-ID: 123@192.0.2.10\r\nCSeq: 2 REGISTER\r\nContent-Length: 0\r\n\r\n";
        let m = SipMessage::parse(raw).unwrap();
        assert!(m.is_response());
        assert_eq!(m.status(), Some(200));
        assert_eq!(m.cseq(), Some((2, "REGISTER".to_string())));
        assert_eq!(m.header("Call-ID").as_deref(), Some("123@192.0.2.10"));
        assert!(m.method().is_none());
    }

    #[test]
    fn parses_request_with_compact_headers_and_body() {
        let xml = "<Notify><CmdType>Keepalive</CmdType></Notify>";
        let raw = format!(
            "MESSAGE sip:34020000002000000001@3402000000 SIP/2.0\r\nv: SIP/2.0/UDP 192.0.2.64:5060;branch=z9hG4bK2\r\nf: <sip:34020000001320000001@3402000000>;tag=t1\r\nt: <sip:34020000002000000001@3402000000>\r\ni: call-9\r\nCSeq: 7 MESSAGE\r\nc: Application/MANSCDP+xml\r\nl: {}\r\n\r\n{}",
            xml.len(),
            xml
        );
        let m = SipMessage::parse(raw.as_bytes()).unwrap();
        assert!(!m.is_response());
        assert_eq!(m.method().as_deref(), Some("MESSAGE"));
        assert_eq!(m.header("call-id").as_deref(), Some("call-9"));
        assert_eq!(m.body, xml);
        assert_eq!(sip_uri_user(m.header("from").unwrap()).as_deref(), Some("34020000001320000001"));
    }

    #[test]
    fn rejects_non_sip_datagram() {
        assert!(SipMessage::parse(b"hello world\r\n\r\n").is_none());
        assert!(SipMessage::parse(b"\x80\x00\x00\x01").is_none());
    }

    #[test]
    fn builds_200_with_to_tag_and_challenge() {
        let req = SipMessage::parse(b"REGISTER sip:3402000000 SIP/2.0\r\nVia: SIP/2.0/UDP 1.2.3.4:5060;branch=z9hG4bK1\r\nFrom: <sip:34020000001320000001@3402000000>;tag=1\r\nTo: <sip:34020000001320000001@3402000000>\r\nCall-ID: c1\r\nCSeq: 3 REGISTER\r\n\r\n").unwrap();
        let r = build_response(&req, 200, &[("Expires", "3600".into())], "", "");
        assert!(r.starts_with("SIP/2.0 200 OK\r\n"));
        assert!(r.contains("To: <sip:34020000001320000001@3402000000>;tag="));
        assert!(r.contains("Expires: 3600\r\n"));
        assert!(r.contains("CSeq: 3 REGISTER\r\n"));
        assert!(r.contains("Content-Length: 0\r\n\r\n"));
        let r401 = build_response(&req, 401, &[("WWW-Authenticate", "Digest realm=\"3402000000\", nonce=\"ab\", algorithm=MD5".into())], "", "");
        assert!(r401.starts_with("SIP/2.0 401 Unauthorized\r\n"));
        assert!(r401.contains("WWW-Authenticate: Digest realm=\"3402000000\", nonce=\"ab\", algorithm=MD5\r\n"));
        let r100 = build_response(&req, 100, &[], "", "");
        assert!(r100.contains("To: <sip:34020000001320000001@3402000000>\r\n"));
    }

    #[test]
    fn parses_authorization_params_from_device() {
        let hdr = "Digest username=\"34020000001320000001\", realm=\"3402000000\", nonce=\"a1b2\", uri=\"sip:3402000000\", response=\"deadbeef\", algorithm=MD5";
        let p = parse_params(hdr.trim_start_matches("Digest").trim());
        assert_eq!(p.get("username").map(String::as_str), Some("34020000001320000001"));
        assert_eq!(p.get("uri").map(String::as_str), Some("sip:3402000000"));
        assert_eq!(p.get("response").map(String::as_str), Some("deadbeef"));
        assert!(p.get("qop").is_none());
    }

    #[test]
    fn derives_platform_id_from_domain() {
        let c = PlatformConfig::for_domain("3402000000", None, 5060);
        assert_eq!(c.platform_id, "34020000002000000001");
        assert_eq!(c.platform_id.len(), 20);
    }

    #[test]
    fn parses_catalog_xml() {
        let xml = "<Response><CmdType>Catalog</CmdType><SN>1</SN><DeviceID>34020000001320000001</DeviceID><SumNum>2</SumNum><DeviceList Num=\"2\"><Item><DeviceID>34020000001320000001</DeviceID><Name>大门口</Name><Manufacturer>Hikvision</Manufacturer><Model>DS-2CD</Model><Status>ON</Status></Item><Item><DeviceID>34020000001320000002</DeviceID><Name>后院</Name><Status>OFFLINE</Status></Item></DeviceList></Response>";
        let ch = parse_catalog(xml);
        assert_eq!(ch.len(), 2);
        assert_eq!(ch[0].id, "34020000001320000001");
        assert_eq!(ch[0].name, "大门口");
        assert!(ch[0].online);
        assert_eq!(ch[0].manufacturer.as_deref(), Some("Hikvision"));
        assert!(!ch[1].online);
        assert!(parse_catalog("<Response><DeviceList/></Response>").is_empty());
        let probe = GbProbe { device_id: "34020000001320000001".into(), channels: ch, ..Default::default() };
        assert_eq!(probe.channels_without_device().len(), 1);
        assert_eq!(probe.channels_without_device()[0].id, "34020000001320000002");
    }

    #[test]
    fn parses_sdp_answer_for_rtp_endpoint() {
        let sdp = "v=0\r\no=34020000001320000001 0 0 IN IP4 192.0.2.64\r\ns=Play\r\nc=IN IP4 192.0.2.64\r\nt=0 0\r\nm=video 30000 RTP/AVP 96\r\na=sendonly\r\na=rtpmap:96 PS/90000\r\ny=0100000001\r\n";
        let m = parse_sdp_answer(sdp);
        assert_eq!(m.port, 30000);
        assert_eq!(m.ip.as_deref(), Some("192.0.2.64"));
        assert_eq!(m.ssrc.as_deref(), Some("0100000001"));
        assert_eq!(m.rtpmap.as_deref(), Some("96 PS/90000"));
        let sdp2 = "v=0\r\nc=IN IP4 192.0.2.1\r\nm=audio 4000 RTP/AVP 8\r\nm=video 4002 RTP/AVP 96\r\nc=IN IP4 192.0.2.2\r\ny=123\r\n";
        let m2 = parse_sdp_answer(sdp2);
        assert_eq!(m2.port, 4002);
        assert_eq!(m2.ip.as_deref(), Some("192.0.2.2"));
        assert_eq!(m2.ssrc.as_deref(), Some("123"));
    }

    #[test]
    fn strips_rtp_header_variants() {
        let mut p = vec![0x80, 96, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1];
        p.extend_from_slice(&[1, 2, 3]);
        assert_eq!(rtp_payload(&p), &[1, 2, 3]);
        let mut p = vec![0xB1, 96, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1];
        p.extend_from_slice(&[0, 0, 0, 9]);
        p.extend_from_slice(&[0xBE, 0xDE, 0, 1, 0, 0, 0, 0]);
        p.extend_from_slice(&[9, 9, 7]);
        p.extend_from_slice(&[0, 2]);
        assert_eq!(rtp_payload(&p), &[9, 9, 7]);
        assert!(rtp_payload(b"OPTIONS sip:x SIP/2.0").is_empty());
        assert!(rtp_payload(&[0x80, 96]).is_empty());
    }

    #[tokio::test]
    async fn register_requires_digest_and_accepts_correct_password() {
        let platform = GbPlatform::start(PlatformConfig::for_domain("3402000000", Some("127.0.0.1".into()), 0))
            .await
            .unwrap();
        let dev = "34020000001320000001";
        platform.set_credentials(&[(dev.to_string(), "secret".to_string())]);
        let from = format!("<sip:{dev}@3402000000>;tag=abc");
        let mk = |auth: Option<&str>| {
            let raw = format!(
                "REGISTER sip:3402000000 SIP/2.0\r\nVia: SIP/2.0/UDP 127.0.0.1:9999;branch=z9hG4bK{}\r\nFrom: {from}\r\nTo: <sip:{dev}@3402000000>\r\nCall-ID: c1\r\nCSeq: 1 REGISTER\r\nContact: <sip:{dev}@127.0.0.1:9999>\r\nExpires: 3600\r\n{}{}\r\n",
                random_hex(4),
                auth.map(|a| format!("Authorization: {a}\r\n")).unwrap_or_default(),
                "Content-Length: 0"
            );
            SipMessage::parse(raw.as_bytes()).unwrap()
        };
        let src: SocketAddr = "127.0.0.1:9999".parse().unwrap();
        // 1) 无 Authorization → 401 + nonce
        let r = platform.handle_register(&mk(None), src);
        assert!(r.starts_with("SIP/2.0 401"));
        let nonce = platform.nonces.lock().unwrap().get(dev).cloned().unwrap();
        // 2) 错误密码 → 403
        let bad = digest_response(dev, "wrong", "3402000000", &nonce, "REGISTER", "sip:3402000000", None, "", "");
        let r = platform.handle_register(
            &mk(Some(&format!("Digest username=\"{dev}\", realm=\"3402000000\", nonce=\"{nonce}\", uri=\"sip:3402000000\", response=\"{bad}\", algorithm=MD5"))),
            src,
        );
        assert!(r.starts_with("SIP/2.0 403"));
        assert!(!platform.is_registered(dev));
        // 3) 正确密码 → 200 且登记地址
        let ok = digest_response(dev, "secret", "3402000000", &nonce, "REGISTER", "sip:3402000000", None, "", "");
        let r = platform.handle_register(
            &mk(Some(&format!("Digest username=\"{dev}\", realm=\"3402000000\", nonce=\"{nonce}\", uri=\"sip:3402000000\", response=\"{ok}\", algorithm=MD5"))),
            src,
        );
        assert!(r.starts_with("SIP/2.0 200"));
        assert!(platform.is_registered(dev));
        assert_eq!(platform.registered(dev).unwrap().addr, src);
        // 4) Keepalive MESSAGE 回 200
        let ka = SipMessage::parse(format!("MESSAGE sip:34020000002000000001@3402000000 SIP/2.0\r\nVia: SIP/2.0/UDP 127.0.0.1:9999;branch=z9hG4bK1\r\nFrom: {from}\r\nTo: <sip:34020000002000000001@3402000000>\r\nCall-ID: k1\r\nCSeq: 2 MESSAGE\r\nContent-Type: Application/MANSCDP+xml\r\nContent-Length: 50\r\n\r\n<Notify><CmdType>Keepalive</CmdType><Status>OK</Status></Notify>").as_bytes()).unwrap();
        let r = platform.handle_request(&ka, src).unwrap();
        assert!(r.starts_with("SIP/2.0 200"));
    }

    #[test]
    fn parses_gb_alarm_notification() {
        let body = "<Notify><CmdType>Alarm</CmdType><SN>17</SN><DeviceID>34020000001320000001</DeviceID>\
                    <AlarmPriority>1</AlarmPriority><AlarmTime>2026-01-01T12:00:00</AlarmTime><AlarmStatus>0</AlarmStatus></Notify>";
        let a = parse_alarm(body, "34020000001320000001").expect("应识别为报警通知");
        assert_eq!(a.channel.as_deref(), Some("34020000001320000001"));
        assert!(a.active, "AlarmStatus=0 表示报警发生");
        // 北京时间 2026-01-01 12:00:00 = UTC 04:00:00
        assert_eq!(a.ts_ms, 1_767_240_000_000);

        let cleared = body.replace("<AlarmStatus>0</AlarmStatus>", "<AlarmStatus>1</AlarmStatus>");
        assert_eq!(parse_alarm(&cleared, "x").map(|a| a.active), Some(false));

        // 没有 AlarmStatus 字段时按「发生」处理
        let no_status = body.replace("<AlarmStatus>0</AlarmStatus>", "");
        assert_eq!(parse_alarm(&no_status, "x").map(|a| a.active), Some(true));
    }

    #[test]
    fn ignores_non_alarm_messages_and_bad_times() {
        assert!(parse_alarm("<Notify><CmdType>Keepalive</CmdType><Status>OK</Status></Notify>", "x").is_none());
        assert!(parse_alarm("<Notify><CmdType>Catalog</CmdType></Notify>", "x").is_none());
        assert_eq!(parse_alarm_time("2026-01-01T12:00:00"), Some(1_767_240_000_000));
        assert_eq!(parse_alarm_time("2026-13-01T12:00:00"), None);
        assert_eq!(parse_alarm_time("2026-01-01T25:00:00"), None);
        assert_eq!(parse_alarm_time("bad"), None);
    }
}
