//! API 层配置。

use std::net::SocketAddr;
use std::path::PathBuf;

/// 飞牛统一网关接入配置：监听 Unix Socket，并只信任该监听上的 `X-Trim-*` 身份头。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatewayConfig {
    /// Socket 路径，飞牛安装后为 `$TRIM_APPDEST/app.sock`（如 `/var/apps/dwellhub/target/app.sock`）。
    pub socket_path: PathBuf,
    /// 网关注册的公开路径前缀，如 `/app/dwellhub`。
    pub prefix: String,
}

impl GatewayConfig {
    /// 规范化前缀：必须以 `/` 开头、去掉末尾斜杠；空值回退 `/app/dwellhub`。
    pub fn new(socket_path: impl Into<PathBuf>, prefix: impl AsRef<str>) -> Self {
        let raw = prefix.as_ref().trim();
        let mut p = if raw.is_empty() {
            "/app/dwellhub".to_string()
        } else if raw.starts_with('/') {
            raw.to_string()
        } else {
            format!("/{raw}")
        };
        while p.len() > 1 && p.ends_with('/') {
            p.pop();
        }
        Self {
            socket_path: socket_path.into(),
            prefix: p,
        }
    }
}

/// `dwell-api` 运行配置。
#[derive(Clone, Debug)]
pub struct ApiConfig {
    /// 监听地址。默认 `0.0.0.0:8787`（局域网可访问）。
    pub bind: SocketAddr,
    /// 可选的静态资源目录（前端原型构建产物）。目录不存在时只记 warn，不影响 API。
    pub static_dir: Option<PathBuf>,
    /// 是否允许任意跨域来源（含 OPTIONS 预检）。默认 `true`，仅适合局域网开发。
    pub cors_permissive: bool,
    /// 设置后改为监听该 Unix Socket（飞牛统一网关模式），不再绑定 TCP 端口。
    pub gateway: Option<GatewayConfig>,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([0, 0, 0, 0], 8787)),
            static_dir: None,
            cors_permissive: true,
            gateway: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_lan_friendly() {
        let cfg = ApiConfig::default();
        assert_eq!(cfg.bind.to_string(), "0.0.0.0:8787");
        assert!(cfg.static_dir.is_none());
        assert!(cfg.cors_permissive);
        assert!(cfg.gateway.is_none());
    }

    #[test]
    fn gateway_prefix_is_normalized() {
        let g = GatewayConfig::new("/tmp/app.sock", "/app/dwellhub/");
        assert_eq!(g.prefix, "/app/dwellhub");
        let g = GatewayConfig::new("/tmp/app.sock", "app/dwellhub");
        assert_eq!(g.prefix, "/app/dwellhub");
        let g = GatewayConfig::new("/tmp/app.sock", "");
        assert_eq!(g.prefix, "/app/dwellhub");
    }
}
