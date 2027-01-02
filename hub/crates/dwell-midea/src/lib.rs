//! 栖居（Dwell-Hub）美的 M-Smart 局域网适配器。
//!
//! 移植自开源项目 `wuwentao/midea_ac_lan`（v2026.12.0，`midealan` 包）的设备局域网协议：
//!
//! - `protocol`：8370 帧（v3 握手 / 加密数据 / 心跳）、`LocalSecurity`（AES-CBC 会话密钥派生、
//!   AES-256-CBC 数据帧）、`5a5a` 数据包（AES-128-ECB + MD5 签名）、AA 消息帧、CRC8，
//!   以及空调（0xAC）、电热水器（0xE2）、燃气热水器（0xE3）的报文布局与能力映射。
//! - `adapter`：[`MideaAdapter`] 实现 [`dwell_core::Adapter`]：每台设备独立任务，连接握手 →
//!   首次全量查询 → 周期轮询（默认 5s，可配）→ 属性变化才发 `State`；断线指数退避重连。
//! - `mock`：假美的设备 TCP 服务器，使用与真实协议相同的帧格式/握手/加解密，供端到端测试。
//!
//! **未经真机验证**：协议实现逐行对照源码，但没有真实设备参与测试，详见 README 的 UNVERIFIED 清单。

pub mod adapter;
pub mod discover;
pub mod mock;
pub mod protocol;

pub use adapter::{MideaAdapter, MideaConfig, MideaDeviceConfig, MideaKind, TLS_UNSUPPORTED_MSG};
pub use discover::{
    discover, discover_targets, discover_via_windows_host_targets, expand_scan_targets, local_broadcast_targets, local_scan_targets,
    DiscoveredDevice,
};
