# 栖居 Dwell-Hub · 多生态智能家居

一套**本地优先、跨生态**的全屋智能方案：一个跑在家庭小主机上的 Rust 中枢 `dwelld`，把米家、美的、格力的设备与 ONVIF / RTSP / GB/T 28181 摄像头收进同一套物模型，通过局域网 REST + WebSocket 提供给三端自适应前端。本地协议可达的设备，开关灯、调空调的链路不经过云；只有小米 `specV2Access=false` 的设备（如部分空调伴侣）由小米云端 MIoT 属性接口兜底。

- 英文名 **Dwell-Hub**，中文名 **栖居**；crate 统一 `dwell-*`，守护进程 `dwelld`，环境变量 `DWELL_*`。
- 前端只以**实时模式**运行：设备、场景、自动化、安防、消息全部来自中枢；页面不内置演示数据，未连接中枢时只显示连接引导并每 10 秒重试。

---

## 1. 能力总览

### 设备接入（局域网直连为主，验证状态如实标注）

| 生态 | 实现 | 能力边界与验证状态 |
|---|---|---|
| 小米米家 | 中枢本地：MIPS TLV + mTLS MQTT 5 + mDNS + `proxy/*`；Wi-Fi 设备 miIO 局域网直连（UDP 54321）；云端兜底：MIoT 属性 `get`/`set` | 有中枢网关时 `specV2Access=true` 的设备走本地读写与推送；没有中枢网关或设备不支持中枢直连时进入云端模式，其中云端下发了局域网 IP 与 token 的 Wi-Fi 设备优先走 miIO 本地读写（无需网关），其余走小米云 MIoT 属性读写。miIO 已在本机对真实 Wi-Fi 开关完成握手与属性读取验证，不可达或超时的设备自动回退云端。不支持蓝牙单点、红外、虚拟设备。OAuth、证书签发、mTLS、设备同步已用真实账号与中枢验证；云端兜底已用真实空调伴侣验证读写。 |
| 美的美居 | M-Smart v3：TCP 6444 握手（0x8370 帧）、AES-256-CBC 会话、5a5a 数据包 | 已实现空调 AC、电热水器 E2、燃气热水器 E3 的协议与适配器。真实设备验证到连接与状态读取（AC、E2），写控制与 E3 尚未真机验证。检测到 TLS / 5a5a 新固件通道时明确报 `Unsupported`（仅云控，未实现）。 |
| 格力+ | UDP 7000：V1 AES-ECB / V2 AES-GCM，扫描、轮询、控制、`bind` | 云登录与设备列表拉取已用真实账号验证，局域网扫描能解析回包；V2 `bind`、轮询与真机控制仅有 Mock / 协议层验证，尚未真机验证。新固件关闭 UDP 7000（仅云 MQTT）时本地不可控。 |
| ESP32 / ESP8266 自研设备 | `dwell-diy`：统一 JSON 协议（`GET /api/dwell/v1/state`、`POST /api/dwell/v1/command`，Bearer 配对 token），HTTP 轮询状态、能力声明、命令下发 | 适配器与 API 带 Mock 单测，**未用真实硬件验证**；MQTT 仅保留配置字段，未实现 MQTT 收发；前端「添加设备 → ESP32 / ESP8266 自研设备」可配对、测试与删除。 |
| 能源计量 | `dwell-energy`：手工 / 本地导入（JSON 数组或 CSV 文本），按日 / 月汇总用电、水、气与费用 | **不伪造实时读数**：国网 / 南网 / 水 / 燃气无公开个人 API，只做手工或从本地计量文件导入；前端能源页展示导入表单、SVG 图表与数据来源标注，无数据时显示真实空态。 |
| IPC 摄像头 | `dwell-camera`：ONVIF / RTSP / GB/T 28181（平台侧） | **仅协议栈与回环测试，未用真实摄像头验证。** 支持 H.264 直出 fMP4 预览与 60 秒分段录像、ONVIF 抓图/云台/预置位/PullPoint、RTSP PCMU 对讲、国标注册与报警通知；添加/编辑页可选主码流/子码流或指定 ONVIF profile，并可配置录像、抓图与高级连接参数；H.265 需主机安装 ffmpeg 转码；不含 NVR 整机、按时间段检索录像、国标语音广播与订阅式通知。 |

### 账号绑定（App 内「我的 → 账号绑定」）

- **小米米家**：官方 OAuth 授权（内置与 Home Assistant `xiaomi_home` 相同的公共客户端，可用 `DWELL_XIAOMI_*` 覆盖）→ 云端签发 Ed25519 客户端证书 → 挂载 mTLS 适配器；后台自动续期并轮换令牌/证书。
- **格力+ / 美的美居**：云登录只用于拉取设备列表与本地控制密钥；绑定后自动做局域网发现（WSL NAT 下经 Windows 宿主 `powershell.exe` 定向广播 + `/24` 单播探测）。默认不保存密码，勾选自动续期才把密码加密写入 vault。
- **凭据安全**：SQLite 中的凭证使用 XChaCha20-Poly1305 静态加密，主密钥来自 `DWELL_MASTER_KEY`（64 位十六进制）或 `<data_dir>/master.key`（0600）。密钥与数据库同机存放，只防「只拿到数据库文件」的场景。

### 家庭中枢应用层

- **统一物模型与设备影子**：设备状态、在线状态、能力清单；REST + WebSocket 实时推送（`state_changed` / `online_changed` / `device_upserted` / `device_removed` / `command_ack` / `app_changed`）。
- **场景**：按动作顺序逐设备下发，返回真实回执统计，未接入或离线设备记为 `skipped`。
- **自动化**：「当…且…就…」规则，本地定时（10 秒检查、5 分钟补触发宽限）与传感器上升沿触发，支持生效时段；执行记录落库。
- **安防与消息**：在家 / 外出 / 撤防三态持久化；门磁、烟感、燃气、水浸告警与设备离线/恢复、自动化执行都会生成消息（最多保留最近 200 条）。

### 摄像头（`dwell-camera`）

- **ONVIF**：WS-Discovery、设备信息、媒体配置、取流/抓图地址、云台方向与变倍、预置位增删转、PullPoint 移动侦测事件。
- **RTSP**：TCP 交织、Basic/Digest 鉴权、RFC 6184 H.264 解包（单 NAL / STAP-A / FU-A）、PCMU 音频回传通道（对讲）。
- **GB/T 28181（平台侧）**：内置 SIP 服务（UDP 5060），处理 REGISTER 摘要鉴权、MESSAGE（Keepalive / Catalog / DeviceInfo / Alarm）、INVITE 点播与 BYE，PS/RTP 解复用 H.264。
- **实时预览**：H.264 直接转封装为 fMP4 供浏览器 MSE 播放；H.265 在主机装有 ffmpeg（`DWELL_FFMPEG` 或 `PATH`，需带 libx264）时自动转码。
- **录像与回放**：60 秒分段 fMP4 写入 `<data-dir>/recordings/<id>/`，索引 `index.json`，重启后可回放下载；**未做**容量上限与自动清理。
- **语音对讲**：浏览器采集麦克风 → 8 kHz G.711 μ-law → WebSocket → RTSP 回传通道（仅 PCMU）。
- **移动侦测**：ONVIF PullPoint 与国标 Alarm 通知，按摄像头 10 秒节流生成安防消息并推送前端。

### 前端（手机 / 平板 / 电脑三端自适应）

- 首页、房间、设备列表、设备详情（灯光 / 空调 / 热水器 / 窗帘 / 插座 / 开关 / 传感器 / 摄像头）、智能（场景与自动化）、安防、能源、消息中心、我的、家庭管理、生态接入、账号绑定、添加设备、摄像头实时页。
- 摄像头实时页：实时画面、云台、预置位、多通道切换、录像列表与回放、按住说话对讲、重新探测、编辑配置与切换码流；添加/编辑页按协议卡片与分区表单重构。
- 设备列表：按规范化房间名自动合并不同生态的同名房间；设备卡片展示在线状态、类型/品牌/房间标签、状态摘要与按类型区分的快捷操作（灯光亮度、空调温度步进、多路开关分路、窗帘进度条、传感器电量）。
- 能源页如实显示「用电计量尚未接入」，不展示示例数字；NVR 整机、录像按时间段检索尚未接入。
- 飞牛网关模式下按飞牛账号区分身份：管理员拥有全部权限；普通成员由管理员在「家庭管理 → 飞牛成员权限」设为禁止访问 / 只读 / 可控制设备，只读成员页面不显示控制入口，后端同时校验写操作。
- 首次配置引导：全新安装且没有设备、账号、摄像头时弹出三步引导（欢迎 → 家庭信息与自动更新开关 → 完成），已有数据的升级用户不受影响。
- 系统更新页（我的 → 系统更新）：当前版本、检查更新、更新说明、下载进度、自动更新开关与完整更新记录。

---

## 2. 架构

```
 浏览器（手机 / 平板 / 电脑，三端自适应，仅实时模式）
        │  HTTP REST /api/v1/*      WebSocket /api/v1/ws
        ▼
┌──────────────────────────── dwelld ────────────────────────────┐
│  dwell-api    axum 路由 / WS 广播 / 静态托管 / 网关身份与成员权限    │
│  dwelld::Hub  设备影子 ← 事件泵 ← 适配器      命令 → 适配器        │
│               └─ 持久化：dwell-store（SQLite WAL + 凭证加密）      │
│  dwell-xiaomi  中枢 MIPS/mTLS/MQTT5 + 云端 MIoT 属性兜底          │
│  dwell-midea   M-Smart v3：TCP 6444 / 0x8370 帧 / AES-CBC / 5a5a │
│  dwell-gree    UDP 7000：V1 AES-ECB / V2 AES-GCM，轮询 + 命令     │
│  dwell-account 小米 OAuth / 格力+ / 美的美居云登录与密钥拉取        │
│  dwell-camera  ONVIF / RTSP / GB28181 / fMP4 转封装 / 录像 / 对讲  │
│  dwell-sim     回环模拟网关（仅 --sim；用真实协议栈连它）           │
└─────────────────────────────────────────────────────────────────┘
```

## 3. 快速开始

```bash
cd hub && source ./env.sh            # 加载本地工具链（rustc/cargo 1.101 + conda gcc）
cargo build -p dwelld --offline

# 模拟家居（6 台模拟设备：米家台灯/灯控/门窗、美的空调/热水器、格力空调）
./target/debug/dwelld --sim
# 浏览器打开 http://localhost:8787/
```

- 默认监听 `127.0.0.1:8787`；`--bind 0.0.0.0:8787` 可让局域网访问，但**独立 TCP 模式不做身份校验、无 TLS，只应在可信局域网使用**。装在飞牛 fnOS 上时由统一网关鉴权（见下文「飞牛 OS 安装与版本发布」）。
- `--sim` 时 `/api/v1/health` 返回 `simulated:true`，页面标注「模拟中枢 · 非真机」。
- Windows 可双击 `start-hub.cmd`（默认通过 WSL 发行版 `Ubuntu` 的 `/root/dwell-hub/scripts/serve-sim.sh` 启动，可用环境变量 `DWELL_HUB` 覆盖路径）。

### 真机模式

```bash
# 1) 生成配置模板 hub/hub.json（0600，已被 .gitignore 忽略）
node hub/scripts/real-doctor.mjs --init
# 2) 按 docs/真机接入清单.md 填写；离线校验字段/证书
node hub/scripts/real-doctor.mjs --no-network
# 3) 带网络探测（证书链、mTLS、TCP 可达性、端口占用）
node hub/scripts/real-doctor.mjs
# 4) 启动
cd hub && ./target/release/dwelld --config hub.json
```

- 数据目录（`--data-dir` 或配置 `data_dir`，默认 `./data`）：`dwell.db` 与 `master.key`（0600）。**备份/迁移时两者一起带走**。
- 只配置哪个生态就只启动哪个适配器；某个生态初始化失败只记 `warn` 并跳过。推荐直接在网页「我的 → 账号绑定」里绑定小米米家 / 格力+ / 美的美居，无需手写密钥。
- 摄像头无需写进 `hub.json`，在「安防 → 添加摄像头」或 `POST /api/v1/cameras` 添加，配置存中枢本地。
- 常见环境变量：`DWELL_MASTER_KEY`、`DWELL_FFMPEG`、`DWELL_STATIC_DIR`、`DWELL_BIND`、`DWELL_ROOT`、`DWELL_XIAOMI_*`、`DWELL_GREE_API_BASE`、`DWELL_ACCOUNT_RENEW_TICK_SECS`、`DWELL_GATEWAY_SOCKET`、`DWELL_GATEWAY_PREFIX`、`DWELL_PLATFORM`。

## 4. 接口速览

统一前缀 `/api/v1`，JSON。完整说明见 [`hub/README.md`](hub/README.md)。

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/health` · `/snapshot` · `/devices` · `/devices/{id}` | 健康检查、全量快照、设备列表、单台设备 |
| GET / POST | `/setup`、`/setup/complete` | 首次配置引导状态；提交家庭名称、时区、自动更新开关 |
| GET / POST / PUT | `/update`、`/update/check`、`/update/apply`、`/update/settings`、`/update/changelog` | 在线更新状态、手动检查、下载校验并安装、自动更新开关与内置更新线路选择、内置更新记录 |
| GET | `/auth/me` | 当前访问身份：来源、uid、用户名、是否管理员、成员策略与可执行权限 |
| GET / PUT | `/access` | 查看 / 设置普通飞牛成员的访问策略（`denied` / `readonly` / `control`，仅管理员可写） |
| GET | `/adapters` | 各生态适配器连接状态 |
| POST | `/devices/{id}/commands` | 下发能力命令，同步返回 `Ack` |
| WS | `/ws` | 首帧 `snapshot`，随后推送 `RegistryEvent`，慢消费者收到 `resync` |
| GET / PUT / DELETE | `/app`、`/app/scenes/{id}`、`/app/automations/{id}`、`/app/security`、`/app/messages` | 场景、自动化、安防模式、消息已读/清空 |
| GET / POST / DELETE | `/accounts`、`/accounts/{ecosystem}/bind`、`/accounts/xiaomi/oauth/start\|complete`、`/accounts/{ecosystem}/renew` | 账号绑定与续期 |
| GET / POST / DELETE | `/cameras`、`/cameras/{id}`、`/cameras/{id}/refresh`、`/cameras/discover`、`/cameras/gb` | 摄像头管理与发现 |
| GET / POST | `/cameras/{id}/snapshot`、`/ptz`、`/presets`、`/presets/{token}/goto`、`/recording`、`/recordings`、`/recordings/{segment}/file` | 抓图、云台、预置位、录像与回放 |
| GET / WS | `/cameras/{id}/live?channel=…`、`/cameras/{id}/talk` | fMP4 实时预览、G.711 μ-law 语音对讲 |

应用层校验失败返回 `422`，不存在返回 `404`，摄像头不支持的操作返回 `501`，连接/鉴权/协议失败返回 `502`。

**网关模式**（`--gateway-socket` 或 `DWELL_PLATFORM=fnos`）：只监听 Unix Socket、不开放 TCP；对外路径统一带前缀 `/app/dwellhub`（`/app/dwellhub` 308 到 `/app/dwellhub/`），身份取自飞牛网关注入的 `X-Trim-Userid` / `X-Trim-Username` / `X-Trim-Isadmin`，不读取客户端自报的用户 id。无身份返回 `401`，策略不允许返回 `403`。普通成员只读可访问快照、设备、应用状态与 WS；可控制设备额外允许下发命令、执行场景、切换安防与标记消息已读；账号绑定、摄像头管理、系统更新、成员策略仅管理员可用。

### 飞牛 OS 安装与版本发布

- **应用包**：`scripts/build-fnos.sh` 用官方 `fnpack` 构建标准 `dist/dwellhub_<版本>_x86.fpk`（外层含 `app.tgz`、`cmd/`、`config/`、`wizard/`、`manifest`）。包内 `dwelld` 以 **x86_64-unknown-linux-musl 静态链接**（`static-pie`，不依赖目标机 glibc 版本，构建需要 `musl-gcc` 与对应 Rust 标准库，可用 `DWELL_MUSL_CC` 指定编译器）；构建脚本优先用 `DWELL_FNPACK` 或 PATH 中的 `fnpack`，都没有时自动下载并校验 fnpack 1.3.3。版本号为 `年份.月日.当日第几次修改`（本版 `2027.102.2`，1 月 2 日 → `102`）：Cargo、应用内展示与 fnOS manifest 使用同一三段整数版本。安装后由 `cmd/main` 守护 `dwelld`，数据位于应用数据目录（`TRIM_PKGVAR`）；卸载脚本会停止并清理残留进程，删除应用数据目录中的数据库、密钥、配置、日志与更新缓存（升级走 `upgrade_init` / `upgrade_callback`，不会触发卸载清理）。
- **飞牛账号认证**：应用声明 `gatewayPrefix=/app/dwellhub`、`gatewaySocket=app.sock`、`allUsers=true`，由飞牛统一网关校验登录态并注入 `X-Trim-*` 身份头，应用不保存飞牛密码、也不提供独立注册登录。管理员在页面「家庭管理 → 飞牛成员权限」或 `PUT /api/v1/access` 设置普通成员策略；默认只读。只有显式设置 `DWELL_FNOS_BIND` 时才改回 TCP 监听。
- **版本号**：`年份.月日.当日第几次修改`，如 `2027.102.1`（2027-01-02 当天第 1 次）。`dwelld --version`、`/api/v1/health`、页面与 fnOS manifest 使用同一版本号；同一天多次发版只保留最新一个 Release。
- **发布**：先在 `CHANGELOG.md` 顶部写 `## [新版本号] - 日期` 说明，改 `hub/Cargo.toml` 的 workspace 版本，提交后执行 `GITHUB_TOKEN=… scripts/release.sh`。脚本会上传 `dwell-hub-<版本>-linux-x86_64.tar.gz`、`.sha256`、`.fpk`、`.sha256`，把 CHANGELOG 小节作为 Release 说明；新版本上传成功后会删除同一天更早的 Release 与 `v*` 标签（同一天多次发布只保留最新一次），不同天的历史版本继续保留。
- **自动更新**：默认开启，启动 20 秒后首次检查、此后每 6 小时一次；发现新版本自动下载、校验 SHA-256、替换二进制与前端资源并重启（飞牛包内以退出码 75 通知守护进程拉起）。GitHub API 匿名限流时回退到 `releases/latest` 跳转与原始 `CHANGELOG.md`。

## 5. 目录结构

```
index.html                  前端入口（由 dwelld 托管在 /）
assets/css/                 tokens / app / responsive：暖白底 + 松绿主色，三端断点
assets/js/
  data.js                   状态层：生态、类型、房间预设与动作（不含演示数据）
  bridge.js                 中枢桥接：健康探测、快照/WS 同步、命令队列、离线状态
  registry.js               模块注册表：路由、底部 Tab、侧栏、我的菜单、安防入口的唯一来源
  core/ui.js                共享 UI 工具：转义、图标、富设备行、消息行
  views/                    每页一模块：home / room / devices / device / camera / smart / security /
                            energy / messages / me / accounts / family / ecosystems / add
  nvr.js                    NVR 录像中心模块：实时网格、24h 时间轴、事件、录像设置
  remote-live.js            远程访问模块：自托管 relay 配置与状态
  cameras-live.js           摄像头实时能力：MSE 预览、云台、预置位、添加表单
  onboarding.js             首次配置引导 + 系统更新页（注册 update 模块）
  app.js                    路由解析、渲染、事件委托、弹层/toast（不硬编码任何页面）
assets/css/onboarding.css   引导与更新页样式
fnos/dwellhub/              飞牛 OS 原生应用包源：manifest、图标、cmd/* 生命周期、wizard/*、config/*
scripts/
  build-fnos.sh             构建 release 二进制 → .fpk 与独立更新包 + SHA-256（输出到 dist/）
  release.sh                校验 CHANGELOG → 构建 → 打 tag → 创建 GitHub Release 并上传产物
CHANGELOG.md                更新日志；每次发布新增 `## [版本号] - 日期` 一节，即 Release 说明
hub/
  Cargo.toml                workspace（10 个 crate）
  crates/
    dwell-core              统一物模型、Adapter 契约、DeviceRegistry、应用层模型
    dwell-store             SQLite WAL 持久化 + XChaCha20-Poly1305 凭证 vault
    dwell-xiaomi            小米中枢 MIPS 协议与适配器
    dwell-midea             美的 M-Smart v3 协议与适配器
    dwell-gree              格力 UDP V1/V2 协议与适配器
    dwell-account           小米 OAuth / 格力+ / 美的美居云账号与密钥拉取
    dwell-camera            ONVIF / RTSP / GB/T 28181 / fMP4 / 录像 / 对讲
    dwell-api               REST + WS + 静态托管（HubBackend trait）
    dwell-sim               回环模拟网关
    dwelld                  守护进程：CLI、装配、持久化、调度、优雅退出
  scripts/                  real-doctor.mjs、e2e-sim.mjs、serve-sim.sh
  README.md                 中枢 API、账号绑定、摄像头、已知缺口、风险清单
docs/
  服务端设计.md             服务端边界、数据模型、接口设计
  真机接入清单.md           真机接入步骤与验收顺序
  rust团队.md               团队分工与契约
tools/                      前端冒烟/交互回归/宽屏巡检/截图脚本（访问运行中的中枢）
```

## 6. 验证

```bash
cd hub && source ./env.sh
cargo test --workspace --offline          # 399 passed, 0 failed, 2 ignored
cargo clippy --workspace --all-targets -- -D warnings
cargo build --release -p dwelld

# 端到端（模拟家居，需先构建 release 或指定二进制路径）
node scripts/e2e-sim.mjs target/release/dwelld
```

前端检查脚本默认访问 `http://127.0.0.1:8787/index.html`（可用 `DWELL_URL` 覆盖），需先启动中枢：

```bash
node tools/smoke.mjs      # 全路由：JS 异常、横向溢出、缺失图标
node tools/interact.mjs   # 真实触摸交互回归
node tools/audit.mjs      # 模板用到但 CSS 未定义的 class
node tools/wide.mjs       # 宽屏巡检
```

### 远程访问（自托管反向中继，跨局域网）

没有公网 IP 的家庭中枢可通过自托管 relay 从外网访问：公网服务器运行 `dwell-relay --bind 0.0.0.0:8790 --token <强随机串>`（可选 `--hub-id`，或环境变量 `RELAY_BIND`/`RELAY_TOKEN`/`RELAY_HUB_ID`），开放端口并**强烈建议用 Caddy/Nginx 反代 HTTPS**；中枢在「我的 → 远程访问」填写 relay 地址（反代后的 HTTPS 地址）、hub_id、token 并启用（也可用 hub.json `remote_access` 段或 `DWELL_RELAY_URL`/`DWELL_RELAY_TOKEN`/`DWELL_RELAY_HUB_ID`），保存后主动出站长轮询 relay。之后用返回的远程访问地址 `https://<relay>/<hub_id>/` 打开前端即可控制与刷新。配置/状态接口：`GET/PUT /api/v1/remote-access`（GET 永不回显 token，只返回 `token_set`）。当前只转发 REST，**WebSocket 暂不转发**：远程模式下前端自动降级为每 3 秒 REST 轮询（状态栏提示「远程中继」，控制与刷新可用，状态同步有数秒延迟）。**relay token 即控制权**，务必使用强随机值并只经 HTTPS 传输；relay 只做转发，不存储业务数据。详见 [`hub/README.md`](hub/README.md) 第 5.1 节。

## 7. 已知边界

- **认证依赖飞牛统一网关**：网关模式下应用只监听 Unix Socket，身份完全来自网关注入的 `X-Trim-*` 头，没有自己的密码体系；独立 TCP 模式仍不做身份校验、无 TLS，只适合可信局域网。远程访问不要把 8787 直接映射公网。
- **网关接入验证范围**：已用真实 Unix Socket + 模拟 `X-Trim-*` 头的网关代理验证路由、身份、只读/可控制/禁止访问矩阵与前端页面；尚未在真实飞牛 fnOS 设备上经官方网关端到端验证（`app/ui/config` 与网关转发细节以实际系统版本为准）。
- **能源计量未接入**：只有热水器上报 `power_w`，没有真实电量统计，能源页如实显示未接入。
- **摄像头未经真实 IPC 硬件验证**：协议栈由单元/集成测试与回环覆盖；厂商 ONVIF 方言、H.265 转码延迟、RTSP 回传通道兼容性、国标注册网络可达性待真机核对。NVR 整机、按时间段检索录像、国标语音广播未接入。
- **账号验证范围**：小米 OAuth / 证书签发 / mTLS / 设备同步与属性读取已在真实账号与真中枢验证；美的云登录、密钥拉取、局域网发现与部分设备连接已验证；格力云登录与设备列表已验证，真机控制仍待验证。自动续期到期轮换与长期稳定性待观察。
- **适配器离线测试主要基于回环模拟网关**：模拟网关通过 ≠ 全型号真机验证通过；各 crate README 有逐条 `UNVERIFIED` 清单。
- **只实现三生态**：不含涂鸦、水星私有云协议、ESP32 自研设备；不含推送；米家不支持蓝牙单点、红外、虚拟设备与多模网关路径；格力不做云 MQTT/红外；美的定时器等未做。
- **自动化**：触发器只有定时与传感器属性比较，不支持安防模式变化、地理围栏、延时/多条件组合；进程关闭期间错过的规则不会补跑。
- **前端**：成员策略只区分管理员 / 普通成员三档，不含邀请与更细的按房间、按设备授权；添加设备虚拟配网仍是原型交互；页面不提供离线演示模式。
- **在线更新**：系统更新页内置可选线路（智能选择 / GitHub 官方直连 / gh-proxy.com / gh-proxy.org / ghproxy.net 仅加速下载），智能模式检查与下载逐条回退，线路依赖对应反代服务可用。独立部署（x86_64 Linux）使用 tar.gz 更新包替换程序与前端资源，系统需有 `tar`。飞牛 fnOS 原生应用（`DWELL_PLATFORM=fnos`）在应用内检查、下载并校验官方 `.fpk`，再调用飞牛官方 `appcenter-cli install-fpk <包路径>` 交给应用中心安装/升级；应用会等待已安装 manifest 的版本变为目标版本后才重启，不自行替换程序或提前拉起旧进程。该命令通过飞牛 RPC broker 通信，因此 fnOS 包使用 `run-as: root`（普通包用户访问 `/run/trim_app_cgi/rpcbroker` 会被拒绝）。`.fpk` 由官方 `fnpack build --nosign` 生成，属本地调试用的未签名包：手动安装时系统可能提示“未经验证应用”，属正常现象；正式上架飞牛应用中心需用开发者证书签名。

## 8. 相关文档

- [`hub/README.md`](hub/README.md)：中枢 REST/WS 接口、账号绑定、摄像头能力与限制、验证数据、风险清单
- [`docs/真机接入清单.md`](docs/真机接入清单.md)：体检工具、三生态与摄像头接入步骤、验收顺序
- [`docs/接入扩展方案.md`](docs/接入扩展方案.md)：能源（国网/南网/水电燃气边界与本地计量）、ESP32/ESP8266 自研设备协议、NVR 能力对照与分阶段方案
- [`docs/服务端设计.md`](docs/服务端设计.md)：服务端边界、数据模型、接口设计提案
- [`docs/rust团队.md`](docs/rust团队.md)：模块分工与契约
- 各协议 crate 的 `README.md`：协议出处、能力映射、`UNVERIFIED` 清单

## 9. 命名与兼容

- 中文名「栖居」，英文名 **Dwell-Hub**；crate `dwell-*`，守护进程 `dwelld`，数据库 `dwell.db`，环境变量 `DWELL_*`。
- 凭证 vault 的 AAD 前缀已改为 `dwell-store:secret:v1:`；旧版本写入的密文解密时会回退到旧前缀 `qiju-store:secret:v1:`，无需迁移数据即可继续读取。
- 旧环境变量 `QIJU_*` 不再读取，请改用 `DWELL_*`。
