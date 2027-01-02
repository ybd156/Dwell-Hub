# 栖居中枢 `dwelld`

本地优先的智能家居 Hub：一台家庭内的小主机跑一个进程，把**米家（小米中枢网关）/ 美的 / 格力**的设备收进同一套物模型，对 App 暴露局域网 REST + WebSocket。本地协议可达的设备，控制链路不经过云；小米 `specV2Access=false` 的设备（如部分空调伴侣）由云端 MIoT 属性接口兜底。

> **当前状态（2026-12-31）**：设备链路（协议栈、适配器、设备影子、持久化、HTTP/WS 接口、守护进程）与应用层（场景、自动化、安防、消息）均已实现并通过测试；应用层由中枢本地持久化到 SQLite 并执行。真机模式支持在 App 内**绑定小米米家、格力+、美的美居账号**：小米米家走官方 OAuth 授权，云端签发 Ed25519 客户端证书并自动续期；格力/美的登录云端只用于拉取设备列表与本地控制密钥。凭据写入加密 vault，不勾选自动续期时不保存密码（小米续期会自动保存并轮换令牌/证书）。账号登录、密钥拉取与局域网自动发现已在真实账号与部分真机设备上验证；适配器协议栈的离线测试仍主要基于回环模拟网关，真机长期稳定性与自动续期到期轮换仍需观察，见第 7 节。

## 1. 架构

```
 App（浏览器原型 / 后续小程序）
        │  HTTP  REST /api/v1/*      WebSocket /api/v1/ws
        ▼
┌──────────────────────────── dwelld ────────────────────────────┐
│  dwell-api   axum 路由 / WS 广播 / 静态托管 / 网关身份与成员权限 │
│  dwelld::Hub 设备影子 ← 事件泵 ← 适配器       命令 → 适配器      │
│              └─ 持久化：dwell-store（SQLite + 凭证加密）        │
│  dwell-xiaomi   中枢 MIPS/mTLS/MQTT5 + 云端 MIoT 属性兜底        │
│  dwell-midea    M-Smart v3：TCP 6444 / 0x8370 帧 / AES-CBC/5a5a │
│  dwell-gree     UDP 7000：V1 AES-ECB / V2 AES-GCM，轮询 + 命令  │
│  dwell-sim      回环模拟网关（仅 --sim；用真实协议栈连它）       │
└───────────────────────────────────────────────────────────────┘
        │ LAN                         │ LAN                    │ LAN
  小米中枢网关 :8883 mTLS      美的设备 TCP :6444         格力空调 UDP :7000
```

- 设计背景见 [`docs/服务端设计.md`](../docs/服务端设计.md)，团队分工与契约见 [`docs/rust团队.md`](../docs/rust团队.md)。
- 选择 Rust 的原因（ADR-001）：目标是 512 MB 内存以上的 ARM64/x86 小主机，长期运行、少依赖；性能不是瓶颈。

### 目录

| 路径 | 职责 | 测试 |
|---|---|---|
| `crates/dwell-core` | 统一物模型 `Device`/`Capability`、`Adapter` 契约、`DeviceRegistry` 设备影子、应用层数据模型与校验（`app.rs`） | 10 |
| `crates/dwell-store` | SQLite（WAL）设备/设置/凭证；凭证 XChaCha20-Poly1305 静态加密，主密钥来自 `DWELL_MASTER_KEY` 或 `<data_dir>/master.key`(0600) | 25 |
| `crates/dwell-xiaomi` | 小米中枢 MIPS：TLV 编解码、`proxy/getDevList`·`get`·`rpcReq`、属性推送、mDNS `_miot-central._tcp`、重连退避 | 50 |
| `crates/dwell-midea` | 美的 M-Smart v3：AC（空调）、E2（电热水器）、E3（燃气热水器）；TLS 新固件明确报 `Unsupported` | 32 |
| `crates/dwell-gree` | 格力 UDP：V1/V2 加密、运行时 bind 取 key、状态轮询、控制命令校验 | 59 |
| `crates/dwell-api` | REST + WS + 静态托管，`HubBackend` trait 与 Hub 解耦 | 31 |
| `crates/dwell-account` | 格力+/美的美居云账号登录与设备/密钥拉取（AES-ECB 信封 / RSA+AES 信封，参考开源实现移植；格力云 key 兼容 32 位 hex 与 16 字符原样 ASCII） | 8 |
| `crates/dwell-camera` | IPC 摄像头接入：ONVIF（WS-Discovery、设备信息/媒体能力/取流地址、抓图、云台与预置位、PullPoint 移动侦测事件）、RTSP（TCP 交织，Basic/Digest，音频回传通道）、GB/T 28181 平台侧（内置 SIP 服务、目录查询、INVITE 点播、PS/RTP 解复用、报警通知）、H.264 → fMP4 转封装与 60 秒分段录像、H.265 经本机 ffmpeg 转码、G.711 μ-law 语音对讲；Rust 侧只依赖 tokio/reqwest 等纯 Rust 库，ffmpeg 为可选外部程序 | 46 + 6 集成 |
| `crates/dwell-sim` | 6 台模拟设备的「我的家」，封装三个协议 crate 的 `mock` 模块 | — |
| `crates/dwelld` | 守护进程：CLI、JSON 配置、装配、持久化、账号绑定与适配器热挂载、场景/自动化/安防/消息的本地执行与调度、优雅退出 | 21 |

各协议 crate 自带 `README.md`，含协议出处、能力映射、**UNVERIFIED 清单**与风险，改协议前先读它。

## 2. 快速开始（模拟家居）

```bash
cd hub && source ./env.sh          # rustc/cargo 1.101 + conda gcc
cargo build -p dwelld
./target/debug/dwelld --sim         # 或 target/release/dwelld --sim
```

- 监听 `127.0.0.1:8787`（仅本机）；`--bind 0.0.0.0:8787` 可让手机访问，但**独立 TCP 模式不做身份校验、无 TLS，只应在可信局域网使用**。飞牛 fnOS 包使用 `--gateway-socket <app.sock> --gateway-prefix /app/dwellhub`，只监听 Unix Socket 并由飞牛统一网关鉴权。
- 同时把仓库根目录的前端原型（`index.html`）托管在 `/`（可用 `--static-dir` 覆盖）。前端 `assets/js/bridge.js` 会自动探测 `/api/v1/health`：经本服务访问时进入实时模式（设备快照 + WS + 命令下发 + 场景/自动化/安防/消息均读写中枢）；页面不内置演示数据，经 `file://` 或服务不可达时只显示「未连接家庭中枢」的连接引导并每 10 秒重试。
- 模拟网关只绑定 `127.0.0.1` 随机端口，状态只在内存；`Ctrl-C` 优雅退出。

**Windows 一键启动**：双击仓库根目录的 `start-hub.cmd`（可带端口参数，默认 8787）。它在 WSL（默认发行版 `Ubuntu`）的新窗口里执行 `scripts/serve-sim.sh` 启动中枢，等待 2 秒后用默认浏览器打开 `http://localhost:<端口>/`。服务器在 WSL 内监听 `0.0.0.0:8787`，Windows 浏览器经 WSL 的 localhost 转发访问。默认通过 WSL 内 `/root/dwell-hub`（指向 `hub/` 的软链接）调用，可用环境变量 `DWELL_HUB` 覆盖。关闭弹出的 wsl 窗口或 `Ctrl+C` 即停止。

模拟家居（`--sim`）：6 台模拟设备，覆盖米家（台灯、灯控开关、门窗传感器）、美的（空调、电热水器）与格力（空调）三类生态；型号与 siid/piid 均为待核对的假设值，设备清单由 `dwell-sim` 提供。

## 3. HTTP / WebSocket 接口

统一前缀 `/api/v1`，JSON。字段细节以 `dwell-core::model` 与 `crates/dwell-api/README.md` 为准。

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/health` | `{"status":"ok","version":"2027.102.1","uptime_ms":…,"backend_ok":true,"simulated":false}`；`version` 为展示版本（年份.月日.当日第几次修改，如 2027.102.1）；`--sim` 启动时 `simulated:true`，前端据此显示“模拟中枢 · 模拟设备（非真机）” |
| GET · POST | `/setup`、`/setup/complete` | 首次配置引导：`{needs_setup,completed,simulated,version,home,devices,accounts,cameras,auto_update,platform,data_dir}`；只有未完成引导且无设备/账号/摄像头时才 `needs_setup:true`。`complete` 提交 `{home_name,timezone,auto_update}`，写入 `setup.completed`、`home.profile`、`update.config` 并广播 `app_changed` |
| GET | `/update` | 更新状态 `{current_version,latest_version,available,auto_update,repo,source,source_name,sources,active_source,release_url,notes,published_at,checked_at_ms,downloading,downloaded_bytes,total_bytes,last_error,applied_version,restart_required}`；`sources` 为内置线路表 `{id,name,note,kind}`，`active_source` 为上次实际使用的线路名 |
| POST | `/update/check` | 立即联网检查 GitHub Releases：`auto` 依次尝试 gh-proxy.org → gh-proxy.com → GitHub 官方，指定线路只走该线路；API 失败或限流时回退 `releases/latest` 网页跳转与 `CHANGELOG.md`；结果写入状态并返回 |
| POST | `/update/apply` | 下载 `dwell-hub-<版本>-linux-x86_64.tar.gz`、校验 `.sha256`、替换二进制与 `www/` 后重启；下载安装包与校验文件按线路回退（`auto` 优先上次成功线路，再 gh-proxy.org → gh-proxy.com → ghproxy.net → GitHub 官方；等响应头 20 秒、响应体 30 秒无数据即切换下一条），失败返回汇总后的简短原因 |
| PUT | `/update/settings {"auto_update":bool,"source":"auto"\|"official"\|"ghproxy_com"\|"ghproxy_org"\|"ghproxy_net"}` | 持久化自动更新开关与更新线路到 settings `update.config`；`source` 可省略表示保持不变，未知线路返回 422 |
| GET | `/update/changelog` | `{current_version,changelog}`：内置 `CHANGELOG.md` 原文，供更新记录页展示 |
| GET | `/auth/me` | 当前访问身份 `{source,uid,username,is_admin,role,member_policy,can_view,can_control,can_admin}`；TCP 模式返回本机管理员 |
| GET · PUT | `/access` | 普通飞牛成员策略：`GET` 返回 `{member_policy,is_admin}`；`PUT {"member_policy":"denied"\|"readonly"\|"control"}` 仅管理员可写，落 SQLite `access.members` |
| GET | `/snapshot` | `HomeSnapshot { home, devices[], seq, server_time }` |
| GET | `/devices` · `/devices/{id}` | 设备列表 / 单台（`id` 形如 `mijia:100000000001`，URL 中 `:` 可编码为 `%3A`） |
| GET | `/adapters` | 各生态 `AdapterHealth { eco, connected, detail, last_seen_at }`，对应「生态接入」页 |
| POST | `/devices/{id}/commands` | 下发命令，同步返回 `Ack` |
| WS | `/api/v1/ws` | 首帧 `{"type":"snapshot","snapshot":{…}}`，随后推送 `RegistryEvent`；消费过慢丢帧时发 `{"type":"resync","skipped":n}`，客户端应重取快照 |
| GET | `/app` | 应用状态全量 `{version,scenes,automations,security,messages}` |
| PUT / DELETE | `/app/scenes/{id}` | 新建/覆盖或删除场景；执行 `POST /app/scenes/{id}/run` 返回逐设备 `RunReport{total,succeeded,failed,skipped,errors}` |
| PUT / DELETE | `/app/automations/{id}` | 新建/覆盖或删除「当…且…就…」规则；`PUT /app/automations/{id}/enabled {"enabled":bool}` 启停 |
| PUT | `/app/security {"mode":"home"\|"away"\|"disarm"}` | 切换安防模式，并生成一条安防事件消息 |
| POST | `/app/messages/read {"id":"…"}` 或 `{}` | 单条或全部标记已读（不存在的 id 返回 404） |
| DELETE | `/app/messages` | 清空全部消息 |
| GET · POST | `/cameras` | 已接入摄像头列表 / 新增或更新（`protocol`：`onvif` · `rtsp` · `gb28181`；`id` 留空自动生成 `cam-xxxxxxxx`，带 `id` 为更新已有摄像头，密码留空沿用旧值）。`CameraInfo` 额外返回 `profiles[]`、`profile_token`、`record`、`snapshot_url`、`rtsp_url`（密码脱敏）、`onvif_path`、`username`、`gb{…}`；`profile_token` 支持 `auto` / `main` / `sub` 或具体 ONVIF profile token。保存即返回 `CameraInfo`，设备暂时连不上时仍保存成功，`online=false` 且 `last_error` 写明原因 |
| DELETE | `/cameras/{id}` | 移除摄像头并停止其预览任务 |
| POST | `/cameras/{id}/refresh` | 重新探测设备信息、取流/抓图地址与在线状态 |
| GET | `/cameras/discover?timeout_ms=3500` | ONVIF WS-Discovery 局域网搜索（UDP 组播 239.255.255.250:3702），返回候选设备列表 |
| GET | `/cameras/{id}/snapshot` | 抓图，返回 `image/jpeg` 等原始字节（ONVIF 快照地址，或配置里的 `snapshot_url`） |
| POST | `/cameras/{id}/ptz` | 云台 `{"cmd":"up\|down\|left\|right\|zoomin\|zoomout\|stop\|home"}`（也接受 `zoom_in`/`zoom_out`）；仅 ONVIF 支持，方向/变倍 800 ms 后自动停 |
| GET | `/cameras/{id}/live?channel=…` | 实时预览：HTTP 分块 fMP4（`ftyp+moov` 初始化段后接 `moof+mdat`），供浏览器 MSE 播放；`channel` 选多通道设备（如国标 NVR）的某一路，缺省第一路。直出仅 H.264；H.265 在主机装有 ffmpeg 时自动转成 H.264 |
| GET | `/cameras/gb` | 内置国标 SIP 平台信息 `{local_ip,port,platform_id,domain,registered}`；尚未有国标设备接入时返回 `null` |
| GET · POST | `/cameras/{id}/presets` | 云台预置位：GET 返回 `{presets:[{token,name}]}`；POST `{"name":"正门"}` 把当前朝向存为新预置位并返回该预置位（仅 ONVIF） |
| POST · DELETE | `/cameras/{id}/presets/{token}/goto`、`/cameras/{id}/presets/{token}` | 转到 / 删除指定预置位（仅 ONVIF） |
| POST | `/cameras/{id}/recording {"on":true\|false,"channel":"…"}` | 开始 / 停止录像，返回最新 `CameraInfo`（`recording` 字段）。H.264 码流直接封成 fMP4，每 60 秒切一段写到 `<data-dir>/recordings/<id>/`；H.265 且主机有 ffmpeg 时同步转成 H.264 再落盘。配置项 `record:true` 表示接入后自动录像 |
| GET | `/cameras/{id}/recordings` | 录像片段索引 `{recordings:[{id,camera_id,camera_name,channel,started_at,ended_at,duration_ms,size_bytes,codec,width,height}]}`，按开始时间倒序；`ended_at < started_at` 表示仍在录制 |
| GET | `/cameras/{id}/recordings/{segment}/file` | 下载 / 回放单个片段（`video/mp4`，`Content-Disposition: inline`，可直接在浏览器 `<video>` 播放；fMP4 分片本身可独立播放） |
| GET（WebSocket） | `/cameras/{id}/talk` | 语音对讲：客户端 → 服务端发二进制帧（G.711 μ-law，8 kHz 单声道，每 160 字节 = 20 ms）；服务端 → 客户端发文本状态帧 `{"type":"talk","state":"active\|closed\|error","frames":n,"sent_ms":ms,"error":…}`。仅当摄像头 SDP 提供 PCMU 音频回传通道（`a=sendonly` / `backchannel`）时可用，否则握手前返回 `501` |

应用层校验失败返回 `422 {"error":"invalid","message":…}`，不存在返回 `404 not_found`，写盘失败返回 `500 persist_failed`。`GET /app` 会等待正在进行的写操作完成，不会因并发写入返回 500。

摄像头接口的错误映射：不存在 `404`，配置无效 `422`，设备/协议不支持（如 RTSP 摄像头没有抓图地址、对 RTSP 摄像头发云台指令、没有回传通道却发起对讲）`501`，连接/鉴权/协议失败 `502`，错误体均为 `{"error":…,"message":…}`。

**摄像头接入（`dwell-camera`，模拟与真机模式都可用）：**

- **ONVIF**：SOAP 1.2 + WS-Security UsernameToken Digest；`GetDeviceInformation` / `GetProfiles` / `GetStreamUri` / `GetSnapshotUri`，有云台能力的设备自动出现方向键；`onvif_path` 默认 `/onvif/device_service`，端口默认 80。
- **RTSP**：`DESCRIBE → SETUP(RTP/AVP/TCP;interleaved) → PLAY`，`OPTIONS`/`GET_PARAMETER` 保活，Basic / Digest 鉴权，RFC 6184 H.264 解包（单 NAL / STAP-A / FU-A）。`rtsp_url` 可带账号密码；不填时用 `username`/`password` 拼进请求。
- **GB/T 28181（国标，平台侧）**：中枢自己当 SIP 服务器（UDP，默认 5060），设备作为下级注册上来。处理 `REGISTER`（401 下发 nonce + Digest 校验）、`MESSAGE`（Keepalive / Catalog / DeviceInfo）、`INVITE`（SDP `PS/90000` 点播）与 `BYE`；RTP 负载按 PS 解复用出 H.264。平台 ID = `domain` + `2000000001`，`domain` 留空取设备编码前 10 位；`local_ip` 留空自动探测，`local_rtp_port` 默认 0（由系统分配）。
- **实时预览**：每台摄像头一条后台任务，把访问单元封成 fMP4 后广播给订阅者；没有观看者时任务自动结束，下一个人再打开会重新取流。RTSP 空闲 15 秒发一次保活，连续 3 次失败判定断流。
- **H.265 转码**：探测到媒体配置或 RTSP 流是 H.265 时，若主机装有 ffmpeg（优先环境变量 `DWELL_FFMPEG`，否则 `PATH` 里的 `ffmpeg`，需带 libx264），中枢会拉起 `ffmpeg` 子进程把流转成 H.264 fMP4 再广播 / 录像，`CameraInfo.transcoding=true`。没有 ffmpeg 时实时预览 `live=false` 并在 `last_error` 说明原因，抓图仍可用。装了 ffmpeg 无需重启，下次探测自动识别。
- **多通道**：ONVIF 设备按媒体配置（profile）列出通道（`channels`），国标设备按目录查询结果列出通道；`/live?channel=` 选择具体通道。
- **云台预置位（仅 ONVIF）**：`GetPresets` / `SetPreset` / `GotoPreset` / `RemovePreset`；设备有云台能力时 `presets=true`。
- **录像与回放**：见上方 `/recording`、`/recordings`、`/recordings/{segment}/file`。录像写到 `<data-dir>/recordings/<id>/<segment>.mp4`，索引存于 `<data-dir>/recordings/index.json`（不进入 `dwell.db`），启动时加载，重启后历史片段仍可回放。当前只支持 H.264（或经 ffmpeg 转码后的 H.264），**未做**容量上限、自动清理与循环覆盖，长时间开启需自行留意磁盘占用；`data-dir` 未配置（纯内存运行）时录像接口返回 `501`。
- **语音对讲**：浏览器采集麦克风 → 重采样到 8 kHz → G.711 μ-law → WebSocket → 中枢经 RTSP 回传通道（`SETUP` 第二个交织通道，PCMU）发给摄像头。只支持 PCMU（PT 0），不支持 G.711 A-law、AAC、ONVIF 私有对讲协议与国标语音广播；浏览器要求安全上下文（HTTPS 或 localhost）才能使用麦克风。
- **移动侦测事件**：ONVIF 设备通过 `CreatePullPointSubscription` + 定时 `PullMessages` 拉取（兼容 `tns1:RuleEngine/CellMotionDetector/Motion`、`MotionAlarm` 等主题的 `IsMotion`/`State`）；国标设备解析 `MESSAGE` 里的 `Alarm` 报警通知（`AlarmStatus=0` 视为发生）。中枢对同一摄像头的「检测到移动」消息做 10 秒节流，生成一条安防类消息（`MessageKind::Security`）并通过 WS `app_changed` 推给前端。事件只在设备支持并启用移动侦测上报时才会到达。
- **明确不做**：NVR 整机接入与录像回放检索（按时间段查询、时间轴拖动）、云台巡航/轨迹、预置位以外的图像参数、ONVIF 之外的私有对讲协议、国标语音广播与订阅通知（`Subscribe` 方式）。
- **验证边界**：协议栈（SIP 摘要鉴权、SDP、PS 解复用、RTP 解包、H.264 SPS 解析、fMP4 封装与尾帧刷出、ONVIF SOAP/WS-Security、预置位与事件 XML 解析、RTSP 会话与回传通道 SDP 解析、国标报警解析）只有单元测试与回环集成测试覆盖；**没有用真实 IPC 硬件实测过**，真机行为（厂商 ONVIF 方言、H.265 转码延迟、RTSP 回传通道兼容性、国标注册网络可达性、移动侦测上报）待验证。WSL2 默认 NAT 下局域网设备无法主动连回中枢，国标注册需要镜像网络或把中枢放到同网段主机。前端摄像头页的预置位、录像列表、回放、对讲交互是用拦截接口的浏览器脚本验收的，未接真实摄像头。

**应用层本地执行语义（模拟与真机模式一致）：**

- **场景**：按动作顺序逐设备下发能力命令，返回真实回执统计；未接入生态或离线设备记为 `skipped` 并在报告中列出；场景可附带 `security` 模式一并切换。
- **自动化**：中枢每 10 秒检查定时规则（按家庭时区），到点触发；若进程被挂起错过目标分钟，5 分钟宽限期内补触发一次，超过不补。传感器规则在设备属性真正变化且条件由假变真（上升沿）时触发，可带生效时段；窗外事件不消费上升沿。执行后 `runs/last_ts` 与一条自动化消息落库。
- **安防与消息**：布防模式持久化；布防期间门磁 `open` 由假变真或烟感/燃气/水浸报警字段变为真值时生成告警消息；适配器重复推送相同属性值不会重复告警。设备离线/恢复在线（状态真正变化时）与自动化执行都会生成消息，最多保留最近 200 条。
- **前端**：实时模式下场景执行、自动化启停与模板新建、安防三态切换、消息已读/全部已读均调用上述接口；新建自动化只展示当前设备清单能真实执行的两个模板（回家自动亮灯、空调定时关机）。

**飞牛网关模式**：`dwelld --gateway-socket /path/app.sock --gateway-prefix /app/dwellhub`（或 `DWELL_PLATFORM=fnos`）只监听 Unix Socket，不开放 TCP。网关转发的请求行保留前缀，因此整个应用挂在 `/app/dwellhub` 下：`/app/dwellhub` 308 到 `/app/dwellhub/`，API 为 `/app/dwellhub/api/v1/*`，WS 为 `/app/dwellhub/api/v1/ws`；也兼容网关剥离前缀后的无前缀请求。身份只认网关注入的 `X-Trim-Userid` / `X-Trim-Username` / `X-Trim-Isadmin`（`true` 或 `1`），缺失时 API 返回 `401`。管理员始终全权；普通成员按 `access.members` 策略：`denied` 仅能读 `/auth/me`，`readonly`（默认）可读快照、设备、应用状态与 WS，`control` 额外可下发设备命令、执行场景、切换安防、标记消息已读；账号绑定、摄像头、系统更新、配置与成员策略仅管理员可用。`/api/v1/access` 持久化策略并立即生效。

状态码：`ok` 200；`invalid`/`unsupported` 422；`offline`/`not_connected` 503；`timeout` 504；`adapter_error` 502；未知设备 404；畸形 JSON 400；请求体 > 64 KB 413。`ok:true` 的含义是**适配器拿到了设备/网关确认**（米家 `rpcReq` 结果码 0、美的回执回读一致、格力 `r==200` 或幂等无需发送），不是「已投递」。

## 4. 真机模式

```bash
按下方字段说明自建 `hub.json`（0600 权限，已被 `.gitignore` 忽略），或先运行 `node scripts/real-doctor.mjs --init` 生成配置模板。
./target/release/dwelld --config hub.json
```

- 只配置哪个生态就只启动哪个适配器；某个生态初始化失败只记 `warn` 并跳过，不影响其它生态。
- 数据目录（`--data-dir` 或配置 `data_dir`，默认 `./data`）：`dwell.db` 与首次启动生成的 `master.key`（0600）。**备份/迁移时两者一起带走**；丢失 `master.key` 后已存凭证无法解密，需要重新写入。主密钥也可用环境变量 `DWELL_MASTER_KEY`（64 位十六进制）注入。
- 启动时把上次持久化的设备预载进影子（只读展示），适配器连上后以真实上报覆盖。
- `static_dir`、证书文件等相对路径按**配置文件所在目录**解析。
- 配置字段：`home{id,name,timezone}`、`bind`、`static_dir`、`data_dir`；`xiaomi{uid,virtual_did,group_id,client_cert_pem_file,client_key_pem_file,ca_pem_file,hub_ip?,hub_port?,profiles_file?,request_timeout_ms?}`；`midea{poll_interval_ms?,devices[{id,ip,port,token_hex,key_hex,kind:ac|e2|e3,name?,model?}]}`；`gree{poll_interval_ms?,devices[{mac,ip,port,key_hex?,encryption?:auto|v1|v2,name?,model?}]}`。
- **App 内绑定账号（小米米家 / 格力+ / 美的美居）**：真机模式启动后打开「我的 → 账号绑定」，或直接调用接口：
  - 小米米家 OAuth **开箱即用**：默认使用与 Home Assistant `xiaomi_home` 相同的已注册公共客户端（`client_id=2882303761520251711`，回调 `http://homeassistant.local:8123`），无需申请开放平台凭证。可选环境变量：`DWELL_XIAOMI_CLIENT_ID` / `DWELL_XIAOMI_REDIRECT_URI`（覆盖内置公共客户端）、`DWELL_XIAOMI_AUTH_BASE` / `DWELL_XIAOMI_OAUTH_BASE` / `DWELL_XIAOMI_API_BASE` / `DWELL_XIAOMI_ACCOUNT_BASE`（默认指向小米官方端点）、`DWELL_XIAOMI_CONNECT_WAIT_MS`（绑定后等待中枢 MQTT 真正连上的毫秒数，默认 6000）。前端「生成米家授权链接」→ 在浏览器登录小米账号并同意授权；默认回调地址不是本机，授权后页面可能打不开，属正常现象，把浏览器地址栏里的完整回调 URL（或其中的 `code`）粘贴回来即可。中枢用 `code` 换令牌、用 Ed25519 CSR 调 `get_central_cert` 取客户端证书，再挂载小米适配器。没有填 `hub_ip` 且 mDNS 发现不到中枢时会返回待补全，按提示补中枢局域网 IP 即可；若适配器已挂载但中枢暂时不可达，账号保持「待补全」并显示真实连接错误，后台会自动重连。小米令牌与客户端证书保存在加密 vault，到期前由后台任务自动续期（`DWELL_ACCOUNT_RENEW_TICK_SECS` 默认 900 秒检查一次）。
  - `POST /api/v1/accounts/xiaomi/oauth/start`：请求体 `{}`，返回 `{auth_url, state, flow_id, expires_in}`；`POST /api/v1/accounts/xiaomi/oauth/complete`：`{flow_id, code, state?, hub_ip?}`，`code` 可传纯 code 或完整回调 URL（必须与发起时的 state 一致，flow 15 分钟过期且只能消费一次）。
  - `POST /api/v1/accounts/{ecosystem}/renew`：`{force?:bool}`，立即续期小米访问令牌与客户端证书（格力/美的则用 vault 中保存的密码重新登录刷新本地密钥）。
  - `GET /api/v1/accounts`：已绑定生态、账号名（小米显示昵称，格力/美的脱敏为 `100****1234` 这类形式）、设备总数/已连接数、`status`（`active` / `needs_setup` / `needs_reauth`）、`renewable` / `auto_renew` / `last_renewed_at` / `expires_at` / `cert_expires_at` / `renew_error` 与说明。
  - `GET /api/v1/accounts/{eco}/discover?subnet=...&timeout_ms=...`：格力/美的局域网发现（`eco` 为 `gree` 或 `midea`）。不传 `subnet` 时扫描本机各网卡所在 /24 的定向广播与单播（WSL 同时经 Windows 宿主）；`subnet` 可传逗号分隔的 CIDR 或单 IP（上限 /22）。返回 `{ok,list:[{ip,port,mac,device_id,name,model,kind,encryption_hint,…}],scanned,warnings}`。绑定与补 IP 时 `ip` 留空会自动发现并匹配云端设备。
  - `POST /api/v1/accounts/bind`：绑定格力+ / 美的美居。请求字段：`ecosystem`（`gree` | `midea`）、`account`、`password`、`region`（默认 `cn`）、`auto_renew`（是否把密码加密保存用于自动续期）、`addresses`（可选，元素含 `device_id`（形如 `gree:<mac>`）、`ip`、`port`）。中枢用账号登录云、拉取家庭/设备/本地密钥，密钥写入 SQLite 加密 vault（`account:gree:key:*`、`account:midea:token:*` / `account:midea:key:*`）。**默认不保存账号密码**；仅当 `auto_renew:true` 时把密码加密写入 vault 以便到期前自动重新登录刷新本地密钥，不勾选则删除已存密码。成功后就地挂载适配器，无需重启。重启时按已保存的绑定与密钥自动恢复适配器。
  - 美的与格力绑定都会自动做局域网发现，无需手填 IP：本机（含 WSL）先发 UDP 广播/扫描；WSL NAT 收不到物理局域网广播时，自动改由 Windows 宿主 `powershell.exe` 向各网卡定向广播并对 `/24` 网段做单播探测（美的 UDP 6445/20086，格力 UDP 7000），再按应答里的设备 ID/MAC 匹配云端设备。局域网内应答的设备会被发现并接入，未应答的设备留在 `pending_devices`；只要至少 1 台就绪就会挂载适配器，不再因单台离线阻塞全部设备；离线设备重新上线后目前需重新绑定/重启中枢（适配器不支持热加设备）。美的再次提交且密码留空时复用 vault 密钥，不重新登录云；格力重新提交需再次填密码登录云账号。密码只在请求内存中使用，成功后前端即清空。
  - 格力云地址可用 `DWELL_GREE_API_BASE`、小米云地址可用 `DWELL_XIAOMI_*_BASE` 指向自建代理或本地模拟云（集成测试用）；美的云地址目前固定在代码中。小米仍保留配置段手写证书的旧方式，但推荐用 App 内 OAuth 绑定（可自动续期）。
  - 安全边界：独立 TCP 模式不做身份校验，同一可信局域网内的设备都能调用绑定/控制；绑定请求体含明文密码，只应经本机回环或可信局域网发送，不要暴露到公网。飞牛网关模式下账号绑定、摄像头管理与系统更新仅管理员可调用，普通成员默认只读。

**凭证从哪来（都需要你已有对应账号；真机验证状态见各行）：**

| 生态 | 运行期是否需要云 | 需要的本地凭证 | 获取方式 / 现状 |
|---|---|---|---|
| 小米 | 仅绑定/续期时需要云；运行期不需要 | `uid`、`virtual_did`、`group_id` + 客户端证书/私钥 PEM + Mijia CA PEM；中枢 IP（或 mDNS） | 可走「我的 → 账号绑定」用官方 OAuth 授权，自动获取上述字段并由小米云 `get_central_cert` 用 Ed25519 CSR 签发证书，后台自动续期。已用真实账号验证 OAuth 授权、证书签发、mTLS 连接与设备同步；自动续期到期轮换待观察。也可继续在配置里手写证书（先用官方 `ha_xiaomi_home` 登录后取缓存/日志里的 `uid`、`virtual_did`、`group_id` 与 `miot_cert`）。要求中枢网关固件 ≥ 3.3.0_0023 或内置中枢软件 ≥ 0.8.9，且只支持挂在中枢下的设备。 |
| 美的 | 仅绑定/补 IP 时需要云；运行期不需要 | 每台设备 64 字节 `token` + 32 字节 `key`（hex） | 可走「我的 → 账号绑定」自动登录美居云拉取（参考 `wuwentao/midea_ac_lan` 流程），也可继续在配置里手写。已用真实账号验证云登录、设备/密钥拉取、局域网自动发现与设备连接，能读到设备真实属性；未通电或不在同一局域网的设备不会应答。设备若走新固件 TLS（5a5a）通道，适配器会报 `Unsupported`（仅云控）。 |
| 格力 | 仅绑定/补 IP 时需要云；运行期不需要 | 16 字节设备 key（32 位 hex 或 16 字符原样 ASCII）；留空则运行时用通用密钥 `bind` 自动获取 | 可走「我的 → 账号绑定」登录格力+云拉取 key，也可配置手写或让适配器自动 bind。已用真实账号验证云登录与设备列表拉取；云端返回的 key 为 16 字符 ASCII，按原样保留大小写；局域网扫描（WSL 下经 Windows 宿主 UDP 7000 广播 + `/24` 单播）可发现并解析设备回包；设备上线与真机控制仍待验证。若空调固件关闭了 UDP 7000（仅云 MQTT），本地不可控。 |

## 5. 验证

```bash
cd hub && source ./env.sh
cargo test --workspace                                   # 348 passed, 0 failed, 2 ignored
cargo clippy --workspace --all-targets -- -D warnings    # 0 警告
cargo build --release -p dwelld
node scripts/e2e-sim.mjs target/release/dwelld            # 模拟家居端到端验收，报告写入 target/e2e-sim-report.json
```

`scripts/e2e-sim.mjs` 会启动 `dwelld --sim`，经真实 REST/WS 验证 39 项：三生态适配器在线、6 台设备上线与初始属性、15 条正向命令全部拿到回执且影子更新、5 类异常输入（越界值、只读能力、未知设备、畸形 JSON、热水器越界）返回正确状态码、WS 首帧/推送/回执、90 次命令延迟、进程套接字对端检查。最近一次结果见下表（数字随机器负载波动，以你自己跑出的报告为准）：

| 指标 | 结果 |
|---|---|
| `cargo test --workspace` | **348 passed / 0 failed / 2 ignored**（含应用层持久化、场景执行、自动化边沿/定时、安防消息、并发读、账号绑定、摄像头等回归；2 项 ignored 为需外部环境的用例） |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 警告 |
| e2e（模拟家居） | **39 / 39 通过** |
| 命令往返延迟（release 构建，回环，每生态串行 30 次共 90 次） | 米家 P50 43.9 ms / P95 44.5 ms；美的 P50 0.6 ms / P95 1.2 ms；格力 P50 0.5 ms / P95 0.6 ms；整体 P50 0.6 ms / P95 44.4 ms / max 44.5 ms（目标 < 150 ms） |
| release 二进制 | `target/release/dwelld` 9.3 MB（stripped，LTO thin） |
| e2e 稳定性 | 修正脚本等待条件后连续 10 次运行全部 39/39 |
| 运行期套接字对端（模拟模式） | 12 个 tcp/udp 套接字全部为 `127.0.0.1` 或未指定地址，无任何外网连接 |
| 断外网（网络命名空间隔离实测） | `unshare -rn` 新建仅含 `lo`、路由表 0 条、外网探测不可达的网络命名空间，在其中运行 release 版 e2e：**39/39 通过**，整体 P95 44.4 ms，12 个套接字全回环；报告 `target/e2e-sim-report-offline.json` |
| 持久化 | `dwell-store` 25 项单测（含重开文件、篡改检测、错误密钥）；`dwelld` 单测覆盖「持久化设备 → 启动预载进影子」；**未做真机模式下杀进程重启的端到端演练** |

关于这些数字的诚实说明：

- **延迟是回环模拟网关的数字，不代表真实 Wi-Fi/Zigbee 链路**。真实延迟主要取决于网关和设备本身；米家的 ~44 ms 里含协议栈与模拟 broker 的调度，真机通常更慢。`< 150 ms` 目标目前只能算「Hub 自身开销足够小」。
- 「断外网可用」在模拟模式下已用隔离网络命名空间实测（仅 `lo`、无路由、外网不可达，e2e 仍 39/39）；真机模式下运行期不调用任何云接口（代码里没有云 HTTP 客户端），但**未在真实路由器断网条件下对真机做实测**。
- 米家设备刚上线时先以「在线、属性为空」出现，随后适配器逐属性 `proxy/get`（同一设备 ≥ 0.1 s 间隔）补齐，约 0.3–1 s。**这期间 App 会短暂看到属性不全的设备**，前端需要容忍缺字段；e2e 脚本按「台灯 on/bri/ct、灯控 on、门窗 open 都已出现」等待后再断言（最初版本只等「属性非空」，导致 10 次里有 3 次误报，已修正为按具体键等待；Hub 本身无问题）。
- 以上延迟与稳定性数字均来自模拟模式；release 与 debug 的米家延迟几乎相同（约 44 ms），更像是模拟 MQTT 往返的固有等待而非 CPU 开销。

## 5.1 远程访问（自托管反向中继，跨局域网）

家庭中枢没有公网 IP 时，可在有公网 IP 的服务器上部署轻量 relay，由中枢**主动出站**长轮询连接，外部浏览器经 relay 访问。relay 只做请求/响应转发，不存储任何业务数据。

**1) 部署 relay（公网服务器，Linux x86_64 示例）**

```bash
cd hub && cargo build --release -p dwell-relay --offline
# 产物：hub/target/release/dwell-relay
./dwell-relay --bind 0.0.0.0:8790 --token "$(openssl rand -hex 32)" --hub-id home-1
```

- 参数：`--bind`（或 `RELAY_BIND`，默认 `0.0.0.0:8790`）、`--token`（必需，或 `RELAY_TOKEN`）、`--hub-id`（可选，或 `RELAY_HUB_ID`，设置后只接受该 hub_id，其它返回 404）、`--request-timeout`（默认 30s）、`--poll-timeout`（默认 25s）；`--help` / `--version`。
- 防火墙/安全组放行 8790；**强烈建议**用 Caddy / Nginx 反代并启用 HTTPS（只对外暴露 443，代理透传 `Host` 与 `X-Forwarded-Proto`，relay 据此生成 `remote_base_url`）。
- 健康检查：`GET /healthz`。

**2) 中枢侧配置**（三选一，优先级 store < hub.json < 环境变量）

- 前端：「我的 → 远程访问」填写 relay 地址（如反代后的 `https://relay.example.com`）、hub_id、token 并勾选启用，保存即热生效（持久化到 SQLite settings `remote_access.config`）。
- hub.json：`"remote_access": { "enabled": true, "relay_url": "https://relay.example.com", "hub_id": "home-1", "token": "<与 --token 相同>" }`。
- 环境变量：`DWELL_RELAY_URL`、`DWELL_RELAY_TOKEN`、`DWELL_RELAY_HUB_ID`（只给 URL+TOKEN 时 hub_id 缺省 `dwell-home`）、`DWELL_RELAY_ENABLED=0` 可显式禁用。

**3) 接口**

- `GET /api/v1/remote-access`：`enabled / configured / relay_url / hub_id / connected / last_heartbeat / last_error / remote_base_url / token_set / version / latency_ms / requests_forwarded / websocket_forwarding`；**不回显 token**。
- `PUT /api/v1/remote-access`：`{ enabled?, relay_url?, hub_id?, token?, clear_token? }`；`token` 留空或省略保留已保存值；启用时要求三项齐全；保存后立即重启出站轮询。

**4) relay 协议**

- 中枢侧（需 token：`?token=`、`X-Relay-Token` 或 `Authorization: Bearer`，常量时间比较）：`GET /relay/{hub_id}/poll` 长轮询取 `{req_id, method, path, headers, body_base64}`（无请求 204）；`POST /relay/{hub_id}/respond/{req_id}` 回传 `{status, headers, body_base64}`；`POST /relay/{hub_id}/heartbeat` `{version, latency_ms}`；`GET /relay/{hub_id}/status`。
- 外部访问：任意方法 `/{hub_id}/...`（去掉 `/{hub_id}` 前缀后转发到中枢，保留方法/路径/查询串/请求头/请求体）；请求体上限 2 MiB（413）；中枢离线（45s 内无心跳/轮询）返回 502 `hub_offline`；等待回传超时返回 504 `hub_timeout`；带 CORS 与 OPTIONS 预检。
- **限制**：WebSocket Upgrade 暂不转发（返回 426 `websocket_unsupported`）。经 relay 打开前端时 `bridge.js` 自动把实时推送降级为每 3 秒 REST 轮询（状态栏显示「远程中继」），设备控制、快照刷新、设置页可用，状态变化有数秒延迟；摄像头实时流（MJPEG/fMP4/WS）等长连接未经 relay 验证，建议局域网使用。静态资源需由中枢托管（`static_dir`，真机模式默认自动寻找仓库根目录 `index.html`）。

**5) 安全提示**

- **relay token 即家庭中枢的控制权**：务必使用高强度随机值（如 `openssl rand -hex 32`），只通过 HTTPS 传输，不要写进公开链接或截图；泄露后立即更换 `--token` 与中枢配置中的 token。
- relay 只转发请求/响应，不落盘业务数据；但公网部署仍需限制端口暴露面（只开 443 反代）、保持系统与依赖更新。
- 独立 TCP 模式的 dwelld 本身无登录鉴权，relay 的 token 是唯一入口凭据；不要把 8787 直接映射公网。

## 6. 已知缺口（有意暂不做或尚未接入）

- 认证依赖飞牛统一网关：网关模式下 `dwell-api` 只监听 Unix Socket，身份取自网关注入的 `X-Trim-Userid` / `X-Trim-Username` / `X-Trim-Isadmin`，应用没有独立密码体系；独立 TCP 模式仍无身份校验、无 TLS，只适合可信局域网，不要把 8787 直接映射公网。
- 网关接入验证范围：已用真实 Unix Socket 与模拟 `X-Trim-*` 头的网关代理验证前缀路由（`/app/dwellhub` → 308、带前缀 API、静态资源、WS）、`401/403` 矩阵、只读 / 可控制 / 禁止访问三档策略与前端页面；尚未在真实飞牛 fnOS 设备上经官方网关端到端验证。
- 应用层已有后端，但只覆盖上述语义：场景/自动化没有图形化规则编辑器对应的完整编辑接口（前端仅支持启停与模板新建）；自动化触发器只有「定时」与「传感器属性比较」，不支持安防模式变化、地理围栏、延时/多条件组合；传感器规则依赖设备属性上报，重启后边沿状态从空开始；定时补触发只覆盖进程仍在运行的短时停顿，进程关闭期间错过的规则不会在启动后补跑。`dwell-xiaomi` 已能列出并执行中枢本地场景（`scenes()`/`exec_scene()`），但未接 API，也未映射成应用层场景。
- 能源计量改为手工 / 本地文件导入（`POST /api/v1/energy/readings`，JSON 或 CSV；`GET /api/v1/energy` 汇总；`DELETE /api/v1/energy` 清空），国网 / 南网 / 水 / 燃气无公开个人 API，因此不提供实时读数；前端能源页在无数据时显示真实空态，导入后展示日 / 月序列与总览；成员权限仅管理员 / 普通成员三档，不含邀请、按房间或按设备授权；生态账号绑定已支持小米米家（官方 OAuth + 证书签发/自动续期）与格力+/美的美居（见第 4 节）。账号登录、密钥拉取与局域网自动发现已在真实账号与部分真机设备上验证；自动续期到期轮换与长期稳定性仍待观察。
- 安防的传感器部分只接入了门磁与烟感/燃气/水浸类属性事件；摄像头已支持直连 IPC 的 ONVIF / RTSP / GB/T 28181（添加、抓图、云台与预置位、实时预览、H.265 经 ffmpeg 转码、60 秒分段录像与回放、G.711 μ-law 对讲、ONVIF/国标移动侦测事件，见上文 API），但均为协议层实现、未经真实摄像头验证；NVR 整机、按时间段检索录像、国标语音广播与订阅式通知未接入，安防页的「NVR 录像中」仍显示「—」。
- 只实现了三生态接入（局域网直连为主，米家另含云端 MIoT 属性兜底），不含涂鸦、水星安防私有云协议；ESP32 / ESP8266 自研设备通过 `dwell-diy` 适配器 + `/api/v1/diy/devices` 接入（HTTP 轮询，MQTT 仅配置占位，未用真实硬件验证）；不含推送。
- 小米需要中枢网关并以中枢 `getDevList` 为设备来源；`specV2Access=true` 的设备走本地 MIPS，`specV2Access=false` 的设备（如部分空调伴侣）走云端 MIoT 属性读写兜底，需有效 OAuth 令牌。不支持蓝牙单点、红外、虚拟设备，也不支持通过多模网关的 XiaomiGateway3 路径。
- 美的只支持 M-Smart v3 的空调/电热水器/燃气热水器（局域网 UDP 自动发现已做，TLS 新固件、定时器等未做）；格力只做 UDP 7000（云 MQTT、红外未做）。两家的真实设备验证到连接/状态读取，写控制、燃气热水器 E3 与格力 V2 `bind` 等仍未真机验证，详见各 crate README 的验证范围。
- 在线更新只支持 x86_64 Linux。飞牛 fnOS 原生应用（`DWELL_PLATFORM=fnos`、设置了 `DWELL_FNOS_MANIFEST` 或存在 `/var/apps/dwellhub/manifest`）在应用内检查并下载 `.fpk`、校验 SHA-256 后调用飞牛官方 `appcenter-cli install-fpk <路径>` 交给应用中心安装/升级；应用会轮询已安装 manifest，确认版本变为目标版本后才重启，不自行替换程序或提前拉起旧进程。因 `appcenter-cli` 需要访问 root 才能连接的 `/run/trim_app_cgi/rpcbroker`，fnOS 包以 `run-as: root` 运行；命令行工具可用 `DWELL_APPCENTER_CLI` 指定。独立部署使用 tar.gz：依赖 `tar` 解包与替换 `dwelld` 所在目录及 `static_dir` 的写权限；更新源为 GitHub Releases（可用环境变量 `DWELL_UPDATE_REPO` 改仓库）；内置线路表为智能选择、官方直连、gh-proxy.com、gh-proxy.org、ghproxy.net（仅文件加速），反代可用性取决于第三方服务；未做增量包、签名（仅 SHA-256 完整性）与灰度。自动更新开关只保存在应用数据库 `update.config`，由应用内「我的 → 系统更新」修改；飞牛安装/设置向导不收集该设置，也不再读取 `DWELL_AUTO_UPDATE` 或 `update.env`。
- 前端实时模式已接通设备快照 / WS 推送 / 设备命令 / 适配器状态 / 场景 / 自动化 / 安防 / 消息 / 摄像头 / 账号绑定 / 首次配置引导 / 在线更新 / 飞牛网关身份与成员策略；只读成员不渲染控制入口且写操作被后端拒绝，非管理员跳过账号绑定、摄像头与更新请求；能源页已接入手工导入与 SVG 图表（未在真实浏览器中人工验收），NVR 录像检索等尚未接入。页面不内置演示数据，未连接中枢时只显示连接引导。
- 模拟后端（`dwell-sim`）是静态属性存储：热水器断电后仅 `on` 变为 `false`，`heating` 仍为 `true`、`power_w` 仍为 `2000`、`remain_min` 仍为 `95`。前端已按 `on` 派生「已关闭 / 0 W / 剩余 —」的显示，接入真机后这些派生属性应以后端上报为准。

## 7. 未验证与风险（上真机前必读）

三个协议栈都是按公开开源实现移植，离线测试主要基于回环模拟网关；部分真机流程已有实测，但**模拟网关通过 ≠ 全型号真机验证通过**。每个 crate 的 README 有逐条 `UNVERIFIED` 清单，最需要先核对的是：

- **米家**：内置 6 个 `DeviceProfile` 的 model/urn/siid/piid/取值范围全部是假设（例如台灯 `2.1 on / 2.2 brightness / 2.3 color-temperature`、门窗 `open = !2.1`）。真机型号不符时设备会显示为未知传感器、无可控能力——需要用真实 MIoT spec 修正 `profiles.rs` 或通过 `profiles_file` 追加。mTLS 证书签发/续期、mDNS 在真实多网卡主机上的发现、`pushAvailable` 行为需真机确认。
- **美的**：云登录、密钥拉取与局域网自动发现已在真实账号与设备上跑通，已连接设备可读到真实状态。写控制、长时间轮询稳定性、美居 App 同时在线互踢、燃气热水器 E3 以及 TLS 新固件（明确报 `Unsupported`）尚未验证；未通电或不在同一局域网的设备不会应答。WSL NAT 下自动发现依赖 Windows 宿主 `powershell.exe` 代发广播与 `/24` 单播探测，非 WSL 的 Linux 主机走本机广播。
- **格力**：真实账号登录与设备列表已跑通，云端返回的 16 字符 ASCII key 已按原样字节解析；V2 bind 报文细节、真机控制、TemSen 温度偏移、风速归一化有损等仍待验证。新固件关闭 UDP 7000 时本地不可控，请确认格力空调固件仍开放 7000 端口。
- **安全**：真机配置里的 `token_hex`/`key_hex` 是明文放在 `hub.json` 中（请 `chmod 600`，不要提交到 git；`data/` 已在 `.gitignore`）；SQLite 中的凭证用 `master.key` 加密，但 `master.key` 与数据库同机存放，只防「只拿到数据库文件」的场景，不防主机被入侵。日志已脱敏（`MideaDeviceConfig`/`XiaomiCredentials` 的 `Debug` 不打印密钥）。
