# dwell-gree

栖居（Dwell-Hub）智能家居的格力空调**局域网 UDP 7000** 适配器：协议编解码（`crypto` / `encryption` / `pack` / `wire`）、设备发现（`discovery`）、`dwell-core::Adapter` 实现（`adapter`），以及用**同一套**实现搭建的假设备服务器（`mock`）。

> 纯 Rust 依赖：`aes`、`aes-gcm`（RustCrypto）、`base64`、`serde_json`、`tokio`。不依赖系统库，不访问格力云。

---

## 1. 协议出处

所有常量、字段名、编码方式都来自下列公开源码的**实际文件**（研究时缓存在 `/tmp/gree-ref`，不属于本仓库）：

| 来源 | 实际文件 | 用途 |
| --- | --- | --- |
| `tomikaa87/gree-remote`（master，提交 `828c9ec7`） | `PythonCLI/gree.py` | 主要对照：`GENERIC_KEY` / `GENERIC_GCM_KEY` / `GCM_IV` / `GCM_ADD`、V1 `encrypt`/`decrypt`、V2 `encrypt_GCM`/`decrypt_GCM`、`search_devices`（scan）、`bind_device`、`get_param`（status）、`set_param`（cmd）的信封与 pack 明文格式 |
| `RobHofmann/HomeAssistant-GreeClimateComponent`（现 `hass-gree/gree-climate`，master 快照） | `docs/protocol.md`、`docs/configuration.md`、`docs/encryption-key.md`、`docs/connection-methods.md` | 加密说明（V1/V2、绑定回退、设备静默丢弃无法解密的包）、请求/批量/列数上限、温度 `TemSen` 偏移与 `TemRec`、发现与网络、仅云固件行为 |
| 同上 | `custom_components/gree_custom/aiogree/{cipher.py, helpers.py, transport.py, transport_udp.py, const.py, device_state.py, features/*.py}` | `CipherV1`/`CipherV2` 细节（tag、0xFF 填充字节、`decode(errors="replace")`）、`gree_encrypt_pack`/`gree_decrypt_pack`（扫描回包带 `tag` 时切到通用 V2 密钥）、扫描回包结构、列名与取值约定 |
| PyPI `greeclimate`（0.1.0 … 0.12.5 快照，原 `greeclimate` 库） | `greeclimate/network.py`、`greeclimate/device.py`、`greeclimate/discovery.py`、`gree.py` | 早期实现的列名、取值、扫描/绑定流程交叉核对 |

### 关于任务描述里“tomikaa87/gree-remote（Go 实现）”的勘误

实际拉取 GitHub 仓库后确认：`tomikaa87/gree-remote` 的 `master` 是 **C++/Qt + Android + PythonCLI** 的混合仓库，没有 Go 源码；唯一可直接对照的参考实现是 **`PythonCLI/gree.py`（Python）**，本 crate 的加密与信封格式以它为主要依据。HA 组件仓库也已重构为 `custom_components/gree_custom`（`aiogree` 库），其 `docs/protocol.md` 是最完整的实机行为笔记。

### 关于“二进制 nibble pack”的勘误

研究源码后确认：格力局域网 UDP 的状态 pack **不是**二进制/半字节位域布局（那是格力红外遥控编码的混淆），而是加密后的 **JSON 文本**：

```json
{"t":"dat","mac":"00005e005302","r":200,"cols":["Pow","Mod","SetTem","TemSen"],"dat":[1,1,26,66]}
```

因此 `GreePack` 是“强类型的列模型”：保留 `cols`/`dat` 的列顺序与未知列、未知顶层字段，按列名读写。

---

## 2. 协议要点（均有源码出处）

### 2.1 加密

| | V1（ECB） | V2（GCM） |
| --- | --- | --- |
| 算法 | AES-128-ECB + PKCS7（块 16 字节，总是补 1..=16 字节） | AES-128-GCM，固定 12 字节 IV `5440784449675a516c5e6313`，AAD `qualcomm-test`，16 字节 tag |
| 通用密钥（绑定前） | `a3K8Bx%2r8Y7#xDh` | `{yxAHAY_Lm6pbC/<` |
| 密钥形态 | 16 字节（设备 key 是 16 个 ASCII 字符） | 同左 |
| 信封 | `"pack":"<base64 密文>"`，无 `tag` | `"pack":"<base64 密文>","tag":"<base64 16 字节 tag>"` |
| 解密容错 | PKCS7 不合法时不报错，原样返回，由上层截到最后一个 `}` | 先验 tag；明文中的 `0xFF` 填充字节（部分固件 `bc` 字段）按 UTF-8 宽松解码为 U+FFFD，不影响 JSON 解析 |

- V1 解密实现见 `src/crypto.rs::decrypt_v1`：严格 PKCS7 去填充失败时回退为“返回原始明文块”，对应 HA master `CipherV1.decrypt` 的 fallback 与 `gree.py::decrypt` 的 `rfind(b'}')` 截断；`pack.rs::json_from_pack_bytes` 负责截到最后一个 `}` 并用 `from_utf8_lossy`。
- 篡改检测：V2 任何密文/tag/AAD 改动都会在 `decrypt_v2` 返回 `GreeError::Crypto`；V1 无认证，错误密钥通常表现为 JSON 解析失败/超时（**设备对无法解密的包静默丢弃**，见 `docs/protocol.md`）。

### 2.2 握手与自动判定（`src/encryption.rs` + `src/adapter.rs`）

1. **扫描**：明文 `{"t":"scan"}`（无换行）发往广播地址 UDP 7000。设备回一个 `t=="pack"` 信封，用**通用密钥**解密：
   - 回包带 `tag` → 用通用 V2 密钥（GCM），`encryption_hint = Some(V2)`；
   - 否则 → 用通用 V1 密钥（ECB），`encryption_hint = None`（V1 或未知）。
   解密后的 JSON 含 `mac`（部分固件只在 `mac` 给出，`cid` 为空）、`name`、`model`、`brand`、`ver` 等。
2. **绑定**（配置 `key: None` 时）：向设备发 `t:"pack"`，`tcid = <mac>`，pack 明文 `{"mac":"<mac>","t":"bind","uid":0}`，用**该版本的通用密钥**加密。设备回 `t=="pack"`（同样用通用密钥加密），解密后 `{"t":"bindok","mac":..,"key":"<16 字符>","r":200}`，`key` 即设备密钥。
3. **自动判定**（`GreeEncryption::Auto`）：按 `candidate_versions` 依次尝试 `V1` → `V2`：用通用密钥 bind（若配置了预置 key 则直接拿它发 status 验证）；设备不回应即超时，换下一个版本；成功后把 `GreeCipher { version, key }` 固定下来。对应 `docs/protocol.md`：“With the fallback (UDP), the given version comes first, then the other one”。由于设备静默丢包，错误版本/错误密钥的表现就是**超时**，因此每次尝试都要等满 `request_timeout`（默认 1s）。
4. **正常通信**：`t:"pack"` 信封，`cid:"app"`、`i:<seq>`、`uid:0`、`tcid:"<mac>"`，pack 用设备密钥加密（V1 ECB 或 V2 GCM+tag）。解密后的明文 pack：
   - 状态查询 `{"cols":[...],"mac":"<mac>","t":"status"}` → 回 `{"t":"dat","mac":..,"r":200,"cols":[...],"dat":[...]}`（设备可少回列；`r=200` 且 `cols/dat` 为空表示“无数据”）；
   - 控制 `{"opt":["Pow",...],"p":[1,...],"t":"cmd"}` → 回 `{"t":"res","opt":[...],"p":[...],"r":200,...}`；
   - 绑定后的查询/控制全部使用**设备密钥**。

`encryption.rs::decrypt_auto` 另提供“拿到一个已加密信封时”的判定：有 `tag` 走 V2，无 `tag` 走 V1（与 `gree_decrypt_pack` 的判据一致）。

### 2.3 温度

- `SetTem` 是整摄氏度；`TemRec` 为半度位（`target = SetTem + 0.5*TemRec`）。本 crate 的 `target_temp` 对外是 **16–30 的整数**（与 `docs/protocol.md` 的 `MIN_TEMP_C`/`MAX_TEMP_C` 一致），`TemRec` 保持设备原值不主动改。
- 室内温度（只读）：`GreePack::indoor_temp()` 按 HA `TempOffsetResolver` 的思路做了**自动偏移判定**（`src/pack.rs::indoor_sample`）：
  1. 原始值取 `TemSen`；但若 `TemSen < 20` 且 `EnvTem >= 40`，改信 `EnvTem`；`TemSen` 缺失时用 `EnvTem`；原始值 `0` 视为缺失。
  2. 原始值 `> 40` 判为带 +40 偏移（`℃ = raw − 40`，如 `66 → 26.0`、`67 → 26.5`），否则按直报（`℃ = raw`）。
  3. 结果四舍五入到 0.5℃（`f32`）。
  老固件（`TemSen = 温度 + 40`）与新固件直报（`TemSen = 温度`）因此都能读出合理值；原始值落在 21..=40 的歧义区间时按直报处理（见 §8 UNVERIFIED）。
- 室外温度（只读）：优先 `TemsSenOut`，否则 `OutEnvTem`；偏移判定跟随室内传感器（室内缺失时 `raw > 60` 判为带偏移）。仅暴露为 `GreePack::outdoor_temp()`，**不写入**设备 properties（见 §5）。
- `TemRec`/`TemUn`/`TemSen` 等的读写映射见 `src/pack.rs`。

---

## 3. 模块与公开 API

```
src/
  lib.rs         re-export
  crypto.rs      V1/V2 原语、PKCS7、base64、GreeError
  encryption.rs  GreeEncryption / CipherVersion / EncryptedPack / GreeCipher / decrypt_auto
  pack.rs        GreePack、GreeMode、GreeFanSpeed、GreeVerticalSwing、GreeHorizontalSwing、STATUS_COLUMNS
  wire.rs        信封编码/解析、bind/status/cmd 明文
  discovery.rs   DiscoveredGree、scan、parse_scan_reply、normalize_mac
  adapter.rs     GreeDeviceConfig、GreeConfig、GreeAdapter（impl dwell-core Adapter）
  mock.rs        MockGree、MockGreeDevice、MockState、MockCommand
tests/
  mock_e2e.rs    回环 UDP 端到端测试（V1/V2/Auto/离线/畸形包/扫描）
```

### 3.1 `crypto`

```rust
pub const GENERIC_KEY_V1: &[u8; 16] = b"a3K8Bx%2r8Y7#xDh";
pub const GENERIC_KEY_V2: &[u8; 16] = b"{yxAHAY_Lm6pbC/<";
pub const GCM_IV: [u8; 12];            // 5440784449675a516c5e6313
pub const GCM_AAD: &[u8] = b"qualcomm-test";
pub const GCM_TAG_LEN: usize = 16;
pub const KEY_LEN: usize = 16;

pub enum GreeError { Crypto(String), Invalid(String), Protocol(String), Timeout(String), Unsupported(String), Io(std::io::Error) }

pub fn b64_encode(&[u8]) -> String;
pub fn b64_decode(&str) -> Result<Vec<u8>, GreeError>;
pub fn key_from_bytes(&[u8]) -> Result<[u8; 16], GreeError>;
pub fn key_from_str(&str) -> Result<[u8; 16], GreeError>;
pub fn pkcs7_pad(&[u8]) -> Vec<u8>;
pub fn pkcs7_unpad(&[u8]) -> Result<&[u8], GreeError>;
pub fn encrypt_v1(key: &[u8; 16], plaintext: &[u8]) -> Result<String, GreeError>;
pub fn decrypt_v1(key: &[u8; 16], pack_b64: &str) -> Result<Vec<u8>, GreeError>;
pub fn encrypt_v2(key: &[u8; 16], plaintext: &[u8]) -> Result<(String, String), GreeError>; // (pack, tag)
pub fn decrypt_v2(key: &[u8; 16], pack_b64: &str, tag_b64: &str) -> Result<Vec<u8>, GreeError>;
```

### 3.2 `encryption`

```rust
pub enum GreeEncryption { Auto, V1, V2 }          // Default = Auto；FromStr 接受 auto|v1|v2|ecb|gcm|1|2
pub enum CipherVersion { V1, V2 }
pub fn candidate_versions(e: GreeEncryption) -> &'static [CipherVersion]; // Auto → [V1, V2]
pub struct EncryptedPack { pub pack: String, pub tag: Option<String> }
pub struct GreeCipher { /* version + key */ }
impl GreeCipher {
    pub fn new(version: CipherVersion, key: [u8; 16]) -> Self;
    pub fn generic(version: CipherVersion) -> Self;
    pub fn version(&self) -> CipherVersion;
    pub fn with_key(&self, key: [u8; 16]) -> Self;
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<EncryptedPack, GreeError>;
    pub fn decrypt(&self, pack: &EncryptedPack) -> Result<Vec<u8>, GreeError>;
}
pub fn decrypt_auto(key: &[u8; 16], pack: &EncryptedPack) -> Result<(CipherVersion, Vec<u8>), GreeError>;
```

### 3.3 `pack`（`GreePack`）

```rust
pub const STATUS_COLUMNS: &[&str] = &["Pow","Mod","SetTem","TemRec","TemUn","WdSpd","SwUpDn","SwingLfRig","Lig","SwhSlp","Tur","Quiet","Blo","Health","Air","StHt","SvSt","TemSen","TemsSenOut","hid"];

// 枚举均 derive Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize（serde snake_case）
pub enum GreeMode { Auto, Cool, Dry, Fan, Heat }                        // 协议值 0..=4
pub enum GreeFanSpeed { Auto, Low, LowMedium, Medium, MediumHigh, High } // 协议值 0..=5
pub enum GreeVerticalSwing { Default, FullSwing, Upmost, MiddleUp, Middle, MiddleLow, Lowest, SwingDownmost, MiddleLowRegion, MiddleRegion, MiddleUpRegion, UpmostRegion } // 0..=11
pub enum GreeHorizontalSwing { Default, FullSwing, Leftmost, MiddleLeft, Middle, MiddleRight, Rightmost } // 0..=6

impl GreeMode {
    pub fn code(self) -> i64; pub fn from_code(code: i64) -> Option<Self>;
    pub fn as_str(self) -> &'static str;              // auto|cool|dry|fan|heat
    pub fn parse(s: &str) -> Option<Self>;            // 名称（大小写不敏感）或 "0".."4"
}
impl GreeFanSpeed {
    pub fn code(self) -> i64; pub fn from_code(code: i64) -> Option<Self>;
    pub fn as_str(self) -> &'static str;              // auto|low|medium_low|medium|medium_high|high
    pub fn property_str(self) -> &'static str;        // 上报属性用 4 档：auto|low|low|mid|high|high
    pub fn parse(s: &str) -> Option<Self>;            // 4 档键、协议细档名（medium_low/low_medium/medium_high…）、"0".."5"
}
impl GreeVerticalSwing   { pub fn code(self) -> i64; pub fn from_code(code: i64) -> Option<Self>; pub fn is_swinging(self) -> bool; /* 1 或 7 */ }
impl GreeHorizontalSwing { pub fn code(self) -> i64; pub fn from_code(code: i64) -> Option<Self>; pub fn is_swinging(self) -> bool; /* 1 */ }

#[derive(Debug, Clone, PartialEq)] pub struct GreePack { /* mac, cols, dat, extra */ }
impl GreePack {
    pub fn from_cols_dat(mac: Option<&str>, cols: &[&str], dat: Vec<Value>) -> Result<Self, GreeError>;
    pub fn from_bytes(plain: &[u8]) -> Result<Self, GreeError>;     // 宽松 UTF-8、截到最后一个 '}' 后解析
    pub fn from_json_str(text: &str) -> Result<Self, GreeError>;
    pub fn from_value(value: Value) -> Result<Self, GreeError>;     // 消费 {"t":"dat","cols":[..],"dat":[..],..}
    pub fn to_value(&self) -> Value;        // 保留未知列、未知顶层字段、列顺序
    pub fn to_json_string(&self) -> String;
    pub fn to_bytes(&self) -> Vec<u8>;
    pub fn mac(&self) -> Option<&str>;
    pub fn cols(&self) -> &[String];
    pub fn dat(&self) -> &[Value];
    pub fn has_col(&self, col: &str) -> bool;
    pub fn raw(&self, col: &str) -> Option<&Value>;
    pub fn raw_i64(&self, col: &str) -> Option<i64>;
    pub fn raw_f64(&self, col: &str) -> Option<f64>;
    pub fn set_raw(&mut self, col: &str, value: Value) -> Result<(), GreeError>; // 列不存在 → Err(Unsupported)
    pub fn insert_raw(&mut self, col: &str, value: Value);          // 不存在则追加（构造/测试用；适配器不用它造列）
    pub fn set_extra(&mut self, key: &str, value: Value);           // 顶层附加字段（r、model 等）
    // 强类型字段：列不存在时 getter → None，setter → Err(Unsupported)
    pub fn power(&self) -> Option<bool>;                           pub fn set_power(&mut self, on: bool) -> Result<(), GreeError>;
    pub fn mode(&self) -> Option<GreeMode>;                        pub fn set_mode(&mut self, mode: GreeMode) -> Result<(), GreeError>;
    pub fn target_temp(&self) -> Option<f32>;                      pub fn set_target_temp(&mut self, temp: u8) -> Result<(), GreeError>;
    pub fn fan_speed(&self) -> Option<GreeFanSpeed>;               pub fn set_fan_speed(&mut self, fan: GreeFanSpeed) -> Result<(), GreeError>;
    pub fn vertical_swing(&self) -> Option<GreeVerticalSwing>;     pub fn set_vertical_swing(&mut self, s: GreeVerticalSwing) -> Result<(), GreeError>;
    pub fn horizontal_swing(&self) -> Option<GreeHorizontalSwing>; pub fn set_horizontal_swing(&mut self, s: GreeHorizontalSwing) -> Result<(), GreeError>;
    pub fn swing(&self) -> Option<bool>;                           pub fn set_swing(&mut self, on: bool) -> Result<(), GreeError>; // true→SwUpDn=1，false→0
    pub fn indoor_temp(&self) -> Option<f32>;                      // 只读，自动偏移判定，见 §2.3
    pub fn outdoor_temp(&self) -> Option<f32>;                     // 只读
    pub fn firmware(&self) -> Option<&str>;                        // hid
    pub fn changed_cols(&self, other: &GreePack) -> Vec<String>;   // 按本包列顺序，比较原始值
    pub fn values_of(&self, cols: &[String]) -> Vec<Value>;
}
```

**读-改-写保证**：`set_*` 只改目标列对应的 `dat` 元素，其余列（包括本 crate 不认识的列、只读传感器等）与未知顶层字段原样保留。`set_target_temp` 额外把 `TemRec` 半度位清 0（若设备上报该列）；`target_temp()` 读值是 `SetTem + 0.5*TemRec`。缺失列上调用强类型 setter **不会凭空造列**，而是返回 `GreeError::Unsupported`（适配器映射为 `AdapterError::Unsupported`）；只有 `insert_raw` 会追加列。

### 3.4 `wire` / `discovery`

```rust
pub fn encode_request(tcid: &str, seq: u64, cipher: &GreeCipher, plaintext: &[u8]) -> Result<Vec<u8>, GreeError>;
pub fn parse_json_prefix(bytes: &[u8]) -> Result<serde_json::Value, GreeError>;   // 截到最后一个 '}'
pub fn envelope_pack(v: &serde_json::Value) -> Result<EncryptedPack, GreeError>;  // 要求 t=="pack"
pub fn decode_pack_value(v: &serde_json::Value, cipher: &GreeCipher) -> Result<serde_json::Value, GreeError>;

pub const SCAN_REQUEST: &[u8] = br#"{"t":"scan"}"#;
pub const DEFAULT_SCAN_TARGETS: &[&str] = &["255.255.255.255:7000", "127.0.0.1:7000"];
pub struct DiscoveredGree { pub mac: String, pub ip: String, pub port: u16, pub name: String, pub encryption_hint: Option<GreeEncryption> }
pub fn normalize_mac(raw: &str) -> String;   // 去掉 : - 空格等，转小写
pub fn parse_scan_reply(data: &[u8], src: SocketAddr) -> Result<DiscoveredGree, GreeError>;
pub async fn scan(timeout: Duration, broadcast_addr: Option<&str>) -> Result<Vec<DiscoveredGree>, GreeError>;
```

- `scan`：`broadcast_addr = None` 时发往 `DEFAULT_SCAN_TARGETS`（全局广播 + 回环，便于本机 mock）；`Some("a.b.c.d")` 或 `Some("a.b.c.d:port")` 或逗号分隔多个目标（定向广播/跨网段单播/mock）。返回按 mac 去重排序的结果。
- 超时且无任何设备应答 → `GreeError::Timeout`，消息中提示：设备可能为新固件仅支持格力云 MQTT、UDP 7000 已关闭/被防火墙拦截。`timeout == 0` → `Invalid`；所有目标都发送失败 → `Io`。
- `encryption_hint`：扫描回包带 `tag` → `Some(V2)`；不带 `tag` → `None`（V1，或无法从回包区分）。

### 3.5 `adapter`

```rust
pub const PROTO: &str = "gree-udp";
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(10);
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_millis(1000);
pub const DEFAULT_RETRIES: usize = 2;

pub struct GreeDeviceConfig {
    pub mac: String,                 // 任意常见写法，connect 时规范化为 12 位小写十六进制
    pub ip: String,
    pub port: u16,                   // 0 → 7000
    pub name: Option<String>,        // None → "格力空调 <mac 后 4 位>"
    pub key: Option<Vec<u8>>,        // None = 运行时 bind 获取；Some 必须是 16 字节
    pub encryption: GreeEncryption,  // Auto | V1 | V2
    pub model: Option<String>,
}
pub struct GreeConfig { pub devices: Vec<GreeDeviceConfig>, pub home_id: String, pub poll_interval: Duration }
impl GreeDeviceConfig { pub fn new(mac, ip, port) -> Self; pub fn device_id(&self) -> DeviceId; } // "gree:<12位小写>"
impl GreeConfig {
    pub fn new(devices: Vec<GreeDeviceConfig>) -> Self;      // home_id = "", poll = 10s
    pub fn with_home_id(self, impl Into<String>) -> Self;
    pub fn with_poll_interval(self, Duration) -> Self;
}   // + Default（空设备）

pub struct GreeAdapter { .. }
impl GreeAdapter {
    pub async fn connect(cfg: GreeConfig) -> Result<Self, AdapterError>;
    pub fn with_request_policy(self, request_timeout: Duration, retries: usize) -> Self; // 默认 (1s, 2)
    pub fn device_ids(&self) -> Vec<DeviceId>;
    pub fn health(&self) -> AdapterHealth;
}
impl dwell_core::adapter::Adapter for GreeAdapter { eco() -> Eco::Gree; run(...); command(...); }
```

`connect` 只校验配置并构造适配器（**不发起网络 IO**：bind 与首次状态查询都在 `run` 的设备任务里进行，因此 `connect` 成功不代表设备可达）。`with_request_policy(request_timeout, retries)` 须在 `run` 之前调用才生效。

**`run(events, shutdown)` 行为**

- 每台设备一个独立 tokio 任务，各自持有 UDP socket；`health().connected` 在 `run` 启动后为 `true`，`shutdown` 取消后立即为 `false`。`shutdown` 后 ≤1s 返回 `Ok(())`（内部对设备任务做总计 900ms 的 join 预算，超时则 abort）。
- 设备任务：
  1. 若无预置 key：先 `bind` 取设备 key（`Auto` 时 V1 超时→V2；`bindok` 的 `t` 大小写不敏感，`r` 若存在必须为 200，`key` 必须 16 字节）。
  2. 首次 `status` 查询（`STATUS_COLUMNS` 全部 20 列）→ `DeviceUpsert`（`online: true`，`capabilities` 仅包含设备实际返回的列对应能力：`Pow→power`、`Mod→mode`、`SetTem→target_temp`、`WdSpd→fan_speed`、`SwUpDn→swing`；`properties` 为全量当前值）→ `State`（初始全量增量，`source: Some("gree-udp")`）→ `Online{online:true}`。即使设备回 `r=200` 但 `cols/dat` 为空，也会 Upsert（`capabilities`/`properties` 为空并打 warn 日志），不视为离线。
  3. 之后每 `poll_interval` 轮询一次，**仅当属性变化时**发 `State`（只含变化键的增量 `PropertyPatch`）。
  4. 运行时 bind 得到的链路在查询失败时会丢弃并**重新 bind 一次**（对应设备重启/换 key 后 key 失效）。
  5. 单轮查询失败（重试耗尽）→ 该设备标记离线并发 `Online{online:false}`（仅状态切换时发一次）；恢复后重新 `DeviceUpsert` + `Online{online:true}`，状态有差异时同时发 `State`。
- `command(cmd)`：
  - 未运行/已 shutdown → `NotConnected`；未知 `device_id` → `Unsupported`；设备当前离线 → `Offline`。
  - 校验并转换（`capability` 未知 → `Unsupported`；已知 capability 但设备 pack 缺对应列 → setter 返回 `GreeError::Unsupported` → `Unsupported`；值类型/取值非法 → `Invalid`）：
    - `power`：`true`/`false`、数字 `0`/`1`、字符串 `"on"`/`"off"`/`"true"`/`"false"`/`"1"`/`"0"`（大小写不敏感）。
    - `mode`：**字符串** `"auto"|"cool"|"dry"|"fan"|"heat"`（也接受 `"0".."4"` 字符串）；纯数字 `1` 等非字符串值 → `Invalid`。
    - `target_temp`：**整数 16..=30**，可以是 JSON 整数（`24`）、整数值的浮点（`24.0`）或整数字符串（`"24"`）；`24.5`、`15`、`31`、`"warm"`、bool、null → `Invalid`。
    - `fan_speed`：**字符串**，4 档键 `"auto"|"low"|"mid"|"high"`，协议细档 `"medium_low"|"medium"|"medium_high"` 及其别名（`low_medium`/`low-medium`/`low_mid`/`medium-high`/`high_medium`/`high-medium`/`high_mid`/`mid_high`/`lowest`/`highest`/`med`），以及 `"0".."5"` 字符串；非字符串 → `Invalid`。
    - `swing`：同 `power` 的布尔解析规则；`true → SwUpDn=1`（全范围扫风），`false → SwUpDn=0`。
    - 其他 capability（如 `indoor`、`power_w`）→ `Unsupported`。
  - 基于最近一次设备状态 pack 做读-改-写，只发送**变化的列**：`{"t":"cmd","opt":[...],"p":[...]}`。目标值已满足 → 直接 `Ok(())`，不发包。
  - 发送后等待设备回包：明文 `t=="res"` **且 `r==200`** 才算确认，否则 `Protocol`（`r` 缺失同样视为未确认）；超时/重试耗尽 → `Timeout`。确认后立即用本地计算的新值更新缓存，并用 `try_send`（不阻塞）发一条只含变化键的增量 `State`，**下一次轮询以设备实际回读值校正**（例如 Auto 模式下设备可能不接受设定温度而回报自己的目标温度）。`try_send` 失败（通道满/关闭）只记 debug 日志，不影响命令返回。
  - **语义说明**：格力 UDP 命令是“请求-应答”式（`t:"res"`, `r:200`），本实现把 `r==200` 视为“设备已确认收到并应用”；若个别固件对某列盲发或不回报该列，状态仍会在下一次轮询被校正。`Ok(())` 的含义是“已发送且设备确认/或幂等无需发送”，不是“已通过独立回读验证”。
- 日志（`tracing`）只打印 mac、操作类型、耗时与错误，**不打印设备 key 或密文**。
- 错误映射：`GreeError::Crypto → AdapterError::Auth`、`Invalid → Invalid`、`Protocol → Protocol`、`Timeout → Timeout`、`Unsupported → Unsupported`、`Io → Io`。对外 `command` 可能返回：`NotConnected` / `Offline` / `Unsupported` / `Invalid` / `Timeout` / `Protocol` / `Auth` / `Io`。

**轮询间隔**：默认 10s；真机建议 **15–30s**（`with_poll_interval` 或 `GreeConfig.poll_interval` 配置）。`docs/protocol.md` 记录单机 600 次连续单列请求无丢包，但降低频率可减少 WiFi 模块负载，且部分固件对列数/包长敏感（见 §8）。

### 3.6 `mock`

```rust
pub struct MockState {
    pub power: bool,                 // 默认 false
    pub mode: GreeMode,              // 默认 Cool
    pub target_temp: u8,             // 默认 26（16..=30）
    pub fan_speed: GreeFanSpeed,     // 默认 Auto
    pub swing: bool,                 // 默认 false（SwUpDn 1/0）
    pub horizontal_swing: bool,      // 默认 false（SwingLfRig 1/0）
    pub indoor_temp: f32,            // 默认 26.5（TemSen = indoor + 40）
    pub outdoor_temp: Option<f32>,   // 默认 Some(31.0)（TemsSenOut = outdoor + 40）
    pub light: bool,                 // 默认 true（Lig）
    pub sleep: bool,                 // 默认 false（SwhSlp）
    pub turbo: bool,                 // 默认 false（Tur）
    pub quiet: bool,                 // 默认 false（Quiet）
}   // impl Default；pub fn to_pack(&self, mac: &str, firmware: &str) -> Result<GreePack, GreeError>

pub struct MockGreeDevice {
    pub mac: String, pub name: String, pub model: String,
    pub encryption: GreeEncryption,  // Auto 按 V1 处理
    pub key: Option<Vec<u8>>,        // None → 默认 "<mac>M0CK"（16 个 ASCII 字符）
    pub initial: MockState,
}
impl MockGreeDevice {
    pub fn new(mac: impl Into<String>, encryption: GreeEncryption) -> Self; // name "", model "Mock-Gree-V1", key None, initial default
    pub fn with_name(self, ..) -> Self; pub fn with_model(self, ..) -> Self;
    pub fn with_key(self, ..) -> Self;  pub fn with_initial(self, MockState) -> Self;
}

pub struct MockCommand { pub mac: String, pub opt: Vec<String>, pub p: Vec<serde_json::Value> }

pub struct MockGree { .. }
impl MockGree {
    pub async fn start(devices: Vec<MockGreeDevice>) -> Result<MockGree, GreeError>; // 单 socket 绑定 127.0.0.1:0
    pub fn addr(&self) -> SocketAddr;
    pub fn port(&self) -> u16;
    pub fn config(&self) -> GreeConfig;          // 每台设备：ip 127.0.0.1、实际端口、name Some、model Some、key None（由适配器运行时 bind）、encryption 实际 V1/V2；home_id "mock-home"；poll 10s
    pub fn device_key(&self, mac: &str) -> Option<Vec<u8>>;
    pub fn state(&self, mac: &str) -> Option<GreePack>;
    pub fn set_property(&self, mac: &str, key: &str, value: serde_json::Value) -> Result<(), GreeError>; // 静默修改，不推送
    pub fn push_state(&self, mac: &str) -> Result<usize, GreeError>;  // 尽力而为地向最近一次请求方发一个 status 回包（模拟设备回包；未收到过请求或发送失败不报错）
    pub fn received_commands(&self) -> Vec<MockCommand>;
    pub fn clear_commands(&self);
    pub fn set_silent(&self, silent: bool);      // true 时完全不应答（模拟离线/新固件关 UDP）
    pub async fn shutdown(self);
}
```

- 所有设备共用一个 UDP socket（真实空调也是“一个设备一个 IP:7000”），用信封 `tcid` 或明文 `mac` 路由。
- `start` 校验：设备非空、MAC 合法、无重复、key 为 16 字节 ASCII、初始 `target_temp ∈ 16..=30`。
- 应答：
  - 明文 `{"t":"scan"}` → 每台设备一个加密回包（通用密钥；V2 带 tag），内含 `mac/name/model/brand/ver/cid`。
  - `t:"pack"`：先用**通用密钥**尝试解密——解出 `t:"bind"` 则回 `bindok`（含 `mac`、`key`、`r:200`，用通用密钥加密）；否则用设备密钥解密，`t:"status"` 按请求列回 `{"t":"dat","r":200,"cols":[...],"dat":[...]}`，`t:"cmd"` 做取值清洗（bool→0/1、枚举名→数值、`SetTem` 16..=30 等）写入状态、记录原始 `opt/p`、回 `{"t":"res","r":200,"opt":[...],"p":[...]}`；非法值回 `r:400`。
  - 畸形 JSON、无法解密、未知设备、未知 `t`：静默忽略（与真机行为一致）。
- `set_property(mac, key, value)` 的 `key` 可用友好名或协议列名：`power/on/Pow`、`mode/Mod`（字符串或 0..=4）、`target/target_temp/SetTem`（整数或 `.5`，换算 `TemRec`）、`fan/fan_speed/WdSpd`（字符串或 0..=5）、`swing/SwUpDn`（bool 或 0..=11）、`horizontal_swing/SwingLfRig`、`indoor/indoor_temp/TemSen`（℃ 值，自动 +40）、`outdoor/outdoor_temp/TemsSenOut`、`light/Lig`、`sleep/SwhSlp`、`turbo/Tur`、`quiet/Quiet`、`temrec/TemRec`。
- `state(mac)` 返回**设备当前真实 pack**（不是适配器认为的状态），用于断言。
- `push_state` 仅用于模拟“设备主动回包”；本适配器的状态仍靠轮询与命令应答驱动（`push_state` 产生的回包可能被下一次轮询/命令读走，不会让适配器凭空产生事件）。

---

## 4. 快速开始

```rust
use dwell_gree::{GreeAdapter, GreeConfig, GreeDeviceConfig, GreeEncryption};
use std::time::Duration;

let mut dev = GreeDeviceConfig::new("00:00:5e:00:53:02", "192.0.2.50", 7000);
dev.encryption = GreeEncryption::Auto; // key: None → 运行时 bind
let cfg = GreeConfig::new(vec![dev]).with_home_id("home-1").with_poll_interval(Duration::from_secs(20));
let adapter = GreeAdapter::connect(cfg).await?;
// 交给 dwell-core 运行时：adapter.run(events_tx, shutdown).await
```

发现：

```rust
let found = dwell_gree::scan(Duration::from_secs(3), None).await?;            // 广播 + 回环
let found = dwell_gree::scan(Duration::from_secs(3), Some("192.0.2.255")).await?; // 定向广播/单播
```

Mock 端到端（供 `dwell-sim` 使用）：

```rust
let mock = dwell_gree::MockGree::start(vec![
    dwell_gree::MockGreeDevice::new("00:00:5E:00:53:02", dwell_gree::GreeEncryption::V1).with_name("客厅空调"),
    dwell_gree::MockGreeDevice::new("00:00:5E:00:53:04", dwell_gree::GreeEncryption::V2).with_name("主卧空调"),
]).await?;
let cfg = mock.config().with_poll_interval(Duration::from_millis(200));
// ... GreeAdapter::connect(cfg) / run ...
mock.set_property("00005e005302", "target", serde_json::json!(25))?; // 外部变化 → 下一次轮询产生 State
mock.shutdown().await;
```

---

## 5. 支持字段表

设备属性（`Device.properties` / `PropertyPatch`）与 capability：

| capability | property | 类型 | 来源列 | 读 | 写（command） | 映射 |
| --- | --- | --- | --- | --- | --- | --- |
| `power` | `on` | bool | `Pow` | ✔ | ✔ | 0/1 |
| `mode` | `mode` | string | `Mod` | ✔ | ✔ | 0..=4 ↔ `auto/cool/dry/fan/heat` |
| `target_temp` | `target` | number | `SetTem` (+`TemRec`) | ✔ | ✔ | 整数 16–30 ℃；读值含半度位（`26.5` 需设备置 `TemRec`） |
| `fan_speed` | `fan` | string | `WdSpd` | ✔ | ✔ | 0..=5 ↔ 协议名 `auto/low/medium_low/medium/medium_high/high`；**property 归一化为** `auto/low/mid/high`（`LowMedium→low`，`MediumHigh→high`，避免与前端 4 档冲突）；command 接受 4 档名与全部 6 档别名/数值 |
| `swing` | `swing` | bool | `SwUpDn` | ✔ | ✔ | 协议 1（`FullSwing`）或 7（`SwingDownmost`）→ true，其余 → false；写 true → 1，false → 0 |
| —（只读属性） | `indoor` | number | `TemSen`（必要时 `EnvTem`） | ✔ | ✘ | 自动偏移判定（见 §2.3），0.5℃ 分辨率；整数值输出为 JSON 整数，半度输出为 `.5` |

- `power_w`：**Gree UDP pack 没有功率计量列**，因此不产出 `power_w` 属性（不编造）。`docs/protocol.md` 提到的 `ElcAll` 能耗列属于部分机型的额外云/本地列，本 crate 未纳入。
- 其他已核实的 pack 列（保留在 `GreePack` 中可读写，但**不映射**为设备 properties/capabilities）：`TemRec`（半度位）、`TemUn`（温标位）、`SwingLfRig`（水平扫风 0..=6，`GreePack::horizontal_swing()` 可读）、`Lig`（灯光）、`SwhSlp`（睡眠）、`Tur`（强劲）、`Quiet`（静音）、`Blo`（微风）、`Health`（健康）、`Air`（换气）、`StHt`（辅热）、`SvSt`（节能）、`TemsSenOut`（室外温度，−40，`GreePack::outdoor_temp()` 只读）、`hid`（固件标识）。
- `DeviceUpsert` 字段：`id = "gree:<12位小写mac>"`，`eco = Eco::Gree`，`proto = "gree-udp"`，`device_type = DeviceType::Ac`，`home_id` 来自配置，`name` 来自配置或默认名（`格力空调 <mac 后 4 位>`），`model` 来自配置，未配置时取 pack 顶层 `model` 字段（若设备回了的话），`firmware` 来自 `hid` 列，`online = true`，`capabilities` 按本次设备实际返回的列给出（无任何已知控制列时为空，不视为离线），`properties` 为全量属性。
- **属性沿用**：某次轮询设备少回了某列时，对应属性保留上一次的值（不删除、不发 State）；capability 列表则按本次返回的列重算（可能因此变化并触发一次 `DeviceUpsert`）。这是“只改不删”的保守策略，见 §8。
- `State`：`PropertyPatch.source = Some("gree-udp")`；轮询仅发变化键；命令确认后发单键增量。

---

## 6. 错误与超时

| 场景 | `GreeError` / `AdapterError` |
| --- | --- |
| V2 tag 校验失败、base64 非法、密文长度非法 | `Crypto` → `Auth`（轮询中被视为一次失败尝试，最终离线；不回传为命令错误除非正在 command） |
| 配置非法（MAC、key 长度、poll=0、重复设备、端口等） | `Invalid`（`connect` 直接返回） |
| 命令值非法 / 类型不符 | `Invalid` |
| 未知设备、未知 capability、设备缺少该列 | `Unsupported` |
| 回包 `r != 200` 或 `t` 不符 | `Protocol` |
| 重试耗尽仍无有效回包 | `Timeout`（`scan` 也返回 `Timeout`，消息提示可能为新固件仅云控） |
| 离线设备 command | `Offline` |
| `run` 未启动或已 shutdown 后 command | `NotConnected` |
| socket 绑定/发送失败 | `Io` |

超时策略：每次请求默认 `request_timeout = 1s`、`retries = 2`（即最多 3 次尝试，总耗时上限约 3s），可用 `GreeAdapter::with_request_policy` 调整；轮询中遇到的畸形/无关/无法解密的报文被忽略并继续等到本次请求的截止时间；`ConnectionRefused` 不会提前终止等待。所有等待（请求、轮询 sleep、shutdown join、`scan`）都有超时或取消。

---

## 7. 测试与质量门槛

```bash
cd hub && source ./env.sh
cargo test -p dwell-gree
cargo clippy -p dwell-gree --all-targets -- -D warnings
cargo fmt -p dwell-gree --check
```

- 单元测试 49 个（`src/` 内）：V1/V2 往返、已知向量（`tests/test_cipher.py`、`tests/fakes/device.py` 的 V2 `0xFF` 明文）、V2 篡改（密文/tag/AAD）检测、PKCS7、`decrypt_auto`、`GreePack` 读-改-写保留其他列/未知字段、列顺序、`TemSen` 偏移、`changed_cols`、wire 信封、scan 回包解析、配置校验等。
- 集成测试 10 个（`tests/mock_e2e.rs`，真实 UDP 回环）：
  - `v1_full_lifecycle`：V1 bind → Upsert → 初始 State → `power`/`target_temp`/`mode`/`fan_speed`/`swing` 命令 → State → 外部 `set_property` 经轮询产生 State → 非法/不支持/幂等命令 → shutdown ≤1s → 之后 `NotConnected`。
  - `v2_full_lifecycle_with_auto_encryption`：`Auto` 先试 V1 超时再走 V2 GCM（bind、status、cmd、外部修改、`push_state`）。
  - `auto_encryption_handles_mixed_v1_and_v2_devices`：同一 mock 上 V1 与 V2 两台设备并存。
  - `scan_discovers_mock_devices_and_rejects_noise`：扫描、加密噪声干扰、静默超时提示云控、关闭后超时。
  - `timeout_offline_recovery_and_error_mapping`：无响应 → 命令 `Timeout`（约 180ms，3 次 × 60ms）→ `Online(false)` → `Offline` → 恢复 `Online(true)` 并重新 Upsert → 命令恢复。
  - `wrong_preshared_key_marks_device_offline_without_upsert`：错误预置 key 不 panic、不产生状态、设备离线。
  - `preshared_key_skips_bind_and_auto_detects_v2`：预置 key 直接验证并自动判定 V2。
  - `malformed_and_hostile_replies_do_not_panic`：垃圾、截断 JSON、非 pack 信封、伪造密文、6KB 超长包、错误类型字段。
  - `empty_config_idles_until_shutdown`、`already_cancelled_shutdown_exits_immediately`。

**验证范围**：以上多为 Mock/回环验证，证明“实现与同一套 crypto/pack 的假设备自洽、错误路径与生命周期正确”；真实账号登录与设备列表拉取已验证，真机控制、V2 bind 细节等仍未验证，见下方 UNVERIFIED 清单。

---

## 8. 已知限制与 UNVERIFIED 清单

### 已知限制

- **仅本地 UDP 7000**。2025 年底起部分新固件（如 Clivia v2.12+）关闭 UDP 7000、只走格力云 MQTT；此类设备 `scan` 无响应、`connect`/轮询超时离线。本 crate 不做云 MQTT、不做账号绑定、不做云 API。超时错误消息会提示这一可能原因。
- 不同机型/固件 pack 列集合不同：设备可能少回列（缺失列对应的 capability 不下发，命令返回 `Unsupported`）；部分固件限制单次请求的列数（`docs/protocol.md` 记录 `U-CS532Z(LT)V3.75` 最多 29 列，30 列返回空、≥31 列不回包；极端情况下过大的请求可让 WiFi 模块短时掉线）。本 crate 固定请求 20 列（`STATUS_COLUMNS`），低于已知上限，但**未实现**列数探测（`probe_device_limits`）与分包批量查询（`MAX_PACK_SIZE`）。
- 设备可回 `r=200` 且 `cols/dat` 为空（“无数据”）；本适配器在首次查询得到空状态时仍会 Upsert 一个 `capabilities` 为空、`properties` 为空的设备（离线语义不触发），下一次轮询若仍空则不发 State。仅当回包缺少 `Pow` 等列时该能力自动缺席。
- 命令应答校验只要求 `t=="res"` 且 `r==200`（`r` 缺失视为未确认 → `Protocol`），不逐列核对回显的 `opt/p/val`；最终以设备实际回读为准。
- 属性沿用策略：设备某次状态回包缺少某列时，该属性沿用旧值而不是被删除；若设备长期不再上报该列，属性会保持最后一次的值。
- 空调在 Auto 模式下可能不接受外部设定的目标温度而回报自己的目标温度；命令确认后的即时 State 可能短暂与下一次轮询结果不同（会校正）。
- V1 无认证，错误密钥只能靠超时/JSON 解析失败发现；错误预置 key 表现为设备离线而非 `Auth`。
- 单适配器内每设备一个任务、串行轮询；设备数量多时轮询总时长随设备数线性增长。
- 只支持 IPv4 UDP。

### UNVERIFIED（依据源码推断或仅由单一来源支持，未在真机验证）

1. **V2 绑定 pack 明文**：`wire::bind_plaintext` 对 V2 发送 `{"cid":"<mac>","i":0,"mac":"<mac>","t":"bind","uid":0}`（取自 HA `get_bind_pack` 对 GCM 设备的做法）；而 `tomikaa87/gree-remote` 的 `PythonCLI/gree.py` 对 V1/V2 都只发 `{"mac":"<mac>","t":"bind","uid":0}`。真实 V2 固件是否介意多出的 `cid/i` 未知；若真机 V2 bind 无响应，优先怀疑此处。
2. **`bindok` 的 `key` 格式**：按 16 个 ASCII 字符直接作为 AES-128 密钥字节处理（`key_from_str`），与参考实现 `key.encode('utf-8')` 一致；若固件返回非 ASCII 或长度不是 16 的 key 会报 `Protocol`。
3. **V2 自动判定顺序**：`Auto` 固定先 V1 后 V2（`docs/protocol.md` 的 UDP 回退顺序）；没有实现“扫描回包 `tag` 已指明 V2 时跳过 V1”的捷径（`scan` 的 `encryption_hint` 可供调用方手工设置 `encryption: V2` 来避免一次超时）。
4. **室内/室外温度偏移判定**：`indoor_temp()` 实现的是启发式（`TemSen < 20 && EnvTem >= 40` 改信 `EnvTem`；原始值 `> 40` 判为带 +40 偏移，否则直报；`0` 视为缺失；四舍五入到 0.5℃），参考了 HA `TempOffsetResolver` 的默认与 issue 592 的描述，但**不是**逐字节移植其完整状态机，也未在真机校准。原始值落在 21..=40 的歧义区间时按直报处理（例如带偏移的老固件在室温 10℃ 时 `TemSen=50` 会被正确判为偏移，但在室温 0℃ 时 `TemSen=40` 会被当成 40℃）；部分机型 `TemSen` 恒为异常值、`EnvTem` 语义随模式变化。`outdoor_temp()` 的偏移跟随室内判定（室内缺失时 `raw > 60`），`OutEnvTem` 回退来自 HA 源码，未真机核对。
5. **`hid` 列**：按 `STATUS_COLUMNS` 请求并作为 `firmware`；并非所有固件都回 `hid`，且其值格式（如 `"100000000000"` 之类的固件标识）未在真机核对。
6. **`fan_speed` 4 档归一化**：设备 `WdSpd=2`（`LowMedium`）在属性中显示为 `low`、`4`（`MediumHigh`）显示为 `high`，这是为对齐前端约定的有损映射；`GreePack` 层保留完整 6 档。
7. **`swing` 的读映射**：`SwUpDn` 的 2..=6、8..=11（固定风向/分区扫风）统一读为 `false`，写 true 只会得到 `SwUpDn=1`（全扫风）。水平扫风未暴露为 capability，仅在 `GreePack::horizontal_swing()` 可读。
8. **`r` 字段**：`status` 回包与 `bindok` 回包只在 `r` 存在时校验其等于 200（缺失视为成功）；**命令应答 `res` 则要求 `r == 200` 存在**，缺失或非 200 → `Protocol`。除 200/400 外的 `r` 取值集合未核对。
9. **状态应答的 `cols/dat` 长度不一致**：`docs/protocol.md` 提到某 GCM 机型 `InfoProp` 会出现 `cols=10, dat=9`。本 crate 的 `GreePack::from_value` 对 `cols.len() != dat.len()` **直接返回 `GreeError::Protocol`（不做截断/补齐）**，因此这类机型的该回包会被当作一次失败尝试（重试后离线），未针对该机型做兼容验证。
10. **列数上限与包长**：20 列 < 512 字节的参考上限，未在真机测量；`docs/protocol.md` 记录 ≥31 列可能导致模块掉线，本 crate 不发送超过 20 列的请求。
11. **多网卡/广播路由**：`scan(None)` 向 `255.255.255.255:7000` 与 `127.0.0.1:7000` 发送；跨网段需显式传目标地址（定向广播或单播）。未实现按网卡绑定（`SO_BINDTODEVICE`）或 CIDR 扫段。
12. **同机多设备共用 IP**：真实设备各自独立 IP；mock 用单 socket + `tcid` 路由，`scan` 回包源端口相同，`config()` 全部指向同一 `127.0.0.1:port`，属 mock 简化。
13. **命令应答时延**：参考文档称局域网应答在毫秒级，默认 1s 超时 + 2 次重试对真机应足够宽裕，但未实测慢固件（尤其刚唤醒的 WiFi 模块）是否需要更长。
14. **`res` 回包 `val` 字段**（部分设备/VRF 网关返回，可能含 `None`）未解析，仅要求 `t=="res"` 且 `r==200`。
15. **属性沿用与空状态**：设备少回列时属性保留旧值；设备回 `r=200` 但 `cols/dat` 为空时仍 Upsert 一个无 capability、无属性的在线设备。这两条是按“保守、不误删”的原则设计的，真机上新固件/异常固件的实际表现未验证。

---

## 9. 未做项

- 格力云 MQTT / 云 API / 账号绑定 / 云设备发现（`docs/protocol.md` 的 Cloud 部分）。
- 固件为云控的新机型（UDP 7000 关闭）——仅返回超时错误并提示。
- 列数探测（`probe_device_limits`）、分包批量 status（`MAX_PACK_SIZE`、`max_props`）、`InfoProp` 分列重试。
- 半度设定温度（`target_temp` 只写整数；读取可呈现 `.5`）、华氏温标（`TemUn` 写 1 时不换算，仍按摄氏读写）。
- 仅云/部分机型才有的列：`ElcAll` 能耗（`power_w`）、压缩机频率/盘管温度、湿度、静压、换新风、UV 灯、区域控制器/VRF 子设备（`pmac`、多列 MAC）、遥控锁等。
- 灯光/睡眠/强劲/静音/健康/微风/辅热/节能等列的 capability 与 command 暴露（`GreePack` 可读写原始值，但未映射为设备属性）。
- 适配器级别的自动重连退避（当前按 `poll_interval` 持续重试；无指数退避）、多适配器实例协调、持久化缓存设备 key。
- 真机验证（本机无设备）。
