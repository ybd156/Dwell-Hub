//! 栖居中枢守护进程 `dwelld`。
//!
//! 两种运行方式：
//! - `dwelld --sim`：进程内启动回环模拟网关（米家 mTLS MQTT5 / 美的 M-Smart v3 / 格力 UDP V2），
//!   用**真实的**适配器协议栈连上去，数据仅存内存。用于没有硬件时验收整条链路。
//! - `dwelld --config hub.json`：真机模式，按配置文件连接家里的中枢与设备，状态落 SQLite。

mod account;
mod config;
mod hub;
mod relay_client;
mod update;
mod xiaomi_callback;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use dwell_api::{ApiConfig, GatewayConfig, HubBackend};
use dwell_core::registry::{DeviceRegistry, HomeInfo};
use dwell_store::Store;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use crate::config::FileConfig;
use crate::hub::{Hub, ManagedAdapter};

#[derive(Debug, Default)]
struct Args {
    sim: bool,
    config: Option<PathBuf>,
    bind: Option<String>,
    static_dir: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    gateway_socket: Option<PathBuf>,
    gateway_prefix: Option<String>,
    help: bool,
    version: bool,
}

const HELP: &str = "\
栖居中枢 dwelld —— 本地优先的智能家居 Hub（米家 / 美的 / 格力）

用法：
  dwelld --sim [选项]              启动模拟家居（仅回环网络、内存存储），用于演示与验收
  dwelld --config <file.json>      真机模式：读取配置文件连接真实网关与设备

选项：
  --sim                 使用进程内模拟网关（米家 3 台 / 美的 2 台 / 格力 1 台）
  --config <path>       真机模式配置文件（JSON，字段见 hub/README.md；可用 scripts/real-doctor.mjs --init 生成模板）
  --bind <addr:port>    监听地址；模拟模式默认 127.0.0.1:8787，真机模式默认取配置文件或 0.0.0.0:8787
  --static-dir <dir>    前端原型静态目录（默认自动寻找仓库根目录的 index.html）
  --data-dir <dir>      真机模式数据目录（SQLite + master.key），默认 ./data 或配置文件 data_dir
  --gateway-socket <path>  飞牛统一网关模式：只监听该 Unix Socket（不开放 TCP 端口），信任网关注入的 X-Trim-* 身份头
  --gateway-prefix <path>  网关注册的公开前缀，默认 /app/dwellhub
  --version             显示版本号（年份.月份.日.第几次修改）并退出
  -h, --help            显示本帮助

环境变量：
  DWELL_BIND             监听地址（优先级低于 --bind）
  DWELL_GATEWAY_SOCKET   同 --gateway-socket；DWELL_PLATFORM=fnos 时默认 $TRIM_APPDEST/app.sock
  DWELL_GATEWAY_PREFIX   同 --gateway-prefix
  DWELL_STATIC_DIR       前端静态目录（优先级低于 --static-dir）
  DWELL_MASTER_KEY       64 位十六进制主密钥；不设时使用数据目录下的 master.key
  RUST_LOG              日志过滤，默认 info
";

fn parse_args<I: IntoIterator<Item = String>>(iter: I) -> anyhow::Result<Args> {
    let mut args = Args::default();
    let mut it = iter.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--sim" => args.sim = true,
            "--config" => {
                args.config = Some(PathBuf::from(
                    it.next().ok_or_else(|| anyhow!("--config 需要一个路径"))?,
                ))
            }
            "--bind" => args.bind = Some(it.next().ok_or_else(|| anyhow!("--bind 需要一个地址"))?),
            "--static-dir" => {
                args.static_dir = Some(PathBuf::from(
                    it.next()
                        .ok_or_else(|| anyhow!("--static-dir 需要一个目录"))?,
                ))
            }
            "--data-dir" => {
                args.data_dir = Some(PathBuf::from(
                    it.next()
                        .ok_or_else(|| anyhow!("--data-dir 需要一个目录"))?,
                ))
            }
            "--gateway-socket" => {
                args.gateway_socket = Some(PathBuf::from(
                    it.next()
                        .ok_or_else(|| anyhow!("--gateway-socket 需要一个路径"))?,
                ))
            }
            "--gateway-prefix" => {
                args.gateway_prefix = Some(
                    it.next()
                        .ok_or_else(|| anyhow!("--gateway-prefix 需要一个路径前缀"))?,
                )
            }
            "-h" | "--help" => args.help = true,
            "--version" | "-V" => args.version = true,
            other => bail!("未知参数：{other}（用 --help 查看用法）"),
        }
    }
    if args.sim && args.config.is_some() {
        bail!("--sim 与 --config 不能同时使用");
    }
    Ok(args)
}

/// 自动寻找仓库根目录的前端原型（`index.html`）。
fn default_static_dir() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join(".."));
        candidates.push(cwd.join("web"));
        candidates.push(cwd.clone());
    }
    if let Ok(exe) = std::env::current_exe() {
        // hub/target/debug/dwelld → hub → 仓库根
        if let Some(hub_dir) = exe
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
        {
            candidates.push(hub_dir.join(".."));
        }
    }
    candidates
        .into_iter()
        .find(|dir| dir.join("index.html").is_file())
}

fn install_signal(shutdown: &CancellationToken) {
    let sd = shutdown.clone();
    tokio::spawn(async move {
        match tokio::signal::ctrl_c().await {
            Ok(()) => {
                info!("收到退出信号（Ctrl-C），开始优雅退出");
                sd.cancel();
            }
            Err(e) => warn!(error = %e, "监听退出信号失败"),
        }
    });
}

/// 启动 HTTP/WS 服务并等待退出信号；返回前等待适配器任务收敛。
async fn run_until_shutdown(
    hub: &Arc<Hub>,
    api_cfg: ApiConfig,
    shutdown: CancellationToken,
    handles: Vec<JoinHandle<()>>,
) -> anyhow::Result<()> {
    let bind = api_cfg.bind;
    let gateway = api_cfg.gateway.clone();
    let static_dir = api_cfg.static_dir.clone();
    let backend: Arc<dyn HubBackend> = hub.clone();
    let mut api_task = tokio::spawn(dwell_api::serve(backend, api_cfg, shutdown.clone()));
    match &gateway {
        Some(g) => info!(
            socket = %g.socket_path.display(),
            prefix = %g.prefix,
            static_dir = ?static_dir,
            "栖居中枢已启动（飞牛统一网关）：仅 Unix Socket，无 TCP 端口"
        ),
        None => info!(%bind, static_dir = ?static_dir, "栖居中枢已启动：REST /api/v1/*，WebSocket /api/v1/ws"),
    }
    let api_result: anyhow::Result<()> = tokio::select! {
        _ = shutdown.cancelled() => {
            match (&mut api_task).await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(e)) => Err(anyhow!("HTTP 服务退出异常：{e}")),
                Err(e) => Err(anyhow!("HTTP 任务异常：{e}")),
            }
        }
        res = &mut api_task => {
            shutdown.cancel();
            match res {
                Ok(Ok(())) => Ok(()),
                Ok(Err(e)) => Err(anyhow!("HTTP 服务异常退出：{e}")),
                Err(e) => Err(anyhow!("HTTP 任务异常：{e}")),
            }
        }
    };
    for mut h in handles {
        if tokio::time::timeout(Duration::from_millis(1500), &mut h)
            .await
            .is_err()
        {
            h.abort();
            warn!("适配器任务未在 1.5s 内退出，已强制中止");
        }
    }
    api_result
}

/// 解析飞牛统一网关配置：显式参数/环境变量优先；`DWELL_PLATFORM=fnos` 且存在 `TRIM_APPDEST` 时自动启用。
fn resolve_gateway(args: &Args) -> Option<GatewayConfig> {
    let socket = args
        .gateway_socket
        .clone()
        .or_else(|| std::env::var_os("DWELL_GATEWAY_SOCKET").map(PathBuf::from))
        .or_else(|| {
            let is_fnos = std::env::var("DWELL_PLATFORM")
                .map(|v| v.eq_ignore_ascii_case("fnos"))
                .unwrap_or(false);
            if is_fnos {
                std::env::var_os("TRIM_APPDEST").map(|d| PathBuf::from(d).join("app.sock"))
            } else {
                None
            }
        })?;
    let prefix = args
        .gateway_prefix
        .clone()
        .or_else(|| std::env::var("DWELL_GATEWAY_PREFIX").ok())
        .unwrap_or_else(|| "/app/dwellhub".to_string());
    Some(GatewayConfig::new(socket, prefix))
}

fn parse_bind(text: &str) -> anyhow::Result<SocketAddr> {
    text.parse::<SocketAddr>()
        .with_context(|| format!("监听地址非法：{text}（示例 127.0.0.1:8787）"))
}

async fn run_sim(args: &Args) -> anyhow::Result<()> {
    let shutdown = CancellationToken::new();
    install_signal(&shutdown);

    let demo = dwell_sim::DemoHome::start()
        .await
        .context("启动模拟网关失败")?;
    info!(
        xiaomi = %demo.xiaomi.addr(),
        midea_port = demo.midea.port(),
        gree_port = demo.gree.port(),
        "模拟网关已就绪（仅本机回环，使用真实协议栈）"
    );

    let mut adapters: Vec<ManagedAdapter> = Vec::new();
    let xiaomi = dwell_xiaomi::XiaomiAdapter::connect(demo.xiaomi_config())
        .await
        .context("初始化米家适配器失败")?;
    adapters.push(ManagedAdapter::new(Arc::new(xiaomi), |a| a.health()));
    let midea =
        dwell_midea::MideaAdapter::connect(demo.midea_config()).context("初始化美的适配器失败")?;
    adapters.push(ManagedAdapter::new(Arc::new(midea), |a| a.health()));
    let gree = dwell_gree::GreeAdapter::connect(demo.gree_config())
        .await
        .context("初始化格力适配器失败")?;
    adapters.push(ManagedAdapter::new(Arc::new(gree), |a| a.health()));

    let registry = DeviceRegistry::new(HomeInfo::default());
    let hub = Arc::new(
        Hub::new(registry, adapters, None)
            .with_initial_app(dwell_core::app::AppState::demo())
            .with_simulated(true),
    );
    let mut handles = hub.spawn_adapters(shutdown.clone());
    handles.push(hub.spawn_automation_engine(shutdown.clone()));

    let bind_text = args
        .bind
        .clone()
        .or_else(|| std::env::var("DWELL_BIND").ok())
        .unwrap_or_else(|| "127.0.0.1:8787".to_string());
    let static_dir = args
        .static_dir
        .clone()
        .or_else(|| std::env::var_os("DWELL_STATIC_DIR").map(PathBuf::from))
        .or_else(default_static_dir);
    let api_cfg = ApiConfig {
        bind: parse_bind(&bind_text)?,
        static_dir,
        cors_permissive: true,
        gateway: resolve_gateway(args),
    };
    relay_client::bootstrap(&hub, None, None, &api_cfg, shutdown.clone());
    info!("模拟模式：米家 3 台 + 美的 2 台 + 格力 1 台；设备影子在内存，场景/自动化/安防/消息由中枢本地执行");
    let result = run_until_shutdown(&hub, api_cfg, shutdown.clone(), handles).await;
    shutdown.cancel();
    demo.shutdown().await;
    result
}

async fn run_real(args: &Args) -> anyhow::Result<()> {
    let path = args
        .config
        .as_ref()
        .ok_or_else(|| anyhow!("缺少 --config <file.json>"))?;
    let file = FileConfig::load(path)?;
    let base: PathBuf = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let home_id = file.home.id.clone();
    let shutdown = CancellationToken::new();
    install_signal(&shutdown);

    let data_dir = match (&args.data_dir, &file.data_dir) {
        (Some(d), _) => d.clone(),
        (None, Some(d)) if d.is_absolute() => d.clone(),
        (None, Some(d)) => base.join(d),
        (None, None) => PathBuf::from("data"),
    };
    let db_path = data_dir.join("dwell.db");
    let db_for_open = db_path.clone();
    let store = tokio::task::spawn_blocking(move || Store::open(&db_for_open))
        .await
        .context("打开存储任务失败")?
        .with_context(|| {
            format!(
                "打开本地存储失败：{}（检查目录权限与主密钥）",
                db_path.display()
            )
        })?;
    info!(db = %db_path.display(), "本地存储已打开");
    let store = Arc::new(store);

    // 首次配置引导里保存的家庭信息优先于配置文件。
    let mut home = file.home.to_info();
    if let Ok(Some(saved)) = store.get_setting("home.profile") {
        match serde_json::from_str::<HomeInfo>(&saved) {
            Ok(h) if !h.name.trim().is_empty() => home = h,
            _ => warn!("已保存的家庭信息无法解析，使用配置文件默认值"),
        }
    }
    let registry = DeviceRegistry::new(home);
    let mut adapters: Vec<ManagedAdapter> = Vec::new();

    // 每个生态独立初始化：某个生态配置有误或凭据失效，只跳过它，不影响其它生态。
    match file.xiaomi_config(&base, &home_id) {
        Ok(Some(cfg)) => match dwell_xiaomi::XiaomiAdapter::connect(cfg).await {
            Ok(a) => {
                info!("米家适配器已就绪（小米中枢 MIPS，mTLS MQTT5）");
                adapters.push(ManagedAdapter::new(Arc::new(a), |a| a.health()));
            }
            Err(e) => warn!(error = %e, "米家适配器初始化失败，已跳过"),
        },
        Ok(None) => info!("未配置 xiaomi 生态，跳过"),
        Err(e) => warn!(error = %e, "xiaomi 配置无效，已跳过"),
    }
    match file.midea_config(&home_id) {
        Ok(Some(cfg)) => {
            let n = cfg.devices.len();
            match dwell_midea::MideaAdapter::connect(cfg) {
                Ok(a) => {
                    info!(devices = n, "美的适配器已就绪（M-Smart v3 局域网）");
                    adapters.push(ManagedAdapter::new(Arc::new(a), |a| a.health()));
                }
                Err(e) => warn!(error = %e, "美的适配器初始化失败，已跳过"),
            }
        }
        Ok(None) => info!("未配置 midea 生态，跳过"),
        Err(e) => warn!(error = %e, "midea 配置无效，已跳过"),
    }
    match file.gree_config(&home_id) {
        Ok(Some(cfg)) => {
            let n = cfg.devices.len();
            match dwell_gree::GreeAdapter::connect(cfg).await {
                Ok(a) => {
                    info!(devices = n, "格力适配器已就绪（UDP 7000 本地）");
                    adapters.push(ManagedAdapter::new(Arc::new(a), |a| a.health()));
                }
                Err(e) => warn!(error = %e, "格力适配器初始化失败，已跳过"),
            }
        }
        Ok(None) => info!("未配置 gree 生态，跳过"),
        Err(e) => warn!(error = %e, "gree 配置无效，已跳过"),
    }
    // 账号绑定落盘的设备（密钥在加密 vault 中）在启动时恢复为适配器。
    for ad in account::restore_bound_adapters(&store, &home_id).await {
        adapters.push(ad);
    }
    if adapters.is_empty() {
        warn!(
            "当前没有可用适配器；服务仍会启动，可通过前端「我的 → 绑定生态账号」接入小米米家/格力/美的设备"
        );
    }

    // 摄像头子系统：配置存于 settings（cameras.config），启动后在后台逐台探测，不阻塞服务就绪。
    // 录像片段落在 <data_dir>/recordings/<摄像头 id>/，索引为 recordings/index.json。
    let cameras = Arc::new(dwell_camera::CameraManager::new());
    cameras.set_recordings_dir(data_dir.join("recordings")).await;
    // 每 5 分钟按各摄像头录像计划（保留天数 / 容量上限）清理最旧片段。
    cameras.spawn_maintenance(std::time::Duration::from_secs(300));
    let saved_cams: Vec<dwell_camera::CameraConfig> = store
        .get_setting(hub::CAMERAS_SETTING_KEY)
        .ok()
        .flatten()
        .and_then(|s| match serde_json::from_str(&s) {
            Ok(v) => Some(v),
            Err(e) => {
                warn!(error = %e, "已保存的摄像头配置无法解析，已忽略");
                None
            }
        })
        .unwrap_or_default();
    if !saved_cams.is_empty() {
        info!(cameras = saved_cams.len(), "正在后台探测已保存的摄像头");
        let cams = cameras.clone();
        tokio::spawn(async move {
            for cfg in saved_cams {
                let id = cfg.id.clone();
                match cams.add(cfg).await {
                    Ok(info) => info!(
                        camera = %id,
                        online = info.online,
                        error = info.last_error.as_deref().unwrap_or(""),
                        "摄像头探测完成"
                    ),
                    Err(e) => warn!(camera = %id, error = %e, "摄像头配置无效，已跳过"),
                }
            }
        });
    }

    let bind_text = args
        .bind
        .clone()
        .or_else(|| std::env::var("DWELL_BIND").ok())
        .or_else(|| file.bind.clone())
        .unwrap_or_else(|| "0.0.0.0:8787".to_string());
    let static_dir = args
        .static_dir
        .clone()
        .or_else(|| std::env::var_os("DWELL_STATIC_DIR").map(PathBuf::from))
        .or_else(|| {
            file.static_dir.as_ref().map(|d| {
                if d.is_absolute() {
                    d.clone()
                } else {
                    base.join(d)
                }
            })
        })
        .or_else(default_static_dir);

    // 在线更新：auto_update 只持久化在 settings 的 update.config（应用内「系统更新」开关），默认开启。
    // 飞牛安装/设置向导不收集任何配置，避免启动环境变量覆盖用户在应用内保存的选择。
    let update_cfg = store
        .get_setting("update.config")
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
    let auto_update = update_cfg
        .as_ref()
        .and_then(|v| v.get("auto_update").and_then(|b| b.as_bool()))
        .unwrap_or(true);
    let update_source = update_cfg
        .as_ref()
        .and_then(|v| v.get("source").and_then(|s| s.as_str()))
        .map(String::from);
    let updater = update::UpdateManager::new(
        data_dir.clone(),
        static_dir.clone(),
        auto_update,
        update_source,
    );

    // ESP32 / ESP8266 自研设备：从 settings 读取已配对配置、从 vault 读取 token，挂到 Eco::Esp32 路由。
    let diy_adapter = Arc::new(dwell_diy::DiyAdapter::new());
    let paired_diy = Hub::load_diy_devices(&store);
    let paired_diy_count = paired_diy.len();
    for (cfg, token) in paired_diy {
        diy_adapter.set_device(cfg, token);
    }
    if paired_diy_count > 0 {
        info!(devices = paired_diy_count, "已加载已配对的自研设备（ESP32 / ESP8266）");
    }

    let hub = Arc::new(
        Hub::new(registry, adapters, Some(store.clone()))
            .with_cameras(cameras)
            .with_update(updater.clone())
            .with_data_dir(data_dir.clone())
            .with_diy(diy_adapter),
    );
    let preloaded = hub.preload_from_store();
    info!(devices = preloaded, "已从本地存储预载设备影子");
    let mut handles = hub.spawn_adapters(shutdown.clone());
    handles.push(hub.spawn_automation_engine(shutdown.clone()));
    if let Some(h) = hub.spawn_camera_events(shutdown.clone()) {
        handles.push(h);
    }
    account::spawn_renewal_scheduler(store.clone(), shutdown.clone(), hub.clone());
    update::spawn_auto_update(updater.clone(), shutdown.clone());
    xiaomi_callback::spawn(hub.clone(), shutdown.clone());
    let api_cfg = ApiConfig {
        bind: parse_bind(&bind_text)?,
        static_dir,
        cors_permissive: true,
        gateway: resolve_gateway(args),
    };
    relay_client::bootstrap(
        &hub,
        Some(store.clone()),
        file.remote_access.as_ref(),
        &api_cfg,
        shutdown.clone(),
    );
    let result = run_until_shutdown(&hub, api_cfg, shutdown.clone(), handles).await;
    shutdown.cancel();
    result
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .compact()
        .init();

    let args = match parse_args(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("参数错误：{e}\n\n{HELP}");
            std::process::exit(2);
        }
    };
    if args.help {
        print!("{HELP}");
        return Ok(());
    }
    if args.version {
        println!("dwelld {}", dwell_api::current_version());
        return Ok(());
    }
    if !args.sim && args.config.is_none() {
        eprintln!("请指定 --sim（模拟家居）或 --config <file.json>（真机模式）。\n\n{HELP}");
        std::process::exit(2);
    }
    // 自更新重启：旧进程刚拉起新进程就会退出，这里稍等片刻再绑定端口，
    // 避免旧进程尚未释放监听套接字导致 "Address in use"。
    if let Ok(raw) = std::env::var("DWELL_RESTART_GRACE_MS") {
        if let Ok(ms) = raw.trim().parse::<u64>() {
            let ms = ms.min(5_000);
            if ms > 0 {
                tokio::time::sleep(Duration::from_millis(ms)).await;
            }
        }
    }
    let result = if args.sim {
        run_sim(&args).await
    } else {
        run_real(&args).await
    };
    if let Err(e) = &result {
        eprintln!("dwelld 退出：{e:#}");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn parse_args_accepts_sim_and_overrides() {
        let a = parse_args(
            [
                "--sim",
                "--bind",
                "127.0.0.1:9000",
                "--static-dir",
                "/tmp/web",
            ]
            .map(String::from),
        )
        .expect("parse");
        assert!(a.sim);
        assert_eq!(a.bind.as_deref(), Some("127.0.0.1:9000"));
        assert_eq!(a.static_dir.as_deref(), Some(Path::new("/tmp/web")));
    }

    #[test]
    fn parse_args_rejects_conflicts_and_unknown() {
        let err = parse_args(["--sim", "--config", "hub.json"].map(String::from))
            .unwrap_err()
            .to_string();
        assert!(err.contains("不能同时使用"), "{err}");
        let err = parse_args(["--nope".to_string()]).unwrap_err().to_string();
        assert!(err.contains("未知参数"), "{err}");
    }

    #[test]
    fn parse_bind_validates_socket_addr() {
        assert!(parse_bind("127.0.0.1:8787").is_ok());
        assert!(parse_bind("not-an-addr").is_err());
    }
}
