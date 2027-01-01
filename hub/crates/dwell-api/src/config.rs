//! API 层配置。

use std::net::SocketAddr;
use std::path::PathBuf;

/// `dwell-api` 运行配置。
#[derive(Clone, Debug)]
pub struct ApiConfig {
    /// 监听地址。默认 `0.0.0.0:8787`（局域网可访问）。
    pub bind: SocketAddr,
    /// 可选的静态资源目录（前端原型构建产物）。目录不存在时只记 warn，不影响 API。
    pub static_dir: Option<PathBuf>,
    /// 是否允许任意跨域来源（含 OPTIONS 预检）。默认 `true`，仅适合局域网开发。
    pub cors_permissive: bool,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([0, 0, 0, 0], 8787)),
            static_dir: None,
            cors_permissive: true,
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
    }
}
