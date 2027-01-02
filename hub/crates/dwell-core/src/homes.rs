//! 多家庭模型：家庭列表与当前家庭。
//!
//! 持久化在 SQLite `settings` 表的 [`HOMES_STATE_KEY`]；首次启动（无该键）时由
//! 现有单家庭配置（`HomeInfo`）初始化，兼容旧的单家庭数据。

use serde::{Deserialize, Serialize};

use crate::now_ms;
use crate::registry::HomeInfo;

/// 家庭列表与当前家庭在 settings 表中的键。
pub const HOMES_STATE_KEY: &str = "homes.state";
/// 家庭状态版本。
pub const HOMES_STATE_VERSION: u32 = 1;
/// 旧版单家庭应用状态键；首次启动且当前家庭没有独立键时作为迁移来源。
pub const LEGACY_APP_STATE_KEY: &str = crate::app::APP_STATE_KEY;

/// 单个家庭。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Home {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub created_at: i64,
}

/// 多家庭状态。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HomesState {
    #[serde(default = "default_version")]
    pub version: u32,
    pub current_home_id: String,
    #[serde(default)]
    pub homes: Vec<Home>,
}

fn default_version() -> u32 {
    HOMES_STATE_VERSION
}

/// 某家庭的 AppState 持久化键。
pub fn app_state_key(home_id: &str) -> String {
    format!("app.state.{home_id}")
}

impl HomesState {
    /// 用现有单家庭配置初始化（首次启动 / 旧数据迁移）。
    pub fn from_info(info: &HomeInfo) -> Self {
        let name = if info.name.trim().is_empty() {
            "我的家".to_string()
        } else {
            info.name.trim().to_string()
        };
        let id = if info.id.trim().is_empty() {
            "home-1".to_string()
        } else {
            info.id.clone()
        };
        Self {
            version: HOMES_STATE_VERSION,
            current_home_id: id.clone(),
            homes: vec![Home {
                id,
                name,
                created_at: now_ms(),
            }],
        }
    }

    pub fn current(&self) -> Option<&Home> {
        self.homes.iter().find(|h| h.id == self.current_home_id)
    }

    /// 默认家庭：列表中的第一个家庭。
    pub fn default_home_id(&self) -> Option<&str> {
        self.homes.first().map(|h| h.id.as_str())
    }

    /// 设备归属的有效家庭：空归属或指向已删除家庭时落到默认家庭。
    pub fn effective_home_id(&self, raw: &str) -> String {
        if !raw.is_empty() && self.homes.iter().any(|h| h.id == raw) {
            raw.to_string()
        } else {
            self.default_home_id()
                .map(|s| s.to_string())
                .unwrap_or_else(|| self.current_home_id.clone())
        }
    }

    /// 修复不变量：至少一个家庭、当前家庭必须存在。
    pub fn normalize(&mut self) {
        if self.homes.is_empty() {
            let home = Home {
                id: "home-1".into(),
                name: "我的家".into(),
                created_at: now_ms(),
            };
            self.current_home_id = home.id.clone();
            self.homes.push(home);
        }
        if !self.homes.iter().any(|h| h.id == self.current_home_id) {
            self.current_home_id = self.homes[0].id.clone();
        }
        self.version = HOMES_STATE_VERSION;
    }

    pub fn current_info(&self, timezone: &str) -> HomeInfo {
        let cur = self.current().cloned().unwrap_or_else(|| self.homes[0].clone());
        HomeInfo {
            id: cur.id,
            name: cur.name,
            timezone: if timezone.trim().is_empty() {
                "Asia/Shanghai".into()
            } else {
                timezone.to_string()
            },
        }
    }
}
