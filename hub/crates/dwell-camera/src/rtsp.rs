//! 轻量 RTSP 客户端（TCP 交织 RTP，H.264 解包）——只依赖 tokio，不引入原生库。
//!
//! 支持：DESCRIBE → SETUP(RTP/AVP/TCP;interleaved=0-1) → PLAY → OPTIONS/GET_PARAMETER 保活 → TEARDOWN；
//! Basic / Digest 鉴权；SDP 解析（H264/H265）；RFC 6184 H.264 RTP 解包（单 NAL / STAP-A / FU-A）。

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::auth::{
    base64_decode, base64_encode, digest_authorization, parse_www_authenticate, HttpChallenge,
};
use crate::h264::AccessUnit;
use crate::{CameraError, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoCodec {
    H264,
    H265,
    Other(String),
}

impl VideoCodec {
    pub fn label(&self) -> String {
        match self {
            VideoCodec::H264 => "H.264".into(),
            VideoCodec::H265 => "H.265".into(),
            VideoCodec::Other(s) => s.clone(),
        }
    }
}

/// SDP 协商出的视频轨。
#[derive(Debug, Clone)]
pub struct RtspTrack {
    pub codec: VideoCodec,
    pub payload_type: u8,
    pub clock: u32,
    pub sps: Option<Vec<u8>>,
    pub pps: Option<Vec<u8>>,
    pub control: String,
}

/// 解析 `rtsp://[user:pass@]host[:port]/path`。
pub fn split_rtsp_url(url: &str) -> Result<(Option<(String, String)>, String, u16, String)> {
    let rest = url
        .strip_prefix("rtsp://")
        .or_else(|| url.strip_prefix("RTSP://"))
        .ok_or_else(|| CameraError::Invalid(format!("不是 rtsp:// 地址：{url}")))?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, "/".to_string()),
    };
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((u, h)) => {
            let (user, pass) = u.split_once(':').unwrap_or((u, ""));
            (Some((user.to_string(), pass.to_string())), h)
        }
        None => (None, authority),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (
            h.trim_matches(|c| c == '[' || c == ']').to_string(),
            p.parse::<u16>()
                .map_err(|_| CameraError::Invalid(format!("RTSP 端口非法：{p}")))?,
        ),
        None => (hostport.to_string(), 554),
    };
    if host.is_empty() {
        return Err(CameraError::Invalid("RTSP 地址缺少主机".into()));
    }
    Ok((userinfo, host, port, path))
}

/// 去掉 URL 中的用户信息（`rtsp://user:pass@host/...` → `rtsp://host/...`）。
pub fn strip_userinfo(url: &str) -> String {
    if let Some(pos) = url.find("://") {
        let (scheme, rest) = url.split_at(pos + 3);
        let auth_end = rest.find('/').unwrap_or(rest.len());
        if let Some(at) = rest[..auth_end].rfind('@') {
            return format!("{scheme}{}", &rest[at + 1..]);
        }
    }
    url.to_string()
}

/// 把用户名密码注入 RTSP 地址（若地址中尚无用户信息）。
pub fn inject_userinfo(url: &str, user: Option<&str>, pass: Option<&str>) -> String {
    let Some(user) = user.filter(|u| !u.is_empty()) else {
        return url.to_string();
    };
    if let Some(pos) = url.find("://") {
        let (scheme, rest) = url.split_at(pos + 3);
        let auth_end = rest.find('/').unwrap_or(rest.len());
        if rest[..auth_end].contains('@') {
            return url.to_string();
        }
        return format!("{scheme}{user}:{}@{}", pass.unwrap_or(""), rest);
    }
    url.to_string()
}

struct Response {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

pub struct RtspClient {
    stream: TcpStream,
    buf: Vec<u8>,
    pending_rtp: VecDeque<Vec<u8>>,
    cseq: u32,
    url: String,
    session: Option<String>,
    user: Option<String>,
    pass: Option<String>,
    challenge: Option<HttpChallenge>,
    pub track: RtspTrack,
    depay: H264Depacketizer,
    /// DESCRIBE 返回的原始 SDP（用于识别音频回传通道等附加能力）
    pub sdp: String,
}

impl RtspClient {
    /// 建立 TCP 连接并完成 DESCRIBE / SETUP / PLAY，返回可以 `next_au()` 的客户端。
    pub async fn connect(url: &str, timeout: Duration) -> Result<Self> {
        let (userinfo, host, port, _) = split_rtsp_url(url)?;
        let addr = format!("{host}:{port}");
        let stream = tokio::time::timeout(timeout, TcpStream::connect(&addr))
            .await
            .map_err(|_| CameraError::Connect(format!("连接 {addr} 超时")))?
            .map_err(|e| CameraError::Connect(format!("连接 {addr} 失败：{e}")))?;
        let _ = stream.set_nodelay(true);
        let (user, pass) = match userinfo {
            Some((u, p)) => (Some(u), Some(p)),
            None => (None, None),
        };
        let mut c = Self {
            stream,
            buf: Vec::with_capacity(16 * 1024),
            pending_rtp: VecDeque::new(),
            cseq: 0,
            url: url.to_string(),
            session: None,
            user,
            pass,
            challenge: None,
            track: RtspTrack {
                codec: VideoCodec::H264,
                payload_type: 96,
                clock: 90000,
                sps: None,
                pps: None,
                control: String::new(),
            },
            depay: H264Depacketizer::new(90000),
            sdp: String::new(),
        };

        // DESCRIBE
        let resp = c.request("DESCRIBE", url, &[("Accept", "application/sdp")], None).await?;
        if resp.status != 200 {
            return Err(CameraError::Protocol(format!("RTSP DESCRIBE 返回 {}", resp.status)));
        }
        let sdp = String::from_utf8_lossy(&resp.body).to_string();
        let track = parse_sdp(&sdp)?;
        c.sdp = sdp.clone();
        c.depay = H264Depacketizer::new(track.clock);
        let track_url = resolve_control(url, &track.control);
        c.track = track;

        // SETUP
        let resp = c
            .request(
                "SETUP",
                &track_url,
                &[("Transport", "RTP/AVP/TCP;unicast;interleaved=0-1")],
                None,
            )
            .await?;
        if resp.status != 200 {
            return Err(CameraError::Protocol(format!("RTSP SETUP 返回 {}", resp.status)));
        }
        let session = resp
            .headers
            .get("session")
            .map(|s| s.split(';').next().unwrap_or(s).trim().to_string())
            .ok_or_else(|| CameraError::Protocol("RTSP SETUP 响应缺少 Session".into()))?;
        c.session = Some(session);

        // PLAY
        let resp = c
            .request("PLAY", url, &[("Range", "npt=0.000-")], None)
            .await?;
        if resp.status != 200 {
            return Err(CameraError::Protocol(format!("RTSP PLAY 返回 {}", resp.status)));
        }
        Ok(c)
    }

    async fn send_request(
        &mut self,
        method: &str,
        url: &str,
        extra: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> Result<()> {
        self.cseq = self.cseq.wrapping_add(1);
        let cseq = self.cseq;
        let mut req = format!("{method} {url} RTSP/1.0\r\nCSeq: {cseq}\r\nUser-Agent: DwellHub/0.1\r\n");
        if let Some(session) = &self.session {
            if method != "SETUP" && !session.is_empty() {
                req.push_str(&format!("Session: {session}\r\n"));
            }
        }
        for (k, v) in extra {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        if let Some(ch) = &self.challenge {
            if let Some((u, p)) = self.user.clone().zip(self.pass.clone()) {
                match ch {
                    HttpChallenge::Basic { .. } => {
                        req.push_str(&format!(
                            "Authorization: Basic {}\r\n",
                            base64_encode(format!("{u}:{p}").as_bytes())
                        ));
                    }
                    HttpChallenge::Digest(d) => {
                        let auth = digest_authorization(d, &u, &p, method, url, "00000001", "dwell0cnonce");
                        req.push_str(&format!("Authorization: {auth}\r\n"));
                    }
                    HttpChallenge::Other(_) => {}
                }
            }
        }
        if let Some(b) = body {
            req.push_str(&format!("Content-Length: {}\r\n", b.len()));
        }
        req.push_str("\r\n");
        let mut bytes = req.into_bytes();
        if let Some(b) = body {
            bytes.extend_from_slice(b);
        }
        self.stream
            .write_all(&bytes)
            .await
            .map_err(|e| CameraError::Connect(format!("RTSP 发送失败：{e}")))?;
        Ok(())
    }

    async fn request(
        &mut self,
        method: &str,
        url: &str,
        extra: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> Result<Response> {
        let mut attempts = 0;
        loop {
            self.send_request(method, url, extra, body).await?;
            let resp = self.read_response().await?;
            if resp.status == 401 && attempts < 2 {
                if let Some(h) = resp.headers.get("www-authenticate") {
                    self.challenge = Some(parse_www_authenticate(h));
                    attempts += 1;
                    continue;
                }
            }
            return Ok(resp);
        }
    }

    /// 读取一个 RTSP 响应；期间遇到的交织 RTP 帧暂存到 `pending_rtp`。
    async fn read_response(&mut self) -> Result<Response> {
        loop {
            // 尝试从缓冲区解析
            if !self.buf.is_empty() {
                if self.buf[0] == b'$' {
                    if self.buf.len() >= 4 {
                        let ch = self.buf[1];
                        let len = u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize;
                        if self.buf.len() >= 4 + len {
                            let payload = self.buf[4..4 + len].to_vec();
                            self.buf.drain(..4 + len);
                            if ch == 0 {
                                self.pending_rtp.push_back(payload);
                            }
                            continue;
                        }
                    }
                } else if self.buf.starts_with(b"RTSP/") {
                    if let Some((end, sep)) = find_header_end(&self.buf) {
                        let head = String::from_utf8_lossy(&self.buf[..end]).to_string();
                        let headers = parse_headers(&head);
                        let clen = headers
                            .get("content-length")
                            .and_then(|v| v.parse::<usize>().ok())
                            .unwrap_or(0);
                        if self.buf.len() >= end + sep + clen {
                            let body = self.buf[end + sep..end + sep + clen].to_vec();
                            self.buf.drain(..end + sep + clen);
                            let status = head
                                .lines()
                                .next()
                                .and_then(|l| l.split_whitespace().nth(1))
                                .and_then(|s| s.parse::<u16>().ok())
                                .unwrap_or(0);
                            return Ok(Response { status, headers, body });
                        }
                    }
                } else if self.buf.starts_with(b"\r\n") || self.buf.starts_with(b"\n") {
                    let n = if self.buf.starts_with(b"\r\n") { 2 } else { 1 };
                    self.buf.drain(..n);
                    continue;
                } else {
                    // 未知字节：跳到下一个可能的帧边界
                    let next = self
                        .buf
                        .iter()
                        .position(|&b| b == b'$' || b == b'R')
                        .unwrap_or(self.buf.len());
                    let next = next.max(1);
                    self.buf.drain(..next);
                    continue;
                }
            }
            let n = self.fill().await?;
            if n == 0 {
                return Err(CameraError::Connect("RTSP 连接已被设备关闭".into()));
            }
        }
    }

    async fn fill(&mut self) -> Result<usize> {
        let mut tmp = [0u8; 16 * 1024];
        let n = self
            .stream
            .read(&mut tmp)
            .await
            .map_err(|e| CameraError::Connect(format!("RTSP 读取失败：{e}")))?;
        self.buf.extend_from_slice(&tmp[..n]);
        Ok(n)
    }

    /// 读取下一个访问单元（H.264 Annex-B + 相对毫秒时间戳）。仅 H.264 轨道可用。
    pub async fn next_au(&mut self) -> Result<AccessUnit> {
        if self.track.codec != VideoCodec::H264 {
            return Err(CameraError::Unsupported(format!(
                "实时预览暂只支持 H.264，当前轨道为 {}",
                self.track.codec.label()
            )));
        }
        loop {
            if let Some(payload) = self.pending_rtp.pop_front() {
                if let Some(pkt) = parse_rtp(&payload) {
                    let aus = self.depay.push(&pkt);
                    if let Some(au) = aus.into_iter().next() {
                        return Ok(au);
                    }
                }
                continue;
            }
            // 直接从缓冲区解析交织帧
            if self.buf.len() >= 4 && self.buf[0] == b'$' {
                let ch = self.buf[1];
                let len = u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize;
                if self.buf.len() >= 4 + len {
                    let payload = self.buf[4..4 + len].to_vec();
                    self.buf.drain(..4 + len);
                    if ch == 0 {
                        if let Some(pkt) = parse_rtp(&payload) {
                            let aus = self.depay.push(&pkt);
                            if let Some(au) = aus.into_iter().next() {
                                return Ok(au);
                            }
                        }
                    }
                    continue;
                }
            } else if self.buf.starts_with(b"RTSP/") {
                // 设备主动发来的响应/通知（例如保活响应），丢弃
                let _ = self.read_response().await?;
                continue;
            } else if !self.buf.is_empty() && self.buf[0] != b'$' {
                // 非交织数据：跳过到下一个 '$'
                let next = self.buf.iter().position(|&b| b == b'$').unwrap_or(self.buf.len());
                let next = next.max(1);
                self.buf.drain(..next);
                continue;
            }
            let n = self.fill().await?;
            if n == 0 {
                return Err(CameraError::Connect("RTSP 连接已被设备关闭".into()));
            }
        }
    }

    /// 保活：优先 OPTIONS，失败再试 GET_PARAMETER。
    pub async fn keepalive(&mut self) -> Result<()> {
        let url = self.url.clone();
        let resp = self.request("OPTIONS", &url, &[], None).await?;
        if (200..300).contains(&resp.status) {
            return Ok(());
        }
        let resp = self.request("GET_PARAMETER", &url, &[], None).await?;
        if (200..300).contains(&resp.status) {
            Ok(())
        } else {
            Err(CameraError::Protocol(format!(
                "RTSP 保活失败：{}",
                resp.status
            )))
        }
    }

    pub async fn teardown(&mut self) {
        let url = self.url.clone();
        let _ = tokio::time::timeout(Duration::from_millis(800), self.request("TEARDOWN", &url, &[], None)).await;
    }

    /// 最近一次成功解包得到的 SPS / PPS（带内）。
    pub fn inband_sps_pps(&self) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
        (self.depay.sps.clone(), self.depay.pps.clone())
    }
}

fn find_header_end(buf: &[u8]) -> Option<(usize, usize)> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| (p, 4)).or_else(|| {
        buf.windows(2)
            .position(|w| w == b"\n\n")
            .map(|p| (p, 2))
    })
}

fn parse_headers(head: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for line in head.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            out.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    out
}

fn resolve_control(base: &str, control: &str) -> String {
    let c = control.trim();
    if c.is_empty() || c == "*" {
        return base.to_string();
    }
    if c.to_ascii_lowercase().starts_with("rtsp://") {
        return c.to_string();
    }
    let base_no_query = base.split('?').next().unwrap_or(base);
    let base_trim = base_no_query.trim_end_matches('/');
    format!("{base_trim}/{}", c.trim_start_matches('/'))
}

/// 解析 SDP，选出视频轨（优先 H.264，其次 H.265，再退回第一路视频）。
pub fn parse_sdp(sdp: &str) -> Result<RtspTrack> {
    struct Media {
        kind: String,
        payloads: Vec<u8>,
        rtpmap: HashMap<u8, (String, u32)>,
        fmtp: HashMap<u8, String>,
        control: Option<String>,
    }
    let mut medias: Vec<Media> = Vec::new();
    let mut session_control: Option<String> = None;
    for raw in sdp.lines() {
        let line = raw.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("m=") {
            let mut it = rest.split_whitespace();
            let kind = it.next().unwrap_or("").to_string();
            let _port = it.next();
            let _proto = it.next();
            let payloads: Vec<u8> = it.filter_map(|p| p.parse().ok()).collect();
            medias.push(Media {
                kind,
                payloads,
                rtpmap: HashMap::new(),
                fmtp: HashMap::new(),
                control: None,
            });
            continue;
        }
        if let Some(rest) = line.strip_prefix("a=control:") {
            match medias.last_mut() {
                Some(m) => {
                    if m.control.is_none() {
                        m.control = Some(rest.trim().to_string());
                    }
                }
                None => session_control = Some(rest.trim().to_string()),
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("a=rtpmap:") {
            if let Some(m) = medias.last_mut() {
                let mut it = rest.split_whitespace();
                if let (Some(pt), Some(enc)) = (it.next(), it.next()) {
                    if let Ok(pt) = pt.parse::<u8>() {
                        let mut parts = enc.split('/');
                        let name = parts.next().unwrap_or("").to_string();
                        let clock = parts.next().and_then(|c| c.parse().ok()).unwrap_or(90000);
                        m.rtpmap.insert(pt, (name, clock));
                    }
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("a=fmtp:") {
            if let Some(m) = medias.last_mut() {
                if let Some((pt, params)) = rest.split_once(char::is_whitespace) {
                    if let Ok(pt) = pt.parse::<u8>() {
                        m.fmtp.insert(pt, params.trim().to_string());
                    }
                }
            }
        }
    }
    let video = medias
        .into_iter()
        .find(|m| m.kind == "video")
        .ok_or_else(|| CameraError::Protocol("SDP 中没有视频轨".into()))?;
    let pick = |pred: &dyn Fn(&str) -> bool| -> Option<u8> {
        video
            .payloads
            .iter()
            .copied()
            .find(|pt| video.rtpmap.get(pt).map(|(n, _)| pred(n)).unwrap_or(false))
    };
    let (pt, codec) = if let Some(pt) = pick(&|n| n.eq_ignore_ascii_case("H264")) {
        (pt, VideoCodec::H264)
    } else if let Some(pt) = pick(&|n| n.eq_ignore_ascii_case("H265") || n.eq_ignore_ascii_case("HEVC")) {
        (pt, VideoCodec::H265)
    } else {
        let pt = video
            .payloads
            .first()
            .copied()
            .ok_or_else(|| CameraError::Protocol("SDP 视频轨没有负载类型".into()))?;
        let name = video.rtpmap.get(&pt).map(|(n, _)| n.clone()).unwrap_or_else(|| "unknown".into());
        (pt, VideoCodec::Other(name))
    };
    let (_, clock) = video.rtpmap.get(&pt).cloned().unwrap_or(("".into(), 90000));
    let mut sps = None;
    let mut pps = None;
    if let Some(fmtp) = video.fmtp.get(&pt) {
        for kv in fmtp.split(';') {
            let kv = kv.trim();
            if let Some(rest) = kv.strip_prefix("sprop-parameter-sets=") {
                let mut parts = rest.split(',');
                if let Some(s) = parts.next().and_then(base64_decode) {
                    sps = Some(s);
                }
                if let Some(p) = parts.next().and_then(base64_decode) {
                    pps = Some(p);
                }
            }
        }
    }
    let control = video
        .control
        .or(session_control)
        .unwrap_or_default();
    Ok(RtspTrack {
        codec,
        payload_type: pt,
        clock,
        sps,
        pps,
        control,
    })
}

#[derive(Debug, Clone)]
pub struct RtpPacket {
    pub marker: bool,
    pub payload_type: u8,
    pub seq: u16,
    pub timestamp: u32,
    pub payload: Vec<u8>,
}

/// 解析 RTP 包（RFC 3550），返回负载（已去填充与扩展头）。
pub fn parse_rtp(data: &[u8]) -> Option<RtpPacket> {
    if data.len() < 12 {
        return None;
    }
    if data[0] >> 6 != 2 {
        return None;
    }
    let padding = data[0] & 0x20 != 0;
    let extension = data[0] & 0x10 != 0;
    let cc = (data[0] & 0x0f) as usize;
    let marker = data[1] & 0x80 != 0;
    let payload_type = data[1] & 0x7f;
    let seq = u16::from_be_bytes([data[2], data[3]]);
    let timestamp = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    let mut offset = 12 + cc * 4;
    if data.len() < offset {
        return None;
    }
    if extension {
        if data.len() < offset + 4 {
            return None;
        }
        let words = u16::from_be_bytes([data[offset + 2], data[offset + 3]]) as usize;
        offset += 4 + words * 4;
        if data.len() < offset {
            return None;
        }
    }
    let mut end = data.len();
    if padding {
        let pad = *data.last()? as usize;
        if pad == 0 || pad > end - offset {
            return None;
        }
        end -= pad;
    }
    Some(RtpPacket {
        marker,
        payload_type,
        seq,
        timestamp,
        payload: data[offset..end].to_vec(),
    })
}

/// H.264 RTP 解包器：把 RTP 包还原为 Annex-B 访问单元。
pub struct H264Depacketizer {
    clock: u32,
    first_ts: Option<u32>,
    cur_ts: Option<u32>,
    cur: Vec<u8>,
    has_vcl: bool,
    keyframe: bool,
    fu: Option<Vec<u8>>,
    pub sps: Option<Vec<u8>>,
    pub pps: Option<Vec<u8>>,
}

impl H264Depacketizer {
    pub fn new(clock: u32) -> Self {
        Self {
            clock: if clock == 0 { 90000 } else { clock },
            first_ts: None,
            cur_ts: None,
            cur: Vec::new(),
            has_vcl: false,
            keyframe: false,
            fu: None,
            sps: None,
            pps: None,
        }
    }

    fn append_nal(&mut self, nal: &[u8]) {
        if nal.is_empty() {
            return;
        }
        let t = nal[0] & 0x1f;
        match t {
            9 => return, // AUD 不写入样本
            7 => self.sps = Some(nal.to_vec()),
            8 => self.pps = Some(nal.to_vec()),
            1..=5 => {
                self.has_vcl = true;
                if t == 5 {
                    self.keyframe = true;
                }
            }
            _ => {}
        }
        self.cur.extend_from_slice(&[0, 0, 0, 1]);
        self.cur.extend_from_slice(nal);
    }

    fn take_au(&mut self) -> Option<AccessUnit> {
        self.fu = None;
        if self.cur.is_empty() || !self.has_vcl {
            self.cur.clear();
            self.has_vcl = false;
            self.keyframe = false;
            return None;
        }
        let data = std::mem::take(&mut self.cur);
        let keyframe = self.keyframe;
        self.has_vcl = false;
        self.keyframe = false;
        let ts = self.cur_ts.unwrap_or(0);
        let first = *self.first_ts.get_or_insert(ts);
        let rel = ts.wrapping_sub(first) as u64;
        let pts_ms = rel.saturating_mul(1000) / self.clock as u64;
        Some(AccessUnit {
            data,
            pts_ms,
            keyframe,
        })
    }

    pub fn push(&mut self, rtp: &RtpPacket) -> Vec<AccessUnit> {
        let mut out = Vec::new();
        if self.cur_ts != Some(rtp.timestamp) {
            if let Some(au) = self.take_au() {
                out.push(au);
            }
            self.cur_ts = Some(rtp.timestamp);
        }
        let p = &rtp.payload;
        if p.is_empty() {
            return out;
        }
        let t = p[0] & 0x1f;
        match t {
            1..=23 => self.append_nal(p),
            24 => {
                // STAP-A
                let mut i = 1;
                while i + 2 <= p.len() {
                    let sz = u16::from_be_bytes([p[i], p[i + 1]]) as usize;
                    i += 2;
                    if sz == 0 || i + sz > p.len() {
                        break;
                    }
                    let nal = p[i..i + sz].to_vec();
                    self.append_nal(&nal);
                    i += sz;
                }
            }
            28 => {
                // FU-A
                if p.len() < 2 {
                    return out;
                }
                let fu_ind = p[0];
                let fu_hdr = p[1];
                let start = fu_hdr & 0x80 != 0;
                let end = fu_hdr & 0x40 != 0;
                let nt = fu_hdr & 0x1f;
                if start {
                    let mut v = Vec::with_capacity(1 + p.len());
                    v.push((fu_ind & 0xe0) | nt);
                    v.extend_from_slice(&p[2..]);
                    self.fu = Some(v);
                } else if let Some(f) = self.fu.as_mut() {
                    f.extend_from_slice(&p[2..]);
                }
                if end {
                    if let Some(f) = self.fu.take() {
                        self.append_nal(&f);
                    }
                }
            }
            // 25 STAP-B / 26 MTAP16 / 27 MTAP24 / 29 FU-B / 30-31 保留：交织模式，监控设备不使用
            _ => {}
        }
        if rtp.marker {
            if let Some(au) = self.take_au() {
                out.push(au);
            }
        }
        out
    }
}


/// SDP 里的音频回传通道（ONVIF backchannel：`m=audio ... sendonly`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackchannelTrack {
    pub payload_type: u8,
    pub control: String,
}

/// 解析 SDP 中摄像头提供的音频回传通道。只认 PCMU（PT 0），因为中枢只发 μ-law 8kHz。
pub fn parse_backchannel(sdp: &str) -> Option<BackchannelTrack> {
    let mut sections: Vec<Vec<&str>> = Vec::new();
    for line in sdp.lines() {
        let line = line.trim();
        if line.starts_with("m=") {
            sections.push(vec![line]);
        } else if let Some(cur) = sections.last_mut() {
            cur.push(line);
        }
    }
    for sec in sections {
        let m = sec[0];
        if !m.starts_with("m=audio") {
            continue;
        }
        let is_back = sec.iter().any(|l| {
            let l = l.to_ascii_lowercase();
            l == "a=sendonly" || l.contains("backchannel")
        });
        if !is_back {
            continue;
        }
        // m=audio 0 RTP/AVP 0
        let pt = m
            .split_whitespace()
            .skip(3)
            .next()
            .and_then(|s| s.parse::<u8>().ok())
            .unwrap_or(0);
        let mut control = String::new();
        let mut codec_ok = pt == 0;
        for l in &sec[1..] {
            if let Some(rest) = l.strip_prefix("a=control:") {
                control = rest.trim().to_string();
            } else if let Some(rest) = l.strip_prefix("a=rtpmap:") {
                let mut it = rest.split_whitespace();
                if let (Some(p), Some(name)) = (it.next(), it.next()) {
                    if p == pt.to_string() {
                        codec_ok = name.to_ascii_uppercase().starts_with("PCMU");
                    }
                }
            }
        }
        if codec_ok {
            return Some(BackchannelTrack { payload_type: pt, control });
        }
    }
    None
}

/// 是否带音频回传通道（只做快速判断，不分配）。
pub fn sdp_has_backchannel(sdp: &str) -> bool {
    parse_backchannel(sdp).is_some()
}

/// 构造一个交织（TCP interleaved）的 RTP 包：`$` + 通道号 + 长度 + 12 字节 RTP 头 + 负载。
/// `marker` 置位表示一段话的开始；`ts` 为 8kHz 采样计数。
pub fn interleaved_rtp(channel: u8, marker: bool, pt: u8, seq: u16, ts: u32, ssrc: u32, payload: &[u8]) -> Vec<u8> {
    let len = 12 + payload.len();
    let mut out = Vec::with_capacity(4 + len);
    out.push(b'$');
    out.push(channel);
    out.extend_from_slice(&(len as u16).to_be_bytes());
    out.push(0x80);
    out.push((if marker { 0x80 } else { 0 }) | (pt & 0x7F));
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&ts.to_be_bytes());
    out.extend_from_slice(&ssrc.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// 摄像头音频回传通道客户端（ONVIF backchannel over RTSP/TCP）。
///
/// 流程：DESCRIBE 找到 `sendonly` 的 PCMU 音频轨道 → ANNOUNCE 提供上行 SDP →
/// SETUP（`mode=record` + `Require: www.onvif.org/ver20/backchannel`）→ PLAY →
/// 按 20ms 一帧发送 G.711 μ-law RTP。各厂商对 ANNOUNCE 控制地址的写法略有差异，
/// 这里用轨道 SDP 里的 control 地址；失败时把设备返回的状态码如实报出。
pub struct RtspBackchannel {
    stream: TcpStream,
    buf: Vec<u8>,
    cseq: u32,
    base_url: String,
    session: Option<String>,
    user: Option<String>,
    pass: Option<String>,
    challenge: Option<HttpChallenge>,
    payload_type: u8,
    seq: u16,
    ts: u32,
    ssrc: u32,
    started: bool,
}

impl RtspBackchannel {
    pub async fn connect(url: &str, timeout: Duration) -> Result<Self> {
        let mut probe = RtspClient::connect(url, timeout).await?;
        let sdp = probe.sdp.clone();
        probe.teardown().await;
        let bc = parse_backchannel(&sdp)
            .ok_or_else(|| CameraError::Unsupported("该摄像头没有 PCMU 音频回传通道（ONVIF backchannel），无法对讲".into()))?;
        let (userinfo, host, port, _) = split_rtsp_url(url)?;
        let addr = format!("{host}:{port}");
        let stream = tokio::time::timeout(timeout, TcpStream::connect(&addr))
            .await
            .map_err(|_| CameraError::Connect(format!("连接 {addr} 超时")))?
            .map_err(|e| CameraError::Connect(format!("连接 {addr} 失败：{e}")))?;
        let _ = stream.set_nodelay(true);
        let (user, pass) = match userinfo {
            Some((u, p)) => (Some(u), Some(p)),
            None => (None, None),
        };
        // 轨道控制地址：绝对地址原样用；相对地址按摄像头惯例拼在基础地址后（去掉基础地址里的 userinfo）
        let base_no_auth = strip_userinfo(url);
        let track_url = if bc.control.starts_with("rtsp://") {
            bc.control.clone()
        } else if bc.control.is_empty() || bc.control == "*" {
            format!("{}/trackID=audio", base_no_auth.trim_end_matches('/'))
        } else {
            resolve_control(&base_no_auth, &bc.control)
        };
        let mut c = Self {
            stream,
            buf: Vec::new(),
            cseq: 0,
            base_url: url.to_string(),
            session: None,
            user,
            pass,
            challenge: None,
            payload_type: bc.payload_type,
            seq: 1,
            ts: 0,
            ssrc: 0x51_4A_55_01,
            started: false,
        };
        let offer = format!(
            "v=0\r\no=dwell 0 0 IN IP4 0.0.0.0\r\ns=DwellTalk\r\nt=0 0\r\na=control:*\r\nm=audio 0 RTP/AVP {pt}\r\na=rtpmap:{pt} PCMU/8000\r\na=sendonly\r\na=control:{ctrl}\r\n",
            pt = bc.payload_type,
            ctrl = if bc.control.is_empty() { "trackID=audio".to_string() } else { bc.control.clone() }
        );
        let resp = c
            .request("ANNOUNCE", &c.base_url.clone(), &[("Content-Type", "application/sdp")], Some(offer.as_bytes()))
            .await?;
        if resp.status != 200 {
            return Err(CameraError::Protocol(format!("摄像头拒绝音频回传（ANNOUNCE 返回 {}）", resp.status)));
        }
        let resp = c
            .request(
                "SETUP",
                &track_url,
                &[
                    ("Transport", "RTP/AVP/TCP;unicast;interleaved=0-1;mode=record"),
                    ("Require", "www.onvif.org/ver20/backchannel"),
                ],
                None,
            )
            .await?;
        if resp.status != 200 {
            return Err(CameraError::Protocol(format!("音频回传 SETUP 返回 {}", resp.status)));
        }
        c.session = resp.headers.get("session").map(|s| s.split(';').next().unwrap_or(s).trim().to_string());
        let resp = c
            .request("PLAY", &c.base_url.clone(), &[("Require", "www.onvif.org/ver20/backchannel")], None)
            .await?;
        if resp.status != 200 {
            return Err(CameraError::Protocol(format!("音频回传 PLAY 返回 {}", resp.status)));
        }
        c.started = true;
        Ok(c)
    }

    async fn send_request(&mut self, method: &str, url: &str, extra: &[(&str, &str)], body: Option<&[u8]>) -> Result<()> {
        self.cseq = self.cseq.wrapping_add(1);
        let cseq = self.cseq;
        let mut req = format!("{method} {url} RTSP/1.0\r\nCSeq: {cseq}\r\nUser-Agent: DwellHub/0.1\r\n");
        if let Some(session) = &self.session {
            if method != "SETUP" && !session.is_empty() {
                req.push_str(&format!("Session: {session}\r\n"));
            }
        }
        for (k, v) in extra {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        if let Some(ch) = &self.challenge {
            if let Some((u, p)) = self.user.clone().zip(self.pass.clone()) {
                match ch {
                    HttpChallenge::Basic { .. } => {
                        req.push_str(&format!("Authorization: Basic {}\r\n", base64_encode(format!("{u}:{p}").as_bytes())));
                    }
                    HttpChallenge::Digest(d) => {
                        let auth = digest_authorization(d, &u, &p, method, url, "00000001", "dwell0cnonce");
                        req.push_str(&format!("Authorization: {auth}\r\n"));
                    }
                    HttpChallenge::Other(_) => {}
                }
            }
        }
        if let Some(b) = body {
            req.push_str(&format!("Content-Length: {}\r\n", b.len()));
        }
        req.push_str("\r\n");
        let mut bytes = req.into_bytes();
        if let Some(b) = body {
            bytes.extend_from_slice(b);
        }
        self.stream.write_all(&bytes).await.map_err(|e| CameraError::Connect(format!("RTSP 发送失败：{e}")))?;
        Ok(())
    }

    async fn read_response(&mut self) -> Result<Response> {
        loop {
            if let Some((end, sep)) = find_header_end(&self.buf) {
                let head = String::from_utf8_lossy(&self.buf[..end]).to_string();
                let headers = parse_headers(&head);
                let clen = headers.get("content-length").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
                if self.buf.len() >= end + sep + clen {
                    let body = self.buf[end + sep..end + sep + clen].to_vec();
                    self.buf.drain(..end + sep + clen);
                    let status = head.lines().next().and_then(|l| l.split_whitespace().nth(1)).and_then(|s| s.parse::<u16>().ok()).unwrap_or(0);
                    return Ok(Response { status, headers, body });
                }
            } else if self.buf.first() == Some(&b'$') && self.buf.len() >= 4 {
                let len = u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize;
                if self.buf.len() >= 4 + len {
                    self.buf.drain(..4 + len);
                    continue;
                }
            }
            let mut tmp = [0u8; 4096];
            let n = self.stream.read(&mut tmp).await.map_err(|e| CameraError::Connect(format!("RTSP 读取失败：{e}")))?;
            if n == 0 {
                return Err(CameraError::Connect("RTSP 连接已被设备关闭".into()));
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
    }

    async fn request(&mut self, method: &str, url: &str, extra: &[(&str, &str)], body: Option<&[u8]>) -> Result<Response> {
        let mut attempts = 0;
        loop {
            self.send_request(method, url, extra, body).await?;
            let resp = self.read_response().await?;
            if resp.status == 401 && attempts < 2 {
                if let Some(h) = resp.headers.get("www-authenticate") {
                    self.challenge = Some(parse_www_authenticate(h));
                    attempts += 1;
                    continue;
                }
            }
            return Ok(resp);
        }
    }

    /// 发送一帧 20ms 的 G.711 μ-law（8kHz，160 字节）。
    pub async fn send_pcmu(&mut self, payload: &[u8]) -> Result<()> {
        if !self.started {
            return Err(CameraError::Connect("音频回传尚未建立".into()));
        }
        let marker = self.ts == 0;
        let pkt = interleaved_rtp(0, marker, self.payload_type, self.seq, self.ts, self.ssrc, payload);
        self.seq = self.seq.wrapping_add(1);
        self.ts = self.ts.wrapping_add((payload.len() as u32).max(1));
        self.stream.write_all(&pkt).await.map_err(|e| CameraError::Connect(format!("音频发送失败：{e}")))
    }

    /// 保活（GET_PARAMETER）。
    pub async fn keepalive(&mut self) -> Result<()> {
        let url = self.base_url.clone();
        let resp = self.request("GET_PARAMETER", &url, &[], None).await?;
        if (200..300).contains(&resp.status) {
            Ok(())
        } else {
            Err(CameraError::Protocol(format!("音频回传保活失败：{}", resp.status)))
        }
    }

    pub async fn close(&mut self) {
        let url = self.base_url.clone();
        let _ = tokio::time::timeout(Duration::from_millis(800), self.request("TEARDOWN", &url, &[], None)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rtp(ts: u32, marker: bool, payload: &[u8]) -> RtpPacket {
        RtpPacket {
            marker,
            payload_type: 96,
            seq: 1,
            timestamp: ts,
            payload: payload.to_vec(),
        }
    }

    #[test]
    fn splits_rtsp_url() {
        let (ui, host, port, path) = split_rtsp_url("rtsp://admin:p%40ss@192.0.2.64:8554/Streaming/Channels/102").unwrap();
        assert_eq!(ui, Some(("admin".into(), "p%40ss".into())));
        assert_eq!(host, "192.0.2.64");
        assert_eq!(port, 8554);
        assert_eq!(path, "/Streaming/Channels/102");
        let (ui, host, port, _) = split_rtsp_url("rtsp://192.0.2.2/live").unwrap();
        assert!(ui.is_none());
        assert_eq!((host.as_str(), port), ("192.0.2.2", 554));
    }

    #[test]
    fn injects_credentials_only_when_missing() {
        assert_eq!(inject_userinfo("rtsp://h/live", Some("u"), Some("p")), "rtsp://u:p@h/live");
        assert_eq!(inject_userinfo("rtsp://a:b@h/live", Some("u"), Some("p")), "rtsp://a:b@h/live");
        assert_eq!(inject_userinfo("rtsp://h/live", None, None), "rtsp://h/live");
    }

    #[test]
    fn parses_sdp_prefers_h264() {
        let sdp = "v=0\r\no=- 0 0 IN IP4 192.0.2.64\r\ns=Media Server\r\nt=0 0\r\na=control:*\r\nm=audio 0 RTP/AVP 8\r\na=rtpmap:8 PCMA/8000\r\na=control:trackID=0\r\nm=video 0 RTP/AVP 97 96\r\na=rtpmap:97 H265/90000\r\na=fmtp:97 sprop-vps=QAEMAf//;sprop-sps=QgE;...\r\na=rtpmap:96 H264/90000\r\na=fmtp:96 packetization-mode=1; sprop-parameter-sets=Z0IAH5WoFAFuQA==,aM48gA==\r\na=control:trackID=1\r\n";
        let t = parse_sdp(sdp).unwrap();
        assert_eq!(t.codec, VideoCodec::H264);
        assert_eq!(t.payload_type, 96);
        assert_eq!(t.clock, 90000);
        assert_eq!(t.control, "trackID=1");
        assert_eq!(t.sps.unwrap()[0], 0x67);
        assert_eq!(t.pps.unwrap()[0], 0x68);
        assert_eq!(resolve_control("rtsp://h/Streaming/Channels/102/", "trackID=1"), "rtsp://h/Streaming/Channels/102/trackID=1");
    }

    #[test]
    fn depacketizes_single_nal_and_fu_a() {
        let mut d = H264Depacketizer::new(90000);
        // SPS/PPS 作为单 NAL，随后 FU-A 组成一个 IDR，最后 marker 结束 AU
        assert!(d.push(&rtp(1000, false, &[0x67, 0x42, 0xC0, 0x1F])).is_empty());
        assert!(d.push(&rtp(1000, false, &[0x68, 0xCE, 0x3C, 0x80])).is_empty());
        assert!(d.push(&rtp(1000, false, &[0x7c, 0x85, 0xAA, 0xBB])).is_empty()); // FU-A start, type 5
        assert!(d.push(&rtp(1000, false, &[0x7c, 0x05, 0xCC])).is_empty()); // FU-A middle
        let aus = d.push(&rtp(1000, true, &[0x7c, 0x45, 0xDD, 0xEE])); // FU-A end + marker
        assert_eq!(aus.len(), 1);
        let au = &aus[0];
        assert!(au.keyframe);
        assert_eq!(au.pts_ms, 0);
        let nals = crate::h264::split_annexb(&au.data);
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0], &[0x67, 0x42, 0xC0, 0x1F]);
        assert_eq!(nals[2], &[0x65, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE]);
    }

    #[test]
    fn depacketizes_stap_a_and_pts_delta() {
        let mut d = H264Depacketizer::new(90000);
        // STAP-A：SPS + PPS
        let mut stap = vec![24];
        for nal in [&[0x67, 0x42, 0xC0, 0x1F][..], &[0x68, 0xCE, 0x3C, 0x80][..]] {
            stap.extend_from_slice(&(nal.len() as u16).to_be_bytes());
            stap.extend_from_slice(nal);
        }
        d.push(&rtp(0, false, &stap));
        let aus = d.push(&rtp(0, true, &[0x65, 0x88, 0x84, 0x00]));
        assert_eq!(aus.len(), 1);
        assert_eq!(aus[0].pts_ms, 0);
        // 40ms 后（90kHz → 3600 ticks）下一帧非关键帧
        let aus = d.push(&rtp(3600, true, &[0x41, 0x9A, 0x01]));
        assert_eq!(aus.len(), 1);
        assert_eq!(aus[0].pts_ms, 40);
        assert!(!aus[0].keyframe);
        assert_eq!(d.sps.as_deref(), Some(&[0x67, 0x42, 0xC0, 0x1F][..]));
        assert_eq!(d.pps.as_deref(), Some(&[0x68, 0xCE, 0x3C, 0x80][..]));
    }

    #[test]
    fn parses_rtp_header_with_extension_and_padding() {
        let mut pkt = vec![0xB0, 0xE0, 0x00, 0x01, 0, 0, 0x0F, 0xA0, 0, 0, 0, 0x01];
        // 扩展头：1 word
        pkt.extend_from_slice(&[0xBE, 0xDE, 0x00, 0x01, 1, 2, 3, 4]);
        pkt.extend_from_slice(&[0x65, 0xAA, 0x00, 0x00, 0x00, 0x04]); // 末尾 4 字节填充
        let p = parse_rtp(&pkt).unwrap();
        assert!(p.marker);
        assert_eq!(p.payload_type, 96);
        assert_eq!(p.timestamp, 4000);
        assert_eq!(p.payload, vec![0x65, 0xAA]);
    }

    #[test]
    fn parses_pcmu_backchannel_track() {
        let sdp = "v=0\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\na=control:track1\r\n\
                   m=audio 0 RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=sendonly\r\na=control:track2\r\n";
        let t = parse_backchannel(sdp).expect("应识别出 PCMU 回传通道");
        assert_eq!(t.payload_type, 0);
        assert_eq!(t.control, "track2");
        assert!(sdp_has_backchannel(sdp));
    }

    #[test]
    fn rejects_forward_only_or_non_pcmu_audio() {
        // 普通双向音频（sendrecv）不是回传通道
        let forward = "v=0\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\n\
                       m=audio 0 RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=control:track2\r\n";
        assert!(parse_backchannel(forward).is_none());
        // G.711 A-law 不支持，只发 μ-law
        let alaw = "v=0\r\nm=audio 0 RTP/AVP 8\r\na=rtpmap:8 PCMA/8000\r\na=sendonly\r\na=control:track2\r\n";
        assert!(parse_backchannel(alaw).is_none());
        // 只有视频时没有回传通道
        assert!(!sdp_has_backchannel("v=0\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\n"));
    }
}
