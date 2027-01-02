//! `dwell-relay` 可执行：部署在公网 VPS 上的轻量反向中继服务。

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use dwell_relay::{RelayConfig, DEFAULT_POLL_TIMEOUT, DEFAULT_REQUEST_TIMEOUT};
use tracing_subscriber::EnvFilter;

const HELP: &str = "\
dwell-relay —— 栖居家庭中枢自托管公网反向中继

用法：
  dwell-relay --token <secret> [--bind 0.0.0.0:8790] [--hub-id <id>]

选项：
  --bind <addr:port>   监听地址（默认 0.0.0.0:8790；也可用 RELAY_BIND）
  --token <secret>     中枢鉴权 token，必需（也可用 RELAY_TOKEN）
  --hub-id <id>        可选：只接受指定 hub_id，其它一律 404
  --request-timeout <秒>  外部请求等待中枢回传的超时，默认 30
  --poll-timeout <秒>     中枢长轮询挂起时长，默认 25
  --version            显示版本号
  -h, --help           显示本帮助

安全提示：token 即家庭中枢的控制权，请使用高强度随机值并只通过 HTTPS 反向代理暴露本服务。
relay 只做请求/响应转发，不存储任何业务数据；WebSocket 转发暂不支持，前端会自动降级为轮询。
";

#[derive(Debug)]
struct Args {
    bind: Option<String>,
    token: Option<String>,
    hub_id: Option<String>,
    request_timeout_s: Option<u64>,
    poll_timeout_s: Option<u64>,
    help: bool,
    version: bool,
}

fn parse_args<I: IntoIterator<Item = String>>(iter: I) -> anyhow::Result<Args> {
    let mut args = Args {
        bind: None,
        token: None,
        hub_id: None,
        request_timeout_s: None,
        poll_timeout_s: None,
        help: false,
        version: false,
    };
    let mut it = iter.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--bind" => {
                args.bind = Some(it.next().ok_or_else(|| anyhow!("--bind 需要一个地址"))?)
            }
            "--token" => {
                args.token = Some(it.next().ok_or_else(|| anyhow!("--token 需要一个值"))?)
            }
            "--hub-id" => {
                args.hub_id = Some(it.next().ok_or_else(|| anyhow!("--hub-id 需要一个值"))?)
            }
            "--request-timeout" => {
                let v = it
                    .next()
                    .ok_or_else(|| anyhow!("--request-timeout 需要秒数"))?;
                args.request_timeout_s = Some(v.parse().context("--request-timeout 必须是整数秒")?);
            }
            "--poll-timeout" => {
                let v = it.next().ok_or_else(|| anyhow!("--poll-timeout 需要秒数"))?;
                args.poll_timeout_s = Some(v.parse().context("--poll-timeout 必须是整数秒")?);
            }
            "-h" | "--help" => args.help = true,
            "--version" | "-V" => args.version = true,
            other => bail!("未知参数：{other}（用 --help 查看用法）"),
        }
    }
    Ok(args)
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn build_config(args: &Args) -> anyhow::Result<(RelayConfig, String)> {
    let token = args
        .token
        .clone()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| env_nonempty("RELAY_TOKEN"))
        .ok_or_else(|| anyhow!("缺少 --token（或环境变量 RELAY_TOKEN）"))?;
    let bind = args
        .bind
        .clone()
        .or_else(|| env_nonempty("RELAY_BIND"))
        .unwrap_or_else(|| "0.0.0.0:8790".to_string());
    let hub_id = args
        .hub_id
        .clone()
        .or_else(|| env_nonempty("RELAY_HUB_ID"));
    if let Some(id) = &hub_id {
        if id.is_empty()
            || id.len() > 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            bail!("--hub-id 只能包含字母、数字、-、_，长度 1-64");
        }
    }
    let mut cfg = RelayConfig::new(token).with_hub_id(hub_id);
    if let Some(s) = args.request_timeout_s {
        if s == 0 {
            bail!("--request-timeout 必须大于 0");
        }
        cfg.request_timeout = Duration::from_secs(s);
    } else {
        cfg.request_timeout = DEFAULT_REQUEST_TIMEOUT;
    }
    if let Some(s) = args.poll_timeout_s {
        if s == 0 {
            bail!("--poll-timeout 必须大于 0");
        }
        cfg.poll_timeout = Duration::from_secs(s);
    } else {
        cfg.poll_timeout = DEFAULT_POLL_TIMEOUT;
    }
    Ok((cfg, bind))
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
        println!("dwell-relay {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let (cfg, bind_text) = match build_config(&args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("配置错误：{e}\n\n{HELP}");
            std::process::exit(2);
        }
    };
    let bind: SocketAddr = bind_text
        .parse()
        .with_context(|| format!("监听地址非法：{bind_text}（示例 0.0.0.0:8790）"))?;
    tracing::info!(
        hub_id = ?cfg.hub_id,
        request_timeout_s = cfg.request_timeout.as_secs(),
        poll_timeout_s = cfg.poll_timeout.as_secs(),
        "dwell-relay 启动（只做转发，不存储业务数据）"
    );
    dwell_relay::serve(cfg, bind).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_build_config() {
        let a = parse_args(
            [
                "--bind",
                "127.0.0.1:9999",
                "--token",
                "abc",
                "--hub-id",
                "home-1",
                "--request-timeout",
                "5",
            ]
            .map(String::from),
        )
        .unwrap();
        let (cfg, bind) = build_config(&a).unwrap();
        assert_eq!(bind, "127.0.0.1:9999");
        assert_eq!(cfg.token, "abc");
        assert_eq!(cfg.hub_id.as_deref(), Some("home-1"));
        assert_eq!(cfg.request_timeout, Duration::from_secs(5));
        assert!(parse_args(["--nope".to_string()]).is_err());
        // 缺 token 且环境变量未设置时报错
        let empty = parse_args(Vec::<String>::new()).unwrap();
        if std::env::var("RELAY_TOKEN").is_err() {
            assert!(build_config(&empty).is_err());
        }
        let bad = parse_args(["--token".into(), "x".into(), "--hub-id".into(), "a/b".into()]).unwrap();
        assert!(build_config(&bad).is_err());
    }
}
