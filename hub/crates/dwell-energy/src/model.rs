//! 能源读数模型：能源种类、单位归一化、读数结构。

use serde::{Deserialize, Serialize};

/// 统计口径固定为北京时间（UTC+8，无夏令时）：家庭账单的「日/月」按此切分。
pub const TZ_OFFSET_MS: i64 = 8 * 3600 * 1000;
/// 一天的毫秒数。
pub const DAY_MS: i64 = 86_400_000;
/// 默认来源：手工导入 / 本地抄表。
pub const SOURCE_MANUAL: &str = "manual";

/// 能源种类：电 / 水 / 燃气。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnergyKind {
    /// 用电，规范单位 kWh（度）。
    Electricity,
    /// 用水，规范单位 m³（立方米 / 吨）。
    Water,
    /// 燃气，规范单位 m³（立方米 / 方）。
    Gas,
}

impl EnergyKind {
    /// 全部种类（固定顺序）。
    pub const ALL: [EnergyKind; 3] = [Self::Electricity, Self::Water, Self::Gas];

    /// 机器可读名（`electricity` / `water` / `gas`）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Electricity => "electricity",
            Self::Water => "water",
            Self::Gas => "gas",
        }
    }

    /// 中文短标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Electricity => "电",
            Self::Water => "水",
            Self::Gas => "燃气",
        }
    }

    /// 汇总输出使用的规范单位。
    pub fn canonical_unit(self) -> &'static str {
        match self {
            Self::Electricity => "kWh",
            Self::Water | Self::Gas => "m³",
        }
    }

    /// 解析种类名（兼容中英文与常见别名，忽略大小写与首尾空白）。
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim().to_ascii_lowercase();
        match s.as_str() {
            "electricity" | "electric" | "elec" | "power" | "energy" | "kwh" | "kw·h" | "kw.h"
            | "度" | "电" | "用电" | "电量" | "电费" => Some(Self::Electricity),
            "water" | "水" | "用水" | "自来水" | "水费" => Some(Self::Water),
            "gas" | "燃气" | "天然气" | "煤气" | "气" | "用气" | "燃气费" => Some(Self::Gas),
            _ => None,
        }
    }
}

/// 一条能源读数：表示 `ts` 所在本地日（或该时刻所属账期）的用量。
///
/// - `value` 已按 `unit` 归一化：电为 kWh，水/燃气为 m³。
/// - `cost` 为可选的费用（人民币元）；未提供时汇总不显示金额，不做任何估算。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    /// Unix 毫秒时间戳（按 UTC+8 切分日/月）。
    pub ts: i64,
    /// 能源种类。
    pub kind: EnergyKind,
    /// 用量（已归一化）。
    pub value: f64,
    /// 规范单位（`kWh` / `m³`）。
    pub unit: String,
    /// 可选费用（元）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    /// 数据来源（`manual` 表示手工导入）。
    #[serde(default = "default_source")]
    pub source: String,
    /// 可选备注。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

fn default_source() -> String {
    SOURCE_MANUAL.to_string()
}

impl Reading {
    /// 构造一条规范读数（调用方保证 `value` 已归一化到 `kind.canonical_unit()`）。
    pub fn new(ts: i64, kind: EnergyKind, value: f64, cost: Option<f64>) -> Self {
        Self {
            ts,
            kind,
            value,
            unit: kind.canonical_unit().to_string(),
            cost,
            source: default_source(),
            note: None,
        }
    }
}

/// 把输入单位归一化到规范单位，返回 `(换算后的数值, 规范单位)`。
///
/// - 电：`kWh` / `度` / `千瓦时`（原值），`Wh` / `瓦时`（÷1000），`MWh`（×1000）。
/// - 水：`m³` / `立方米` / `方` / `吨`（原值），`L` / `升`（÷1000）。
/// - 燃气：`m³` / `立方米` / `方` / `Nm³`（原值）。
/// - 单位留空时按规范单位处理。
pub fn normalize_unit(kind: EnergyKind, unit: &str, value: f64) -> Result<(f64, &'static str), String> {
    let u = unit.trim().to_ascii_lowercase().replace(' ', "");
    let canonical = kind.canonical_unit();
    let converted = match kind {
        EnergyKind::Electricity => match u.as_str() {
            "" | "kwh" | "kw·h" | "kw.h" | "kwh(度)" | "度" | "千瓦时" => value,
            "wh" | "瓦时" => value / 1000.0,
            "mwh" => value * 1000.0,
            _ => return Err(format!("电量的单位「{unit}」不支持，仅支持 kWh（度）或 Wh")),
        },
        EnergyKind::Water => match u.as_str() {
            "" | "m3" | "m³" | "m^3" | "立方米" | "方" | "吨" | "t" | "ton" => value,
            "l" | "升" | "liter" | "litre" => value / 1000.0,
            _ => return Err(format!("用水的单位「{unit}」不支持，仅支持 m³（立方米/吨）或 L（升）")),
        },
        EnergyKind::Gas => match u.as_str() {
            "" | "m3" | "m³" | "m^3" | "nm3" | "nm³" | "立方米" | "方" => value,
            _ => return Err(format!("燃气的单位「{unit}」不支持，仅支持 m³（立方米/方）")),
        },
    };
    Ok((converted, canonical))
}
