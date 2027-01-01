# 更新日志

版本号规则：`年份.月份.日.第几次修改`。例如 `2027.01.01.1` 是 2027 年 1 月 1 日的第 1 次发布，同一天后续发布依次为 `.2`、`.3`；月份和日期不足两位补零。Cargo 包版本写作 `2027.1.1+1`（semver 不允许前导零与四段），展示与比较统一用四位格式。

每次发布必须在本文档顶部新增一节 `## [版本号] - 日期`。`scripts/release.sh` 会校验该小节存在，把它作为 GitHub Release 的版本说明，并上传更新包与 SHA-256；应用内「系统更新」页展示同一份记录。

## [2027.01.01.2] - 2027-01-01

### 新增

- **飞牛统一账号认证**：应用改为监听飞牛网关注入的 Unix Socket（`$TRIM_APPDEST/app.sock`），对外挂载在 `/app/dwellhub` 前缀下，由飞牛统一网关完成登录校验并注入 `X-Trim-Userid` / `X-Trim-Username` / `X-Trim-Isadmin`；应用不接触飞牛密码，也没有独立注册登录。仅显式设置 `DWELL_FNOS_BIND` 时才退回 TCP 监听。
- **成员访问策略**：新增 `GET /api/v1/auth/me` 与 `GET/PUT /api/v1/access`。普通飞牛成员默认「只读」，管理员可在「家庭管理 → 飞牛成员权限」切换为「禁止访问 / 只读 / 可控制设备」；策略落 SQLite `access.members`，重启保留。管理员始终全权。
- **前端按身份呈现**：侧栏与「我的」显示真实飞牛用户名和角色；只读成员不渲染控制入口，写操作在前端拦截并提示，后端同时返回 `403`；被禁止访问的成员只看到无权限说明页；非管理员不再请求账号绑定、摄像头与系统更新接口。

### 安全

- 网关模式下服务不开放 TCP 端口，身份只取自网关请求头，不信任客户端自报的 uid；所有成员可访问的接口都在后端统一校验，而不是只靠前端隐藏按钮。

### 变更

- 版本号更新为 `2027.01.01.2`（Cargo `2027.1.1+2`）。
- `fnos/dwellhub/cmd/main` 默认以 `--gateway-socket` 启动，`app/ui/config` 的 `allUsers` 改为 `true`，入口对所有飞牛用户可见，由成员策略决定权限。

### 修复

- `.fpk` 改用官方 `fnpack 1.3.3` 打包，外层包含 `app.tgz` 与 `cmd/`、`config/`、`wizard/`、`manifest`，修复飞牛手动安装时提示「解压 app.tgz 失败」。此前直接对应用目录打 tar.gz 得到的不是 fnOS 安装包。
- fnOS manifest 版本改为三段整数 `2027.1.2`（年份.月份.第几次修改），满足 fnpack 的 `x.y.z` 校验；应用内展示版本仍为 `2027.01.01.2`。
- 包内 `dwelld` 改为 `x86_64-unknown-linux-musl` 静态链接（`static-pie`），不再依赖构建机的 glibc 2.39，修复飞牛安装时报「dwelld 二进制无法执行，安装包可能已损坏」。构建脚本会校验二进制确为静态链接并执行 `--version`，不满足则拒绝打包。
- 飞牛安装/设置向导不再询问「自动更新到新版本」，也不写入 `update.env`；自动更新只由应用内「我的 → 系统更新」控制。此前 `config_callback` 写入的 `DWELL_AUTO_UPDATE=true` 会在每次重启时覆盖应用内关闭自动更新的选择，此问题一并修复。

## [2027.01.01.1] - 2027-01-01

首个公开发布版本，同时是飞牛 fnOS 原生应用包的首版。

### 新增

- **飞牛 fnOS 原生应用包**（`fnos/dwellhub/` + `scripts/build-fnos.sh`）：manifest、图标、`cmd/*` 生命周期脚本（启动/停止/升级/卸载与设置向导回调）、`wizard/*` 安装、升级、卸载、设置向导、`app/ui/config` 桌面入口（8787 端口）。`cmd/main` 内置轻量守护：更新后 `dwelld` 以退出码 75 请求重启时自动拉起新进程。数据保存在 `TRIM_PKGVAR`，升级不丢账号、设备、场景与摄像头配置。
- **首次配置引导**：全新安装（未完成引导且没有设备、账号、摄像头）时，页面自动弹出三步引导——欢迎与能力说明 → 家庭信息（名称、时区、自动更新开关）→ 完成页；完成后写入 `setup.completed` 不再打扰，已有数据的升级用户不受影响。
- **在线检查与自动更新**：后端从 GitHub Releases 读取最新版本与版本说明，按日期版本号比较；优先走 GitHub API，匿名限流时回退到 `releases/latest` 跳转地址与原始 `CHANGELOG.md`。支持手动检查、一键下载、SHA-256 校验后替换程序与前端资源并重启；开启自动更新后启动 20 秒做首次检查，此后每 6 小时一次，发现新版本自动应用。
- **系统更新页**：我的 → 系统更新，展示当前版本、最新版本、检查/更新时间、更新说明、下载进度、自动更新开关与完整更新记录；接口 `GET /api/v1/update`、`POST /api/v1/update/check`、`POST /api/v1/update/apply`、`PUT /api/v1/update/settings`、`GET /api/v1/update/changelog`。
- **发布脚本** `scripts/release.sh`：校验 CHANGELOG 小节，构建 `.fpk` 与 `dwell-hub-<版本>-linux-x86_64.tar.gz` 及各自 `.sha256`，打 tag 并创建 GitHub Release、上传产物。

### 修复

- 凭证 vault 的 AAD 前缀改为 `dwell-store:secret:v1:` 后兼容读取旧前缀 `qiju-store:secret:v1:` 写入的密文，升级后无需重新绑定账号。

### 变更

- 版本号从 `0.1.0` 改为日期式 `2027.01.01.1`；`/api/v1/health` 与 `dwelld --version` 返回同一展示版本。
- 技术标识统一为 `dwell-*` / `dwelld` / `DWELL_*`；中文名「栖居」，英文名 Dwell-Hub。
