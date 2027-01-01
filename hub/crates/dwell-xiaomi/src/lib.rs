//! dwell-xiaomi — 小米中枢网关本地 MIPS 协议栈与 [`dwell_core::Adapter`] 实现。
//!
//! 模块概览：
//! - [`frame`]：MIPS TLV 帧编解码（`MipsFrame` / `MipsError`）。
//! - [`discovery`]：mDNS `_miot-central._tcp.local.` 发现与 TXT `profile` 解析。
//! - [`profile`]：设备型号 → 能力/属性/值变换的绑定表（含内置 profile）。
//! - [`transport`]：真实 mTLS MQTT 5 传输（rumqttc v5 + rustls），以及可替换的内部链路 trait。
//! - [`adapter`]：`XiaomiCredentials` / `XiaomiConfig` / `XiaomiAdapter`。
//! - [`mock`]：回环 mTLS MQTT 5 Mock 中枢，供端到端测试与 dwell-sim 使用。
//!
//! 诚实声明：本 crate 的协议实现依据公开文档与 MIoT spec 编写，未在真实中枢网关上验证；
//! 所有未核实处在源码中以 `// UNVERIFIED:` 标注，清单见 README。

pub mod adapter;
pub mod cloud;
pub mod discovery;
pub mod error;
pub mod frame;
mod miio;
pub mod mock;
pub mod profile;
pub mod transport;

pub use adapter::{XiaomiAdapter, XiaomiCloudDevice, XiaomiConfig, XiaomiCredentials};
pub use cloud::{CloudToken, XiaomiCloudConfig};
pub use discovery::{discover_hubs, parse_profile, DiscoveredHub, HubProfile};
pub use error::MipsError;
pub use miio::{MiioClient, MiioError};
pub use frame::{MipsFrame, RequestIdGen};
pub use profile::{builtin_profiles, CapabilityBinding, DeviceProfile, EnumPair, ValueTransform};
