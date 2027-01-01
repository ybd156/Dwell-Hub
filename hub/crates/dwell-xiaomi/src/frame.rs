//! MIPS TLV 帧编解码。
//!
//! 帧格式（依据 unihome `central-protocol.md`）：
//! 由若干 record 拼接，每条为 `u32 length LE | u8 type | value[length]`。
//!
//! | type | 名称 | 值 |
//! |------|------|----|
//! | 0 | id | u32 LE（length 必须为 4） |
//! | 1 | ret_topic | UTF-8 + NUL（length 含结尾 NUL） |
//! | 2 | payload | JSON 文本；请求带结尾 NUL，真机回复不带 NUL（解码两种都接受） |
//! | 3 | sender | `"local"` + NUL（length 含结尾 NUL） |
//!
//! 写入顺序固定为 id, sender, ret_topic, payload；解码接受任意顺序并跳过未知类型。
//! 任何畸形输入都返回 [`MipsError::Frame`]，不 panic。

use crate::error::MipsError;

/// 单帧最大字节数（4 MiB），超过即拒绝解码。
pub const MAX_FRAME_LEN: usize = 4 * 1024 * 1024;

const TYPE_ID: u8 = 0;
const TYPE_RET_TOPIC: u8 = 1;
const TYPE_PAYLOAD: u8 = 2;
const TYPE_SENDER: u8 = 3;

/// 一条 MIPS 帧。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MipsFrame {
    /// 请求/回复关联 id。回复帧的 id 等于请求帧 id。
    pub id: u32,
    /// 发送方标识；请求固定为 `"local"`（对应 type 3 sender）。
    pub from: Option<String>,
    /// 回复主题 `<cid>/reply`（对应 type 1 ret_topic）。
    pub ret_topic: Option<String>,
    /// JSON 文本载荷（对应 type 2 payload）。
    pub payload: Option<String>,
}

impl MipsFrame {
    /// 构造一个发往 `master/<method>` 的请求帧（sender = `"local"`）。
    pub fn request(id: u32, ret_topic: impl Into<String>, payload: impl Into<String>) -> Self {
        Self {
            id,
            from: Some("local".to_string()),
            ret_topic: Some(ret_topic.into()),
            payload: Some(payload.into()),
        }
    }

    /// 按 `id, sender, ret_topic, payload` 顺序编码。
    ///
    /// 注：协议长度字段为 u32，单值超过 `u32::MAX` 在现实中不可能出现（内存所限）。
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(5 + 4 + 4 + 16 + 16 + 64);
        // id
        out.extend_from_slice(&4u32.to_le_bytes());
        out.push(TYPE_ID);
        out.extend_from_slice(&self.id.to_le_bytes());
        // sender
        if let Some(from) = &self.from {
            push_cstr_record(&mut out, TYPE_SENDER, from);
        }
        // ret_topic
        if let Some(topic) = &self.ret_topic {
            push_cstr_record(&mut out, TYPE_RET_TOPIC, topic);
        }
        // payload
        if let Some(payload) = &self.payload {
            push_cstr_record(&mut out, TYPE_PAYLOAD, payload);
        }
        out
    }

    /// 解码一条完整帧。接受任意字段顺序、跳过未知类型。
    ///
    /// 错误情形：截断、record 长度越界、整帧超过 [`MAX_FRAME_LEN`]、id 长度非 4、
    /// 字符串值缺少结尾 NUL 或非 UTF-8、缺少 id。
    pub fn decode(data: &[u8]) -> Result<MipsFrame, MipsError> {
        if data.len() > MAX_FRAME_LEN {
            return Err(MipsError::Frame(format!(
                "frame too large: {} bytes (max {MAX_FRAME_LEN})",
                data.len()
            )));
        }
        let mut frame = MipsFrame::default();
        let mut saw_id = false;
        let mut pos = 0usize;
        while pos < data.len() {
            if data.len() - pos < 5 {
                return Err(MipsError::Frame(format!(
                    "truncated record header at offset {pos}: need 5 bytes, have {}",
                    data.len() - pos
                )));
            }
            let len = u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]])
                as usize;
            let ty = data[pos + 4];
            let value_start = pos + 5;
            let value_end = value_start.checked_add(len).ok_or_else(|| {
                MipsError::Frame(format!("record length overflow at offset {pos}: {len}"))
            })?;
            if value_end > data.len() {
                return Err(MipsError::Frame(format!(
                    "record at offset {pos} (type {ty}) declares {len} bytes but only {} remain",
                    data.len() - value_start
                )));
            }
            let value = &data[value_start..value_end];
            match ty {
                TYPE_ID => {
                    if len != 4 {
                        return Err(MipsError::Frame(format!(
                            "id record must be 4 bytes, got {len}"
                        )));
                    }
                    frame.id = u32::from_le_bytes([value[0], value[1], value[2], value[3]]);
                    saw_id = true;
                }
                TYPE_RET_TOPIC => {
                    frame.ret_topic = Some(decode_cstr(ty, value)?);
                }
                TYPE_PAYLOAD => {
                    // 真机中枢的回复里 payload 长度就是 JSON 字节数，末尾没有 NUL；
                    // 我们发出的请求与模拟中枢会带结尾 NUL。两种形式都接受。
                    frame.payload = Some(decode_payload(value)?);
                }
                TYPE_SENDER => {
                    frame.from = Some(decode_cstr(ty, value)?);
                }
                _ => {
                    // 未知类型：按长度跳过，保证前向兼容。
                }
            }
            pos = value_end;
        }
        if !saw_id {
            return Err(MipsError::Frame("missing id record".to_string()));
        }
        Ok(frame)
    }
}

fn push_cstr_record(out: &mut Vec<u8>, ty: u8, value: &str) {
    let bytes = value.as_bytes();
    // 长度含结尾 NUL。实际字符串长度不可能接近 u32::MAX，这里做饱和保护而非 panic。
    let len = bytes.len().saturating_add(1).min(u32::MAX as usize) as u32;
    out.extend_from_slice(&len.to_le_bytes());
    out.push(ty);
    out.extend_from_slice(bytes);
    out.push(0);
}

fn decode_cstr(ty: u8, value: &[u8]) -> Result<String, MipsError> {
    let Some((&0, body)) = value.split_last() else {
        return Err(MipsError::Frame(format!(
            "record type {ty} is missing trailing NUL"
        )));
    };
    String::from_utf8(body.to_vec()).map_err(|e| {
        MipsError::Frame(format!(
            "record type {ty} is not valid UTF-8: {}",
            e.utf8_error()
        ))
    })
}

/// payload 记录：JSON 文本，结尾 NUL 可有可无（真机回复不带，模拟/请求带）。
fn decode_payload(value: &[u8]) -> Result<String, MipsError> {
    let body = value.strip_suffix(&[0]).unwrap_or(value);
    String::from_utf8(body.to_vec()).map_err(|e| {
        MipsError::Frame(format!(
            "record type {TYPE_PAYLOAD} is not valid UTF-8: {}",
            e.utf8_error()
        ))
    })
}

/// 请求 id 生成器：随机 u32 起步，每条 +1 回绕。
///
/// 注意：`MipsFrame::default()` 的 id 为 0，仅作为占位；真实请求必须经本生成器取号。
#[derive(Debug, Clone)]
pub struct RequestIdGen {
    next: u32,
}

impl RequestIdGen {
    /// 以随机 u32 为起点。
    pub fn random() -> Self {
        Self {
            next: rand::random::<u32>(),
        }
    }

    /// 以指定值为起点（测试/确定性场景）。
    pub fn from_seed(seed: u32) -> Self {
        Self { next: seed }
    }

    /// 取下一条请求 id；`u32::MAX` 之后回绕到 0。
    pub fn next_id(&mut self) -> u32 {
        let id = self.next;
        self.next = self.next.wrapping_add(1);
        id
    }
}

impl Default for RequestIdGen {
    fn default() -> Self {
        Self::random()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(ty: u8, value: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&(value.len() as u32).to_le_bytes());
        v.push(ty);
        v.extend_from_slice(value);
        v
    }

    #[test]
    fn encode_golden_bytes() {
        let frame = MipsFrame {
            id: 0x0102_0304,
            from: Some("local".to_string()),
            ret_topic: Some("12345/reply".to_string()),
            payload: Some("{\"a\":1}".to_string()),
        };
        let bytes = frame.encode();

        let mut expected = Vec::new();
        // id: len=4, type=0, value=04 03 02 01
        expected.extend_from_slice(&[4, 0, 0, 0, 0, 0x04, 0x03, 0x02, 0x01]);
        // sender: len=6, type=3, "local\0"
        expected.extend_from_slice(&[6, 0, 0, 0, 3]);
        expected.extend_from_slice(b"local\0");
        // ret_topic: len=12, type=1, "12345/reply\0"
        expected.extend_from_slice(&[12, 0, 0, 0, 1]);
        expected.extend_from_slice(b"12345/reply\0");
        // payload: len=8, type=2, "{\"a\":1}\0"
        expected.extend_from_slice(&[8, 0, 0, 0, 2]);
        expected.extend_from_slice(b"{\"a\":1}\0");

        assert_eq!(bytes, expected);
        assert_eq!(MipsFrame::decode(&bytes).unwrap(), frame);
    }

    #[test]
    fn encode_is_stable_for_realistic_request() {
        let frame = MipsFrame::request(42, "987654321/reply", r#"{"did":"123","siid":2,"piid":1}"#);
        let bytes = frame.encode();
        // 开头固定是 id record：len=4, type=0, id=42 LE
        assert_eq!(&bytes[..9], &[4, 0, 0, 0, 0, 42, 0, 0, 0]);
        // 紧接着是 sender record：len=6, type=3, "local\0"
        assert_eq!(
            &bytes[9..20],
            &[6, 0, 0, 0, 3, b'l', b'o', b'c', b'a', b'l', 0]
        );
        // 总长 = 各 record 之和
        let payload = r#"{"did":"123","siid":2,"piid":1}"#;
        let expected_len = 9 + 11 + (5 + "987654321/reply".len() + 1) + (5 + payload.len() + 1);
        assert_eq!(bytes.len(), expected_len);
        assert_eq!(MipsFrame::decode(&bytes).unwrap(), frame);
    }

    #[test]
    fn decode_any_order() {
        let mut bytes = Vec::new();
        bytes.extend(rec(TYPE_PAYLOAD, b"{\"value\":true}\0"));
        bytes.extend(rec(TYPE_RET_TOPIC, b"1/reply\0"));
        bytes.extend(rec(TYPE_ID, &7u32.to_le_bytes()));
        bytes.extend(rec(TYPE_SENDER, b"local\0"));
        let frame = MipsFrame::decode(&bytes).unwrap();
        assert_eq!(frame.id, 7);
        assert_eq!(frame.ret_topic.as_deref(), Some("1/reply"));
        assert_eq!(frame.payload.as_deref(), Some("{\"value\":true}"));
        assert_eq!(frame.from.as_deref(), Some("local"));
    }

    #[test]
    fn decode_skips_unknown_types() {
        let mut bytes = Vec::new();
        bytes.extend(rec(99, b"whatever\x00\xff"));
        bytes.extend(rec(TYPE_ID, &1u32.to_le_bytes()));
        bytes.extend(rec(200, b""));
        bytes.extend(rec(TYPE_PAYLOAD, b"{}\0"));
        let frame = MipsFrame::decode(&bytes).unwrap();
        assert_eq!(frame.id, 1);
        assert_eq!(frame.payload.as_deref(), Some("{}"));
        assert_eq!(frame.from, None);
        assert_eq!(frame.ret_topic, None);
    }

    #[test]
    fn decode_empty_value_string_is_allowed() {
        let mut bytes = rec(TYPE_ID, &9u32.to_le_bytes());
        bytes.extend(rec(TYPE_PAYLOAD, b"\0"));
        let frame = MipsFrame::decode(&bytes).unwrap();
        assert_eq!(frame.payload.as_deref(), Some(""));
    }

    #[test]
    fn decode_truncated_header_and_value() {
        let bytes = MipsFrame::request(5, "1/reply", "{}").encode();
        // record 边界：id(9) | sender(11) | ret_topic(5+8) | payload(5+3)
        assert_eq!(bytes.len(), 41);
        let boundaries = [9usize, 20, 33];
        for cut in 0..bytes.len() {
            let res = MipsFrame::decode(&bytes[..cut]);
            if boundaries.contains(&cut) {
                // 恰好截在 record 边界上是合法前缀帧（payload 等字段可缺省）
                assert!(res.is_ok(), "cut={cut}");
            } else {
                assert!(res.is_err(), "cut={cut}");
            }
        }
        assert!(MipsFrame::decode(&bytes).is_ok());
    }

    #[test]
    fn decode_rejects_bad_id_length() {
        let mut bytes = rec(TYPE_ID, &[1, 2, 3]);
        bytes.extend(rec(TYPE_PAYLOAD, b"{}\0"));
        let err = MipsFrame::decode(&bytes).unwrap_err();
        assert!(matches!(err, MipsError::Frame(_)));
    }

    #[test]
    fn decode_payload_accepts_missing_nul_but_strings_require_it() {
        // 真机中枢回复：payload 不带结尾 NUL。
        let mut bytes = rec(TYPE_ID, &1u32.to_le_bytes());
        bytes.extend(rec(TYPE_PAYLOAD, b"{}"));
        let frame = MipsFrame::decode(&bytes).unwrap();
        assert_eq!(frame.payload.as_deref(), Some("{}"));
        // ret_topic / sender 仍然必须是 NUL 结尾的字符串。
        let mut bytes = rec(TYPE_ID, &1u32.to_le_bytes());
        bytes.extend(rec(TYPE_RET_TOPIC, b""));
        assert!(MipsFrame::decode(&bytes).is_err());
        let mut bytes = rec(TYPE_ID, &1u32.to_le_bytes());
        bytes.extend(rec(TYPE_SENDER, b"local"));
        assert!(MipsFrame::decode(&bytes).is_err());
    }

    #[test]
    fn decode_rejects_invalid_utf8() {
        let mut bytes = rec(TYPE_ID, &1u32.to_le_bytes());
        bytes.extend(rec(TYPE_PAYLOAD, &[0xff, 0xfe, 0x00]));
        assert!(matches!(
            MipsFrame::decode(&bytes),
            Err(MipsError::Frame(_))
        ));
        let mut bytes = rec(TYPE_ID, &1u32.to_le_bytes());
        bytes.extend(rec(TYPE_SENDER, &[b'a', 0xff, 0x00]));
        assert!(MipsFrame::decode(&bytes).is_err());
    }

    #[test]
    fn decode_rejects_missing_id() {
        let bytes = rec(TYPE_PAYLOAD, b"{}\0");
        assert!(matches!(
            MipsFrame::decode(&bytes),
            Err(MipsError::Frame(_))
        ));
        assert!(MipsFrame::decode(&[]).is_err());
    }

    #[test]
    fn decode_rejects_length_overflow_and_too_large() {
        // 声明 0xFFFF_FFFF 字节但实际没有
        let bytes = [0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0];
        assert!(MipsFrame::decode(&bytes).is_err());
        // 超限
        let huge = vec![0u8; MAX_FRAME_LEN + 1];
        assert!(matches!(
            MipsFrame::decode(&huge),
            Err(MipsError::Frame(m)) if m.contains("too large")
        ));
    }

    #[test]
    fn decode_never_panics_on_arbitrary_bytes() {
        // 简单伪随机模糊：各种长度与字节组合
        let mut state = 0x1234_5678u32;
        for _ in 0..2000 {
            let mut buf = Vec::new();
            let n = (state % 40) as usize;
            for _ in 0..n {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                buf.push((state >> 24) as u8);
            }
            let _ = MipsFrame::decode(&buf);
        }
    }

    #[test]
    fn id_generator_wraps() {
        let mut gen = RequestIdGen::from_seed(u32::MAX - 1);
        assert_eq!(gen.next_id(), u32::MAX - 1);
        assert_eq!(gen.next_id(), u32::MAX);
        assert_eq!(gen.next_id(), 0);
        assert_eq!(gen.next_id(), 1);
        // 随机起点连续取号严格 +1 回绕
        let mut r = RequestIdGen::random();
        let first = r.next_id();
        assert_eq!(r.next_id(), first.wrapping_add(1));
        assert_eq!(r.next_id(), first.wrapping_add(2));
    }

    #[test]
    fn roundtrip_frame_with_only_id() {
        let frame = MipsFrame {
            id: 0,
            from: None,
            ret_topic: None,
            payload: None,
        };
        let bytes = frame.encode();
        assert_eq!(bytes, vec![4, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(MipsFrame::decode(&bytes).unwrap(), frame);
    }

    #[test]
    fn roundtrip_unicode_payload() {
        let frame = MipsFrame {
            id: 77,
            from: Some("local".into()),
            ret_topic: Some("42/reply".into()),
            payload: Some("{\"name\":\"米家台灯\",\"value\":\"开\"}".into()),
        };
        let bytes = frame.encode();
        assert_eq!(MipsFrame::decode(&bytes).unwrap(), frame);
    }
}
