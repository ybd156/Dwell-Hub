//! 摘要认证（Digest）与编码工具：RTSP / ONVIF HTTP / GB28181 SIP 共用。

use base64::Engine;
use md5::{Digest, Md5};

/// 小写十六进制 MD5。
pub fn md5_hex(data: &[u8]) -> String {
    let mut h = Md5::new();
    h.update(data);
    hex(&h.finalize())
}

/// 小写十六进制 SHA-1（ONVIF WS-Security 摘要用）。
pub fn sha1_hex(data: &[u8]) -> String {
    use sha1::{Digest as _, Sha1};
    let mut h = Sha1::new();
    h.update(data);
    hex(&h.finalize())
}

/// SHA-1 原始 20 字节摘要（WSSE PasswordDigest = Base64(SHA1(nonce + created + password))）。
pub fn sha1_raw(data: &[u8]) -> [u8; 20] {
    use sha1::{Digest as _, Sha1};
    let mut h = Sha1::new();
    h.update(data);
    h.finalize().into()
}

pub fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

pub fn base64_encode(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(s.trim()).ok()
}

/// 随机十六进制串（n 字节 → 2n 个字符）。
pub fn random_hex(n: usize) -> String {
    use rand::RngCore;
    let mut buf = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut buf);
    hex(&buf)
}

/// `WWW-Authenticate` 头里的 Digest 参数（不区分大小写解析）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DigestChallenge {
    pub realm: String,
    pub nonce: String,
    pub opaque: Option<String>,
    pub qop: Option<String>,
    pub algorithm: Option<String>,
    pub stale: bool,
}

/// 解析 `WWW-Authenticate` / `Proxy-Authenticate` 头的值。
/// 支持 `Basic realm=...` 与 `Digest k=v, k="v"`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpChallenge {
    Basic { realm: String },
    Digest(DigestChallenge),
    Other(String),
}

pub fn parse_www_authenticate(header: &str) -> HttpChallenge {
    let header = header.trim();
    let lower = header.to_ascii_lowercase();
    if lower.starts_with("basic") {
        let realm = parse_params(&header[5..]).get("realm").cloned().unwrap_or_default();
        return HttpChallenge::Basic { realm };
    }
    if lower.starts_with("digest") {
        let p = parse_params(&header[6..]);
        let qop = p.get("qop").map(|s| {
            // qop="auth,auth-int" → 优先 auth
            s.split(',').map(|x| x.trim().to_string()).find(|x| x == "auth").unwrap_or_else(|| s.clone())
        });
        return HttpChallenge::Digest(DigestChallenge {
            realm: p.get("realm").cloned().unwrap_or_default(),
            nonce: p.get("nonce").cloned().unwrap_or_default(),
            opaque: p.get("opaque").cloned(),
            qop,
            algorithm: p.get("algorithm").cloned(),
            stale: p.get("stale").map(|v| v.eq_ignore_ascii_case("true")).unwrap_or(false),
        });
    }
    HttpChallenge::Other(header.to_string())
}

/// 解析 `key=value, key="value"` 形式的参数列表（SIP Authorization、WWW-Authenticate 通用）。
pub fn parse_params(input: &str) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // 跳过空白与逗号
        while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b',' || bytes[i] == b'\t') {
            i += 1;
        }
        let ks = i;
        while i < bytes.len() && bytes[i] != b'=' && bytes[i] != b',' && bytes[i] != b' ' {
            i += 1;
        }
        let key = input[ks..i].trim().to_ascii_lowercase();
        if i >= bytes.len() || bytes[i] != b'=' {
            // 没有值的片段（例如 "Digest"）
            continue;
        }
        i += 1; // '='
        let value;
        if i < bytes.len() && bytes[i] == b'"' {
            i += 1;
            let vs = i;
            while i < bytes.len() && bytes[i] != b'"' {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 1;
                }
                i += 1;
            }
            value = input[vs..i].replace("\\\"", "\"");
            if i < bytes.len() {
                i += 1;
            }
        } else {
            let vs = i;
            while i < bytes.len() && bytes[i] != b',' && bytes[i] != b' ' {
                i += 1;
            }
            value = input[vs..i].to_string();
        }
        if !key.is_empty() {
            out.insert(key, value);
        }
    }
    out
}

/// 计算 Digest 响应值。
/// `qop` 为 `Some("auth")` 时使用 RFC 2617 的 qop 形式。
#[allow(clippy::too_many_arguments)]
pub fn digest_response(
    username: &str,
    password: &str,
    realm: &str,
    nonce: &str,
    method: &str,
    uri: &str,
    qop: Option<&str>,
    nc: &str,
    cnonce: &str,
) -> String {
    let ha1 = md5_hex(format!("{username}:{realm}:{password}").as_bytes());
    let ha2 = md5_hex(format!("{method}:{uri}").as_bytes());
    match qop {
        Some(q) if !q.is_empty() => {
            md5_hex(format!("{ha1}:{nonce}:{nc}:{cnonce}:{q}:{ha2}").as_bytes())
        }
        _ => md5_hex(format!("{ha1}:{nonce}:{ha2}").as_bytes()),
    }
}

/// 构造 `Authorization: Digest ...` 头的值（不含 "Authorization: " 前缀）。
pub fn digest_authorization(
    challenge: &DigestChallenge,
    username: &str,
    password: &str,
    method: &str,
    uri: &str,
    nc: &str,
    cnonce: &str,
) -> String {
    let qop = challenge.qop.as_deref();
    let resp = digest_response(
        username, password, &challenge.realm, &challenge.nonce, method, uri, qop, nc, cnonce,
    );
    let mut s = format!(
        "Digest username=\"{}\", realm=\"{}\", nonce=\"{}\", uri=\"{}\", response=\"{}\"",
        username, challenge.realm, challenge.nonce, uri, resp
    );
    if let Some(q) = qop {
        s.push_str(&format!(", qop={q}, nc={nc}, cnonce=\"{cnonce}\""));
    }
    if let Some(op) = &challenge.opaque {
        s.push_str(&format!(", opaque=\"{op}\""));
    }
    if let Some(alg) = &challenge.algorithm {
        s.push_str(&format!(", algorithm={alg}"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_known_vector() {
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
    }

    #[test]
    fn digest_rfc2617_example() {
        // RFC 2617 §3.5 示例（qop=auth）
        let r = digest_response(
            "Mufasa",
            "Circle Of Life",
            "testrealm@host.com",
            "dcd98b7102dd2f0e8b11d0f600bfb0c093",
            "GET",
            "/dir/index.html",
            Some("auth"),
            "00000001",
            "0a4f113b",
        );
        assert_eq!(r, "6629fae49393a05397450978507c4ef1");
    }

    #[test]
    fn parses_digest_challenge_with_qop_list() {
        let c = parse_www_authenticate(
            "Digest realm=\"IP Camera\", nonce=\"abc123\", qop=\"auth,auth-int\", stale=FALSE, algorithm=MD5",
        );
        match c {
            HttpChallenge::Digest(d) => {
                assert_eq!(d.realm, "IP Camera");
                assert_eq!(d.nonce, "abc123");
                assert_eq!(d.qop.as_deref(), Some("auth"));
                assert_eq!(d.algorithm.as_deref(), Some("MD5"));
                assert!(!d.stale);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn parses_basic_challenge() {
        assert_eq!(
            parse_www_authenticate("Basic realm=\"cam\""),
            HttpChallenge::Basic { realm: "cam".into() }
        );
    }

    #[test]
    fn digest_without_qop() {
        // SIP 常见形式：无 qop
        let r = digest_response("34020000001320000001", "pw", "3402000000", "nonce1", "REGISTER", "sip:34020000002000000001@3402000000", None, "", "");
        let ha1 = md5_hex(b"34020000001320000001:3402000000:pw");
        let ha2 = md5_hex(b"REGISTER:sip:34020000002000000001@3402000000");
        assert_eq!(r, md5_hex(format!("{ha1}:nonce1:{ha2}").as_bytes()));
    }
}
