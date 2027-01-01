# dwell-midea — 美的 M-Smart 局域网协议（v3 TCP 6444）与栖居 Adapter

本 crate 把开源项目 [`wuwentao/midea_ac_lan`](https://github.com/wuwentao/midea_ac_lan)（v2026.12.0，`midealan` 包）里的设备局域网协议移植为独立 Rust 库，并用 `dwell-core::Adapter` 接入栖居。仅依赖纯 Rust crate（`aes`/`cbc`/`sha2`/`md-5`/`rand`），不依赖 OpenSSL 等系统库。

> **验证范围**：所有字节布局、密钥派生与状态解析均逐行对照源码实现，并由同协议 Mock 做端到端测试；云登录、密钥拉取、局域网发现与部分设备连接已用真实账号与设备验证，但不同型号/固件（如燃气热水器 E3、TLS 新固件）仍有未验证项，上线前请按文末 UNVERIFIED 清单实测。

## 1. 协议出处

源码来自 PyPI sdist `midea_lan-2026.12.0`（GitHub 仓库 `wuwentao/midea_ac_lan` 同一代码），包根 `midealan/`。对应关系：

| 本 crate | 上游源码（`midealan/…`） | 内容 |
| --- | --- | --- |
| `protocol/crypto.rs` | `security.py`（`LocalSecurity`）、`crc8.py` | 8370 帧编解码、token 握手、AES-CBC 会话密钥派生、AES-256-CBC 数据加解密、SHA-256 签名 |
| `protocol/packet.rs` | `packet_builder.py`、`message.py`（`MessageRequest`/`MessageResponse`）、`crc8.py` | `5a5a` 数据包（AES-128-ECB + MD5 签名）、AA 消息帧（10 字节头 + body + 校验）、CRC8 |
| `protocol/ac.rs` | `devices/ac/message.py`、`devices/ac/device.py` | 空调 0xAC 的查询/控制/响应报文与属性、能力映射 |
| `protocol/e2.rs` | `devices/e2/message.py`、`devices/e2/device.py` | 电热水器 0xE2 |
| `protocol/e3.rs` | `devices/e3/message.py`、`devices/e3/device.py` | 燃气热水器 0xE3 |
| `protocol/mod.rs` | `devices/device.py`（通用查询 0xA0/0xA1）、`const.py`（`DeviceType`） | `MideaKind`、属性规范化、增量 diff |
| `adapter.rs` | `devices/device.py`（`_supervise`/`_connect_loop`/`_check_heartbeat`/`_check_refresh`）、`devices/device.py::_recv_8370_auth_frame`/`parse_message`、`message.py::MessageType` | 连接、握手、心跳、轮询、重连、请求/响应匹配、主动上报 |
| `mock.rs` | 同上（复用本 crate 的协议层，服务端方向） | 假美的设备 TCP 服务器 |

未移植：`discover.py`（UDP 发现，见 §8）、`tls.py`/`midea_security` 的 5a5a 证书通道（见 §7）、云端登录（`cloud.py`）、其它机型（A0/A1/B0/B1/B4/B6/B8/CC/CE/CF/DA/DB/DC/E1/E6/EA/EC/ED/EF/F1/FD/FA/FC/X* 等）。

## 2. 帧结构与加解密（v3，TCP 6444）

一次完整交互由三层组成：

```
TCP 字节流
  └─ 8370 帧（LocalSecurity）           ：握手 / 加密数据 / 心跳，负责鉴权与会话加密
       └─ 5a5a 数据包（PacketBuilder）  ：40B 头 + AES-128-ECB(AA 帧) + 16B MD5 签名
            └─ AA 消息帧（MessageRequest）：10B 头 + body + 1B 校验和
                 └─ body = body_type + _body（+ AC 机型追加 serial + crc8）
```

### 2.1 8370 帧（`LocalSecurity`）

所有多字节长度/计数均为大端。

**握手请求（客户端 → 设备）**：`encode_8370(token, msgtype=0x0)`，`padding=0`，不加密、不签名：

```
83 70 | size(2B) | 20 | (padding<<4)|msgtype | counter(2B) | token(64B)
```
`size = 2(counter) + 64(token) = 66`，整帧 72 字节。

**握手响应（设备 → 客户端）**：不是 8370 帧，而是 `_recv_8370_auth_frame` 直接读取的 **72 字节**：

```
83 70 | 00 20 | 20 | 01 | 00 00 | payload(32B) | sign(32B)
```
- 鉴权失败时设备回 13 字节明文帧 `83 70 00 05 20 0F 00 00 45 52 52 4F 52`（`ERROR`），客户端判 `CannotAuthenticate`。
- `plain = AES-256-CBC-Decrypt(key, payload, iv=0)`（不 unpad，key 为 32 字节设备 key）。
- `sign` 必须等于 `SHA-256(plain)`，否则 `DataSignDoesntMatch`（key 错）。
- 会话密钥 `tcp_key = plain XOR key`（32 字节）。对应上游 `derive_tcp_key` / `tcp_key`。

**加密数据帧（双向，msgtype 0x6 请求 / 0x3 响应）**：

```
83 70 | size(2B) | 20 | (padding<<4)|msgtype | counter(2B) | AES-256-CBC(tcp_key, iv=0, plaintext) | SHA-256(header || plaintext)(32B)
```
- `plaintext = counter(2B) || payload`，PKCS7 填充到 16 的倍数；`size = 2 + len(plaintext) + 32`。
- `padding`：加密数据为 0；心跳为 `0x1`（`header[5]=0x10`，msgtype 仍为 0x6）。
- 响应计数器校验：明文前 2 字节应与请求计数器相等（不一致只记 debug，不丢包，与上游一致）。
- 解密校验：先验 SHA-256 签名，再 AES-CBC 解密并去填充，再核对方括号内的计数器。

**心跳**：外层仍是加密数据帧（msgtype 0x6），内层为 5a5a 心跳包（见 2.2）；每 10s 一次（上游 `SOCKET_TIMEOUT=10`）。

### 2.2 5a5a 数据包（`PacketBuilder`）

```
5A 5A 01 11 | len(2B LE) | 20 00 | 0×4 | time(8B, 秒级时间戳小端) | device_id(8B LE) | 0×12 | body | sign(16B MD5)
```
- 头 40 字节；`device_id` 即 applianceId（`int.from_bytes(discover[20:26], "little")`，实际设备只用低 6 字节）。
- 数据包：`body = AES-128-ECB-Encrypt(LOCAL_AES_KEY, PKCS7(aa_frame))`，`len = 40 + len(body) + 16`。
- 心跳包：`msg_type=0`（`is_heartbeat=true`）时 `pkt[3]=0x10`、`pkt[6]=0x7B`，不附 body，`len=56`。
- 签名：`MD5(整个包（含头与 body） || SALT)`，`SALT = "xhdiwjnchekd4d512chdjx5d8e4c394D2D7S"`。
- `LOCAL_AES_KEY = 6a92ef406bad2f0359baad994171ea6d`（源码常量，全设备相同，仅用于局域网数据包混淆，不是设备凭据）。

### 2.3 AA 消息帧（`MessageRequest`）

```
AA | length(1B = 10 + len(body)) | device_type | 00 00 00 | 00 00 | protocol_version | message_type | body… | checksum(1B)
```
- `checksum = (0x100 - sum(帧[1..])) & 0xFF`（不含首字节 0xAA）。
- `protocol_version`：v3 = 3；`message_type`：`0x00` default、`0x02` set、`0x03` query、`0x04` notify1、`0x05` notify2、`0x06` exception、`0x0A` exception2、`0xA0` query_appliance。
- 通用查询（`MessageQueryAppliance`）：`body = []`，即 `AA 0A <type> 00 00 00 00 00 03 A0 <checksum>`，用于探测设备协议版本。
- 响应解析：`body = frame[10 .. len-1]`，`body_type = body[0]`。

### 2.4 握手与连接流程（`adapter.rs`）

1. TCP 连接（3s 超时）。
2. 读首 6 字节判定设备类型：
   - `0x5a 0x5a`（或 TLS 记录 `0x16 0x03`）→ **新款 TLS 设备**，直接 `Unsupported("该机型仅支持云端控制…")` 并停止重试（见 §7）。
   - `0x83 0x70` → 继续读满 72 字节握手响应。
3. 发送 8370 握手请求（token）→ 读 72 字节 → 校验 → 派生 `tcp_key`。失败（`ERROR` / 长度错 / 签名错）→ `AuthFailed`。
4. 发送 AA `query_appliance`（`0xA0`，加密）探测协议版本；随后发 AC `0xA1` 或 E2/E3 `query` 获取初始状态（带超时与重试）。
5. 进入主循环：周期轮询（`poll_interval`）、心跳（10s）、读帧（10s 轮询粒度，60s 无任何入站数据判死重连）、处理主动上报（`notify1/notify2`）。心跳响应（`0x7B`）不是 AA 数据帧、不满足 `encode32` 签名，解析时按类型直接放行，不参与校验。
6. 真机固件会约每 60s 主动 RST 一次连接（与轮询间隔无关，参考实现同样如此）。断线后 15s 内（`MideaConfig::offline_grace`）重连成功不会对外发 `Online(false)`，避免前端每分钟闪烁“离线”；超过宽限仍连不上才宣告离线并指数退避重连。

## 3. 支持机型与能力

`MideaKind { Ac, ElectricWaterHeater, GasWaterHeater }`；`DeviceType` 映射：`Ac → Ac`，E2/E3 → `WaterHeater`；`eco = Eco::Midea`，`proto = "msmart-v3"`，`DeviceId = "midea:<applianceId>"`。

| 机型 | device_type | 能力（`cap::*`） | 可写属性（command） | 只读属性（properties） |
| --- | --- | --- | --- | --- |
| `Ac` 空调 | `0xAC` | `power`、`target_temp`、`mode`、`fan_speed`、`swing` | `on`: bool；`mode`: `"auto"\|"cool"\|"dry"\|"heat"\|"fan"`（`"fan_only"` 也接受）；`target`: 16.0–30.0 ℃，步进 0.5；`fan`: `"auto"\|"low"\|"medium"\|"high"`；`swing`: `"off"\|"vertical"\|"horizontal"\|"both"` | `indoor` 室内温度（℃）、`outdoor` 室外温度（℃） |
| `ElectricWaterHeater` 电热水器（E2） | `0xE2` | `power`、`target_temp` | `on`: bool；`target`: 30–75 ℃（整数） | `heating`: bool、`water_temp`（当前水温 ℃）、`remain_min`（剩余分钟）、`power_w`（加热功率 W） |
| `GasWaterHeater` 燃气热水器（E3） | `0xE3` | `power`、`target_temp` | `on`: bool；`target`: 35–65 ℃（整数） | `heating`: bool、`water_temp`（当前水温 ℃） |

说明：
- 属性键使用 `dwell_core::prop::*`；`cap::POWER ↔ prop::ON`、`cap::TARGET_TEMP ↔ prop::TARGET`、`cap::FAN_SPEED ↔ prop::FAN`、`cap::MODE ↔ prop::MODE`、`cap::SWING ↔ prop::SWING`。
- 数值属性统一规范化：整数值的浮点输出为整数 JSON（`24.0 → 24`），非整数保留小数（`26.5`）。
- 属性缺失（设备未上报）时不出现在 `properties` 中，而不是填 0。

### 3.1 空调报文（`devices/ac/message.py`）

**AC 专有尾部**：`body = body_type + _body + serial + crc8(body_type…_body)`，`serial` 为全局自增 1..253（`>=254` 归 1）。

| 报文 | message_type | body_type | `_body` |
| --- | --- | --- | --- |
| 状态查询 `StateQuery` | 0x03 query | `0x41` | `81 00 FF 00×16`（19B） |
| 能力查询 `CapabilitiesQuery` | 0x03 | `0xB5` | `01 00`（`additional=true` 时 `01 01 01`） |
| 分组查询 `GroupDataQuery` | 0x03 | `0x41` | `21 01 (40\|group) 00 01` |
| 状态设置 `StateSet` | 0x02 set | `0x40` | 22 字节，见下 |
| 属性设置 `PropertiesSet`（XA0/A1 用） | 0x02 | `0xB1` | 源码 `PropertiesSet` 布局（默认属性表 + 值） |
| 子协议查询/设置 | 0x03/0x02 | `0xBB` | `SubProtocol*` |

**`StateSet._body`（22 字节，写入时保留未修改字段的当前值）**：

| 字节 | 位域 |
| --- | --- |
| 0 | bit0 power，bit6 prompt_tone |
| 1 | bit7..5 mode，bit3..0 温度整数部分，bit4 半度（`round(t*2)%2`） |
| 2 | bit6..0 fan_speed，bit7 定时标志 |
| 3–5 | 开机定时 / 关机定时 / 定时分钟（本 crate 不支持定时，恒 0） |
| 6 | `0x30` \| 上下摆风 `0x0C` \| 左右摆风 `0x03` |
| 7 | boost `0x20`，power_saving `0x08`，follow_me `0x10` |
| 8 | smart_eye `0x01`，dry `0x04`，aux_heating `0x08`，eco `0x80`，anion `0x20` |
| 9 | fahrenheit `0x04`，sleep `0x01`，boost `0x02` |
| 10 | 0 |
| 16 | natural_wind `0x40` |
| 17 | `target < 17.0` 时 `(int(t)-12) & 0x1F`（低温段扩展编码） |
| 20 | frost_protect `0x80` |
| 21 | comfort_mode `0x01`，independent_ptc `0x08` |

**状态响应 `C0`（`StateBody`，≥18B）**：解析 `power = b[1]&0x01`、`prompt_tone = b[1]&0x40`、`target = (b[2]&0x0F) + 0.5*((b[2]&0x10)!=0)`（`b[2]&0x0F == 4 && (17.0..=17.5)` 时 `+12.0` 低温段）、`mode = b[3]>>5`、`fan = b[3]&0x7F`（映射到 auto/low/medium/high，其余值归 auto 并保留数值仅用于回写）、`swing_vertical = b[7]&0x0C`、`swing_horizontal = b[7]&0x03`、`indoor = b[11]*0.5 + 8`、`outdoor = b[12]*0.5 - 30` 等。属性键 `on/mode/target/fan/swing/indoor/outdoor`。

**`A0`/`A1` 响应（`XA0Body`/`XA1Body`，≥18B）**：只读/周期状态，解析温度与部分运行位（详见 `protocol/ac.rs`）。

### 3.2 电热水器 E2（`devices/e2/message.py`）

E2/E3 的 `MessageE2Base/MessageE3Base` 继承通用 `MessageRequest`，**没有** AC 的 serial + crc8：`body = body_type + _body`，末尾只有 AA 校验和。

| 报文 | message_type | body_type | `_body` |
| --- | --- | --- | --- |
| 查询 | 0x03 | `0x01` | `01 01` |
| 电源 | 0x02 | `0x01`（开）/ `0x02`（关） | `01` |
| 新协议设置 | 0x02 | `0x14` | `07 <target>`（3 字节） |
| 旧协议设置 | 0x02 | `0x04` | 19 字节（`apply_old_set_body`，含目标温度等） |

响应 `body_type=0x01`（`E2GeneralMessageBody`，body 含 body_type 下标）：`power = b[2]&0x01`、`heating = b[2]&0x04`、`keep_warm = b[2]&0x08`、`water_temp = b[4]`、`remain_min = b[9]*60 + b[10]`、`target = b[11]`、`power_w = b[34]*100`。本 crate 只暴露 `on/target/heating/water_temp/remain_min/power_w`；`keep_warm` 未暴露。

### 3.3 燃气热水器 E3（`devices/e3/message.py`）

| 报文 | message_type | body_type | `_body` |
| --- | --- | --- | --- |
| 查询 | 0x03 | `0x01` | `01 01` |
| 电源 | 0x02 | `0x01`（开）/ `0x02`（关） | `01` |
| 新协议设置 | 0x02 | `0x14` | `14 <key> <value> 00×17`（20 字节；key `0x08` 温度、`0x03` 零冷水、`0x04` 点动、`0x07` 增压） |
| 旧协议设置 | 0x02 | `0x04` | 15 字节（`apply_old_set_body`） |

响应（`E3GeneralMessageBody`）：`power = b[2]&0x01`、`burning = b[2]&0x02`（映射为 `heating`）、`zero_cold_water = b[2]&0x04`、`water_temp = b[5]`、`target = b[6]`、`protection = b[8]&0x08`、`zero_cold_pulse = b[20]&0x01`、`smart_volume = b[20]&0x02`（b 为含 body_type 的 body）。本 crate 暴露 `on/target/heating/water_temp`，其余字段在 `E3State` 结构体中保留供后续扩展。

## 4. Adapter 行为

```rust
pub struct MideaAdapter { /* … */ }
impl MideaAdapter {
    pub fn connect(cfg: MideaConfig) -> Result<Self, AdapterError>; // 同步：仅校验配置，不发起网络
    pub fn health(&self) -> AdapterHealth;
    pub fn device_ids(&self) -> Vec<String>;
}
#[async_trait]
impl Adapter for MideaAdapter { fn eco() -> Eco::Midea; async fn run(...); async fn command(...); }
```

- **run()**：每台设备一个独立 Tokio 任务 + 一个读循环。上线顺序：握手 → `A0` 探协议 → 初始全量查询（AC 先 `B5` 能力查询再 `C0` 状态查询；E2/E3 直接查询）→ `DeviceUpsert`（含初始 `properties`、`capabilities`、`name`/`model`/`home_id`）→ `Online{online:true}` → 周期轮询。若初始查询未拿到任何状态（设备无响应），仍 Upsert 但只带能力、不带属性。
- **State 事件**：只在属性发生变化时发送 `PropertyPatch`（`source = "midea-lan"`，`ts = now_ms()`），内容为增量键值；周期轮询、主动上报（notify1/notify2）、命令回执（SET 的 C0 响应）都走同一 diff 路径。
- **command()**：先做能力校验（类型/枚举/范围/步进）→ `Invalid` / `Unsupported`；设备离线 → `Offline`；未连接/未运行 → `NotConnected`；鉴权失败 → `Auth`；TLS 新固件 → `Unsupported`。通过校验的命令发给设备任务，以 `StateSet`（AC）/ `NewProtocolSet`（E2/E3）写入并**等待设备回执**：仅当收到 SET 的 C0/通用状态响应且回读值等于目标值才返回 `Ok(())`；3s 内未确认返回 `Timeout`。命令按到达顺序串行执行。
- **重连**：断线（读错误/对端关闭/心跳或读空闲超时 60s/设备回 `ERROR`）→ `Online{false}` → 指数退避 `500ms × 2^n`，上限 30s；稳定在线 ≥3s 后重置退避。被同网其它客户端“踢下线”表现为 TCP 断开，自动进入同一重连流程并记录日志（`warn`）。
- **鉴权失败 / TLS 新固件**：属设备级结论，任务停止重试（不冲击设备、不绕过），health 中显示 `auth_failed` / `unsupported`，命令分别映射 `Auth` / `Unsupported`。**不产生** `DeviceUpsert`（设备没有可用状态）。
- **health()**：`connected = 至少一台设备在线`；`last_seen_at` = 最近一次收到任一设备有效帧的时间（ms）；`detail` 形如 `midea:1000000001: online; midea:1000000002: offline(…); …`，空配置为 `未配置设备`。
- **shutdown**：取消 `CancellationToken` 后中止所有设备任务，≤1s 返回 `Ok(())`；未处于鉴权失败/不支持的设备状态置回 `NotConnected`（`health().connected = false`）。
- **超时**：TCP 连接 3s、握手读 5s、写 3s、`A0` 2s、初始状态查询 5s、命令确认 3s、轮询读粒度 10s、读空闲 60s、心跳 10s。所有等待均有超时。
- **日志**：`tracing` 仅记录 device_id、阶段、错误原因；token/key/tcp_key 不打印（`MideaDeviceConfig` 的 `Debug` 输出 `<redacted N bytes>`）。

### 轮询间隔与单连接限制（真机注意）

- `MideaConfig::poll_interval` 默认 **30s**（与参考实现刷新间隔一致）；测试与 Mock 用 `short_poll` 调成 200ms。美的设备 CPU/串口资源有限，不建议过密轮询；每台设备每轮只发 1 条状态查询（E2/E3 另有 10s 心跳），不做多余查询。命令下发是即时的，不受轮询间隔影响。
- **美的设备只允许一个局域网 TCP 连接**：美居 App 或其它集成连接时会把本适配器踢下线。表现为连接被断开，适配器会退避重连并打日志；不会出现双连接并发。若反复被踢，请在手机上退出美居 App 的局域网控制或降低重连频率。

## 5. 凭据：token / key

- 本 crate **不**做美居账号登录；`token`（64 字节）与 `key`（32 字节）由云适配层（登录美居账号后按设备拉取）传入 `MideaDeviceConfig`，已是解码后的原始字节。
- 上游 `midealan` 的 `cli.py`/云登录会把每台设备的凭据缓存为 `.json` 文件；**请妥善备份每台设备的 .json**：凭据与设备绑定，丢失后需重新登录美居账号获取；token/key 等同设备控制权，不要提交到仓库、不要写入日志或工单。
- 若需局域网发现（UDP 广播返回 applianceId/ip/port/model），上游 `discover.py` 可枚举设备，但本 crate 未实现（见 §8）。

## 6. Mock（`dwell_midea::mock`）

假美的设备 TCP 服务器，绑定 `127.0.0.1:0`，与真实设备使用**同一套** 8370 握手/AES-CBC 会话、5a5a 数据包、AA 帧与设备报文布局。每台设备的测试凭据由 applianceId 确定性派生（token 64B、key 32B，固定测试值，非真实凭据），`config()` 会为每台设备填入对应 `token`/`key`/`ip`/`port`；自行拼 `MideaDeviceConfig` 指向 Mock 端口时请使用 `config()` 返回的凭据。Mock 校验客户端握手签名与帧计数器，按真实设备方式解析 SET 并更新内部状态、回复状态响应。

```rust
pub struct MockMideaDevice { pub id: String, pub kind: MideaKind, pub name: Option<String>, pub model: Option<String>, pub initial: Vec<(String, Value)> }
// 便捷构造：MockMideaDevice::ac(id) / electric_water_heater(id) / gas_water_heater(id)，.with_name().with_model().with_initial([...])
pub struct MockCommand { pub device_id: String, pub appliance_id: u64, pub device_type: u8, pub message_type: u8, pub body_type: u8, pub body: Vec<u8>, pub changed: Map<String, Value> }

impl MockMidea {
    pub fn start(devices: Vec<MockMideaDevice>) -> Self;        // 同步；需在 Tokio runtime 内调用
    pub fn config(&self) -> MideaConfig;                        // 直接喂给 MideaAdapter::connect
    pub fn port(&self) -> u16;
    pub fn state(&self, appliance_id: &str) -> Option<Map<String, Value>>;
    pub fn set_raw_property(&self, appliance_id: &str, key: &str, value: Value) -> Result<(), String>; // 静默改，不推送，等客户端轮询发现
    pub fn push_property(&self, appliance_id: &str, key: &str, value: Value) -> Result<(), String>;   // 改状态并立即以 notify 帧主动上报
    pub fn push_report(&self, appliance_id: &str) -> Result<(), String>;                              // 不改状态，仅主动上报当前状态
    pub fn received_commands(&self) -> Vec<MockCommand>;       // 已执行的控制命令（静音期间的不计入）
    pub fn clear_commands(&self);
    pub fn set_mute_commands(&self, mute: bool);               // 模拟设备不执行也不回执 → 客户端命令超时
    pub fn set_offline(&self, offline: bool);                  // 离线：断开现有连接并拒绝新连接
    pub fn disconnect_all(&self);                              // 模拟被同网其它客户端踢下线
    pub fn shutdown(&self);
}
```

- `appliance_id` 参数接受 `"midea:<id>"`、裸十进制或 `0x` 十六进制（内部归一化为数值 applianceId）。
- 设备侧收到 SET 时：AC 解析 `StateSet`（0x40）22 字节体；E2 解析 0x14 新协议温度 / 0x04 旧协议 / 0x01|0x02 电源；E3 解析 0x14 新协议键值 / 0x04 旧协议 / 0x01|0x02 电源。执行后立即回一帧状态响应（AC 为 `set + C0`，E2/E3 为 `set + body_type 0x01`）。
- 设备侧主动上报：AC 用 `notify2 + C0`；E2/E3 用 `notify1 + body_type 0x01`（与上游 `_check_refresh` 周期上报一致）。心跳（5a5a 空包）由 Mock 正常应答，`push_report` 等不会触发心跳。
- `state()` 返回规范化后的属性表（整数值浮点为整数）。

## 7. 新款 TLS 设备（仅识别，不支持）

源码判定：局域网发现返回的 `udp_version >= 4` 即新固件（`discover.py::SECURE_UDP_VERSION = 4`），其 TCP 通道不是 8370 明文握手，而是 `5a5a` 魔数帧（40B 头 + 16B 签名，类型 `0x75/0x8075` 证书、`0x0020/0x8020` 数据、`0x007B/0x807B` 心跳），用设备证书经 ECDH 协商后走 AES-128-CCM（上游 `tls.py`/`midea_security.py`）。上游注释也说明这并非标准 TLS。

本 crate 的处理：连接后若首字节为 `0x5a 0x5a`（或 TLS 记录 `0x16 0x03`），判定为新款设备，返回 `AdapterError::Unsupported("该机型仅支持云端控制：设备使用 5a5a/TLS 新固件通道（udp_version>=4），本适配器未实现该通道")`，health 中体现 `unsupported`，**不重试、不绕过、不 Upsert**。此类设备请走美的云端控制。

## 8. 未实现项

- **UDP 局域网发现 `discover(timeout)`**：未实现。`discover.py` 依赖 UDP 广播到 6445/20086 并监听 7083/15000，回复解析含多版本扩展字段；本轮聚焦 TCP 6444 v3 连接路径，发现请使用美居 App/上游工具或云适配层。README 此处明确说明（任务允许略过）。
- **新款 TLS/5a5a 证书通道**：仅识别并返回 `Unsupported`（§7）。
- **v2 / V1（UDP 明文 XML、8370 v2 密钥）**：未实现。
- **AC 定时器（power_on_timer/power_off_timer）、XA0/A1 扩展属性写入、子协议 0xBB（有线控制器/新风/电量统计等）、`GroupDataQuery` 分组查询**：报文常量/部分解析已保留，但未接入 Adapter 能力。
- **E2 旧协议完整字段（keep_warm/夜电/预约等）与 E3 零冷水/增压/防护设置**：协议结构体有字段，Adapter 未暴露为能力。
- **其它美的机型**（冰箱、洗衣机、洗碗机、除湿机、电风扇、热水器 E1/E6/EA/EC 等）：未实现。
- **云端登录与凭据拉取**：不在本 crate 范围。
- **多网关/子设备（subtype、SN8 等）**：未实现。

## 9. UNVERIFIED 清单（未经真机验证）

以下均按源码实现并有 Mock 往返测试，但**没有真机证据**，真机首测请重点核对：

1. **8370 握手响应读取方式**：实现按上游 `_recv_8370_auth_frame` 读满 72 字节后 `derive_tcp_key(frame[8..], key)`（payload 32B + sign 32B），而非 `decode_8370`。不同固件是否存在首包长度/分片差异未验证。
2. **会话密钥派生** `tcp_key = plain XOR key`（32B XOR 32B）与 AES-256-CBC/零 IV 的加解密方向：与源码一致，未在真机比对密文。
3. **响应计数器校验**：源码在计数器不一致时仅记录日志不丢包；本实现同样宽松处理。真机是否严格递增/回显未验证。
4. **5a5a 数据包 `device_id` 取值**：实现使用数值 applianceId 低 8 字节小端（上游 `PacketBuilder` 用 `device_id.to_bytes(8, "little")`，通常 applianceId 为 6 字节整数，高 2 字节为 0）；若真机要求 6 字节或其他字节序，需实测确认。
5. **5a5a 数据包时间戳字段**：实现按秒级 Unix 时间小端写入；上游用 `datetime.now()` 相关字节序列，具体字段语义未在真机验证。
6. **AA 帧 `query_appliance`（0xA0）**：实现 `body` 为空并解析响应 `body[1]` 为协议版本；不同设备可能要求特定 body 或忽略该查询，若真机不回 0xA0 响应，会回退到发送 AC `0xA1`/E2/E3 `query` 取状态。
7. **AC `StateBody` 温度编码**：`target = low + 0.5*half`，低温段（`low==4` 且 17.0–17.5）`+12`；`indoor = b[11]*0.5 + 8`、`outdoor = b[12]*0.5 - 30`。边界值（16.0/17.0/30.0）仅由 Mock 与源码字面验证。
8. **AC `StateSet` 的未修改字段保持**：实现以最近一次 C0 状态回填 22 字节（含 prompt_tone/boost/sleep 等未暴露位），若设备 C0 未携带某些位（如 eco/anion），写入时可能把这些位清 0；上游 `make_message_set` 同样从缓存属性构造，行为应一致但未真机验证。
9. **E2/E3 无 serial+crc8**：与上游 `MessageE2Base/MessageE3Base` 继承 `MessageRequest` 一致；E2 `0x14` 新协议体为 3 字节、E3 为 20 字节，响应索引（E2 功率 `b[34]*100`、剩余分钟 `b[9]*60+b[10]` 等）未真机验证。
10. **E2/E3 命令确认**：实现以 SET 响应回读值等于目标值作为 `Ok(())` 依据；若真机对 SET 不回复而只发 notify，命令会 `Timeout`（状态仍会由 notify 更新）。
11. **AC 能力查询 `0xB5`**：实现按源码发送并解析 `CapabilityBody`，但 Adapter 的能力表固定为已知能力集合（不随响应裁剪），真机若某能力不可用，命令会由设备回执差异体现（超时/值不符）。
12. **心跳与读空闲判死**：心跳 10s、60s 无入站数据重连；上游为连续 12 次 10s 读超时判死，节奏相近但非逐字等价。
13. **设备踢下线重连**：以“对端断开 → 退避重连”模拟；真实美居 App 抢占时设备是否回 `ERROR` 帧或直接 RST 未验证，两种路径均已处理。
14. **TLS 新固件识别**：仅凭首字节 `5a5a`/`16 03` 判定；若新固件先静默或发送其他魔数，会被当作握手超时重试而非 `Unsupported`。未在真机（udp_version≥4）上验证。
15. **轮询对设备负载**：5s 默认仅适合 Mock/演示，真机建议 10–15s；实际设备承受能力未测量。

## 10. 测试与质量门槛

```bash
cd hub && source ./env.sh
cargo test -p dwell-midea
cargo clippy -p dwell-midea --all-targets -- -D warnings
cargo fmt -p dwell-midea
```

- 单元测试（`src/protocol/*.rs`、`src/adapter.rs`、`src/mock.rs` 内 `#[cfg(test)]`）：CRC8/校验和、8370 握手请求/响应（含源码已知值 `encode32("abc")` 对照 MD5）、AES-ECB/CBC 往返、5a5a 数据包/心跳/签名篡改、AA 帧构造解析、AC C0/StateSet/A0/A1 已知向量、E2/E3 报文布局、`plan_command` 校验、`f64_value` 规范化等。
- 端到端（`tests/e2e.rs`）：`MideaAdapter` + `MockMidea` 三台设备（AC/E2/E3）连接→Upsert 带初始属性→各能力命令 ack 且 Mock 状态变化→非法值 `Invalid`/不支持 `Unsupported`→主动上报即时 `State`→静默修改轮询发现→状态不变不发 `State`→shutdown ≤1s；鉴权失败（错 key / 错 token）→ `Auth` 且不 panic；离线 `Offline`、恢复重连、被踢重连；设备不回执 `Timeout`；TLS `5a5a` 设备 `Unsupported` 且不 Upsert；畸形握手响应不 panic；空配置。
