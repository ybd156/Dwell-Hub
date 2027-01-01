# 栖居 Dwell-Hub · Rust 团队章程

> 决策记录 ADR-001（2026-12-31）：Hub 后端采用 **Rust**。目标硬件为 512 MB 内存以上的 ARM64/x86 Linux 中枢盒（NAS / 树莓派 / 迷你主机 / 路由器内置中枢），交叉编译与内存上限由发布流水线约束；家庭规模下性能不是瓶颈，选 Rust 是为了内存占用与长期运行的内存安全，用团队熟悉度换开发速度。

## 1. 目标：M1 垂直切片

在真实硬件到位前，用**协议移植 + 本机模拟网关**把链路跑通，硬件到了只换凭证和地址：

1. `dwell-core`：统一物模型、适配器契约、设备影子（已完成，接口冻结）。
2. `dwell-store`：SQLite 持久化 + 凭证静态加密。
3. `dwell-xiaomi`：小米中枢网关 MIPS（mDNS 发现、TLV 编解码、mTLS MQTT 5、`proxy/*` 方法、属性推送）。
4. `dwell-midea`：美的 M-Smart 局域网协议（空调 AC、热水器 E2/E3 基础能力）。
5. `dwell-gree`：格力 UDP 7000 协议（V1/V2 加密，空调状态轮询与控制）。
6. `dwell-api`：局域网 REST + WebSocket（给 App 原型对接）。
7. `dwell-sim` + `dwelld`：模拟网关/设备与守护进程装配（lead 负责）。
8. 验收：`cargo test --workspace` 全绿；`clippy -D warnings`；端到端脚本测得局域网控制 P95 < 150 ms；断开外网（无任何出站）仍可控制模拟设备。

## 2. 仓库与工具链

```
hub/
  Cargo.toml                 # workspace（lead 维护，成员已登记）
  env.sh                     # source 后获得 cargo / rustc / C 工具链
  .cargo/config.toml         # 链接器 = conda-forge gcc
  crates/
    dwell-core/               # 契约（冻结）：model.rs adapter.rs registry.rs
    dwell-store/              # 平台组
    dwell-xiaomi/             # 米家组
    dwell-midea/              # 暖通组
    dwell-gree/               # 暖通组
    dwell-api/                # 实时接口组
    dwell-sim/                # 模拟器（lead）
    dwelld/                   # 守护进程（lead）
docs/服务端设计.md            # 总体方案稿
docs/rust团队.md              # 本文
```

所有命令先加载环境：

```bash
cd hub && source ./env.sh
cargo test -p dwell-xiaomi
cargo clippy -p dwell-xiaomi --all-targets -- -D warnings
cargo fmt -p dwell-xiaomi
```

- 工具链在 `.toolchain/`（rustc 1.101、cargo 1.101、conda-forge gcc 16）。crates.io 可达，用 `cargo add` 取版本，不手猜版本号。
- 不要引入依赖系统库（OpenSSL、libsqlite3 等）的 crate：TLS 一律 `rustls`，SQLite 用 `rusqlite` 的 `bundled` 或纯 Rust 实现，C 编译由 conda gcc 完成。
- 多个成员同时 `cargo` 会排队（`Blocking waiting for file lock`），等待即可，不要删 `target/`。

## 3. 所有权

| 成员 | 负责目录 | 交付 |
|---|---|---|
| lead | `hub/Cargo.toml`、`dwell-core`、`dwell-sim`、`dwelld`、docs、git | 契约、装配、集成、验收、提交 |
| platform-core | `crates/dwell-store` | 设备/凭证持久化、主密钥管理 |
| xiaomi-mips | `crates/dwell-xiaomi` | MIPS 协议栈与适配器 |
| midea-lan | `crates/dwell-midea` | M-Smart 协议栈与适配器 |
| gree-udp | `crates/dwell-gree` | 格力 UDP 协议栈与适配器 |
| api-realtime | `crates/dwell-api` | REST / WebSocket / 静态托管 |

规则：

- **只改自己目录里的文件**。`dwell-core` 公共 API 冻结；确实需要改动时给 lead 发消息说明，不要自行修改。根 `Cargo.toml` 只由 lead 改（新增依赖写进各自 crate 的 `Cargo.toml`）。
- 不执行 `git commit / checkout / reset` 等改变仓库状态的命令；提交由 lead 统一做。
- 不修改前端原型、`docs/服务端设计.md`、`tools/`。
- 不把密钥、token、真实账号写进代码、测试或日志。

## 4. 适配器契约（dwell-core，必读源码）

```rust
#[async_trait]
pub trait Adapter: Send + Sync + 'static {
    fn eco(&self) -> Eco;
    async fn run(&self, events: mpsc::Sender<AdapterEvent>, shutdown: CancellationToken) -> AdapterResult<()>;
    async fn command(&self, cmd: DeviceCommand) -> AdapterResult<()>;
}

pub enum AdapterEvent {
    DeviceUpsert { device: Device },
    DeviceRemoved { device_id: DeviceId },
    State(PropertyPatch),
    Online { device_id: DeviceId, online: bool, ts: i64 },
}
```

每个协议 crate 必须导出（供 `dwelld` 与 `dwell-sim` 直接调用）：

```rust
pub struct <Name>Config { /* Debug + Clone；敏感字段实现自定义 Debug 脱敏 */ }
pub struct <Name>Adapter { /* … */ }
impl <Name>Adapter {
    pub async fn connect(cfg: <Name>Config) -> Result<Self, AdapterError>;
    /// 当前连接/网关健康状态，供“生态接入”页展示
    pub fn health(&self) -> AdapterHealth;
}
impl Adapter for <Name>Adapter { … }
/// 本机假网关/假设备，供单元测试与 dwell-sim 复用；不依赖真实硬件
pub mod mock { … }
```

- `DeviceId` 约定 `<eco>:<原生ID>`（如 `mijia:<did>`、`midea:<applianceId>`、`gree:<mac>`）。
- 设备 `properties` 键与能力键见 `dwell-core::model::{prop, cap}`；`cap::POWER` 对应属性 `prop::ON`，其余同名对应（`brightness→bri`、`color_temp→ct`、`target_temp→target`、`fan_speed→fan`）。
- `command()` 返回 `Ok(())` 仅当设备/网关已确认；失败用最贴近的 `AdapterError` 变体（`Offline`/`Unsupported`/`Timeout`/`Protocol`/`NotConnected`/`Invalid`）。
- `run()` 必须响应 `shutdown.cancelled()` 并在合理时间（≤ 1 s）内返回 `Ok(())`；所有网络等待都要有超时；对端发来的畸形数据只能产生错误日志，不得 panic。
- 适配器自己负责重连与去重；同一状态重复上报不构成错误，但不要每次轮询都发未变化的属性。

## 5. 诚实条款（重要）

本机没有真实中枢网关、空调、热水器，协议移植只能依据公开资料。要求：

- 每个协议结论都要有出处（开源仓库文件路径/URL），写进 crate 的 `README.md` 或模块注释。
- 无法用真机验证的假设，用 `// UNVERIFIED:` 注释标出，并在交付报告里单列。
- 不伪造测试结果；不把“模拟网关通过”写成“真机验证通过”。云端 OAuth/证书签发、格力云 MQTT 等需要真实账号的部分明确列为未实现或留 trait 接缝。
- 安全底线：日志脱敏；凭证结构体 `Debug` 不打印密钥；测试用自签证书/固定测试密钥，不复用任何真实凭据。

## 6. 交付报告格式

完成后向 lead 汇报（简洁）：交付了什么、导出的公开 API（类型名 + 构造签名）、运行的命令与真实结果（测试数/通过数/clippy）、`UNVERIFIED` 清单、未做与后续建议。
