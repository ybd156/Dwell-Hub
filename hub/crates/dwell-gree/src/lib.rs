//! # dwell-gree — 格力空调局域网 UDP 7000 协议 + dwell-core 适配器
//!
//! 移植自公开开源实现（详见 `README.md` 与各模块文档注释）：
//! - `tomikaa87/gree-remote`（Go 实现与 `PythonCLI/gree.py`）：V1/V2 加解密、请求信封、scan/bind/status/cmd。
//! - `RobHofmann/HomeAssistant-GreeClimateComponent`（`aiogree` / `greeclimate`）：设备端包格式与 `docs/protocol.md` 字段语义。
//!
//! 重要事实：**pack 是 JSON 列式状态包**（`cols` + `dat`），不是二进制/半字节布局。
//!
//! 模块：
//! - [`crypto`]：V1 = AES-128-ECB + PKCS7；V2 = AES-128-GCM（固定 IV、12 字节 AAD、16 字节 tag）。
//! - [`encryption`]：`GreeEncryption{Auto,V1,V2}` 与 [`GreeCipher`]；`Auto` 先 V1 后 V2。
//! - [`pack`]：[`GreePack`] 读-改-写与强类型字段（power/mode/target_temp/fan_speed/swing/indoor_temp/outdoor_temp）。
//! - [`wire`]：`t:"pack"` 信封与 bind/status/cmd 明文构造。
//! - [`discovery`]：[`scan`] 与 [`DiscoveredGree`]。
//! - [`adapter`]：[`GreeAdapter`]、[`GreeConfig`]、[`GreeDeviceConfig`]、[`GreeEncryption`]。
//! - [`mock`]：假格力空调 UDP 服务器（[`MockGree`] / [`MockGreeDevice`]），供测试与 dwell-sim 端到端使用。
//!
//! 限制：本 crate 只做本地 UDP；2025 底起部分新固件（如 Clivia v2.12+）关闭 UDP 7000 仅走格力云 MQTT，
//! 扫描/绑定无响应时返回超时错误并提示该可能，不实现云 MQTT。Mock 通过 ≠ 真机验证。

pub mod adapter;
pub mod crypto;
pub mod discovery;
pub mod encryption;
pub mod mock;
pub mod pack;
pub mod wire;

pub use adapter::{
    GreeAdapter, GreeConfig, GreeDeviceConfig, DEFAULT_POLL_INTERVAL, DEFAULT_REQUEST_TIMEOUT,
    DEFAULT_RETRIES, PROTO,
};
pub use crypto::GreeError;
pub use discovery::{
    expand_scan_spec, local_scan_targets, normalize_mac, parse_scan_reply, scan, scan_targets,
    scan_via_windows_host_targets, DiscoveredGree,
};
pub use encryption::{CipherVersion, EncryptedPack, GreeCipher, GreeEncryption};
pub use mock::{MockCommand, MockGree, MockGreeDevice, MockState};
pub use pack::{
    GreeFanSpeed, GreeHorizontalSwing, GreeMode, GreePack, GreeVerticalSwing, STATUS_COLUMNS,
    TEMSEN_OFFSET,
};
