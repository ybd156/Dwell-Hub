# dwell-api —— 栖居（Dwell-Hub）局域网 REST + WebSocket 接口层

`dwell-api` 是 Hub 的对外接口层：把 `dwell-core` 的设备注册表/影子、适配器健康状态和指令通道暴露为局域网 JSON API 与 WebSocket 实时流，供前端原型与后续 App 对接。

- 不直接持有业务状态：数据全部来自实现 `HubBackend` 的 `dwelld`（通常是 `dwell_core::registry::DeviceRegistry` + 适配器管理器）。
- 只依赖纯 Rust crate（axum 0.8、tower-http 0.7、tokio、tokio-tungstenite 仅测试用），不依赖系统库。
- 无 `unsafe`；库代码对外部输入（路径参数、查询、请求体、WS 帧）不做 `unwrap`/`expect`，不会因请求而 panic。

## 目录

```
crates/dwell-api/
├── Cargo.toml
├── README.md
├── src/
│   ├── lib.rs       router() / serve() / router_with_metrics() 与中间件装配
│   ├── backend.rs   HubBackend trait（dwelld 实现）
│   ├── config.rs    ApiConfig
│   ├── error.rs     ApiError、统一错误体 ErrorBody
│   ├── metrics.rs   ApiMetrics（WS 活跃/累计连接数，供测试与观测）
│   ├── rest.rs      /api/v1/* REST 处理器、状态码映射、请求日志中间件
│   └── ws.rs        /api/v1/ws：每连接独立 task 的广播转发
└── tests/
    ├── common/mod.rs  FakeBackend、BareBackend、oneshot 助手、真实端口测试服务器
    ├── rest.rs        REST 全量用例（16）
    ├── ws.rs          WebSocket 全量用例（7）
    ├── static_dir.rs  静态托管与 /api 优先级（3）
    └── serve.rs       serve() 优雅退出与绑定错误（3）
```

## 公开 API（`dwell-api` crate root）

```rust
// backend.rs —— dwell-api 定义，dwelld 实现
#[async_trait::async_trait]
pub trait HubBackend: Send + Sync + 'static {
    /// 当前全量快照（用于 GET /snapshot、/devices 以及命令前的设备存在性检查）。
    fn snapshot(&self) -> dwell_core::registry::HomeSnapshot;
    /// 订阅影子变化事件；每次调用返回新的独立接收者。
    fn subscribe(&self) -> tokio::sync::broadcast::Receiver<dwell_core::registry::RegistryEvent>;
    /// 供“生态接入”页；默认空列表。
    fn adapters(&self) -> Vec<dwell_core::adapter::AdapterHealth> { Vec::new() }
    /// 提交到适配器并等待真实回执；实现方永不 panic（本层用 catch 不到 panic，所以约束在实现方）。
    async fn command(&self, cmd: dwell_core::model::DeviceCommand) -> dwell_core::model::Ack;
    /// 后端健康探针；默认 true。
    fn ping(&self) -> bool { true }
}

// config.rs
#[derive(Clone, Debug)]
pub struct ApiConfig {
    pub bind: std::net::SocketAddr,          // 默认 0.0.0.0:8787
    pub static_dir: Option<std::path::PathBuf>, // 默认 None
    pub cors_permissive: bool,               // 默认 true（局域网开发）
}
impl Default for ApiConfig;

// lib.rs
pub fn router(backend: Arc<dyn HubBackend>, cfg: ApiConfig) -> axum::Router;
pub async fn serve(
    backend: Arc<dyn HubBackend>,
    cfg: ApiConfig,
    shutdown: tokio_util::sync::CancellationToken,
) -> Result<(), ApiError>;

// 额外的公开项（非必需，但稳定可用）
pub fn router_with_metrics(backend: Arc<dyn HubBackend>, cfg: ApiConfig) -> (axum::Router, ApiMetrics);
pub struct ApiMetrics;            // Clone + Debug + Default；ws_active() -> usize，ws_total() -> u64
pub const MAX_BODY_BYTES: usize;  // 65536
pub enum ApiError { Io(std::io::Error) }  // Display + Debug + std::error::Error
pub struct ErrorBody { pub error: &'static str, pub message: String } // 统一错误体
```

说明与约定：

- **`serve` 返回 `Result<(), ApiError>`**（而不是 `anyhow::Result`）：`ApiError` 是 `pub` 的 `thiserror` 枚举，`Display` 形如 `dwell-api I/O error: ...`，实现 `std::error::Error + From<std::io::Error>`，`dwelld` 用 `anyhow` 时 `?` 可直接转换。当前唯一变体是绑定/服务 I/O 错误 `ApiError::Io`。
- `router()` 用于嵌入自定义服务器或测试：它生成的 WebSocket 任务只在客户端断开或服务器被 drop 时结束；`serve()` 会把真实 `shutdown` 令牌注入，取消时同时关闭所有 WS 连接并停止接受新连接。
- `router_with_metrics()` 与 `router()` 行为一致，额外返回 `ApiMetrics`：`ws_active()` 为当前存活连接数，`ws_total()` 为累计接受连接数，用于泄漏观测。
- `HubBackend::subscribe()` 每次调用应返回新的接收者（`broadcast::Sender::subscribe()`）。本层在读取 `snapshot()` **之前**调用 `subscribe()`，避免“快照与订阅之间”漏事件。
- 库代码（`src/`）不含 `unwrap`、`expect`、`panic!`、`unreachable!`、`todo!`：绑定失败通过 `ApiError::Io` 返回；请求路径（路径参数、请求体、WS 帧）的错误全部转为 JSON 错误或正常结束连接，不因外部输入 panic。

### dwelld 集成示意

```rust
use std::sync::Arc;
use dwell_api::{serve, ApiConfig, HubBackend};
use tokio_util::sync::CancellationToken;

let cfg = ApiConfig { static_dir: Some("/opt/dwell/web".into()), ..ApiConfig::default() };
let shutdown = CancellationToken::new();
let backend: Arc<dyn HubBackend> = hub.clone(); // dwelld 的 Hub 实现 HubBackend
tokio::spawn(serve(backend, cfg, shutdown.clone()));
// Ctrl-C / SIGTERM 时：shutdown.cancel();
```

## REST 接口（前缀 `/api/v1`，全部 JSON）

| 方法 | 路径 | 请求 | 成功响应 | 备注 |
|---|---|---|---|---|
| GET | `/api/v1/health` | — | `200` `HealthBody` | 无需认证 |
| GET | `/api/v1/snapshot` | — | `200` `HomeSnapshot` 原样 | `home`、`devices`、`seq`、`server_time` |
| GET | `/api/v1/devices` | — | `200` `Device[]` | 按设备 id 排序（来自注册表 `BTreeMap`） |
| GET | `/api/v1/devices/{id}` | — | `200` `Device` | 未找到 `404 device_not_found`；`id` 含冒号，URL 中写 `mijia:lamp` 或 `mijia%3Alamp` 均可 |
| POST | `/api/v1/devices/{id}/commands` | `{"capability":"power","value":true,"msg_id":"可选"}` | `200` `Ack` | 语义失败仍返回 `Ack` JSON，但 HTTP 状态码按下表映射 |
| GET | `/api/v1/adapters` | — | `200` `AdapterHealth[]` | 供“生态接入”页 |
| GET | `/api/v1/ws` | WebSocket 升级 | `101` | 协议见下节 |

`HealthBody`：

```json
{"status":"ok","version":"0.1.0","uptime_ms":12345,"backend_ok":true}
```

`backend_ok` 来自 `backend.ping()`；`uptime_ms` 是 `serve()`/`router()` 构造状态以来的毫秒数。

### POST 指令

请求体（`Content-Type: application/json`）：

```json
{"capability":"power","value":true,"msg_id":"9d1f0c2e-3b6a-4d0e-9a11-0b0c0d0e0f10"}
```

- `capability`：必填字符串（见 `dwell_core::model::cap`，如 `power`、`brightness`、`color_temp`、`target_temp`、`mode`、`fan_speed`、`swing`、`position`）。
- `value`：必填任意 JSON 值（布尔/数字/字符串/对象均可，由适配器解释）。
- `msg_id`：可选字符串；缺省、`null` 或空白字符串时由服务端生成 UUID v4；提供非空值则原样透传到 `DeviceCommand.msg_id` 与 `Ack.msg_id`。
- 构造的 `DeviceCommand`：`{ msg_id, device_id: <路径 id>, capability, value, ts: dwell_core::now_ms() }`，随后 `backend.command(cmd).await`，把返回的 `Ack` 原样序列化。

成功响应示例：

```json
{"msg_id":"9d1f0c2e-3b6a-4d0e-9a11-0b0c0d0e0f10","device_id":"mijia:lamp","ok":true,"code":"ok","ts":1767160000123}
```

失败响应示例（HTTP `503`）：

```json
{"msg_id":"9d1f0c2e-3b6a-4d0e-9a11-0b0c0d0e0f10","device_id":"mijia:lamp","ok":false,"code":"offline","message":"device offline","ts":1767160000456}
```

`Ack` 字段：`msg_id`、`device_id`、`ok: bool`、`code: AckCode`（`ok|offline|unsupported|invalid|timeout|not_connected|adapter_error`）、`message`（可选，`None` 时省略）、`ts`（Unix 毫秒）。

### REST 状态码映射

| 情形 | HTTP 状态码 | 响应体 |
|---|---|---|
| `Ack.ok == true` | `200 OK` | `Ack` |
| `Ack.code == invalid` / `unsupported`（`ok=false`） | `422 Unprocessable Entity` | `Ack` |
| `Ack.code == offline` / `not_connected`（`ok=false`） | `503 Service Unavailable` | `Ack` |
| `Ack.code == timeout`（`ok=false`） | `504 Gateway Timeout` | `Ack` |
| `Ack.code == adapter_error`（`ok=false`） | `502 Bad Gateway` | `Ack` |
| 其余非 ok（`ok=false, code=ok` 这种矛盾回执） | `500 Internal Server Error` | `Ack` |
| 设备不存在（不调用后端 `command`） | `404 Not Found` | `{"error":"device_not_found","message":"..."}` |
| 非法 JSON / 缺必填字段 / 字段类型错 / 缺少 `Content-Type: application/json` | `400 Bad Request` | `{"error":"bad_request","message":"..."}` |
| 请求体超过 64 KiB（`MAX_BODY_BYTES = 65536`，恰好 64 KiB 允许） | `413 Payload Too Large` | `{"error":"payload_too_large","message":"..."}` |
| 未知 `/api/*` 路径（如 `/api/v1/nope`、`/api`） | `404 Not Found` | `{"error":"not_found","message":"..."}` |
| 已知路径但方法不允许（如 `DELETE /api/v1/devices`） | `405 Method Not Allowed` | `{"error":"method_not_allowed","message":"..."}` |
| 未启用静态托管时访问 `/` 等非 API 路径 | `404 Not Found` | `{"error":"not_found","message":"..."}` |

注意：`ok` 字段优先于 `code`——`Ack.ok == true` 一律 `200`，即使 `code` 异常。客户端应以 HTTP 状态码做传输层判断、以 `Ack.ok/code` 做业务判断。

## WebSocket 协议（`GET /api/v1/ws`）

- 标准 WebSocket 升级（axum `ws` feature），文本帧，JSON。无子协议、无认证（见“安全边界”）。
- 服务端顺序：先 `backend.subscribe()`，再 `backend.snapshot()`，再升级响应并发送首帧，保证首帧之后的事件不会漏。
- 每个连接一个独立 `tokio::spawn` 任务，持有自己的 broadcast 订阅者；慢客户端只会让自己落后（触发 `resync`），不会阻塞其他连接或 Hub 的广播。
- 任务在以下任一条件结束时退出并释放订阅者与 `ApiMetrics` 计数：客户端 Close、客户端断开/读错误、服务端 `shutdown` 取消、写端失败、广播 `Closed`。发送单帧有 10s 超时，超时视为对端失联并结束任务；shutdown 时先发 Close（最多等 200ms）再结束。

### 帧类型

1. 连接建立后的第一帧（必定是它）：

```json
{"type":"snapshot","snapshot":{"home":{"id":"home-1","name":"我的家","timezone":"Asia/Shanghai"},"devices":[...],"seq":12,"server_time":1767160000123}}
```

2. 之后每个 `RegistryEvent` **原样**序列化转发（`serde_json::to_string(&event)`，自带 `type` 标签）：

```json
{"type":"device_upserted","device":{"id":"mijia:lamp","home_id":"home-1","name":"书房台灯","device_type":"light","eco":"mijia","proto":"mips","online":true,"capabilities":["power","brightness"],"properties":{"on":true,"bri":80},"updated_at":1767160000000},"seq":13}
{"type":"device_removed","device_id":"mijia:plug-9","seq":14}
{"type":"state_changed","patch":{"device_id":"mijia:lamp","properties":{"bri":60},"ts":1767160000500,"source":"mips"},"seq":15}
{"type":"online_changed","device_id":"mijia:lamp","online":false,"ts":1767160000600,"seq":16}
{"type":"command_ack","ack":{"msg_id":"...","device_id":"mijia:lamp","ok":true,"code":"ok","ts":1767160000700}}
```

（`device` 内可选字段 `room_id`、`subtype`、`model`、`firmware` 为 `None` 时省略；`patch.source` 为 `None` 时省略。）

3. 落后补偿：当本连接的广播接收者跟不上（`RecvError::Lagged(n)`，即环形缓冲中 `n` 条事件已被覆盖）时，服务端发送：

```json
{"type":"resync","skipped":284}
```

随后继续转发仍在缓冲中的事件。客户端收到 `resync` 应重新 `GET /api/v1/snapshot`（或重连 WS 取首帧快照）做全量对齐，并用 `seq` 判断新旧。`n` 是本次被丢弃的条数（`u64`）。

4. 客户端 → 服务端（可选）：

| 客户端发送 | 服务端行为 |
|---|---|
| 文本帧 `ping`（精确匹配） | 回文本帧 `pong` |
| 其他文本帧、二进制帧、Ping/Pong 控制帧 | 忽略（Pong 由底层自动处理） |
| Close 帧 / 断开 | 正常结束任务 |

## 静态资源托管

- `cfg.static_dir = Some(dir)` 且 `dir` 是已存在目录：在 `/` 挂载 `tower_http::services::ServeDir`：
  - 目录路径 → 其下 `index.html`；
  - 无扩展名路径 → 先尝试补 `.html`（如 `/about` → `about.html`）；
  - 其余未命中 → 回落 `index.html`（支持前端 SPA 路由，如 `/rooms/living`）。
- `/api` 与 `/api/v1` 路由优先于静态资源；`/api/*` 下的未命中**不会**回落到 `index.html`，而是 JSON `404 {"error":"not_found"}`。
- `static_dir = Some(dir)` 但 `dir` 不存在（或不是目录）：仅 `tracing::warn!`，不失败，`/` 返回 JSON 404。
- `static_dir = None`：不托管静态资源。

## 中间件与限制

| 中间件 | 行为 |
|---|---|
| 请求日志（最外层） | `tracing::info!(method, path, status, latency_ms, "api request")`；只记方法、路径（不含查询串）、状态码、耗时，不打印请求体/响应体/请求头 |
| CORS | `cors_permissive=true`：`tower_http::cors::CorsLayer::permissive()`，允许任意来源（`*`）、方法与请求头，自动响应 `OPTIONS` 预检（含 `Content-Type`）；`false`：不添加 CORS 头 |
| 请求体上限 | `DefaultBodyLimit::max(65536)`，仅作用于 `/api`；超限 `413` JSON 错误；静态资源不受此限 |
| 认证 | 无（M1 边界，见下） |

日志不会输出设备属性值、指令值或任何令牌；`Ack.message` 只回给调用方，不写入日志。

## 调试

启动（由 `dwelld` 在 8787 端口提供；默认绑定 `0.0.0.0:8787`）：

```bash
curl -s http://127.0.0.1:8787/api/v1/health | jq
curl -s http://127.0.0.1:8787/api/v1/snapshot | jq '.seq, (.devices|length)'
curl -s http://127.0.0.1:8787/api/v1/devices | jq '.[].id'
curl -s http://127.0.0.1:8787/api/v1/devices/mijia:lamp | jq
curl -s http://127.0.0.1:8787/api/v1/adapters | jq

# 控制指令（-i 看 HTTP 状态码；语义失败时 body 仍是 Ack）
curl -i -X POST http://127.0.0.1:8787/api/v1/devices/mijia:lamp/commands \
  -H 'Content-Type: application/json' \
  -d '{"capability":"power","value":true,"msg_id":"demo-1"}'

# 错误示例
curl -i -X POST http://127.0.0.1:8787/api/v1/devices/mijia:lamp/commands \
  -H 'Content-Type: application/json' -d '{"capability":"power"}'          # 400 bad_request
curl -i http://127.0.0.1:8787/api/v1/devices/not:exist                      # 404 device_not_found
curl -i -X POST http://127.0.0.1:8787/api/v1/devices/mijia:lamp/commands \
  -H 'Content-Type: application/json' -d "{\"capability\":\"power\",\"value\":\"$(head -c 70000 /dev/zero | tr '\0' 'a')\"}"  # 413

# CORS 预检
curl -i -X OPTIONS http://127.0.0.1:8787/api/v1/devices/mijia:lamp/commands \
  -H 'Origin: http://localhost:5173' -H 'Access-Control-Request-Method: POST' \
  -H 'Access-Control-Request-Headers: content-type'
```

WebSocket 调试：

```bash
# websocat（推荐，-t 文本帧）
websocat -t ws://127.0.0.1:8787/api/v1/ws
# 连接后立即打印 snapshot 帧；在另一终端触发设备变化/指令即可看到事件帧；输入 ping 回车得到 pong。

# wscat（Node）
npx wscat -c ws://127.0.0.1:8787/api/v1/ws
# 输入 ping 回车 → pong；Ctrl-C 断开。

# 局域网其他设备：把 127.0.0.1 换成 Hub 的局域网 IP（如 192.0.2.10:8787）。
```

## 安全边界与后续

- **M1 无认证**：本服务面向受信任局域网（家庭内网），不提供认证/授权；CORS 默认放开、绑定 `0.0.0.0:8787` 都是为了局域网内前端原型直连。任何能访问该端口的设备都可以读取设备状态并下发控制指令。
- **远程访问必须经隧道**：不要把 8787 直接端口映射到公网。远程访问须经 WireGuard/Tailscale 等 VPN，或由反向代理（Caddy/Nginx）终止 TLS 后转发；TLS 不在本 crate 内实现（明文 HTTP/WS）。
- **后续（M2+）**：配对令牌（`Authorization: Bearer` 或一次性配对码换取长期令牌，WS 握手校验）、按来源限流、审计日志、可选 mDNS 发现；HTTPS/WSS 由隧道或反代终止。
- 本层不记录请求体与令牌；`tracing` 日志仅含方法/路径/状态/耗时。

## 测试与质量门槛

```bash
cd hub && source ./env.sh
cargo test -p dwell-api
cargo clippy -p dwell-api --all-targets -- -D warnings
cargo fmt -p dwell-api -- --check
```

当前结果（2026-12-31，重复 5 次稳定）：

- `cargo test -p dwell-api`：**32 passed / 0 failed**
  - 单元测试 `src/lib.rs`：2（`config` 默认值、`Ack→HTTP` 映射表）
  - `tests/rest.rs`：16（health、snapshot、devices 列表/单查/404、adapters、默认 trait 实现、非法 JSON/缺字段/错类型/错 Content-Type 400、超限与边界 413、command 成功与命令字段、msg_id 透传/自动生成/空串生成、全部错误码映射、设备不存在 404 且后端未被调用、未知路由 404/405、CORS 开/关、`Arc<dyn HubBackend>` 由任意拥有者构造）
  - `tests/ws.rs`：7（首帧 snapshot 含既有设备、五类事件逐字段到达、小容量广播触发 `resync` 后继续流、多客户端同时在线均收到、慢客户端不阻塞其他客户端、ping/pong/忽略其他文本/Close、断开后服务端任务清理无泄漏）
  - `tests/static_dir.rs`：3（index/资源/`.html` 补全/SPA 回落与 `/api` 优先、目录缺失仅禁用静态、无 index 时仍服务已有文件）
  - `tests/serve.rs`：3（cancel 后 1s 内返回、带打开的 WS 时 cancel 后 1s 内返回且客户端观察到关闭、端口占用返回 `ApiError::Io`）
  - doctest：1（`lib.rs` 模块文档示例编译）
- `cargo clippy -p dwell-api --all-targets -- -D warnings`：通过（0 warning）。
- `cargo fmt -p dwell-api -- --check`：通过。

测试实现要点：`tests/common/mod.rs` 的 `FakeBackend` 持有真实 `dwell_core::registry::DeviceRegistry`（可设小广播容量）、记录收到的 `DeviceCommand`、返回预设 `Ack`；REST 用 `tower::ServiceExt::oneshot`；WS 与 `serve()` 用 `127.0.0.1:0` 真实端口 + `tokio-tungstenite` 客户端；`router_with_metrics()` 的 `ws_active()` 用于断言断开后服务端任务已退出。
