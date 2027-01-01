//! ONVIF 客户端（SOAP 1.2 + WS-Security UsernameToken Digest）与 WS-Discovery。
//! 附带一个只够用的 XML 标签扫描器：不引入 XML 库，按本地标签名匹配。

use std::time::Duration;

use crate::auth::{
    base64_encode, digest_authorization, digest_response, parse_www_authenticate, random_hex, sha1_raw, HttpChallenge,
};
use crate::{CameraError, DiscoveredCamera, PtzCommand, PtzPreset, Result};

// ---------------------------------------------------------------------------
// 极简 XML 扫描
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct XmlTag {
    /// 起始标签 `>` 之前的属性串（含前导空白）。
    pub attrs: String,
    /// 标签内部文本 / 子 XML。
    pub inner: String,
}

fn local_of(qname: &str) -> &str {
    qname.rsplit(':').next().unwrap_or(qname)
}

/// 在 `from` 开始查找本地名为 `local` 的闭合标签（处理同名嵌套）。
/// 返回 (闭合标签起始位置, 闭合标签 `>` 之后的位置)。
fn find_closing(xml: &str, from: usize, local: &str) -> Option<(usize, usize)> {
    let bytes = xml.as_bytes();
    let mut i = from;
    let mut depth = 1usize;
    while i < bytes.len() {
        let off = xml[i..].find('<')?;
        let start = i + off;
        let rest = &xml[start..];
        if rest.starts_with("</") {
            let name_start = start + 2;
            let mut j = name_start;
            while j < bytes.len() && !bytes[j].is_ascii_whitespace() && bytes[j] != b'>' {
                j += 1;
            }
            let name = local_of(&xml[name_start..j]);
            let gt = xml[j..].find('>').map(|x| j + x)?;
            if name == local {
                depth -= 1;
                if depth == 0 {
                    return Some((start, gt + 1));
                }
            }
            i = gt + 1;
        } else if rest.starts_with("<!") || rest.starts_with("<?") {
            let gt = xml[start..].find('>').map(|x| start + x)?;
            i = gt + 1;
        } else {
            let name_start = start + 1;
            let mut j = name_start;
            while j < bytes.len() && !bytes[j].is_ascii_whitespace() && bytes[j] != b'>' && bytes[j] != b'/' {
                j += 1;
            }
            let name = local_of(&xml[name_start..j]);
            let gt = xml[j..].find('>').map(|x| j + x)?;
            let self_closing = gt > start && bytes[gt - 1] == b'/';
            if name == local && !self_closing {
                depth += 1;
            }
            i = gt + 1;
        }
    }
    None
}

/// 查找所有本地名为 `local` 的元素（按文档顺序，不进入已匹配元素内部继续找同名）。
pub fn find_tags(xml: &str, local: &str) -> Vec<XmlTag> {
    let bytes = xml.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let Some(off) = xml[i..].find('<') else { break };
        let start = i + off;
        let rest = &xml[start..];
        if rest.starts_with("</") || rest.starts_with("<!") || rest.starts_with("<?") {
            i = start + 1;
            continue;
        }
        let name_start = start + 1;
        let mut j = name_start;
        while j < bytes.len() && !bytes[j].is_ascii_whitespace() && bytes[j] != b'>' && bytes[j] != b'/' {
            j += 1;
        }
        let name = local_of(&xml[name_start..j]);
        let Some(gt_rel) = xml[j..].find('>') else { break };
        let gt = j + gt_rel;
        let self_closing = gt > start && bytes[gt - 1] == b'/';
        if name == local {
            let attrs = xml[j..gt].trim_end_matches('/').to_string();
            if self_closing {
                out.push(XmlTag { attrs, inner: String::new() });
                i = gt + 1;
            } else if let Some((ce, after)) = find_closing(xml, gt + 1, local) {
                out.push(XmlTag { attrs, inner: xml[gt + 1..ce].to_string() });
                i = after;
            } else {
                break;
            }
        } else {
            i = gt + 1;
        }
    }
    out
}

pub fn first_tag(xml: &str, local: &str) -> Option<XmlTag> {
    find_tags(xml, local).into_iter().next()
}

/// 取第一个 `local` 元素的文本内容（去首尾空白并反转义）。
pub fn text_of(xml: &str, local: &str) -> Option<String> {
    first_tag(xml, local).map(|t| xml_unescape(t.inner.trim()))
}

pub fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

pub fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// 读取起始标签属性（`attrs` 为 `XmlTag.attrs`）。属性名按本地名匹配，不区分大小写。
pub fn attr(attrs: &str, name: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        let ks = i;
        while i < bytes.len() && bytes[i] != b'=' && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let key = &attrs[ks..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let value;
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            i += 1;
            let vs = i;
            while i < bytes.len() && bytes[i] != q {
                i += 1;
            }
            value = &attrs[vs..i];
            if i < bytes.len() {
                i += 1;
            }
        } else {
            let vs = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            value = &attrs[vs..i];
        }
        if key.eq_ignore_ascii_case(name) || local_of(key).eq_ignore_ascii_case(name) {
            return Some(xml_unescape(value));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// SOAP 调用
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq)]
pub struct OnvifDeviceInfo {
    pub manufacturer: Option<String>,
    pub model: Option<String>,
    pub firmware: Option<String>,
    pub serial: Option<String>,
    pub hardware_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct OnvifProfile {
    pub token: String,
    pub name: String,
    pub encoding: String,
    pub width: u32,
    pub height: u32,
    pub fps: Option<f64>,
    pub bitrate_kbps: Option<u32>,
    /// 所属视频源（NVR 上每个通道一个视频源）；单通道 IPC 通常为空或只有一个
    pub source_token: Option<String>,
}

impl OnvifProfile {
    pub fn codec_label(&self) -> String {
        match self.encoding.to_ascii_uppercase().as_str() {
            "H264" => "H.264".into(),
            "H265" | "HEVC" => "H.265".into(),
            "JPEG" => "MJPEG".into(),
            "MPEG4" => "MPEG-4".into(),
            other => other.to_string(),
        }
    }
    pub fn is_h264(&self) -> bool {
        self.encoding.eq_ignore_ascii_case("H264")
    }
}

#[derive(Debug, Clone, Default)]
pub struct OnvifProbe {
    pub device: OnvifDeviceInfo,
    pub profiles: Vec<OnvifProfile>,
    pub chosen: Option<OnvifProfile>,
    pub stream_uri: Option<String>,
    pub snapshot_uri: Option<String>,
    pub ptz_url: Option<String>,
    pub media_url: Option<String>,
    /// ONVIF Events 服务地址（PullPoint 订阅移动侦测用）
    pub events_url: Option<String>,
}

pub struct OnvifClient {
    http: reqwest::Client,
    pub device_url: String,
    user: String,
    pass: String,
}

impl OnvifClient {
    pub fn new(host: &str, port: u16, user: &str, pass: &str, path: Option<&str>) -> Result<Self> {
        let host = host.trim().trim_end_matches('/');
        if host.is_empty() {
            return Err(CameraError::Invalid("ONVIF 主机为空".into()));
        }
        let device_url = if host.starts_with("http://") || host.starts_with("https://") {
            let base = host;
            match path {
                Some(p) if !p.trim().is_empty() => format!("{}/{}", base.trim_end_matches('/'), p.trim().trim_start_matches('/')),
                _ => base.to_string(),
            }
        } else {
            let p = path.unwrap_or("/onvif/device_service").trim();
            let p = if p.is_empty() { "/onvif/device_service".to_string() } else if p.starts_with('/') { p.to_string() } else { format!("/{p}") };
            format!("http://{host}:{port}{p}")
        };
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(6))
            .danger_accept_invalid_certs(true)
            .build()
            .map_err(|e| CameraError::Connect(format!("创建 HTTP 客户端失败：{e}")))?;
        Ok(Self {
            http,
            device_url,
            user: user.to_string(),
            pass: pass.to_string(),
        })
    }

    fn security_header(&self) -> String {
        if self.user.is_empty() {
            return String::new();
        }
        let nonce = random_hex(16);
        let nonce_bytes: Vec<u8> = (0..nonce.len() / 2)
            .map(|i| u8::from_str_radix(&nonce[i * 2..i * 2 + 2], 16).unwrap_or(0))
            .collect();
        let created = utc_iso8601();
        let digest = sha1_raw(&[nonce_bytes.as_slice(), created.as_bytes(), self.pass.as_bytes()].concat());
        let pw_digest = base64_encode(&digest);
        let nonce_b64 = base64_encode(&nonce_bytes);
        format!(
            "<wsse:Security s:mustUnderstand=\"1\" xmlns:wsse=\"http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd\" xmlns:wsu=\"http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-utility-1.0.xsd\">\
<wsse:UsernameToken><wsse:Username>{}</wsse:Username>\
<wsse:Password Type=\"http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-username-token-profile-1.0#PasswordDigest\">{}</wsse:Password>\
<wsse:Nonce EncodingType=\"http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-soap-message-security-1.0#Base64Binary\">{}</wsse:Nonce>\
<wsu:Created>{}</wsu:Created></wsse:UsernameToken></wsse:Security>",
            xml_escape(&self.user),
            pw_digest,
            nonce_b64,
            created
        )
    }

    async fn call(&self, url: &str, body: &str) -> Result<String> {
        let envelope = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
<s:Envelope xmlns:s=\"http://www.w3.org/2003/05/soap-envelope\" xmlns:tds=\"http://www.onvif.org/ver10/device/wsdl\" xmlns:trt=\"http://www.onvif.org/ver10/media/wsdl\" xmlns:tr2=\"http://www.onvif.org/ver20/media/wsdl\" xmlns:tptz=\"http://www.onvif.org/ver20/ptz/wsdl\" xmlns:tt=\"http://www.onvif.org/ver10/schema\" xmlns:tev=\"http://www.onvif.org/ver10/events/wsdl\" xmlns:wsnt=\"http://docs.oasis-open.org/wsn/b-2\">\
<s:Header>{}</s:Header><s:Body>{}</s:Body></s:Envelope>",
            self.security_header(),
            body
        );
        let resp = self
            .http
            .post(url)
            .header("Content-Type", "application/soap+xml; charset=utf-8")
            .body(envelope)
            .send()
            .await
            .map_err(|e| CameraError::Connect(format!("ONVIF 请求 {url} 失败：{e}")))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(CameraError::Auth(format!("ONVIF 鉴权失败（HTTP {}）", status.as_u16())));
        }
        if !status.is_success() {
            // SOAP Fault 里通常有更具体的原因
            let reason = text_of(&text, "Text")
                .or_else(|| text_of(&text, "faultstring"))
                .or_else(|| text_of(&text, "Reason"))
                .unwrap_or_default();
            if !reason.is_empty() && (text.contains("NotAuthorized") || text.contains("Unauthorized")) {
                return Err(CameraError::Auth(format!("ONVIF 拒绝访问：{reason}")));
            }
            return Err(CameraError::Protocol(format!(
                "ONVIF 返回 HTTP {}：{}",
                status.as_u16(),
                if reason.is_empty() { truncate(&text, 160) } else { reason }
            )));
        }
        if text.contains(":Fault") || text.contains("<Fault") {
            let reason = text_of(&text, "Text")
                .or_else(|| text_of(&text, "faultstring"))
                .or_else(|| text_of(&text, "Value"))
                .unwrap_or_default();
            if text.contains("NotAuthorized") || text.contains("Unauthorized") {
                return Err(CameraError::Auth(format!("ONVIF 鉴权失败：{reason}")));
            }
            return Err(CameraError::Protocol(format!("ONVIF 错误：{reason}")));
        }
        Ok(text)
    }

    /// 完整探测：设备信息 → 服务地址 → 媒体配置 → 取流/抓图地址。
    pub async fn probe(&self) -> Result<OnvifProbe> {
        let mut out = OnvifProbe::default();

        let info = self.call(&self.device_url, "<tds:GetDeviceInformation/>").await?;
        out.device = OnvifDeviceInfo {
            manufacturer: text_of(&info, "Manufacturer"),
            model: text_of(&info, "Model"),
            firmware: text_of(&info, "FirmwareVersion"),
            serial: text_of(&info, "SerialNumber"),
            hardware_id: text_of(&info, "HardwareId"),
        };

        // 服务地址：优先 GetServices，失败回退 GetCapabilities
        let mut media_url: Option<String> = None;
        let mut ptz_url: Option<String> = None;
        let mut events_url: Option<String> = None;
        if let Ok(services) = self
            .call(
                &self.device_url,
                "<tds:GetServices><tds:IncludeCapability>false</tds:IncludeCapability></tds:GetServices>",
            )
            .await
        {
            for svc in find_tags(&services, "Service") {
                let ns = text_of(&svc.inner, "Namespace").unwrap_or_default();
                let xaddr = text_of(&svc.inner, "XAddr").unwrap_or_default();
                if xaddr.is_empty() {
                    continue;
                }
                if ns.contains("/events/wsdl") {
                    events_url = Some(xaddr);
                } else if ns.contains("/media/wsdl") && ns.contains("ver10") && media_url.is_none() {
                    media_url = Some(xaddr);
                } else if ns.contains("/ptz/wsdl") {
                    // 优先 ver20 的 PTZ 服务
                    if ns.contains("ver20") || ptz_url.is_none() {
                        ptz_url = Some(xaddr);
                    }
                }
            }
        }
        if media_url.is_none() || ptz_url.is_none() || events_url.is_none() {
            if let Ok(caps) = self
                .call(
                    &self.device_url,
                    "<tds:GetCapabilities><tds:Category>All</tds:Category></tds:GetCapabilities>",
                )
                .await
            {
                if media_url.is_none() {
                    media_url = first_tag(&caps, "Media").and_then(|t| text_of(&t.inner, "XAddr"));
                }
                if ptz_url.is_none() {
                    ptz_url = first_tag(&caps, "PTZ").and_then(|t| text_of(&t.inner, "XAddr"));
                }
                if events_url.is_none() {
                    events_url = first_tag(&caps, "Events").and_then(|t| text_of(&t.inner, "XAddr"));
                }
            }
        }
        out.media_url = media_url.clone();
        out.ptz_url = ptz_url.clone();
        out.events_url = events_url.clone();
        let media_url = media_url.unwrap_or_else(|| self.device_url.clone());

        // 媒体配置
        let prof_resp = self.call(&media_url, "<trt:GetProfiles/>").await?;
        for tag in find_tags(&prof_resp, "Profiles") {
            let token = attr(&tag.attrs, "token").unwrap_or_default();
            let inner = &tag.inner;
            let name = text_of(inner, "Name").unwrap_or_default();
            let encoding = text_of(inner, "Encoding").unwrap_or_default();
            let (mut width, mut height) = (0u32, 0u32);
            if let Some(res) = first_tag(inner, "Resolution") {
                width = text_of(&res.inner, "Width").and_then(|s| s.parse().ok()).unwrap_or(0);
                height = text_of(&res.inner, "Height").and_then(|s| s.parse().ok()).unwrap_or(0);
            }
            let mut fps = None;
            let mut bitrate = None;
            if let Some(rc) = first_tag(inner, "RateControl") {
                fps = text_of(&rc.inner, "FrameRateLimit").and_then(|s| s.parse::<f64>().ok());
                bitrate = text_of(&rc.inner, "BitrateLimit").and_then(|s| s.parse::<u32>().ok());
            }
            // 视频源令牌在 VideoSourceConfiguration 里（`<trt:VideoSourceConfiguration><tt:SourceToken>`）
            let source_token = first_tag(inner, "VideoSourceConfiguration")
                .and_then(|v| text_of(&v.inner, "SourceToken"))
                .filter(|t| !t.is_empty());
            out.profiles.push(OnvifProfile {
                token,
                name,
                encoding,
                width,
                height,
                fps,
                bitrate_kbps: bitrate,
                source_token,
            });
        }
        if out.profiles.is_empty() {
            return Err(CameraError::Protocol("ONVIF 设备没有返回任何媒体配置".into()));
        }
        Ok(out)
    }

    /// 按配置或自动策略挑选媒体配置：优先 H.264，分辨率最低（子码流）。
    pub fn choose_profile<'a>(profiles: &'a [OnvifProfile], want_token: Option<&str>) -> Option<&'a OnvifProfile> {
        if let Some(t) = want_token.filter(|t| !t.trim().is_empty()) {
            if let Some(p) = profiles.iter().find(|p| p.token == t.trim()) {
                return Some(p);
            }
        }
        let mut h264: Vec<&OnvifProfile> = profiles.iter().filter(|p| p.is_h264()).collect();
        if !h264.is_empty() {
            h264.sort_by_key(|p| (p.width as u64) * (p.height as u64));
            return h264.into_iter().next();
        }
        let mut others: Vec<&OnvifProfile> = profiles.iter().collect();
        others.sort_by_key(|p| (p.width as u64) * (p.height as u64));
        others.into_iter().next()
    }

    pub async fn stream_uri(&self, media_url: &str, profile_token: &str) -> Result<String> {
        let body = format!(
            "<trt:GetStreamUri><trt:StreamSetup><tt:Stream>RTP-Unicast</tt:Stream><tt:Transport><tt:Protocol>RTSP</tt:Protocol></tt:Transport></trt:StreamSetup><trt:ProfileToken>{}</trt:ProfileToken></trt:GetStreamUri>",
            xml_escape(profile_token)
        );
        let resp = self.call(media_url, &body).await?;
        text_of(&resp, "Uri").filter(|u| !u.is_empty()).ok_or_else(|| {
            CameraError::Protocol("ONVIF GetStreamUri 没有返回地址".into())
        })
    }

    pub async fn snapshot_uri(&self, media_url: &str, profile_token: &str) -> Result<String> {
        let body = format!(
            "<trt:GetSnapshotUri><trt:ProfileToken>{}</trt:ProfileToken></trt:GetSnapshotUri>",
            xml_escape(profile_token)
        );
        let resp = self.call(media_url, &body).await?;
        text_of(&resp, "Uri").filter(|u| !u.is_empty()).ok_or_else(|| {
            CameraError::Protocol("ONVIF GetSnapshotUri 没有返回地址".into())
        })
    }

    /// 云台控制（ONVIF PTZ）。`cmd` 为 Stop / Home 时直接发送对应指令。
    pub async fn ptz(&self, ptz_url: &str, profile_token: &str, cmd: PtzCommand) -> Result<()> {
        let token = xml_escape(profile_token);
        let body = match cmd {
            PtzCommand::Stop => format!(
                "<tptz:Stop><tptz:ProfileToken>{token}</tptz:ProfileToken><tptz:PanTilt>true</tptz:PanTilt><tptz:Zoom>true</tptz:Zoom></tptz:Stop>"
            ),
            PtzCommand::Home => format!(
                "<tptz:GotoHomePosition><tptz:ProfileToken>{token}</tptz:ProfileToken></tptz:GotoHomePosition>"
            ),
            other => {
                let (x, y, z) = match other {
                    PtzCommand::Up => (0.0, 0.6, 0.0),
                    PtzCommand::Down => (0.0, -0.6, 0.0),
                    PtzCommand::Left => (-0.6, 0.0, 0.0),
                    PtzCommand::Right => (0.6, 0.0, 0.0),
                    PtzCommand::ZoomIn => (0.0, 0.0, 0.6),
                    PtzCommand::ZoomOut => (0.0, 0.0, -0.6),
                    _ => unreachable!(),
                };
                let mut vel = String::new();
                if x != 0.0 || y != 0.0 {
                    vel.push_str(&format!("<tt:PanTilt x=\"{x}\" y=\"{y}\"/>"));
                }
                if z != 0.0 {
                    vel.push_str(&format!("<tt:Zoom x=\"{z}\"/>"));
                }
                format!(
                    "<tptz:ContinuousMove><tptz:ProfileToken>{token}</tptz:ProfileToken><tptz:Velocity>{vel}</tptz:Velocity></tptz:ContinuousMove>"
                )
            }
        };
        let resp = self.call(ptz_url, &body).await?;
        if resp.contains(":Fault") || resp.contains("<Fault") {
            return Err(CameraError::Protocol("云台指令被设备拒绝".into()));
        }
        Ok(())
    }

    /// 云台预置位列表（ONVIF PTZ GetPresets）。
    pub async fn get_presets(&self, ptz_url: &str, profile_token: &str) -> Result<Vec<PtzPreset>> {
        let body = format!(
            "<tptz:GetPresets><tptz:ProfileToken>{}</tptz:ProfileToken></tptz:GetPresets>",
            xml_escape(profile_token)
        );
        let resp = self.call(ptz_url, &body).await?;
        let mut out = Vec::new();
        for tag in find_tags(&resp, "Preset").into_iter().chain(find_tags(&resp, "PTZPreset")) {
            let token = attr(&tag.attrs, "token").unwrap_or_default();
            if token.is_empty() || out.iter().any(|p: &PtzPreset| p.token == token) {
                continue;
            }
            let name = text_of(&tag.inner, "Name").unwrap_or_default();
            out.push(PtzPreset { name: if name.is_empty() { format!("预置位 {token}") } else { name }, token });
        }
        Ok(out)
    }

    /// 把当前云台位置保存为预置位，返回设备分配的预置位令牌。
    pub async fn set_preset(&self, ptz_url: &str, profile_token: &str, name: &str) -> Result<String> {
        let body = format!(
            "<tptz:SetPreset><tptz:ProfileToken>{}</tptz:ProfileToken><tptz:PresetName>{}</tptz:PresetName></tptz:SetPreset>",
            xml_escape(profile_token),
            xml_escape(name)
        );
        let resp = self.call(ptz_url, &body).await?;
        text_of(&resp, "PresetToken")
            .filter(|t| !t.is_empty())
            .ok_or_else(|| CameraError::Protocol("设备没有返回预置位令牌（可能已达预置位上限）".into()))
    }

    /// 转到指定预置位。
    pub async fn goto_preset(&self, ptz_url: &str, profile_token: &str, preset_token: &str) -> Result<()> {
        let body = format!(
            "<tptz:GotoPreset><tptz:ProfileToken>{}</tptz:ProfileToken><tptz:PresetToken>{}</tptz:PresetToken></tptz:GotoPreset>",
            xml_escape(profile_token),
            xml_escape(preset_token)
        );
        self.call(ptz_url, &body).await.map(|_| ())
    }

    /// 删除预置位。
    pub async fn remove_preset(&self, ptz_url: &str, profile_token: &str, preset_token: &str) -> Result<()> {
        let body = format!(
            "<tptz:RemovePreset><tptz:ProfileToken>{}</tptz:ProfileToken><tptz:PresetToken>{}</tptz:PresetToken></tptz:RemovePreset>",
            xml_escape(profile_token),
            xml_escape(preset_token)
        );
        self.call(ptz_url, &body).await.map(|_| ())
    }

    /// 建立事件拉取订阅（WS-BaseNotification PullPoint），返回订阅地址。
    pub async fn create_pullpoint(&self, events_url: &str, ttl_secs: u32) -> Result<String> {
        let body = format!(
            "<tev:CreatePullPointSubscription><tev:InitialTerminationTime>PT{}S</tev:InitialTerminationTime></tev:CreatePullPointSubscription>",
            ttl_secs.max(10)
        );
        let resp = self.call(events_url, &body).await?;
        text_of(&resp, "Address")
            .filter(|a| !a.is_empty())
            .ok_or_else(|| CameraError::Protocol("ONVIF 事件订阅没有返回订阅地址".into()))
    }

    /// 拉取事件消息（长轮询，设备最多挂住 `wait_secs` 秒）。
    pub async fn pull_messages(&self, sub_url: &str, wait_secs: u32) -> Result<Vec<OnvifEvent>> {
        let body = format!(
            "<tev:PullMessages><tev:Timeout>PT{}S</tev:Timeout><tev:MessageLimit>16</tev:MessageLimit></tev:PullMessages>",
            wait_secs.max(1)
        );
        let resp = self.call(sub_url, &body).await?;
        Ok(parse_notifications(&resp))
    }

    /// 取消事件订阅（尽力而为）。
    pub async fn unsubscribe(&self, sub_url: &str) {
        let _ = self.call(sub_url, "<wsnt:Unsubscribe/>").await;
    }
}

/// 一条 ONVIF 事件通知：主题 + 数据项。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OnvifEvent {
    pub topic: String,
    pub data: Vec<(String, String)>,
}

/// 从 PullMessages 响应里解析 NotificationMessage（主题与 SimpleItem 键值）。
pub fn parse_notifications(xml: &str) -> Vec<OnvifEvent> {
    let mut out = Vec::new();
    for msg in find_tags(xml, "NotificationMessage") {
        let topic = text_of(&msg.inner, "Topic").unwrap_or_default();
        let mut data = Vec::new();
        for item in find_tags(&msg.inner, "SimpleItem") {
            if let Some(name) = attr(&item.attrs, "Name") {
                let value = attr(&item.attrs, "Value").unwrap_or_default();
                data.push((name, value));
            }
        }
        // 有的设备把状态放在 `<tt:Message><tt:Data>` 的 Data 元素里，同样收集
        if data.is_empty() {
            for (tag, name) in [("IsMotion", "IsMotion"), ("State", "State")] {
                if let Some(t) = first_tag(&msg.inner, tag) {
                    let v = if t.inner.trim().is_empty() { text_of(&msg.inner, tag).unwrap_or_default() } else { t.inner.trim().to_string() };
                    data.push((name.to_string(), v));
                }
            }
        }
        if !topic.is_empty() || !data.is_empty() {
            out.push(OnvifEvent { topic, data });
        }
    }
    out
}

/// 判断一条 ONVIF 事件是否是移动侦测，并给出当前状态（true=检测到移动）。
pub fn motion_state(ev: &OnvifEvent) -> Option<bool> {
    let topic = ev.topic.to_ascii_lowercase();
    let is_motion = topic.contains("motion") || topic.contains("movement");
    if !is_motion {
        return None;
    }
    for (k, v) in &ev.data {
        let kl = k.to_ascii_lowercase();
        if kl == "ismotion" || kl == "state" || kl == "logicstate" || kl.contains("motion") {
            let vl = v.to_ascii_lowercase();
            if vl == "true" || vl == "1" {
                return Some(true);
            }
            if vl == "false" || vl == "0" {
                return Some(false);
            }
        }
    }
    // 只有主题没有状态字段：视为一次触发
    Some(true)
}

fn truncate(s: &str, n: usize) -> String {
    let t: String = s.chars().take(n).collect();
    if t.len() < s.len() { format!("{t}…") } else { t }
}

/// 当前 UTC 时间（ISO8601，秒精度）。
pub fn utc_iso8601() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as i64;
    let (y, mo, d, h, mi, s) = civil_from_unix(secs);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// Unix 秒 → UTC 年月日时分秒（Howard Hinnant 算法）。
pub fn civil_from_unix(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    ((y), m, d, (rem / 3600) as u32, ((rem % 3600) / 60) as u32, (rem % 60) as u32)
}

// ---------------------------------------------------------------------------
// HTTP 抓图（Basic / Digest）
// ---------------------------------------------------------------------------

fn split_http_userinfo(url: &str) -> (String, Option<(String, String)>) {
    if let Some(pos) = url.find("://") {
        let (scheme, rest) = url.split_at(pos + 3);
        let auth_end = rest.find('/').unwrap_or(rest.len());
        if let Some(at) = rest[..auth_end].rfind('@') {
            let userinfo = &rest[..at];
            let (u, p) = userinfo.split_once(':').unwrap_or((userinfo, ""));
            let cleaned = format!("{scheme}{}", &rest[at + 1..]);
            return (cleaned, Some((u.to_string(), p.to_string())));
        }
    }
    (url.to_string(), None)
}

fn http_path_of(url: &str) -> String {
    if let Some(pos) = url.find("://") {
        let rest = &url[pos + 3..];
        match rest.find('/') {
            Some(i) => rest[i..].to_string(),
            None => "/".to_string(),
        }
    } else {
        url.to_string()
    }
}

/// 拉取一张 JPEG/PNG 抓图。自动处理 401（Basic 或 Digest）。
pub async fn fetch_snapshot(
    http: &reqwest::Client,
    url: &str,
    user: &str,
    pass: &str,
) -> Result<Vec<u8>> {
    let (url, url_creds) = split_http_userinfo(url);
    let (user, pass) = match url_creds {
        Some((u, p)) if user.is_empty() => (u, p),
        _ => (user.to_string(), pass.to_string()),
    };
    let mut challenge: Option<HttpChallenge> = None;
    for attempt in 0..3 {
        let mut req = http.get(&url);
        if let Some(ch) = &challenge {
            match ch {
                HttpChallenge::Basic { .. } => {
                    let token = base64_encode(format!("{user}:{pass}").as_bytes());
                    req = req.header("Authorization", format!("Basic {token}"));
                }
                HttpChallenge::Digest(d) => {
                    let uri = http_path_of(&url);
                    let auth = digest_authorization(d, &user, &pass, "GET", &uri, "00000001", "dwell0cnonce");
                    req = req.header("Authorization", auth);
                }
                HttpChallenge::Other(_) => {}
            }
        }
        let resp = req
            .send()
            .await
            .map_err(|e| CameraError::Connect(format!("抓图请求失败：{e}")))?;
        let status = resp.status();
        if status.as_u16() == 401 && attempt < 2 {
            if let Some(h) = resp.headers().get("www-authenticate").and_then(|v| v.to_str().ok()) {
                challenge = Some(parse_www_authenticate(h));
                continue;
            }
        }
        if !status.is_success() {
            return Err(CameraError::Protocol(format!("抓图返回 HTTP {}", status.as_u16())));
        }
        let ctype = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| CameraError::Connect(format!("读取抓图失败：{e}")))?;
        if bytes.is_empty() {
            return Err(CameraError::Protocol("抓图内容为空".into()));
        }
        if !ctype.is_empty() && !ctype.to_ascii_lowercase().starts_with("image/") && !looks_like_image(&bytes) {
            return Err(CameraError::Protocol(format!(
                "抓图地址返回的不是图片（Content-Type: {ctype}）"
            )));
        }
        return Ok(bytes.to_vec());
    }
    Err(CameraError::Auth("抓图鉴权失败".into()))
}

fn looks_like_image(b: &[u8]) -> bool {
    b.starts_with(&[0xFF, 0xD8]) || b.starts_with(&[0x89, b'P', b'N', b'G'])
}

// ---------------------------------------------------------------------------
// WS-Discovery
// ---------------------------------------------------------------------------

/// 发送 WS-Discovery Probe 并收集应答（ONVIF NetworkVideoTransmitter）。
pub async fn ws_discover(timeout: Duration) -> Vec<DiscoveredCamera> {
    let Ok(sock) = tokio::net::UdpSocket::bind("0.0.0.0:0").await else {
        return Vec::new();
    };
    let _ = sock.set_broadcast(true);
    let _ = sock.set_multicast_ttl_v4(2);
    let msg_id = format!("uuid:{}", uuid::Uuid::new_v4());
    let probe = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
<e:Envelope xmlns:e=\"http://www.w3.org/2003/05/soap-envelope\" xmlns:w=\"http://schemas.xmlsoap.org/ws/2004/08/addressing\" xmlns:d=\"http://schemas.xmlsoap.org/ws/2005/04/discovery\" xmlns:dn=\"http://www.onvif.org/ver10/network/wsdl\">\
<e:Header><w:MessageID>{msg_id}</w:MessageID><w:To e:mustUnderstand=\"true\">urn:schemas-xmlsoap-org:ws:2005:04:discovery</w:To><w:Action e:mustUnderstand=\"true\">http://schemas.xmlsoap.org/ws/2005/04/discovery/Probe</w:Action></e:Header>\
<e:Body><d:Probe><d:Types>dn:NetworkVideoTransmitter</d:Types></d:Probe></e:Body></e:Envelope>"
    );
    let target = "239.255.255.250:3702";
    // 组播在某些网卡上可能发送失败，再补发一次单播到本网段常见网关地址也无意义；失败就返回空。
    if sock.send_to(probe.as_bytes(), target).await.is_err() {
        return Vec::new();
    }
    let deadline = tokio::time::Instant::now() + timeout;
    let mut out: Vec<DiscoveredCamera> = Vec::new();
    let mut buf = vec![0u8; 8192];
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        match tokio::time::timeout(deadline - now, sock.recv_from(&mut buf)).await {
            Ok(Ok((n, _from))) => {
                let text = String::from_utf8_lossy(&buf[..n]).to_string();
                let Some(pm) = first_tag(&text, "ProbeMatch") else { continue };
                let xaddrs = text_of(&pm.inner, "XAddrs").unwrap_or_default();
                let types = text_of(&pm.inner, "Types").unwrap_or_default();
                let scopes = text_of(&pm.inner, "Scopes").unwrap_or_default();
                for xa in xaddrs.split_whitespace() {
                    let ip = host_of_url(xa);
                    if ip.is_empty() || out.iter().any(|d| d.ip == ip) {
                        continue;
                    }
                    out.push(DiscoveredCamera {
                        ip: ip.clone(),
                        xaddr: xa.to_string(),
                        types: types.clone(),
                        scopes: scopes.clone(),
                    });
                }
            }
            Ok(Err(_)) => break,
            Err(_) => break,
        }
    }
    out
}

fn host_of_url(url: &str) -> String {
    let rest = match url.find("://") {
        Some(p) => &url[p + 3..],
        None => url,
    };
    let end = rest.find(['/', ':']).unwrap_or(rest.len());
    rest[..end].to_string()
}

/// 供测试：构造 SOAP 摘要。
#[allow(dead_code)]
pub fn wsse_digest(nonce: &[u8], created: &str, password: &str) -> String {
    base64_encode(&sha1_raw(&[nonce, created.as_bytes(), password.as_bytes()].concat()))
}

/// 供测试：无 qop 的 SIP Digest（GB28181 用）。
#[allow(dead_code)]
pub fn sip_digest(user: &str, realm: &str, password: &str, nonce: &str, method: &str, uri: &str) -> String {
    digest_response(user, password, realm, nonce, method, uri, None, "", "")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::base64_decode;

    #[test]
    fn finds_nested_and_repeated_tags() {
        let xml = "<a:Resp><trt:Profiles token=\"P1\"><tt:Name>main</tt:Name><tt:Resolution><tt:Width>1920</tt:Width><tt:Height>1080</tt:Height></tt:Resolution></trt:Profiles><trt:Profiles token=\"P2\"><tt:Name>sub</tt:Name><tt:Resolution><tt:Width>640</tt:Width><tt:Height>480</tt:Height></tt:Resolution></trt:Profiles></a:Resp>";
        let ps = find_tags(xml, "Profiles");
        assert_eq!(ps.len(), 2);
        assert_eq!(attr(&ps[0].attrs, "token").as_deref(), Some("P1"));
        assert_eq!(attr(&ps[1].attrs, "token").as_deref(), Some("P2"));
        assert_eq!(text_of(&ps[1].inner, "Width").as_deref(), Some("640"));
        assert_eq!(text_of(&ps[0].inner, "Name").as_deref(), Some("main"));
        // 顶层元素不会把同名子元素重复计入
        let res = find_tags(xml, "Resolution");
        assert_eq!(res.len(), 2);
    }

    #[test]
    fn handles_self_closing_and_entities() {
        let xml = "<tds:GetServicesResponse><tds:Service><tds:Namespace>http://www.onvif.org/ver10/media/wsdl</tds:Namespace><tds:XAddr>http://192.0.2.64/onvif/Media?a=1&amp;b=2</tds:XAddr><tds:Capabilities/></tds:Service></tds:GetServicesResponse>";
        let svcs = find_tags(xml, "Service");
        assert_eq!(svcs.len(), 1);
        assert_eq!(text_of(&svcs[0].inner, "XAddr").as_deref(), Some("http://192.0.2.64/onvif/Media?a=1&b=2"));
        let caps = find_tags(&svcs[0].inner, "Capabilities");
        assert_eq!(caps.len(), 1);
        assert!(caps[0].inner.is_empty());
    }

    #[test]
    fn picks_lowest_resolution_h264_profile() {
        let mk = |t: &str, enc: &str, w: u32, h: u32| OnvifProfile { token: t.into(), name: t.into(), encoding: enc.into(), width: w, height: h, fps: None, bitrate_kbps: None, source_token: None };
        let profiles = vec![
            mk("main", "H264", 1920, 1080),
            mk("sub", "H264", 640, 480),
            mk("h265", "H265", 320, 240),
        ];
        assert_eq!(OnvifClient::choose_profile(&profiles, None).unwrap().token, "sub");
        assert_eq!(OnvifClient::choose_profile(&profiles, Some("main")).unwrap().token, "main");
        assert_eq!(OnvifClient::choose_profile(&profiles, Some("nope")).unwrap().token, "sub");
        let only_h265 = vec![mk("h265", "H265", 320, 240)];
        assert_eq!(OnvifClient::choose_profile(&only_h265, None).unwrap().token, "h265");
    }

    #[test]
    fn builds_device_url_variants() {
        let c = OnvifClient::new("192.0.2.64", 80, "admin", "pw", None).unwrap();
        assert_eq!(c.device_url, "http://192.0.2.64:80/onvif/device_service");
        let c = OnvifClient::new("192.0.2.64", 8000, "", "", Some("onvif/device_service")).unwrap();
        assert_eq!(c.device_url, "http://192.0.2.64:8000/onvif/device_service");
        let c = OnvifClient::new("http://cam.local:8080/onvif/device_service", 80, "u", "p", None).unwrap();
        assert_eq!(c.device_url, "http://cam.local:8080/onvif/device_service");
        assert!(OnvifClient::new("  ", 80, "", "", None).is_err());
    }

    #[test]
    fn wsse_digest_matches_manual_sha1() {
        // nonce=0x0102..0x10, created 固定串：手工按 SHA1(nonce+created+password) 验证长度与稳定性
        let nonce: Vec<u8> = (1..=16u8).collect();
        let d = wsse_digest(&nonce, "2026-01-01T00:00:00Z", "secret");
        let raw = base64_decode(&d).unwrap();
        assert_eq!(raw.len(), 20);
        assert_eq!(d, wsse_digest(&nonce, "2026-01-01T00:00:00Z", "secret"));
        assert_ne!(d, wsse_digest(&nonce, "2026-01-01T00:00:00Z", "other"));
    }

    #[test]
    fn civil_time_conversion() {
        assert_eq!(civil_from_unix(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(civil_from_unix(1_767_225_599), (2025, 12, 31, 23, 59, 59));
        assert_eq!(civil_from_unix(1_767_225_600), (2026, 1, 1, 0, 0, 0));
        assert_eq!(civil_from_unix(951_782_400), (2000, 2, 29, 0, 0, 0));
    }

    #[test]
    fn http_credentials_are_split_from_url() {
        let (u, c) = split_http_userinfo("http://admin:pw@192.0.2.64/cgi-bin/snapshot.cgi?c=1");
        assert_eq!(u, "http://192.0.2.64/cgi-bin/snapshot.cgi?c=1");
        assert_eq!(c, Some(("admin".into(), "pw".into())));
        assert_eq!(http_path_of(&u), "/cgi-bin/snapshot.cgi?c=1");
        let (u, c) = split_http_userinfo("http://192.0.2.64/snap.jpg");
        assert!(c.is_none());
        assert_eq!(u, "http://192.0.2.64/snap.jpg");
    }

    #[test]
    fn host_extraction_for_discovery() {
        assert_eq!(host_of_url("http://192.0.2.64/onvif/device_service"), "192.0.2.64");
        assert_eq!(host_of_url("http://cam.local:8080/onvif/device_service"), "cam.local");
        assert_eq!(host_of_url("https://192.0.2.9/x"), "192.0.2.9");
    }

    #[test]
    fn parses_pullpoint_motion_notification() {
        let xml = r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tt="http://www.onvif.org/ver10/schema">
          <s:Body><tev:PullMessagesResponse xmlns:tev="http://www.onvif.org/ver10/events/wsdl">
            <tev:NotificationMessage><tt:Topic Dialect="http://www.onvif.org/ver10/tev/topicExpression/ConcreteSet">tns1:RuleEngine/CellMotionDetector/Motion</tt:Topic>
              <tt:Message UtcTime="2026-01-01T04:00:00Z"><tt:Data><tt:SimpleItem Name="IsMotion" Value="true"/></tt:Data></tt:Message>
            </tev:NotificationMessage>
            <tev:NotificationMessage><tt:Topic>tns1:VideoSource/MotionAlarm</tt:Topic>
              <tt:Message UtcTime="2026-01-01T04:00:01Z"><tt:Data><tt:SimpleItem Name="State" Value="false"/></tt:Data></tt:Message>
            </tev:NotificationMessage>
            <tev:NotificationMessage><tt:Topic>tns1:Device/Trigger/DigitalInput</tt:Topic>
              <tt:Message><tt:Data><tt:SimpleItem Name="LogicalState" Value="true"/></tt:Data></tt:Message>
            </tev:NotificationMessage>
          </tev:PullMessagesResponse></s:Body></s:Envelope>"#;
        let evs = parse_notifications(xml);
        assert_eq!(evs.len(), 3);
        assert!(evs[0].topic.contains("CellMotionDetector"));
        assert_eq!(motion_state(&evs[0]), Some(true));
        assert_eq!(motion_state(&evs[1]), Some(false));
        // 非移动类主题不当作移动侦测
        assert_eq!(motion_state(&evs[2]), None);
    }

    #[test]
    fn motion_topic_without_state_counts_as_trigger() {
        let ev = OnvifEvent { topic: "tns1:RuleEngine/MotionDetector".into(), data: vec![] };
        assert_eq!(motion_state(&ev), Some(true));
        let empty = OnvifEvent { topic: "tns1:RuleEngine/MotionDetector".into(), data: vec![("IsMotion".into(), "0".into())] };
        assert_eq!(motion_state(&empty), Some(false));
    }
}
