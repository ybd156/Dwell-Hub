//! 格力空调“pack”载荷：**JSON 列式状态包**（`cols` + `dat`），不是二进制/半字节布局。
//!
//! 出处：
//! - `tomikaa87/gree-remote` `PythonCLI/gree.py`：`create_status_request_pack`（请求列）、
//!   `get_param`（`cols`/`dat` 一一对应）、`set_param`（`{"opt":[...],"p":[...],"t":"cmd"}`）。
//! - `cmroche/greeclimate` `greeclimate/network.py`：`request_state` / `send_state` 的 pack 结构。
//! - `RobHofmann/HomeAssistant-GreeClimateComponent` `aiogree/api.py` 的列名常量与 `docs/protocol.md`
//!   的字段语义（`Pow`/`Mod`/`SetTem`/`TemRec`/`WdSpd`/`SwUpDn`/`SwingLfRig`/`TemSen`/`TemsSenOut` 等）。
//!
//! 设计原则：**读-改-写**。`GreePack` 保留原始 `cols`/`dat` 与其余顶层字段，强类型 setter 只改目标列，
//! 未知列、未知位、额外字段原样保留；序列化时写回完整包，不会把其它字段清零。

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::crypto::GreeError;

/// 传感器“+40 偏移”约定：多数机型 `TemSen = ℃ + 40`。
pub const TEMSEN_OFFSET: f64 = 40.0;

/// 将明文字节解析为 JSON 值：截取到最后一个 `}`（源码 `rfind('}')` 行为），UTF-8 非法字节按
/// U+FFFD 替换（HA master `decode(errors="replace")`；`gree.py` 是去掉 `0xFF`，效果相近）。
pub fn json_from_pack_bytes(plain: &[u8]) -> Result<Value, GreeError> {
    let end = plain.iter().rposition(|&b| b == b'}').ok_or_else(|| {
        GreeError::Protocol("decrypted pack does not contain a JSON object terminator `}`".into())
    })?;
    let text = String::from_utf8_lossy(&plain[..=end]);
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| GreeError::Protocol(format!("decrypted pack is not valid JSON: {e}")))?;
    if !value.is_object() {
        return Err(GreeError::Protocol(
            "decrypted pack is not a JSON object".into(),
        ));
    }
    Ok(value)
}

/// 从 JSON 文本解析（测试/构造用）。
pub fn json_from_pack_str(text: &str) -> Result<Value, GreeError> {
    json_from_pack_bytes(text.as_bytes())
}

/// 运行模式（`Mod` 列）：0 auto, 1 cool, 2 dry, 3 fan, 4 heat。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GreeMode {
    Auto,
    Cool,
    Dry,
    Fan,
    Heat,
}

impl GreeMode {
    pub const ALL: [GreeMode; 5] = [
        GreeMode::Auto,
        GreeMode::Cool,
        GreeMode::Dry,
        GreeMode::Fan,
        GreeMode::Heat,
    ];

    pub fn code(self) -> i64 {
        match self {
            GreeMode::Auto => 0,
            GreeMode::Cool => 1,
            GreeMode::Dry => 2,
            GreeMode::Fan => 3,
            GreeMode::Heat => 4,
        }
    }

    pub fn from_code(code: i64) -> Option<Self> {
        match code {
            0 => Some(GreeMode::Auto),
            1 => Some(GreeMode::Cool),
            2 => Some(GreeMode::Dry),
            3 => Some(GreeMode::Fan),
            4 => Some(GreeMode::Heat),
            _ => None,
        }
    }

    /// 属性/能力字符串（与前端 `QJ.AC_MODES` 的键一致）：`auto`/`cool`/`dry`/`fan`/`heat`。
    pub fn as_str(self) -> &'static str {
        match self {
            GreeMode::Auto => "auto",
            GreeMode::Cool => "cool",
            GreeMode::Dry => "dry",
            GreeMode::Fan => "fan",
            GreeMode::Heat => "heat",
        }
    }

    /// 解析模式名（大小写不敏感，也接受数字码字符串）。
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "0" => Some(GreeMode::Auto),
            "cool" | "1" => Some(GreeMode::Cool),
            "dry" | "2" => Some(GreeMode::Dry),
            "fan" | "3" => Some(GreeMode::Fan),
            "heat" | "4" => Some(GreeMode::Heat),
            _ => None,
        }
    }
}

/// 风速（`WdSpd` 列）：0 auto, 1 low, 2 medium-low, 3 medium, 4 medium-high, 5 high。
/// 3 速机型只有 0/1/3/5（见 HA `docs/protocol.md`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GreeFanSpeed {
    Auto,
    Low,
    LowMedium,
    Medium,
    MediumHigh,
    High,
}

impl GreeFanSpeed {
    pub const ALL: [GreeFanSpeed; 6] = [
        GreeFanSpeed::Auto,
        GreeFanSpeed::Low,
        GreeFanSpeed::LowMedium,
        GreeFanSpeed::Medium,
        GreeFanSpeed::MediumHigh,
        GreeFanSpeed::High,
    ];

    pub fn code(self) -> i64 {
        match self {
            GreeFanSpeed::Auto => 0,
            GreeFanSpeed::Low => 1,
            GreeFanSpeed::LowMedium => 2,
            GreeFanSpeed::Medium => 3,
            GreeFanSpeed::MediumHigh => 4,
            GreeFanSpeed::High => 5,
        }
    }

    pub fn from_code(code: i64) -> Option<Self> {
        match code {
            0 => Some(GreeFanSpeed::Auto),
            1 => Some(GreeFanSpeed::Low),
            2 => Some(GreeFanSpeed::LowMedium),
            3 => Some(GreeFanSpeed::Medium),
            4 => Some(GreeFanSpeed::MediumHigh),
            5 => Some(GreeFanSpeed::High),
            _ => None,
        }
    }

    /// 协议/源码枚举名：`auto`/`low`/`medium_low`/`medium`/`medium_high`/`high`。
    pub fn as_str(self) -> &'static str {
        match self {
            GreeFanSpeed::Auto => "auto",
            GreeFanSpeed::Low => "low",
            GreeFanSpeed::LowMedium => "medium_low",
            GreeFanSpeed::Medium => "medium",
            GreeFanSpeed::MediumHigh => "medium_high",
            GreeFanSpeed::High => "high",
        }
    }

    /// 上报给 dwell-core 的属性值（对齐前端 `QJ.AC_FANS` 的 4 档键：`auto`/`low`/`mid`/`high`）。
    /// 协议里的 `medium_low`(2) 归入 `low`，`medium_high`(4) 归入 `high`（有损，见 README）。
    pub fn property_str(self) -> &'static str {
        match self {
            GreeFanSpeed::Auto => "auto",
            GreeFanSpeed::Low | GreeFanSpeed::LowMedium => "low",
            GreeFanSpeed::Medium => "mid",
            GreeFanSpeed::MediumHigh | GreeFanSpeed::High => "high",
        }
    }

    /// 解析风速字符串（大小写不敏感）。接受前端 4 档键 `auto/low/mid/high` 与协议细档名
    /// `medium_low/medium/medium_high` 以及数字码。
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "0" => Some(GreeFanSpeed::Auto),
            "low" | "lowest" | "1" => Some(GreeFanSpeed::Low),
            "medium_low" | "medium-low" | "low_medium" | "low-medium" | "low_mid" | "2" => {
                Some(GreeFanSpeed::LowMedium)
            }
            "medium" | "med" | "mid" | "3" => Some(GreeFanSpeed::Medium),
            "medium_high" | "medium-high" | "high_medium" | "high-medium" | "high_mid"
            | "mid_high" | "4" => Some(GreeFanSpeed::MediumHigh),
            "high" | "highest" | "5" => Some(GreeFanSpeed::High),
            _ => None,
        }
    }
}

/// 垂直扫风（`SwUpDn` 列）原始档位。0 默认/关，1 全范围扫风，2..=6 固定位置（最上→最下），
/// 7 最下扫风，8..=11 固定区域（中下→最上）。出处：HA `docs/protocol.md`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GreeVerticalSwing {
    Default,
    FullSwing,
    Upmost,
    MiddleUp,
    Middle,
    MiddleLow,
    Lowest,
    SwingDownmost,
    MiddleLowRegion,
    MiddleRegion,
    MiddleUpRegion,
    UpmostRegion,
}

impl GreeVerticalSwing {
    pub fn code(self) -> i64 {
        match self {
            GreeVerticalSwing::Default => 0,
            GreeVerticalSwing::FullSwing => 1,
            GreeVerticalSwing::Upmost => 2,
            GreeVerticalSwing::MiddleUp => 3,
            GreeVerticalSwing::Middle => 4,
            GreeVerticalSwing::MiddleLow => 5,
            GreeVerticalSwing::Lowest => 6,
            GreeVerticalSwing::SwingDownmost => 7,
            GreeVerticalSwing::MiddleLowRegion => 8,
            GreeVerticalSwing::MiddleRegion => 9,
            GreeVerticalSwing::MiddleUpRegion => 10,
            GreeVerticalSwing::UpmostRegion => 11,
        }
    }

    pub fn from_code(code: i64) -> Option<Self> {
        Some(match code {
            0 => GreeVerticalSwing::Default,
            1 => GreeVerticalSwing::FullSwing,
            2 => GreeVerticalSwing::Upmost,
            3 => GreeVerticalSwing::MiddleUp,
            4 => GreeVerticalSwing::Middle,
            5 => GreeVerticalSwing::MiddleLow,
            6 => GreeVerticalSwing::Lowest,
            7 => GreeVerticalSwing::SwingDownmost,
            8 => GreeVerticalSwing::MiddleLowRegion,
            9 => GreeVerticalSwing::MiddleRegion,
            10 => GreeVerticalSwing::MiddleUpRegion,
            11 => GreeVerticalSwing::UpmostRegion,
            _ => return None,
        })
    }

    /// 是否处于摆动状态（全范围扫风 1 或 最下扫风 7）。
    pub fn is_swinging(self) -> bool {
        matches!(
            self,
            GreeVerticalSwing::FullSwing | GreeVerticalSwing::SwingDownmost
        )
    }
}

/// 水平扫风（`SwingLfRig` 列）原始档位：0 默认/关，1 全范围扫风，2..=6 固定位置（最左→最右）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GreeHorizontalSwing {
    Default,
    FullSwing,
    Leftmost,
    MiddleLeft,
    Middle,
    MiddleRight,
    Rightmost,
}

impl GreeHorizontalSwing {
    pub fn code(self) -> i64 {
        match self {
            GreeHorizontalSwing::Default => 0,
            GreeHorizontalSwing::FullSwing => 1,
            GreeHorizontalSwing::Leftmost => 2,
            GreeHorizontalSwing::MiddleLeft => 3,
            GreeHorizontalSwing::Middle => 4,
            GreeHorizontalSwing::MiddleRight => 5,
            GreeHorizontalSwing::Rightmost => 6,
        }
    }

    pub fn from_code(code: i64) -> Option<Self> {
        Some(match code {
            0 => GreeHorizontalSwing::Default,
            1 => GreeHorizontalSwing::FullSwing,
            2 => GreeHorizontalSwing::Leftmost,
            3 => GreeHorizontalSwing::MiddleLeft,
            4 => GreeHorizontalSwing::Middle,
            5 => GreeHorizontalSwing::MiddleRight,
            6 => GreeHorizontalSwing::Rightmost,
            _ => return None,
        })
    }

    pub fn is_swinging(self) -> bool {
        matches!(self, GreeHorizontalSwing::FullSwing)
    }
}

/// 一轮状态查询请求的列（`t = "status"`）。共 20 列，低于源码中观察到的部分固件 ~29 列上限。
/// 含核心控制列 + 传感器 + 固件版本 `hid`。
pub const STATUS_COLUMNS: &[&str] = &[
    "Pow",
    "Mod",
    "SetTem",
    "TemRec",
    "TemUn",
    "WdSpd",
    "SwUpDn",
    "SwingLfRig",
    "Lig",
    "SwhSlp",
    "Tur",
    "Quiet",
    "Blo",
    "Health",
    "Air",
    "StHt",
    "SvSt",
    "TemSen",
    "TemsSenOut",
    "hid",
];

/// 解码后的格力状态包（`{"t":"dat","mac":..,"r":200,"cols":[...],"dat":[...]}`）。
///
/// 其余顶层字段（`t`/`r`/`hid` 之外的未知字段等）保存在 `extra` 中并原样写回。
#[derive(Debug, Clone, PartialEq)]
pub struct GreePack {
    mac: Option<String>,
    cols: Vec<String>,
    dat: Vec<Value>,
    extra: Map<String, Value>,
}

impl GreePack {
    /// 从 `cols`/`dat` 构造（mock 与测试用）。`cols` 与 `dat` 长度必须一致。
    pub fn from_cols_dat(
        mac: Option<&str>,
        cols: &[&str],
        dat: Vec<Value>,
    ) -> Result<Self, GreeError> {
        if cols.len() != dat.len() {
            return Err(GreeError::Protocol(format!(
                "cols/dat length mismatch: cols={} dat={}",
                cols.len(),
                dat.len()
            )));
        }
        Ok(Self {
            mac: mac.map(str::to_string),
            cols: cols.iter().map(|c| (*c).to_string()).collect(),
            dat,
            extra: Map::new(),
        })
    }

    /// 从解密后的明文字节构造。
    pub fn from_bytes(plain: &[u8]) -> Result<Self, GreeError> {
        Self::from_value(json_from_pack_bytes(plain)?)
    }

    /// 从 JSON 文本构造。
    pub fn from_json_str(text: &str) -> Result<Self, GreeError> {
        Self::from_value(json_from_pack_str(text)?)
    }

    /// 从已解析的 JSON 值构造。必须是带 `cols`/`dat` 数组且等长的对象。
    pub fn from_value(value: Value) -> Result<Self, GreeError> {
        let Value::Object(mut obj) = value else {
            return Err(GreeError::Protocol("gree pack is not a JSON object".into()));
        };
        let cols_value = obj
            .remove("cols")
            .ok_or_else(|| GreeError::Protocol("gree status pack missing `cols`".into()))?;
        let dat_value = obj
            .remove("dat")
            .ok_or_else(|| GreeError::Protocol("gree status pack missing `dat`".into()))?;
        let Value::Array(cols_arr) = cols_value else {
            return Err(GreeError::Protocol(
                "gree pack `cols` is not an array".into(),
            ));
        };
        let Value::Array(dat) = dat_value else {
            return Err(GreeError::Protocol(
                "gree pack `dat` is not an array".into(),
            ));
        };
        let mut cols = Vec::with_capacity(cols_arr.len());
        for c in cols_arr {
            match c {
                Value::String(s) => cols.push(s),
                other => {
                    return Err(GreeError::Protocol(format!(
                        "gree pack `cols` contains non-string item {other}"
                    )))
                }
            }
        }
        if cols.len() != dat.len() {
            return Err(GreeError::Protocol(format!(
                "gree pack cols/dat length mismatch: cols={} dat={}",
                cols.len(),
                dat.len()
            )));
        }
        let mac = obj.remove("mac").and_then(|v| match v {
            Value::String(s) if !s.is_empty() => Some(s),
            _ => None,
        });
        Ok(Self {
            mac,
            cols,
            dat,
            extra: obj,
        })
    }

    /// 序列化为 JSON 值。保留 `extra` 字段；`cols`/`dat`/`mac` 以当前状态为准。
    pub fn to_value(&self) -> Value {
        let mut obj = self.extra.clone();
        obj.remove("cols");
        obj.remove("dat");
        obj.remove("mac");
        if !obj.contains_key("t") {
            obj.insert("t".into(), Value::String("dat".into()));
        }
        if let Some(mac) = &self.mac {
            obj.insert("mac".into(), Value::String(mac.clone()));
        }
        obj.insert(
            "cols".into(),
            Value::Array(self.cols.iter().cloned().map(Value::String).collect()),
        );
        obj.insert("dat".into(), Value::Array(self.dat.clone()));
        Value::Object(obj)
    }

    pub fn to_json_string(&self) -> String {
        self.to_value().to_string()
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        self.to_json_string().into_bytes()
    }

    pub fn mac(&self) -> Option<&str> {
        self.mac.as_deref()
    }

    pub fn cols(&self) -> &[String] {
        &self.cols
    }

    pub fn dat(&self) -> &[Value] {
        &self.dat
    }

    /// 设备是否上报了某列。
    pub fn has_col(&self, col: &str) -> bool {
        self.cols.iter().any(|c| c == col)
    }

    /// 取某列的原始 JSON 值。
    pub fn raw(&self, col: &str) -> Option<&Value> {
        let idx = self.cols.iter().position(|c| c == col)?;
        self.dat.get(idx)
    }

    /// 取某列的整数值（数字或可解析为整数的字符串）。
    pub fn raw_i64(&self, col: &str) -> Option<i64> {
        match self.raw(col)? {
            Value::Number(n) => n
                .as_i64()
                .or_else(|| n.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64)),
            Value::String(s) => s.trim().parse::<i64>().ok(),
            _ => None,
        }
    }

    /// 取某列的浮点值（数字或可解析为浮点的字符串）。
    pub fn raw_f64(&self, col: &str) -> Option<f64> {
        match self.raw(col)? {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        }
    }

    /// 修改已存在列的原始值（只改这一列，其余列与额外字段保持不变）。
    pub fn set_raw(&mut self, col: &str, value: Value) -> Result<(), GreeError> {
        let idx =
            self.cols.iter().position(|c| c == col).ok_or_else(|| {
                GreeError::Unsupported(format!("device pack has no column `{col}`"))
            })?;
        if let Some(slot) = self.dat.get_mut(idx) {
            *slot = value;
        }
        Ok(())
    }

    /// 追加或更新一列（用于构造/测试；适配器路径不会用它掩盖“设备未上报该列”）。
    pub fn insert_raw(&mut self, col: &str, value: Value) {
        if let Some(idx) = self.cols.iter().position(|c| c == col) {
            if let Some(slot) = self.dat.get_mut(idx) {
                *slot = value;
            }
        } else {
            self.cols.push(col.to_string());
            self.dat.push(value);
        }
    }

    /// 设置/覆盖 pack 的顶层附加字段（如 `r: 200`、`model`）。`cols`/`dat`/`mac` 仍以当前状态为准。
    pub fn set_extra(&mut self, key: &str, value: Value) {
        self.extra.insert(key.to_string(), value);
    }

    fn set_int_col(&mut self, col: &str, value: i64) -> Result<(), GreeError> {
        self.set_raw(col, json!(value))
    }

    fn set_bool_col(&mut self, col: &str, on: bool) -> Result<(), GreeError> {
        self.set_int_col(col, i64::from(on))
    }

    /// 开关机（`Pow`，0/1）。
    pub fn power(&self) -> Option<bool> {
        self.raw_i64("Pow").map(|v| v != 0)
    }

    pub fn set_power(&mut self, on: bool) -> Result<(), GreeError> {
        self.set_bool_col("Pow", on)
    }

    /// 运行模式（`Mod`）。
    pub fn mode(&self) -> Option<GreeMode> {
        GreeMode::from_code(self.raw_i64("Mod")?)
    }

    pub fn set_mode(&mut self, mode: GreeMode) -> Result<(), GreeError> {
        self.set_int_col("Mod", mode.code())
    }

    /// 目标温度（℃）：`SetTem` 整数部分 + `TemRec` 半度位（0.5）。未上报 `SetTem` 时为 `None`。
    pub fn target_temp(&self) -> Option<f32> {
        let base = self.raw_i64("SetTem")?;
        let half = self.raw_i64("TemRec").unwrap_or(0) != 0;
        Some(base as f32 + if half { 0.5 } else { 0.0 })
    }

    /// 设置目标温度（整数 16–30℃）。非法值返回 [`GreeError::Invalid`]；设备未上报 `SetTem`
    /// 返回 [`GreeError::Unsupported`]。若设备上报 `TemRec`，同时把半度位清 0。
    pub fn set_target_temp(&mut self, temp: u8) -> Result<(), GreeError> {
        if !(16..=30).contains(&temp) {
            return Err(GreeError::Invalid(format!(
                "target_temp {temp} out of range 16..=30"
            )));
        }
        self.set_int_col("SetTem", i64::from(temp))?;
        if self.has_col("TemRec") {
            self.set_int_col("TemRec", 0)?;
        }
        Ok(())
    }

    /// 风速（`WdSpd`）。
    pub fn fan_speed(&self) -> Option<GreeFanSpeed> {
        GreeFanSpeed::from_code(self.raw_i64("WdSpd")?)
    }

    pub fn set_fan_speed(&mut self, fan: GreeFanSpeed) -> Result<(), GreeError> {
        self.set_int_col("WdSpd", fan.code())
    }

    /// 垂直扫风原始档位（`SwUpDn`）。
    pub fn vertical_swing(&self) -> Option<GreeVerticalSwing> {
        GreeVerticalSwing::from_code(self.raw_i64("SwUpDn")?)
    }

    pub fn set_vertical_swing(&mut self, swing: GreeVerticalSwing) -> Result<(), GreeError> {
        self.set_int_col("SwUpDn", swing.code())
    }

    /// 水平扫风原始档位（`SwingLfRig`）。
    pub fn horizontal_swing(&self) -> Option<GreeHorizontalSwing> {
        GreeHorizontalSwing::from_code(self.raw_i64("SwingLfRig")?)
    }

    pub fn set_horizontal_swing(&mut self, swing: GreeHorizontalSwing) -> Result<(), GreeError> {
        self.set_int_col("SwingLfRig", swing.code())
    }

    /// 扫风开关（dwell 的 `swing` 属性）：垂直扫风是否处于摆动档（`SwUpDn` 为 1 或 7）。
    /// 固定风向（2..=6、8..=11）与默认档（0）视为关。
    pub fn swing(&self) -> Option<bool> {
        self.vertical_swing().map(GreeVerticalSwing::is_swinging)
    }

    /// 开/关垂直扫风：开 → `SwUpDn = 1`（全范围扫风），关 → `SwUpDn = 0`。
    pub fn set_swing(&mut self, on: bool) -> Result<(), GreeError> {
        self.set_int_col("SwUpDn", if on { 1 } else { 0 })
    }

    fn raw_sensor(&self, col: &str) -> Option<f64> {
        let v = self.raw_f64(col)?;
        if v > 0.0 {
            Some(v)
        } else {
            None
        }
    }

    /// 选择室内温度原始值并判定是否带 +40 偏移。
    ///
    /// 规则（据 HA `TempOffsetResolver` 的“未决时按无偏移”默认与 issue 592）：
    /// - 优先 `TemSen`；若 `TemSen < 20` 且 `EnvTem >= 40`，改信 `EnvTem`（制热时 `EnvTem` 偏高/`TemSen` 可能是别的量）。
    /// - 原始值 `> 40` 判为带偏移（`℃ = raw - 40`），否则按直报（`℃ = raw`）。
    /// - 原始值 `0` 视为缺失。
    // UNVERIFIED: 原始值落在 20..=40 的歧义区间时假定直报；真机需对照格力 App 校准。
    fn indoor_sample(&self) -> Option<(f64, bool)> {
        let tem = self.raw_sensor("TemSen");
        let env = self.raw_sensor("EnvTem");
        let raw = match (tem, env) {
            (Some(t), Some(e)) if t < 20.0 && e >= 40.0 => e,
            (Some(t), _) => t,
            (None, Some(e)) => e,
            (None, None) => return None,
        };
        Some((raw, raw > 40.0))
    }

    fn decode_sensor(raw: f64, offset: bool) -> f32 {
        let celsius = if offset { raw - TEMSEN_OFFSET } else { raw };
        // 0.5℃ 分辨率：四舍五入到最近的半度。
        ((celsius * 2.0).round() / 2.0) as f32
    }

    /// 室内温度（℃），只读。带 +40 偏移自动判定；分辨率 0.5℃。
    pub fn indoor_temp(&self) -> Option<f32> {
        let (raw, offset) = self.indoor_sample()?;
        Some(Self::decode_sensor(raw, offset))
    }

    /// 室外温度（℃），只读。优先 `TemsSenOut`，否则 `OutEnvTem`；原始值 0 视为缺失。
    /// 偏移判定跟随室内传感器（若室内缺失则 `raw > 60` 判为带偏移）。
    // UNVERIFIED: 室外传感器偏移判定与部分机型不提供该列；真机需核对。
    pub fn outdoor_temp(&self) -> Option<f32> {
        let raw = self
            .raw_sensor("TemsSenOut")
            .or_else(|| self.raw_sensor("OutEnvTem"))?;
        let offset = match self.indoor_sample() {
            Some((_, offset)) => offset,
            None => raw > 60.0,
        };
        Some(Self::decode_sensor(raw, offset))
    }

    /// 固件版本串（`hid` 列），例如 `362001065279+U-WB05RT13V1.45.bin`。
    pub fn firmware(&self) -> Option<&str> {
        self.raw("hid")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    }

    /// 返回相对 `other` 发生变化的列名（按本包列顺序）。
    pub fn changed_cols(&self, other: &GreePack) -> Vec<String> {
        self.cols
            .iter()
            .filter(|col| self.raw(col) != other.raw(col))
            .cloned()
            .collect()
    }

    /// 取若干列的当前原始值（用于构造命令的 `p`）。
    pub fn values_of(&self, cols: &[String]) -> Vec<Value> {
        cols.iter()
            .map(|c| self.raw(c).cloned().unwrap_or(Value::Null))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{"t":"dat","mac":"00005e005302","r":200,"cols":["Pow","Mod","SetTem","TemRec","TemUn","WdSpd","SwUpDn","SwingLfRig","Lig","SwhSlp","Tur","Quiet","TemSen","TemsSenOut","hid","VendorX"],"dat":[1,1,24,0,0,3,1,0,1,0,0,0,64,71,"362001065279+U-WB05RT13V1.45.bin",777]}"#;

    fn sample() -> GreePack {
        GreePack::from_json_str(SAMPLE).unwrap()
    }

    #[test]
    fn parses_real_shape_sample_and_roundtrips() {
        let p = sample();
        assert_eq!(p.mac(), Some("00005e005302"));
        assert_eq!(p.cols().len(), 16);
        assert_eq!(p.dat().len(), 16);
        assert_eq!(p.power(), Some(true));
        assert_eq!(p.mode(), Some(GreeMode::Cool));
        assert_eq!(p.target_temp(), Some(24.0));
        assert_eq!(p.fan_speed(), Some(GreeFanSpeed::Medium));
        assert_eq!(p.vertical_swing(), Some(GreeVerticalSwing::FullSwing));
        assert_eq!(p.swing(), Some(true));
        assert_eq!(p.horizontal_swing(), Some(GreeHorizontalSwing::Default));
        assert_eq!(p.indoor_temp(), Some(24.0));
        assert_eq!(p.outdoor_temp(), Some(31.0));
        assert_eq!(p.firmware(), Some("362001065279+U-WB05RT13V1.45.bin"));
        // 序列化后再解析完全一致（含未知列 VendorX 与额外字段 r）
        let round = GreePack::from_json_str(&p.to_json_string()).unwrap();
        assert_eq!(round, p);
        assert_eq!(round.raw("VendorX"), Some(&json!(777)));
        assert_eq!(round.to_value()["r"], json!(200));
        assert_eq!(round.to_value()["t"], json!("dat"));
    }

    #[test]
    fn read_modify_write_preserves_everything_else() {
        let orig = sample();
        let mut p = orig.clone();
        p.set_power(false).unwrap();
        p.set_target_temp(21).unwrap();
        p.set_mode(GreeMode::Heat).unwrap();
        p.set_fan_speed(GreeFanSpeed::High).unwrap();
        p.set_swing(false).unwrap();
        assert_eq!(
            p.changed_cols(&orig),
            vec!["Pow", "Mod", "SetTem", "WdSpd", "SwUpDn"]
        );
        // 其它列（含未知列）逐一保持
        for col in [
            "TemRec",
            "TemUn",
            "SwingLfRig",
            "Lig",
            "SwhSlp",
            "Tur",
            "Quiet",
            "TemSen",
            "TemsSenOut",
            "hid",
            "VendorX",
        ] {
            assert_eq!(p.raw(col), orig.raw(col), "column {col} must be preserved");
        }
        assert_eq!(p.raw("VendorX"), Some(&json!(777)));
        assert_eq!(p.to_value()["r"], json!(200));
        assert_eq!(p.extra.len(), 2); // t, r
    }

    #[test]
    fn setters_reject_absent_columns() {
        let mut p = GreePack::from_cols_dat(
            Some("00005e005303"),
            &["Pow", "Mod"],
            vec![json!(0), json!(1)],
        )
        .unwrap();
        assert!(matches!(
            p.set_target_temp(24),
            Err(GreeError::Unsupported(_))
        ));
        assert!(matches!(p.set_mode(GreeMode::Heat), Ok(())));
        assert!(matches!(
            p.set_fan_speed(GreeFanSpeed::Auto),
            Err(GreeError::Unsupported(_))
        ));
        assert!(matches!(p.set_swing(true), Err(GreeError::Unsupported(_))));
        assert!(matches!(
            p.set_vertical_swing(GreeVerticalSwing::FullSwing),
            Err(GreeError::Unsupported(_))
        ));
        assert!(matches!(
            p.set_raw("Nope", json!(1)),
            Err(GreeError::Unsupported(_))
        ));
        // 失败后原值不变
        assert_eq!(p.mode(), Some(GreeMode::Heat));
        assert_eq!(p.power(), Some(false));
    }

    #[test]
    fn target_temp_validation_and_half_degree() {
        let mut p = GreePack::from_cols_dat(None, &["SetTem", "TemRec"], vec![json!(24), json!(1)])
            .unwrap();
        assert_eq!(p.target_temp(), Some(24.5));
        assert!(matches!(p.set_target_temp(15), Err(GreeError::Invalid(_))));
        assert!(matches!(p.set_target_temp(31), Err(GreeError::Invalid(_))));
        assert_eq!(
            p.target_temp(),
            Some(24.5),
            "invalid set leaves pack unchanged"
        );
        p.set_target_temp(16).unwrap();
        assert_eq!(p.target_temp(), Some(16.0));
        assert_eq!(p.raw("TemRec"), Some(&json!(0)));
        p.set_target_temp(30).unwrap();
        assert_eq!(p.raw("SetTem"), Some(&json!(30)));
    }

    #[test]
    fn mode_mapping() {
        for (code, mode) in [
            (0, GreeMode::Auto),
            (1, GreeMode::Cool),
            (2, GreeMode::Dry),
            (3, GreeMode::Fan),
            (4, GreeMode::Heat),
        ] {
            assert_eq!(mode.code(), code);
            assert_eq!(GreeMode::from_code(code), Some(mode));
            assert_eq!(GreeMode::parse(mode.as_str()), Some(mode));
        }
        assert_eq!(GreeMode::from_code(5), None);
        assert_eq!(GreeMode::from_code(-1), None);
        assert_eq!(GreeMode::parse("HEAT"), Some(GreeMode::Heat));
        assert_eq!(GreeMode::parse("turbo"), None);
    }

    #[test]
    fn fan_mapping_and_property_strings() {
        let cases = [
            (0, GreeFanSpeed::Auto, "auto", "auto"),
            (1, GreeFanSpeed::Low, "low", "low"),
            (2, GreeFanSpeed::LowMedium, "medium_low", "low"),
            (3, GreeFanSpeed::Medium, "medium", "mid"),
            (4, GreeFanSpeed::MediumHigh, "medium_high", "high"),
            (5, GreeFanSpeed::High, "high", "high"),
        ];
        for (code, fan, proto, prop) in cases {
            assert_eq!(fan.code(), code);
            assert_eq!(GreeFanSpeed::from_code(code), Some(fan));
            assert_eq!(fan.as_str(), proto);
            assert_eq!(fan.property_str(), prop);
        }
        assert_eq!(GreeFanSpeed::from_code(6), None);
        assert_eq!(GreeFanSpeed::parse("mid"), Some(GreeFanSpeed::Medium));
        assert_eq!(GreeFanSpeed::parse("MID"), Some(GreeFanSpeed::Medium));
        assert_eq!(
            GreeFanSpeed::parse("medium_low"),
            Some(GreeFanSpeed::LowMedium)
        );
        assert_eq!(
            GreeFanSpeed::parse("medium-high"),
            Some(GreeFanSpeed::MediumHigh)
        );
        assert_eq!(GreeFanSpeed::parse("turbo"), None);
    }

    #[test]
    fn swing_codes_and_boolean_projection() {
        for code in 0..=11 {
            let v = GreeVerticalSwing::from_code(code).unwrap();
            assert_eq!(v.code(), code);
            assert_eq!(v.is_swinging(), code == 1 || code == 7);
        }
        assert_eq!(GreeVerticalSwing::from_code(12), None);
        for code in 0..=6 {
            let h = GreeHorizontalSwing::from_code(code).unwrap();
            assert_eq!(h.code(), code);
            assert_eq!(h.is_swinging(), code == 1);
        }
        assert_eq!(GreeHorizontalSwing::from_code(7), None);
        let mut p = sample();
        p.set_vertical_swing(GreeVerticalSwing::SwingDownmost)
            .unwrap();
        assert_eq!(p.swing(), Some(true));
        p.set_vertical_swing(GreeVerticalSwing::Middle).unwrap();
        assert_eq!(p.swing(), Some(false));
    }

    #[test]
    fn indoor_temp_offset_and_direct_heuristics() {
        let mk = |tem: Value, env: Option<Value>| {
            let mut cols = vec!["TemSen"];
            let mut dat = vec![tem];
            if let Some(e) = env {
                cols.push("EnvTem");
                dat.push(e);
            }
            GreePack::from_cols_dat(None, &cols, dat).unwrap()
        };
        // 带偏移：64 → 24
        assert_eq!(mk(json!(64), None).indoor_temp(), Some(24.0));
        // 半度：64.5 → 24.5
        assert_eq!(mk(json!(64.5), None).indoor_temp(), Some(24.5));
        // 直报固件：24 → 24
        assert_eq!(mk(json!(24), None).indoor_temp(), Some(24.0));
        // 字符串数值也接受
        assert_eq!(mk(json!("66"), None).indoor_temp(), Some(26.0));
        // 0 表示缺失
        assert_eq!(mk(json!(0), None).indoor_temp(), None);
        // TemSen < 20 且 EnvTem >= 40：改信 EnvTem（带偏移）
        assert_eq!(mk(json!(18), Some(json!(65))).indoor_temp(), Some(25.0));
        // TemSen 正常时优先 TemSen，即使 EnvTem 更高
        assert_eq!(mk(json!(64), Some(json!(68))).indoor_temp(), Some(24.0));
        // 无传感器列
        let p = GreePack::from_cols_dat(None, &["Pow"], vec![json!(1)]).unwrap();
        assert_eq!(p.indoor_temp(), None);
        assert_eq!(p.outdoor_temp(), None);
    }

    #[test]
    fn outdoor_temp_prefers_temssenout_and_follows_offset_mode() {
        // 直报室内(24) → 室外直报 31
        let p =
            GreePack::from_cols_dat(None, &["TemSen", "TemsSenOut"], vec![json!(24), json!(31)])
                .unwrap();
        assert_eq!(p.outdoor_temp(), Some(31.0));
        // 偏移室内(64) → 室外 71 → 31
        let p =
            GreePack::from_cols_dat(None, &["TemSen", "TemsSenOut"], vec![json!(64), json!(71)])
                .unwrap();
        assert_eq!(p.outdoor_temp(), Some(31.0));
        // 负温：偏移室内 2℃ → 42；室外 -5℃ → 35
        let p =
            GreePack::from_cols_dat(None, &["TemSen", "TemsSenOut"], vec![json!(42), json!(35)])
                .unwrap();
        assert_eq!(p.indoor_temp(), Some(2.0));
        assert_eq!(p.outdoor_temp(), Some(-5.0));
        // 回退到 OutEnvTem；0 视为缺失
        let p = GreePack::from_cols_dat(
            None,
            &["TemSen", "TemsSenOut", "OutEnvTem"],
            vec![json!(64), json!(0), json!(75)],
        )
        .unwrap();
        assert_eq!(p.outdoor_temp(), Some(35.0));
        let p = GreePack::from_cols_dat(None, &["TemSen", "OutEnvTem"], vec![json!(64), json!(0)])
            .unwrap();
        assert_eq!(p.outdoor_temp(), None);
    }

    #[test]
    fn malformed_packs_return_errors_not_panic() {
        assert!(matches!(
            GreePack::from_json_str("not json"),
            Err(GreeError::Protocol(_))
        ));
        assert!(matches!(
            GreePack::from_json_str("[1,2,3]"),
            Err(GreeError::Protocol(_))
        ));
        assert!(matches!(
            GreePack::from_json_str(r#"{"cols":["Pow"]}"#),
            Err(GreeError::Protocol(_))
        ));
        assert!(matches!(
            GreePack::from_json_str(r#"{"cols":["Pow"],"dat":[1,2]}"#),
            Err(GreeError::Protocol(_))
        ));
        assert!(matches!(
            GreePack::from_json_str(r#"{"cols":[1],"dat":[1]}"#),
            Err(GreeError::Protocol(_))
        ));
        assert!(matches!(
            GreePack::from_json_str(r#"{"cols":"Pow","dat":[1]}"#),
            Err(GreeError::Protocol(_))
        ));
        assert!(matches!(
            GreePack::from_bytes(b"garbage without brace"),
            Err(GreeError::Protocol(_))
        ));
        // 空 cols/dat 是合法回包（设备可能什么都不上报）
        let empty = GreePack::from_json_str(r#"{"t":"dat","r":200,"cols":[],"dat":[]}"#).unwrap();
        assert_eq!(empty.power(), None);
        assert!(empty.indoor_temp().is_none());
    }

    #[test]
    fn trailing_garbage_after_brace_is_ignored() {
        let mut bytes = SAMPLE.as_bytes().to_vec();
        bytes.extend_from_slice(&[0xFF, 0xFF, 0x05, b'x']);
        let p = GreePack::from_bytes(&bytes).unwrap();
        assert_eq!(p.power(), Some(true));
    }

    #[test]
    fn status_columns_fit_source_limit() {
        assert!(
            STATUS_COLUMNS.len() <= 29,
            "some firmwares cap status cols near 29"
        );
        assert!(STATUS_COLUMNS.contains(&"Pow"));
        assert!(STATUS_COLUMNS.contains(&"TemSen"));
    }
}
