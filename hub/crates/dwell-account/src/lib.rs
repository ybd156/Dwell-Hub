//! 栖居账号绑定：各生态云登录与设备/密钥获取（参考 Home Assistant 开源插件协议）。
//!
//! - [`gree`]：格力云 `UserLoginV2` → `GetHomes` → `GetDevsInRoomsOfHomeV2`，拿到本地控制 key。
//! - [`midea`]：美的美居（MeijuCloud）账号登录 → 家庭 → 设备列表 → `getToken` 拿本地 token/key。
//! - 本 crate 只做云端协议与纯计算，不落盘、不打日志凭据；存储由 `dwell-store` 加密保存。

pub mod gree;
pub mod midea;
pub mod xiaomi;

/// 账号协议层错误。错误消息不包含密码、token、key。
#[derive(Debug, thiserror::Error)]
pub enum AccountError {
    #[error("网络请求失败：{0}")]
    Network(String),
    #[error("云端返回 HTTP {0}")]
    Http(u16),
    #[error("云端响应无法解析：{0}")]
    InvalidResponse(String),
    #[error("登录失败：{0}")]
    Login(String),
    #[error("加密/编码错误：{0}")]
    Crypto(String),
    #[error("不支持：{0}")]
    Unsupported(String),
}

impl From<reqwest::Error> for AccountError {
    fn from(e: reqwest::Error) -> Self {
        // reqwest 的 Display 含 URL，但不含请求体/响应体；仍是安全可记录的。
        AccountError::Network(e.to_string())
    }
}

/// UTC 秒 → 公历日期时间（Howard Hinnant 算法），避免引入时间库。
pub(crate) fn utc_components(secs: i64) -> (i32, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400) as u32;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = (y + if m <= 2 { 1 } else { 0 }) as i32;
    (year, m, d, rem / 3600, (rem % 3600) / 60, rem % 60)
}

pub(crate) fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) fn random_req_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_components_matches_known_dates() {
        assert_eq!(utc_components(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(utc_components(951_827_045), (2000, 2, 29, 12, 24, 5));
        assert_eq!(utc_components(1_767_323_045), (2026, 1, 2, 3, 4, 5));
    }
}
