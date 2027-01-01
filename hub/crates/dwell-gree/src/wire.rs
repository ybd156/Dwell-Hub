//! UDP 7000 的 JSON 信封与 pack 明文构造。
//!
//! 出处（均已对照源码）：
//! - `tomikaa87/gree-remote` `PythonCLI/gree.py`：`create_request`、`create_status_request_pack`、
//!   `create_command_pack`、`send_data`、`scan` 的收包解析。
//! - `RobHofmann/HomeAssistant-GreeClimateComponent` `aiogree/api.py`（设备端包格式：bind / bindok /
//!   status / cmd / res）与 `greeclimate/network.py`（`request_state` / `send_state`）。

use serde_json::{json, Map, Value};

use crate::crypto::GreeError;
use crate::encryption::{CipherVersion, EncryptedPack, GreeCipher};
use crate::pack::json_from_pack_bytes;

/// 格力本地 UDP 协议默认端口。
pub const DEFAULT_PORT: u16 = 7000;

/// 构造一个加密请求信封（JSON 文本字节）：
/// `{"cid":"app","i":<seq>,"t":"pack","uid":0,"tcid":"<mac>","tag":"<b64>"?,"pack":"<b64>"}`。
///
/// `tag` 仅在 V2（GCM）时出现；V1（ECB）只有 `pack` 字段（与 `gree.py` 一致）。
pub fn encode_request(
    tcid: &str,
    seq: u64,
    cipher: &GreeCipher,
    plaintext: &[u8],
) -> Result<Vec<u8>, GreeError> {
    let enc = cipher.encrypt(plaintext)?;
    let mut obj = Map::new();
    obj.insert("cid".into(), json!("app"));
    obj.insert("i".into(), json!(seq));
    obj.insert("t".into(), json!("pack"));
    obj.insert("uid".into(), json!(0));
    obj.insert("tcid".into(), json!(tcid));
    if let Some(tag) = enc.tag {
        obj.insert("tag".into(), json!(tag));
    }
    obj.insert("pack".into(), json!(enc.pack));
    Ok(Value::Object(obj).to_string().into_bytes())
}

/// 解析对端发来的 JSON 文本：截取到最后一个 `}`（源码 `rfind('}')` 行为），容忍其后的垃圾字节。
pub fn parse_json_prefix(bytes: &[u8]) -> Result<Value, GreeError> {
    let end = bytes
        .iter()
        .rposition(|&b| b == b'}')
        .ok_or_else(|| GreeError::Protocol("datagram has no JSON object terminator `}`".into()))?;
    let text = String::from_utf8_lossy(&bytes[..=end]);
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| GreeError::Protocol(format!("datagram is not valid JSON: {e}")))?;
    if !value.is_object() {
        return Err(GreeError::Protocol("datagram JSON is not an object".into()));
    }
    Ok(value)
}

/// 从 `t == "pack"` 的 JSON 信封中取出 `pack` 与可选 `tag` 字段。
pub fn envelope_pack(value: &Value) -> Result<EncryptedPack, GreeError> {
    let obj = value
        .as_object()
        .ok_or_else(|| GreeError::Protocol("envelope is not a JSON object".into()))?;
    let t = obj.get("t").and_then(Value::as_str).unwrap_or("");
    if t != "pack" {
        return Err(GreeError::Protocol(format!(
            "unexpected envelope type t={t:?} (expected \"pack\")"
        )));
    }
    let pack = obj
        .get("pack")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| GreeError::Protocol("envelope missing `pack` string".into()))?;
    let tag = obj
        .get("tag")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Ok(EncryptedPack {
        pack: pack.to_string(),
        tag,
    })
}

/// 解密 `t == "pack"` 信封并解析其中的 JSON pack 值。
pub fn decode_pack_value(value: &Value, cipher: &GreeCipher) -> Result<Value, GreeError> {
    let enc = envelope_pack(value)?;
    let plain = cipher.decrypt(&enc)?;
    json_from_pack_bytes(&plain)
}

/// 绑定请求的 pack 明文。
///
/// - V1：`{"mac":"<mac>","t":"bind","uid":0}`（`gree.py` `create_bind_request_pack`）。
/// - V2：在 V1 基础上加 `"cid":"<mac>","i":0`（HA `get_bind_pack` 对 GCM 设备的做法）。
// UNVERIFIED: V2 绑定明文里的 cid/i 字段来自 HA 实现；gree-remote 的 V2 绑定只用 mac/t/uid。
pub fn bind_plaintext(mac: &str, version: CipherVersion) -> Vec<u8> {
    let value = match version {
        CipherVersion::V1 => json!({ "mac": mac, "t": "bind", "uid": 0 }),
        CipherVersion::V2 => json!({ "cid": mac, "i": 0, "mac": mac, "t": "bind", "uid": 0 }),
    };
    value.to_string().into_bytes()
}

/// 状态查询 pack 明文：`{"cols":[...],"mac":"<mac>","t":"status"}`。
pub fn status_plaintext(mac: &str, cols: &[&str]) -> Vec<u8> {
    json!({ "cols": cols, "mac": mac, "t": "status" })
        .to_string()
        .into_bytes()
}

/// 控制命令 pack 明文：`{"opt":[...],"p":[...],"t":"cmd"}`。
pub fn command_plaintext(opt: &[String], p: &[Value]) -> Vec<u8> {
    json!({ "opt": opt, "p": p, "t": "cmd" })
        .to_string()
        .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::GENERIC_KEY_V1;
    use crate::encryption::GreeEncryption;

    #[test]
    fn v1_request_has_pack_but_no_tag() {
        let cipher = GreeCipher::generic(CipherVersion::V1);
        let bytes = encode_request("00005e005302", 7, &cipher, b"{\"t\":\"status\"}").unwrap();
        let v = parse_json_prefix(&bytes).unwrap();
        assert_eq!(v["cid"], "app");
        assert_eq!(v["i"], 7);
        assert_eq!(v["t"], "pack");
        assert_eq!(v["uid"], 0);
        assert_eq!(v["tcid"], "00005e005302");
        assert!(v.get("tag").is_none());
        assert!(v["pack"].is_string());
        let pack_value = decode_pack_value(&v, &cipher).unwrap();
        assert_eq!(pack_value["t"], "status");
    }

    #[test]
    fn v2_request_has_tag_and_roundtrips() {
        let key = *b"0123456789abcdef";
        let cipher = GreeCipher::new(CipherVersion::V2, key);
        let bytes = encode_request(
            "00005e005302",
            1,
            &cipher,
            b"{\"t\":\"bind\",\"mac\":\"00005e005302\"}",
        )
        .unwrap();
        let v = parse_json_prefix(&bytes).unwrap();
        let tag = v["tag"].as_str().unwrap();
        assert_eq!(crate::crypto::b64_decode(tag).unwrap().len(), 16);
        let pack_value = decode_pack_value(&v, &cipher).unwrap();
        assert_eq!(pack_value["t"], "bind");
    }

    #[test]
    fn parse_json_prefix_tolerates_trailing_bytes() {
        let mut bytes = br#"{"t":"res","r":200}"#.to_vec();
        bytes.extend_from_slice(&[0x00, 0xFF, 0x7F]);
        let v = parse_json_prefix(&bytes).unwrap();
        assert_eq!(v["r"], 200);
        assert!(parse_json_prefix(b"no braces here").is_err());
        assert!(parse_json_prefix(b"[1,2]").is_err());
    }

    #[test]
    fn envelope_pack_rejects_wrong_shapes() {
        assert!(envelope_pack(&json!({"t":"res","r":200})).is_err());
        assert!(envelope_pack(&json!({"t":"pack"})).is_err());
        assert!(envelope_pack(&json!({"t":"pack","pack":""})).is_err());
        assert!(envelope_pack(&json!("x")).is_err());
        let ep = envelope_pack(&json!({"t":"pack","pack":"AAAA","tag":"BBBB"})).unwrap();
        assert_eq!(ep.pack, "AAAA");
        assert_eq!(ep.tag.as_deref(), Some("BBBB"));
    }

    #[test]
    fn plaintext_shapes_match_sources() {
        let b1 = bind_plaintext("00005e005302", CipherVersion::V1);
        let v1: Value = serde_json::from_slice(&b1).unwrap();
        assert_eq!(v1, json!({"mac":"00005e005302","t":"bind","uid":0}));
        let b2 = bind_plaintext("00005e005302", CipherVersion::V2);
        let v2: Value = serde_json::from_slice(&b2).unwrap();
        assert_eq!(v2["t"], "bind");
        assert_eq!(v2["mac"], "00005e005302");
        assert_eq!(v2["cid"], "00005e005302");

        let s: Value =
            serde_json::from_slice(&status_plaintext("00005e005302", &["Pow", "Mod"])).unwrap();
        assert_eq!(
            s,
            json!({"cols":["Pow","Mod"],"mac":"00005e005302","t":"status"})
        );

        let c: Value =
            serde_json::from_slice(&command_plaintext(&["Pow".into()], &[json!(1)])).unwrap();
        assert_eq!(c, json!({"opt":["Pow"],"p":[1],"t":"cmd"}));
    }

    #[test]
    fn generic_v1_key_constant_is_used_for_v1_envelopes() {
        // 用通用 V1 密钥直接解一个 V1 信封，确认信封层没有额外加盐/变换。
        let cipher = GreeCipher::new(CipherVersion::V1, *GENERIC_KEY_V1);
        let bytes = encode_request("t", 1, &cipher, b"{\"a\":1}").unwrap();
        let v = parse_json_prefix(&bytes).unwrap();
        let pack = v["pack"].as_str().unwrap();
        let plain = crate::crypto::decrypt_v1(GENERIC_KEY_V1, pack).unwrap();
        assert_eq!(plain, b"{\"a\":1}");
        // V1 没有 tag 时，自动判定为 V1
        assert_eq!(GreeEncryption::default(), GreeEncryption::Auto);
    }
}
