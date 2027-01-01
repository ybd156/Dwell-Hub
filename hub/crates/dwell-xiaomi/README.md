# dwell-xiaomi — 小米中枢网关本地 MIPS 协议栈 + 云端 MIoT 属性兜底 + 栖居 `Adapter` 实现

`dwell-xiaomi` 让栖居（Dwell-Hub）通过局域网内的**小米中枢网关**（mTLS + MQTT 5 + MIPS TLV 帧）
读取设备列表、读/写设备属性、接收属性推送，并把它们翻译成 `dwell-core` 的统一设备模型（`Eco::Mijia`、`proto = "mips"`）。
`specV2Access=true` 的设备走中枢本地 `proxy/get` / `proxy/rpcReq`；`specV2Access=false` 的设备（如部分空调伴侣）由 `cloud.rs` 走小米云 `/app/v2/miotspec/prop/{get,set}` 读写兜底。

> **验证范围**：本 crate 的协议实现依据公开文档、开源客户端与 MIoT spec 编写，离线测试基于 `MockHub`；OAuth、证书签发、mTLS 连接、设备列表与属性读取已在真实中枢上验证，但不同固件与型号仍有差异，未核实处在源码中以 `// UNVERIFIED:` 标注。
> `MockHub` 通过只说明本 crate 的客户端/服务端两侧自洽，不等于真机可用。所有未核实处在源码中以 `// UNVERIFIED:` 标注，
> 汇总清单见本文末尾。首次接入真实网关时请对照日志与抓包逐项核对。

---

## 1. 协议来源

| 内容 | 来源 |
| --- | --- |
| mDNS 服务名、TXT `profile` 23 字节布局、帧格式、主题与方法 | <https://github.com/elvin-li/unihome/blob/main/docs/central-protocol.md> |
| 方法语义、`proxy/rpcReq` 写属性/action、错误形态 | <https://github.com/XiaoMi/xiaomi-miloco>（`backend/miot/src/miot/mips_local.py`） |
| 参考客户端行为（订阅、重连、推送） | <https://github.com/ysh0566/go-mihome> |
| 内置 profile 的 model / siid / piid | 公开 MIoT spec（`home.miot-spec.com/spec/<model>`）的常见约定，**UNVERIFIED** |

实现中由本 crate 自己完成的部分：

- `frame.rs`：MIPS TLV 编解码（`u32 LE length | u8 type | value[length]`），纯函数、无 panic。
- `transport.rs`：真实 mTLS MQTT 5 客户端（`rumqttc` v5 + `rustls`/`ring`，不依赖系统 OpenSSL 或其它系统库）。
- `mock.rs`：一个**真实的回环 mTLS MQTT 5 broker**（自签 PKI 由 `rcgen` 生成，TLS 由 `tokio-rustls` 终结），
  在 broker 之上实现 `master/proxy/*` 方法与推送转发规则。`XiaomiAdapter` 对 Mock 与对真机走的是同一条 mTLS 路径，
  没有测试专用旁路（`XiaomiConfig` 没有 `TransportMode` 之类的开关）。

---

## 2. 架构（文字图）

```
                  ┌──────────────────────────── dwell-core ────────────────────────────┐
                  │ Adapter trait / AdapterEvent / DeviceCommand / AdapterError / …   │
                  └───────────────────────────────▲───────────────────────────────────┘
                                                  │ impl Adapter
┌───────────────────────────────────────── dwell-xiaomi ─────────────────────────────────────────┐
│                                                                                               │
│  discovery.rs        profile.rs                 adapter.rs (XiaomiAdapter / Shared)            │
│  ┌──────────────┐    ┌────────────────────┐    ┌──────────────────────────────────────────┐   │
│  │ mdns-sd 浏览 │    │ DeviceProfile      │    │ run(): 连接→订阅→getDevList→Upsert        │   │
│  │ _miot-central│    │  bindings:         │    │   →初始 proxy/get→订属性推送→事件循环     │   │
│  │ TXT profile  │───▶│  (siid,piid)       │───▶│   推送→State / devListChange→重取         │   │
│  │ → group_id   │    │  + ValueTransform  │    │   断线→退避重连→重订阅→约 3s 后全量重读   │   │
│  │ role/suite   │    │ 内置 profiles      │    │ command(): capability→siid/piid→rpcReq    │   │
│  └──────────────┘    └────────────────────┘    └───────────────┬──────────────────────────┘   │
│                                                                │ ConnectionFactory / Link     │
│  frame.rs（MIPS TLV 编解码、请求 id 生成）                      ▼                              │
│  transport.rs：MtlsFactory（rustls：校链不校主机名）→ rumqttc v5 EventLoop（QoS2，keepalive 60s）│
│     ├─ 出站：publish `master/<method>`，payload = MipsFrame{id, sender:"local", ret_topic, payload}│
│     ├─ 入站：订阅 `<cid>/#` 与 `master/appMsg/devListChange`，按帧 id 关联 oneshot（带超时）     │
│     └─ 推送：`<cid>/appMsg/notify/iot/<did>/property/<siid>.<piid>` 裸 JSON → 事件流            │
│                                                                                               │
│  mock.rs（仅测试 / dwell-sim）：MockHub = 回环 mTLS MQTT 5 broker + master/proxy/* 处理器          │
└───────────────────────────────────────────────────────────────────────────────────────────────┘
```

关键行为：

- **帧**：写序 `id, sender("local"), ret_topic, payload`；读端接受任意顺序、跳过未知类型；最大帧长 4 MiB；
  长度越界/超限、非 UTF-8、NUL 缺失、`id` 值长不为 4 均返回 `MipsError::Frame`。
- **请求/回复**：请求 id 从随机 `u32` 起每条 `+1` 回绕（`RequestIdGen`）；回复到 `<cid>/reply`，回复帧 `id = 请求 id`，
  用 `oneshot` 关联；等待上限 `request_timeout`（默认 10s，可配置更短）。
- **订阅**：连接（含每次重连）后订阅 `<cid>/#` 与 `master/appMsg/devListChange`；对 `online && pushAvailable` 且有 profile
  的设备订阅开关主题 `master/appMsg/notify/iot/<did>/property/#`。只有订阅开关后 broker 才会把推送发到
  `<cid>/appMsg/notify/iot/<did>/property/<siid>.<piid>`。
- **单设备读串行**：同一设备的 `proxy/get` 串行且间隔 ≥0.1s；不同设备并行。
- **重连**：首次重连 0s，之后 6s 起倍增封顶 60s；会话成功后重置退避。重连后重放全部订阅，延迟约 3s 全量重读 `getDevList`。
- **shutdown**：`CancellationToken` 取消后 `run` 在 1s 内返回 `Ok(())`（内部等待 DISCONNECT 与泵任务各 ≤0.3s/0.2s）。
- **未知 model**：仍 Upsert 为 `DeviceType::Sensor`、`capabilities` 为空、`properties` 保留原始 `mip.<siid>.<piid>`，并 `warn!`。
- **在线/可写校验**：`command` 对离线设备返回 `AdapterError::Offline`，未连接返回 `NotConnected`，只读/未知 capability 返回
  `Unsupported`，值域/类型非法返回 `Invalid`，等回复超时返回 `Timeout`，网关错误码映射见 `adapter::error_code`。
- **日志脱敏**：`XiaomiCredentials` 的 `Debug` 只打印 PEM 的字节数；任何日志都不输出证书/私钥内容；错误信息同样不含 PEM 内容。

---

## 3. 公开 API

```rust
// 根导出
pub use adapter::{XiaomiAdapter, XiaomiConfig, XiaomiCredentials};
pub use discovery::{discover_hubs, parse_profile, DiscoveredHub, HubProfile};
pub use error::MipsError;
pub use frame::{MipsFrame, RequestIdGen};
pub use profile::{builtin_profiles, CapabilityBinding, DeviceProfile, EnumPair, ValueTransform};
pub mod mock;
pub mod transport;
```

### 3.1 凭据与配置

```rust
#[derive(Clone)] // Debug 已手写：证书/私钥/CA 只打印字节数
pub struct XiaomiCredentials {
    pub uid: String,
    pub virtual_did: String,      // 持久化的随机 u64 十进制字符串；MQTT client id + 证书 CN 的 sha1(virtual_did)
    pub group_id: String,         // 云端 home 的 group_id（十六进制），用于匹配 mDNS 发现的 primary 中枢
    pub client_cert_pem: String,  // 小米云 get_central_cert 签发的客户端证书 PEM
    pub client_key_pem: String,   // 对应私钥 PEM
    pub ca_pem: String,           // Mijia CA PEM（信任根）
    pub hub_ip: Option<Ipv4Addr>, // None → connect() 先做 mDNS 发现
    pub hub_port: u16,            // 0 → 使用发现到的 SRV 端口（直接给 hub_ip 时回落到 8883）
}

pub struct XiaomiConfig {
    pub credentials: XiaomiCredentials,
    pub profiles: Vec<DeviceProfile>,   // XiaomiConfig::new 填入 builtin_profiles()
    pub home_id: String,                // 写入 Device.home_id；new() 默认 "default"
    pub request_timeout: Duration,      // new() 默认 10s；0 会被视为 10s
}

impl XiaomiConfig {
    pub fn new(credentials: XiaomiCredentials) -> Self;
    pub fn profile_for(&self, model: &str) -> Option<&DeviceProfile>;
}
```

### 3.2 `XiaomiAdapter`

```rust
pub struct XiaomiAdapter; // 非 Clone；需要共享时用 Arc<XiaomiAdapter>

impl XiaomiAdapter {
    /// 解析证书、必要时 mDNS 发现中枢；不立即打开网络连接（连接由 run() 建立并维持重连）。
    pub async fn connect(cfg: XiaomiConfig) -> Result<Self, AdapterError>;
    pub fn health(&self) -> AdapterHealth;                 // eco=Mijia, connected, detail, gateway_id(=group_id), last_seen_at
    pub fn hub_endpoint(&self) -> (Ipv4Addr, u16);
    pub async fn scenes(&self) -> Result<Vec<serde_json::Value>, AdapterError>; // proxy/getMijiaActionGroupList
    pub async fn exec_scene(&self, scene_id: &str) -> Result<serde_json::Value, AdapterError>; // proxy/execMijiaActionGroup
}

#[async_trait::async_trait]
impl dwell_core::Adapter for XiaomiAdapter {
    fn eco(&self) -> Eco; // Eco::Mijia
    async fn run(&self, events: mpsc::Sender<AdapterEvent>, shutdown: CancellationToken) -> Result<(), AdapterError>;
    async fn command(&self, cmd: DeviceCommand) -> Result<(), AdapterError>;
}
```

`run` 产出的事件：`DeviceUpsert`（`DeviceId = "mijia:<did>"`，`proto = "mips"`）、`State(PropertyPatch)`（`source` 为
`"mips.push"` 或 `"mips.get"`）、`Online`（仅当已知设备的在线状态发生变化）、`DeviceRemoved`（按 `filter.did` 重取时缺席的 did
被视为已离开中枢）。

### 3.3 帧、发现、profile

```rust
pub struct MipsFrame {
    pub id: u32,
    pub from: Option<String>,        // type 3 sender，写 "local"
    pub ret_topic: Option<String>,   // type 1，UTF-8 + NUL
    pub payload: Option<String>,     // type 2，JSON 文本 + NUL
}
impl MipsFrame {
    pub fn request(id: u32, ret_topic: impl Into<String>, payload: impl Into<String>) -> Self;
    pub fn encode(&self) -> Vec<u8>;
    pub fn decode(data: &[u8]) -> Result<MipsFrame, MipsError>;
}
pub struct RequestIdGen; // random() / from_seed(u32) / next_id() -> u32（回绕）

pub struct HubProfile { pub hub_did: u64, pub group_id: String, pub role: u8, pub suite_mqtt: bool }
pub struct DiscoveredHub { pub hub_did: u64, pub group_id: String, pub role: u8, pub suite_mqtt: bool,
                           pub addrs: Vec<Ipv4Addr>, pub port: u16 }
impl DiscoveredHub { pub fn is_connectable(&self) -> bool; } // role == 1 && suite_mqtt
pub fn parse_profile(txt_bytes: &[u8]) -> Result<HubProfile, MipsError>; // 传入 TXT 的 base64 文本
pub async fn discover_hubs(timeout: Duration) -> Result<Vec<DiscoveredHub>, MipsError>;

pub struct DeviceProfile {
    pub model: String,                      // 匹配键（MIoT model，如 "yeelink.light.lamp1"）
    #[serde(default)] pub urn: Option<String>,
    #[serde(default)] pub device_type: Option<DeviceType>,
    #[serde(default)] pub subtype: Option<String>,
    #[serde(default)] pub name_hint: Option<String>,
    #[serde(default)] pub bindings: Vec<CapabilityBinding>,
}
pub struct CapabilityBinding {
    pub capability: Option<String>,   // Some("power") = 可写能力；None = 只读属性
    pub property: String,             // 统一属性名："on" / "bri" / "ct" / "open" / "battery" / …
    pub siid: u32, pub piid: u32,
    pub writable: bool,
    pub transform: ValueTransform,
}
pub enum ValueTransform {
    Identity,
    Bool { invert: bool },
    Number { min: Option<f64>, max: Option<f64>, integer: bool },
    Scale { device_min: f64, device_max: f64, app_min: f64, app_max: f64, round: bool },
    Enum { map: Vec<EnumPair> },
}
impl ValueTransform {
    pub fn to_device(&self, app: &Value) -> Result<Value, String>;
    pub fn to_app(&self, device: &Value) -> Result<Value, String>;
}
pub fn builtin_profiles() -> Vec<DeviceProfile>;
```

`DeviceProfile` 是 `Serialize + Deserialize` 的，可来自 JSON/TOML 配置后塞进 `XiaomiConfig.profiles`。
`capabilities()` 只列出**可写**能力（`capability: Some(_) && writable`）；只读绑定只作为属性出现在 `properties` 中。

### 3.4 内置 profile（全部 UNVERIFIED，待真机核对）

| model | DeviceType / subtype | 绑定（能力 → 属性, siid.piid, 变换） |
| --- | --- | --- |
| `yeelink.light.lamp1`（米家台灯） | Light / `lamp` | `power`→`on` 2.1 Bool；`brightness`→`bri` 2.2 Scale 设备 1..100 ↔ 应用 0..100（四舍五入）；`color_temp`→`ct` 2.3 Scale 2700..6500 ↔ 2700..6500 |
| `yeelink.light.lamp2`（米家台灯 Pro） | Light / `lamp` | 同上，但 `ct` 为 2500..4800 K |
| `cuco.plug.v3`（米家智能插座 3） | Plug / `plug` | `power`→`on` 2.1 Bool |
| `lumi.switch.b1nacn02`（Aqara D1 单键开关） | Switch / `wall_switch` | `power`→`on` 2.1 Bool |
| `bull.magnet.yf01`（门窗传感器） | Sensor / `door` | 只读 `open`←2.1012 Bool(invert)；只读 `battery`←3.1003 Number 0..100 整数 |
| `lumi.sensor_magnet.v2`（小米门窗传感器 2） | Sensor / `door` | 只读 `open`←2.1 Bool(invert)；只读 `battery`←3.1003（同上） |

说明：亮度按 0..100% ↔ 设备 1..100 线性缩放并四舍五入，因此设备原始值 10 在应用侧显示为 9、30% 下发为设备值 31，
读回再转应用仍是 30。`open = !contact-state` 依据常见 MIoT 约定（`contact-state=true` 表示接触/关闭）。
查不到权威 spec 的型号请勿直接依赖内置项，请按自己的设备 spec 往 `XiaomiConfig.profiles` 里加 `DeviceProfile`。
`XiaomiConfig::new(creds)` 会把 `builtin_profiles()` 预填进 `profiles`；`profile_for(model)` 按列表顺序返回**第一个**匹配项，
所以要覆盖某个内置型号，需要修改 `cfg.profiles`（替换同 model 的条目，或把自己的条目放到列表前面）。

### 3.5 MockHub（回环测试 / dwell-sim）

```rust
pub struct MockDevice {
    pub did: String, pub name: String, pub model: String, pub urn: String,
    pub online: bool, pub spec_v2_access: bool, pub push_available: bool,
    pub properties: Vec<((u32, u32), serde_json::Value)>,
}
impl MockDevice {
    pub fn new(did: &str, name: &str, model: &str, urn: &str) -> Self; // online/spec_v2_access/push_available 默认 true
    pub fn with_online(self, online: bool) -> Self;
    pub fn with_spec_v2_access(self, spec_v2_access: bool) -> Self;
    pub fn with_push_available(self, push_available: bool) -> Self;
    pub fn with_property(self, siid: u32, piid: u32, value: Value) -> Self;
    pub fn with_properties(self, properties: Vec<((u32, u32), Value)>) -> Self;
}

pub struct MockHub;
impl MockHub {
    pub async fn start(devices: Vec<MockDevice>) -> Result<MockHub, AdapterError>; // 绑定 127.0.0.1:0，自签 PKI
    pub fn config(&self) -> XiaomiConfig;            // hub_ip=Some(127.0.0.1)、hub_port=实际端口、自签 CA/客户端证书
    pub fn addr(&self) -> SocketAddr;
    pub fn port(&self) -> u16;
    pub fn connected_clients(&self) -> Vec<String>;  // 当前已 CONNECT 的 client id
    pub fn push_property(&self, did: &str, siid: u32, piid: u32, value: Value);
    pub fn set_device_online(&self, did: &str, online: bool); // 改状态 + 发 devListChange
    pub fn set_device_raw_property(&self, did: &str, siid: u32, piid: u32, value: Value); // 只改状态不发推送
    pub fn device_state(&self, did: &str, siid: u32, piid: u32) -> Option<Value>;
    pub fn received_commands(&self) -> Vec<(String, u32, u32, Value)>; // (did, siid, piid, value)
    pub fn set_delay(&self, method: &str, delay: Option<Duration>);    // 延迟该方法的回复（请求超时测试）
    pub fn inject_error(&self, method: &str, code: i64, message: &str); // 让该方法返回 {"error":{code,message}}
    pub fn clear_injected_error(&self, method: &str);
    pub fn inject_rpc_code(&self, did: &str, code: i64);                // rpcReq 返回 result[].code=code，不改状态
    pub fn clear_rpc_code(&self, did: &str);
    pub fn drop_connections(&self);                                     // 强制断开所有客户端连接（重连测试）
    pub async fn shutdown(mut self);                                    // 幂等；Drop 也会尽力清理
}
```

MockHub 行为：真实的 MQTT 5 CONNECT/CONNACK、SUBSCRIBE/SUBACK（QoS 2）、UNSUBSCRIBE/UNSUBACK、PUBLISH QoS 2（PUBREC/PUBREL/PUBCOMP）、
PINGREQ/PINGRESP、DISCONNECT；mTLS 双向校验证书链（客户端证书由自签 CA 签发，服务端证书 CN/SAN 为 `localhost`，
客户端按"校链不校主机名"连接 127.0.0.1）。broker 之上实现：

- `master/proxy/getDevList`：支持 `info` 与 `filter.did`；缺 `name`/`urn`/`model` 的条目跳过。
- `master/proxy/get`：返回 `{"value":…}`，不存在返回 `{"error":{code,message}}`。
- `master/proxy/rpcReq`：`set_properties` 改状态、记录 `received_commands()`、回 `{"result":[{"did","code":0}]}` 并向订阅了推送开关的客户端推送新值；
  `action` 返回 `{"result":[{"did","code":0}]}`。
- `master/proxy/getMijiaActionGroupList` → `{"result":[]}`；`master/proxy/execMijiaActionGroup`（`id` 为空报错）。
- `master/appMsg/devListChange`：`set_device_online` 后向订阅者发送 `<cid>/appMsg/devListChange` `{"devList":[did]}`。
- 推送转发规则：只有客户端订阅了 `master/appMsg/notify/iot/<did>/property/#`（或精确到 `siid.piid`）且订阅了投递主题
  `<cid>/appMsg/notify/iot/<did>/property/<siid>.<piid>` 时，才把 `{"did","siid","piid","value"}` 发到后者。

用法示例（与 `tests/mock_e2e.rs` 相同）：

```rust
let hub = MockHub::start(vec![
    MockDevice::new("2001", "书房台灯", "yeelink.light.lamp1",
        "urn:miot-spec-v2:device:light:0000A001:yeelight-lamp1:1")
        .with_property(2, 1, json!(true))
        .with_property(2, 2, json!(80)),
]).await?;
let adapter = Arc::new(XiaomiAdapter::connect(hub.config()).await?);
let (tx, mut rx) = tokio::sync::mpsc::channel(256);
let shutdown = tokio_util::sync::CancellationToken::new();
let handle = tokio::spawn({ let a = adapter.clone(); let s = shutdown.clone();
    async move { a.run(tx, s).await } });
// 读事件：DeviceUpsert / State / Online …
adapter.command(DeviceCommand { msg_id: "m1".into(), device_id: "mijia:2001".into(),
    capability: "power".into(), value: json!(false), ts: 0 }).await?;
assert_eq!(hub.device_state("2001", 2, 1), Some(json!(false)));
hub.push_property("2001", 2, 2, json!(55)); // 外部变化 → State(bri=55)
shutdown.cancel();
handle.await??; // 1s 内退出
hub.shutdown().await;
```

---

## 4. 使用真实中枢

本 crate **不包含**云端 OAuth 与证书签发，只接受 PEM 作为输入。要连接真实中枢，需要准备 `XiaomiCredentials`：

1. **`uid`**：小米账号 uid（十进制字符串）。
2. **`virtual_did`**：客户端自己生成并持久化的随机 64 位整数（十进制字符串，建议 `u64` 全范围随机）。
3. **`group_id`**：云端 home 的 `group_id`（十六进制字符串，与 mDNS TXT 中 `bytes[9:17][::-1].hex()` 对应）。
4. **`client_key_pem` / `client_cert_pem`**：用 Ed25519 生成 CSR，`CN = mips.<uid>.<sha1(virtual_did)>.2`，
   经小米云 `get_central_cert` 用上述 OAuth 凭据签发得到客户端证书；私钥本地生成、绝不上传。
5. **`ca_pem`**：Mijia CA 根证书 PEM。
6. **`hub_ip` / `hub_port`**：可直接填中枢局域网 IP（端口通常 8883，填 0 回落 8883）；或都留空（`None`/`0`），
   让 `XiaomiAdapter::connect` 通过 mDNS `_miot-central._tcp.local.` 找到 `group_id` 匹配、`role == 1`（primary）、
   `suite_mqtt == 1` 的中枢并使用 SRV 端口。

证书续签约束：

- 云端签发的客户端证书有有效期，**剩余不足 3 天时必须用同一 `virtual_did` 重新签发**并替换 `client_cert_pem`/`client_key_pem`，
  然后重建 `XiaomiAdapter`（重新 `connect` + `run`）使新证书生效；本 crate 不自动续签，也不检查证书有效期。
- 续签时 CN 中的 `sha1(virtual_did)` 必须保持不变，否则中枢侧会把它当成新客户端。
- TLS 只校验证书链（信任 `ca_pem`）**不校验主机名**，因为客户端按局域网 IP 连接而证书 CN/SAN 通常不是该 IP。

mDNS 发现说明：`discover_hubs` 用 `mdns-sd` 库做主动浏览（带超时），解析 SRV 端口、A 记录 IPv4 与 TXT 单键 `profile`；
不依赖 avahi/系统守护进程。若局域网禁组播，请直接用 `hub_ip` 配置。

---

## 5. 限制与不支持

- **证书续签**：见上节，需调用方自行完成并重建适配器。
- **不支持**：蓝牙单点/蓝牙 Mesh 直连设备（只能经中枢代理）、红外设备、虚拟设备。云端只用于 `specV2Access=false` 设备的 MIoT 属性读写兜底，不调用其它云 API。
- **米家 App 场景**：`proxy/getMijiaActionGroupList` / `execMijiaActionGroup` 只提供列表与执行接口（`scenes()` / `exec_scene()`），
  不解析场景内容、不把场景映射为栖居自动化；且米家 App 里"仅在本地/云端"的场景是否都下发到中枢、场景 id 语义均未核实。
- **`proxy/rpcReq` action**：协议已记录但未封装为 `Adapter` 能力（当前只做 `set_properties` 写属性）。
- **设备事件推送**（`.../event/<siid>.<eiid>`）：只记录 debug 日志，不映射到统一模型。
- **只读属性**（门窗传感器 `open`/`battery`）只随初始读取与推送更新，不能作为 command 目标（返回 `Unsupported`）。
- **初始读取**只读 `online && specV2Access && 有 profile` 的设备的全部绑定属性，单设备串行、间隔 ≥0.1s；无 profile 的未知型号只等推送。
- **真机核对**：真实中枢 `proxy/getDevList` 的 MIPS 回复 payload 记录不带结尾 NUL，`frame.rs` 已按“可选 NUL”解码；`xiaomi.gateway.hub1` 网关自身会被过滤并发送 `DeviceRemoved` 清理旧条目。部分空调伴侣类设备（如 `lumi.acpartner.mcn02`）`specV2Access=false`，中枢拒绝代发本地请求，改由云端 MIoT 属性读写兜底；未配置云端令牌时才会停在“状态未知”。
- **单设备属性读**：同一设备串行，不同设备并行；没有实现分页（协议本身整表返回）。
- **固件版本与网络位置**：`read_device_info` 只读 `siid=1/piid=4`（Device Information → Firmware Revision）；在线且 `specV2Access=true` 的设备走中枢 `proxy/get`，离线或旧款（如 `lumi.acpartner.mcn02`）改走云端 `get_prop` 兜底，可读到设备固件版本号（离线设备由云端返回）。米家设备不向局域网暴露自身 IP，快照里 `ip` 为空、`gateway_ip` 为中枢地址。
- **真机验证范围**：已用真实账号 + 真中枢验证 OAuth、证书签发、mTLS 连接、`getDevList`、属性推送与初始读取；云端兜底已对真实空调伴侣验证属性读写；其余真实设备写控制命令尚未逐项实测。组播被禁、中枢固件方法名/字段差异仍可能导致其他环境失败；单元/集成测试仍基于 `MockHub`。

---

## 6. UNVERIFIED 清单（待真机核对）

1. **mDNS TXT `profile` 位布局**（`discovery.rs`）：23 字节 base64，`[1:9]` hub DID u64 BE、`[9:17]` group id（反转后 hex）、
   `[20]>>4` role（1=primary）、`([22]>>1)&1` suite_mqtt。来源 unihome 文档，未逐位对照真实固件。
2. **mDNS 发现方式**：使用 `mdns-sd` 主动浏览而非 legacy unicast 查询；真实中枢对主动浏览的应答行为未验证。
3. **TLS**：服务端证书 CN/SAN 不是局域网 IP 时需关闭主机名校验（当前 `NoHostnameVerify` 仅校链）；Mijia CA 的签发链、
   客户端证书用途（EKU）与中枢侧校验策略未验证。
4. **MQTT 5 细节**：clean start、keepalive 60s、全部 QoS 2、client id = `virtual_did`、重连退避 0s→6s 倍增封顶 60s，
   均按协议资料实现，未对真实 broker 验证。
5. **推送与 `devListChange` 的 payload 是裸 JSON 文本**（不是 MIPS TLV 帧）：`adapter.rs` 按裸 JSON 解析，并保留"若包了
   MIPS 帧则回退解帧"的兼容路径。真实中枢若改用 TLV 帧也能处理，但未经真机确认。
6. **错误码映射**（`adapter::error_code`）：`-7041` Invalid、`-7043` Offline、`-7044` Unsupported、`-7045` Timeout、
   `-7046` Auth、`-10006` 请求超时，以及 `rpcReq` `result[].code` 与 `error.code` 共用同一套数值。未核对的 code 一律落
   `AdapterError::Other` 并保留原始 code/message。
7. **重连后延迟约 3s 全量重读 `getDevList`**：参考客户端行为，未验证是否所有固件都需要。
8. **`proxy/getDevList` 请求字段**（`info` 六项、可选 `filter.did`）与返回结构 `{"devList":{did:{…}}}`、缺字段条目跳过：按文档实现。
9. **`proxy/rpcReq`**：写属性一次一个属性、`result[].code == 0` 成功；`action` 结构 `params:{did,siid,aiid,in}`；未在真机验证。
10. **`proxy/getMijiaActionGroupList` → `{"result":[…]}`、`proxy/execMijiaActionGroup` `{"id":…}`**：按文档实现，真实返回结构未核对。
11. **内置 profile 的 model / urn / siid / piid / 值域**（见 §3.4 表）：来自公开 MIoT spec 的常见约定，**未在真机核对**；
    尤其亮度 1..100 的映射、色温范围（lamp2 2500..4800）、门窗传感器 `contact-state` 的布尔极性、电量 3.1003 的 0..100 整数约定。
12. **bool 属性宽松接受 0/1**：`ValueTransform::Bool::to_app` 对设备侧 0/1 也接受（个别固件行为）。
13. **`sender` 字段值 `"local"`**、请求主题 `master/<method>`、回复主题 `<cid>/reply` 且回复帧 id = 请求 id：按文档实现。
14. **设备 `online` 变化以 `devListChange` 通知**为前提（`Online` 事件来自重取 `getDevList` 的差异）；若真机不通知在线变化，
    只能靠命令失败/重连后的全量重读更新。

---

## 7. 测试

```bash
cd hub && source ./env.sh
cargo test -p dwell-xiaomi
cargo clippy -p dwell-xiaomi --all-targets -- -D warnings
cargo fmt -p dwell-xiaomi -- --check
```

- 单元测试（`src/*.rs` 内 `#[cfg(test)]`）：`frame.rs`（逐字节 golden、乱序、未知类型、截断、长度越界/超限、非 UTF-8、NUL 缺失、
  请求 id 回绕、随机起点、fuzz 式不 panic）；`discovery.rs`（`parse_profile`/`decode_profile_bytes` 合法与各类非法输入）；
  `profile.rs`（内置 profile 绑定、各 `ValueTransform` 正反向、值域/类型错误、JSON round-trip）；`transport.rs`（PEM 校验与脱敏、
  `MtlsFactory` 参数校验）；`mock.rs`（MQTT 变长整数/报文编码、CONNECT/PUBLISH/SUBSCRIBE 解析、主题通配符匹配、游标越界不 panic）。
  `adapter.rs` 内另有错误码映射、退避序列等纯函数单测。
- 集成测试 `tests/mock_e2e.rs`（全部经真实回环 mTLS MQTT 5 + `XiaomiAdapter`）：
  1. `e2e_upsert_commands_push_offline_and_shutdown`：connect → 收到 `DeviceUpsert`（映射后的 capabilities/properties，含未知 model 的
     Sensor 降级与 `mip.<siid>.<piid>` 原始属性）→ command `power` 后 ack、Mock 状态改变并收到 `State` 推送 → 非法值/只读/未知能力返回
     `Invalid`/`Unsupported` 且不达网关 → `specV2Access=false` 不可控、`pushAvailable=false` 不订推送 → 外部 `push_property` 产生 `State`
     → `set_device_online(false)` 后 `DeviceUpsert(online=false)` + `Online(false)` + 命令返回 `Offline` → 恢复在线 → shutdown 1s 内退出。
  2. `request_timeout_and_error_code_mapping`：未 `run` 的适配器命令返回 `NotConnected`；`set_delay("proxy/rpcReq", 900ms)` +
     较短 `request_timeout` 触发 `Timeout`（延迟结束后结果仍被正确处理）；`inject_rpc_code` 覆盖 `rpcReq` `result[].code` →
     `Invalid`/`Offline`/`Unsupported`/`Timeout`/`Auth`/`Other` 的映射；`inject_error` 覆盖 `-10006`→`Timeout`、`-7046`→`Auth`、
     `proxy/getMijiaActionGroupList` `-7043`→`Offline`；`scenes()` / `exec_scene()` 正常与空 id `Invalid`。
  3. `reconnect_rereads_devices_and_resubscribes_pushes`：`drop_connections()` 后自动重连、重放订阅、约 3s 后全量重读并纠正断线期间
     未推送的状态变化，随后推送仍能到达。
  4. `connect_rejects_bad_credentials_as_auth_error`：非法 PEM 返回 `Auth` 且错误信息不泄露私钥内容；错误 client id 被 Mock 拒绝。
