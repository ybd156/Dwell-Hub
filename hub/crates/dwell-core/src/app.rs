//! 家居应用层模型：场景、自动化、安防与消息。
//!
//! 这些数据由中枢持久化在 SQLite 的 `settings` 表中（键 [`APP_STATE_KEY`]），
//! 并在中枢进程内本地执行：场景/自动化最终都翻译成标准的 [`crate::model::DeviceCommand`]，
//! 经各生态适配器下发；安防与设备事件由中枢生成真实消息，而不是前端示例数据。

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// `settings` 表中保存应用状态的键。
pub const APP_STATE_KEY: &str = "app.state.v1";
/// 当前应用状态结构版本。
pub const APP_STATE_VERSION: u32 = 1;
/// 消息最多保留条数（新的在前）。
pub const MAX_MESSAGES: usize = 200;

/// 安防模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SecurityMode {
    /// 在家布防：外围门磁告警，室内活动不触发。
    Home,
    /// 离家布防：门磁与报警传感器均告警。
    Away,
    /// 撤防。
    #[default]
    Disarm,
}

impl SecurityMode {
    pub fn label(self) -> &'static str {
        match self {
            SecurityMode::Home => "在家布防",
            SecurityMode::Away => "离家布防",
            SecurityMode::Disarm => "已撤防",
        }
    }

    pub fn is_armed(self) -> bool {
        !matches!(self, SecurityMode::Disarm)
    }
}

/// 场景中的单设备动作。`id` 是设备 ID，其余字段是前端物模型字段
/// （`on` / `bri` / `ct` / `target` / `mode` / `fan` / `swing` / `pos` …）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SceneAction {
    pub id: String,
    #[serde(flatten)]
    pub fields: Map<String, Value>,
}

/// 一键场景。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Scene {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub desc: String,
    #[serde(default = "default_icon")]
    pub icon: String,
    #[serde(default = "default_color")]
    pub color: String,
    #[serde(default = "default_bg")]
    pub bg: String,
    #[serde(default)]
    pub actions: Vec<SceneAction>,
    /// 执行场景后同时切换的安防模式。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security: Option<SecurityMode>,
}

/// 自动化触发条件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Trigger {
    /// 每天固定时间（本地时区 `HH:MM`）。
    Time { at: String },
    /// 设备属性满足条件，例如门磁 `open == true`、空调 `indoor > 28`。
    Sensor {
        #[serde(rename = "deviceId")]
        device_id: String,
        field: String,
        op: CompareOp,
        value: Value,
    },
}

/// 传感器条件比较符。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompareOp {
    Eq,
    Ne,
    Gt,
    Gte,
    Lt,
    Lte,
}

impl CompareOp {
    pub fn eval(self, actual: &Value, expected: &Value) -> bool {
        use CompareOp::*;
        match self {
            Eq => values_equal(actual, expected),
            Ne => !values_equal(actual, expected),
            Gt | Gte | Lt | Lte => {
                let (Some(a), Some(b)) = (as_f64(actual), as_f64(expected)) else {
                    return false;
                };
                match self {
                    Gt => a > b,
                    Gte => a >= b,
                    Lt => a < b,
                    Lte => a <= b,
                    _ => false,
                }
            }
        }
    }
}

fn as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

fn values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(_), Value::Number(_))
        | (Value::Bool(_), Value::Number(_))
        | (Value::Number(_), Value::Bool(_)) => {
            matches!((as_f64(a), as_f64(b)), (Some(x), Some(y)) if x == y)
        }
        _ => a == b,
    }
}

/// 自动化执行的动作。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AutoAction {
    /// 执行一个已保存的场景。
    Scene {
        #[serde(rename = "sceneId")]
        scene_id: String,
    },
    /// 直接控制一台设备（字段同 [`SceneAction`]）。
    Device {
        id: String,
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
}

/// 自动化仅在本地时间窗口内生效（`start <= now < end`，可跨午夜）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimeWindow {
    pub start: String,
    pub end: String,
}

/// 自动化规则。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Automation {
    pub id: String,
    pub name: String,
    #[serde(default = "default_icon")]
    pub icon: String,
    #[serde(default = "default_color")]
    pub color: String,
    #[serde(default = "default_bg")]
    pub bg: String,
    #[serde(default)]
    pub enabled: bool,
    pub trigger: Trigger,
    #[serde(default)]
    pub actions: Vec<AutoAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<TimeWindow>,
    /// 以下为界面展示字段，由调用方给出；后端不依赖它们做判断。
    #[serde(rename = "whenIcon", default = "default_clock_icon")]
    pub when_icon: String,
    #[serde(default)]
    pub when: String,
    #[serde(default)]
    pub cond: String,
    #[serde(rename = "thenIcon", default = "default_sparkles_icon")]
    pub then_icon: String,
    #[serde(default)]
    pub then: String,
    /// 上次执行时间（Unix 毫秒），从未执行为 `None`。
    #[serde(rename = "lastTs", default)]
    pub last_ts: Option<i64>,
    #[serde(default)]
    pub runs: u64,
}

/// 消息类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    Security,
    Device,
    Automation,
    System,
}

/// 中枢生成的通知消息。`ts` 为 Unix 毫秒，展示用时间由前端按本地时区格式化。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub kind: MessageKind,
    pub title: String,
    pub body: String,
    pub ts: i64,
    #[serde(default)]
    pub read: bool,
    pub icon: String,
    pub color: String,
    pub bg: String,
}

impl Message {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: impl Into<String>,
        kind: MessageKind,
        title: impl Into<String>,
        body: impl Into<String>,
        ts: i64,
        icon: impl Into<String>,
        color: impl Into<String>,
        bg: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind,
            title: title.into(),
            body: body.into(),
            ts,
            read: false,
            icon: icon.into(),
            color: color.into(),
            bg: bg.into(),
        }
    }
}

/// 持久化的应用状态。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppState {
    pub version: u32,
    #[serde(default)]
    pub scenes: Vec<Scene>,
    #[serde(default)]
    pub automations: Vec<Automation>,
    #[serde(default)]
    pub security: SecurityMode,
    #[serde(default)]
    pub messages: Vec<Message>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            version: APP_STATE_VERSION,
            scenes: Vec::new(),
            automations: Vec::new(),
            security: SecurityMode::Disarm,
            messages: Vec::new(),
        }
    }
}

impl AppState {
    /// 空状态：真机首次启动时的起点（没有演示数据，默认撤防）。
    pub fn empty() -> Self {
        Self::default()
    }

    /// 推送一条消息到列表顶部，并按 [`MAX_MESSAGES`] 截断。
    pub fn push_message(&mut self, mut msg: Message) {
        if msg.id.is_empty() {
            msg.id = format!("msg-{}-{}", msg.ts, self.messages.len());
        }
        self.messages.insert(0, msg);
        self.messages.truncate(MAX_MESSAGES);
    }

    /// 模拟家居的初始应用数据：只引用模拟器里真实存在的设备，所有规则都能本地执行。
    pub fn demo() -> Self {
        let lamp = "mijia:100000000001";
        let switch = "mijia:100000000002";
        let door = "mijia:100000000003";
        let midea_ac = "midea:151234567890123";
        let gree_ac = "gree:00005e005301";

        let action = |id: &str, fields: Value| -> SceneAction {
            let mut map = fields.as_object().cloned().unwrap_or_default();
            map.remove("id");
            SceneAction {
                id: id.to_string(),
                fields: map,
            }
        };
        let scene = |id: &str,
                     name: &str,
                     desc: &str,
                     icon: &str,
                     color: &str,
                     bg: &str,
                     actions: Vec<SceneAction>,
                     security: Option<SecurityMode>| Scene {
            id: id.to_string(),
            name: name.to_string(),
            desc: desc.to_string(),
            icon: icon.to_string(),
            color: color.to_string(),
            bg: bg.to_string(),
            actions,
            security,
        };

        let scenes = vec![
            scene(
                "home",
                "回家",
                "点亮客厅、开暖气，并开启在家布防",
                "home",
                "#1F5A43",
                "#E4EFE8",
                vec![
                    action(lamp, serde_json::json!({"on": true, "bri": 80, "ct": 3500})),
                    action(switch, serde_json::json!({"on": true})),
                    action(
                        midea_ac,
                        serde_json::json!({"on": true, "target": 24, "mode": "heat"}),
                    ),
                ],
                Some(SecurityMode::Home),
            ),
            scene(
                "away",
                "离家",
                "关灯关空调，并开启离家布防",
                "door-exit",
                "#C2683A",
                "#FBEBDF",
                vec![
                    action(lamp, serde_json::json!({"on": false})),
                    action(switch, serde_json::json!({"on": false})),
                    action(midea_ac, serde_json::json!({"on": false})),
                    action(gree_ac, serde_json::json!({"on": false})),
                ],
                Some(SecurityMode::Away),
            ),
            scene(
                "sleep",
                "睡眠",
                "全屋熄灯，只留床头 15% 暖光，空调低风 26°C",
                "moon",
                "#4B55A8",
                "#E9EAF8",
                vec![
                    action(switch, serde_json::json!({"on": false})),
                    action(lamp, serde_json::json!({"on": true, "bri": 15, "ct": 2700})),
                    action(
                        midea_ac,
                        serde_json::json!({"on": true, "target": 26, "mode": "cool", "fan": "low"}),
                    ),
                ],
                None,
            ),
            scene(
                "movie",
                "观影",
                "主灯调暗到 25%，空调制冷 25°C",
                "movie",
                "#7B4EA8",
                "#F0E8F8",
                vec![
                    action(switch, serde_json::json!({"on": false})),
                    action(lamp, serde_json::json!({"on": true, "bri": 25, "ct": 2400})),
                    action(
                        midea_ac,
                        serde_json::json!({"on": true, "target": 25, "mode": "cool"}),
                    ),
                ],
                None,
            ),
            scene(
                "morning",
                "起床",
                "灯光缓缓亮起，空调调到 24°C",
                "sun",
                "#C98A16",
                "#FCF1D5",
                vec![
                    action(lamp, serde_json::json!({"on": true, "bri": 80, "ct": 4500})),
                    action(switch, serde_json::json!({"on": true})),
                    action(
                        midea_ac,
                        serde_json::json!({"on": true, "target": 24, "mode": "cool"}),
                    ),
                ],
                None,
            ),
            scene(
                "dinner",
                "用餐",
                "餐厅暖光，灯光亮度 70%",
                "chef-hat",
                "#B26A2E",
                "#F9EDE1",
                vec![
                    action(lamp, serde_json::json!({"on": true, "bri": 70, "ct": 3500})),
                    action(switch, serde_json::json!({"on": true})),
                ],
                None,
            ),
        ];

        let automations = vec![
            Automation {
                id: "a-door".into(),
                name: "回家自动亮灯".into(),
                icon: "home-bolt".into(),
                color: "#1F5A43".into(),
                bg: "#E4EFE8".into(),
                enabled: true,
                trigger: Trigger::Sensor {
                    device_id: door.into(),
                    field: "open".into(),
                    op: CompareOp::Eq,
                    value: Value::Bool(true),
                },
                actions: vec![AutoAction::Scene {
                    scene_id: "home".into(),
                }],
                window: None,
                when_icon: "door".into(),
                when: "入户门磁 打开".into(),
                cond: "全天".into(),
                then_icon: "sparkles".into(),
                then: "执行「回家」场景".into(),
                last_ts: None,
                runs: 0,
            },
            Automation {
                id: "a-temp".into(),
                name: "高温自动开空调".into(),
                icon: "temperature-sun".into(),
                color: "#2F7BEA".into(),
                bg: "#E4EFFF".into(),
                enabled: true,
                trigger: Trigger::Sensor {
                    device_id: midea_ac.into(),
                    field: "indoor".into(),
                    op: CompareOp::Gt,
                    value: serde_json::json!(28.0),
                },
                actions: vec![AutoAction::Device {
                    id: midea_ac.into(),
                    fields: serde_json::json!({"on": true, "mode": "cool", "target": 26})
                        .as_object()
                        .cloned()
                        .unwrap_or_default(),
                }],
                window: None,
                when_icon: "temperature".into(),
                when: "客厅温度 > 28°C".into(),
                cond: "全天".into(),
                then_icon: "air-conditioning".into(),
                then: "客厅空调 · 制冷 26°C".into(),
                last_ts: None,
                runs: 0,
            },
            Automation {
                id: "a-night".into(),
                name: "晚安模式".into(),
                icon: "moon".into(),
                color: "#4B55A8".into(),
                bg: "#E9EAF8".into(),
                enabled: true,
                trigger: Trigger::Time { at: "23:30".into() },
                actions: vec![AutoAction::Scene {
                    scene_id: "sleep".into(),
                }],
                window: None,
                when_icon: "clock".into(),
                when: "每天 23:30".into(),
                cond: String::new(),
                then_icon: "sparkles".into(),
                then: "执行「睡眠」场景".into(),
                last_ts: None,
                runs: 0,
            },
        ];

        Self {
            version: APP_STATE_VERSION,
            scenes,
            automations,
            security: SecurityMode::Home,
            messages: Vec::new(),
        }
    }
}

/// 应用层错误，API 层据此映射 HTTP 状态码。
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Unsupported(String),
    #[error("{0}")]
    Persist(String),
}

/// 场景或自动化一次执行的结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunReport {
    pub scene_id: String,
    pub name: String,
    /// 动作涉及的设备数（去重前）。
    pub total: usize,
    /// 指令全部成功的设备数。
    pub succeeded: usize,
    /// 至少一条指令失败的设备数。
    pub failed: usize,
    /// 未执行的动作（设备未接入、离线、字段不支持等）。
    pub skipped: Vec<SkippedAction>,
    /// 失败原因（设备名 + 回执说明）。
    pub errors: Vec<String>,
}

/// 被跳过的动作及原因。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkippedAction {
    pub device_id: String,
    pub reason: String,
}

/// 校验场景字段并补齐展示默认值。
pub fn validate_scene(mut scene: Scene) -> Result<Scene, AppError> {
    validate_id(&scene.id, "scene")?;
    scene.name = scene.name.trim().to_string();
    if scene.name.is_empty() || scene.name.chars().count() > 40 {
        return Err(AppError::Invalid("场景名称需为 1–40 个字符".into()));
    }
    if scene.desc.chars().count() > 120 {
        return Err(AppError::Invalid("场景描述不能超过 120 个字符".into()));
    }
    normalize_visual(&mut scene.icon, &mut scene.color, &mut scene.bg)?;
    if scene.actions.is_empty() {
        return Err(AppError::Invalid("场景至少需要一个设备动作".into()));
    }
    if scene.actions.len() > 64 {
        return Err(AppError::Invalid("单个场景最多 64 个动作".into()));
    }
    for a in &scene.actions {
        validate_device_action(&a.id, &a.fields)?;
    }
    Ok(scene)
}

/// 校验自动化规则并补齐展示默认值。
pub fn validate_automation(mut auto: Automation) -> Result<Automation, AppError> {
    validate_id(&auto.id, "automation")?;
    auto.name = auto.name.trim().to_string();
    if auto.name.is_empty() || auto.name.chars().count() > 40 {
        return Err(AppError::Invalid("自动化名称需为 1–40 个字符".into()));
    }
    normalize_visual(&mut auto.icon, &mut auto.color, &mut auto.bg)?;
    match &auto.trigger {
        Trigger::Time { at } => {
            parse_hhmm(at)
                .ok_or_else(|| AppError::Invalid("触发时间需为 HH:MM（00:00–23:59）".into()))?;
        }
        Trigger::Sensor {
            device_id,
            field,
            value,
            ..
        } => {
            if device_id.trim().is_empty() || device_id.chars().count() > 128 {
                return Err(AppError::Invalid("传感器触发需要 deviceId".into()));
            }
            if field.trim().is_empty() || field.chars().count() > 32 {
                return Err(AppError::Invalid("传感器触发需要 field".into()));
            }
            validate_scalar(value)?;
        }
    }
    if let Some(w) = &auto.window {
        if parse_hhmm(&w.start).is_none() || parse_hhmm(&w.end).is_none() {
            return Err(AppError::Invalid("生效时段需为 HH:MM".into()));
        }
    }
    if auto.actions.is_empty() || auto.actions.len() > 16 {
        return Err(AppError::Invalid("自动化需要 1–16 个动作".into()));
    }
    for a in &auto.actions {
        match a {
            AutoAction::Scene { scene_id } => {
                if scene_id.trim().is_empty() {
                    return Err(AppError::Invalid("执行场景动作需要 sceneId".into()));
                }
            }
            AutoAction::Device { id, fields } => validate_device_action(id, fields)?,
        }
    }
    for (label, text) in [
        ("when", &auto.when),
        ("cond", &auto.cond),
        ("then", &auto.then),
    ] {
        if text.chars().count() > 120 {
            return Err(AppError::Invalid(format!(
                "展示字段 {label} 不能超过 120 个字符"
            )));
        }
    }
    if auto.when_icon.is_empty() {
        auto.when_icon = default_clock_icon();
    }
    if auto.then_icon.is_empty() {
        auto.then_icon = default_sparkles_icon();
    }
    validate_icon("whenIcon", &auto.when_icon)?;
    validate_icon("thenIcon", &auto.then_icon)?;
    if auto.when.trim().is_empty() {
        auto.when = match &auto.trigger {
            Trigger::Time { at } => format!("每天 {at}"),
            Trigger::Sensor { field, .. } => format!("{field} 条件触发"),
        };
    }
    if auto.then.trim().is_empty() {
        auto.then = format!("{} 个动作", auto.actions.len());
    }
    Ok(auto)
}

fn validate_id(id: &str, what: &str) -> Result<(), AppError> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    if ok {
        Ok(())
    } else {
        Err(AppError::Invalid(format!(
            "{what} id 只能包含字母、数字、- 和 _，长度 1–64"
        )))
    }
}

fn normalize_visual(
    icon: &mut String,
    color: &mut String,
    bg: &mut String,
) -> Result<(), AppError> {
    if icon.is_empty() {
        *icon = default_icon();
    }
    if color.is_empty() {
        *color = default_color();
    }
    if bg.is_empty() {
        *bg = default_bg();
    }
    validate_icon("icon", icon)?;
    for (label, v) in [("color", &*color), ("bg", &*bg)] {
        let bytes = v.as_bytes();
        let ok = bytes.len() == 7
            && bytes[0] == b'#'
            && bytes[1..].iter().all(|b| b.is_ascii_hexdigit());
        if !ok {
            return Err(AppError::Invalid(format!("{label} 需为 #RRGGBB 颜色值")));
        }
    }
    Ok(())
}

fn validate_icon(label: &str, value: &str) -> Result<(), AppError> {
    let ok = !value.is_empty()
        && value.len() <= 32
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if ok {
        Ok(())
    } else {
        Err(AppError::Invalid(format!("{label} 需为小写图标名")))
    }
}

/// 校验单个设备动作的字段集合。
pub fn validate_device_action(id: &str, fields: &Map<String, Value>) -> Result<(), AppError> {
    if id.trim().is_empty() || id.chars().count() > 128 {
        return Err(AppError::Invalid("动作需要有效的设备 id".into()));
    }
    if fields.is_empty() {
        return Err(AppError::Invalid(format!("设备 {id} 的动作没有任何字段")));
    }
    if fields.len() > 8 {
        return Err(AppError::Invalid(format!("设备 {id} 的动作字段过多")));
    }
    for (k, v) in fields {
        let known = matches!(
            k.as_str(),
            "on" | "bri" | "ct" | "target" | "mode" | "fan" | "swing" | "pos"
        );
        if !known {
            return Err(AppError::Invalid(format!(
                "设备 {id} 的动作包含不支持的字段 {k}（可用 on/bri/ct/target/mode/fan/swing/pos）"
            )));
        }
        validate_scalar(v)
            .map_err(|_| AppError::Invalid(format!("字段 {k} 的值必须是布尔、数字或字符串")))?;
        match k.as_str() {
            "on" if !v.is_boolean() => {
                return Err(AppError::Invalid(format!("设备 {id} 的 on 必须是布尔值")));
            }
            "bri" | "ct" | "target" | "pos" if !v.is_number() => {
                return Err(AppError::Invalid(format!("设备 {id} 的 {k} 必须是数字")));
            }
            "mode" | "fan" | "swing" if !v.is_string() => {
                return Err(AppError::Invalid(format!("设备 {id} 的 {k} 必须是字符串")));
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_scalar(v: &Value) -> Result<(), AppError> {
    match v {
        Value::Bool(_) | Value::Number(_) | Value::String(_) => Ok(()),
        _ => Err(AppError::Invalid("值必须是布尔、数字或字符串".into())),
    }
}

fn default_icon() -> String {
    "sparkles".into()
}
fn default_color() -> String {
    "#1F5A43".into()
}
fn default_bg() -> String {
    "#E4EFE8".into()
}
fn default_clock_icon() -> String {
    "clock".into()
}
fn default_sparkles_icon() -> String {
    "sparkles".into()
}

/// 解析 `HH:MM` 为当天分钟数。
pub fn parse_hhmm(text: &str) -> Option<u32> {
    let (h, m) = text.trim().split_once(':')?;
    if h.len() != 2
        || m.len() != 2
        || !h.bytes().all(|b| b.is_ascii_digit())
        || !m.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let h: u32 = h.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    (h < 24 && m < 60).then_some(h * 60 + m)
}

/// 时区相对 UTC 的固定偏移（秒）。不处理夏令时；未知时区按 UTC+8 处理（与默认家庭一致）。
pub fn tz_offset_seconds(tz: &str) -> i32 {
    match tz.trim() {
        "UTC" | "Etc/UTC" | "GMT" | "Europe/London" | "Europe/Lisbon" => 0,
        "Europe/Paris" | "Europe/Berlin" | "Europe/Madrid" | "Europe/Rome" | "Europe/Amsterdam" => {
            3600
        }
        "Asia/Kolkata" => 5 * 3600 + 1800,
        "Asia/Bangkok" | "Asia/Ho_Chi_Minh" | "Asia/Jakarta" => 7 * 3600,
        "Asia/Shanghai" | "Asia/Chongqing" | "Asia/Hong_Kong" | "Asia/Macau" | "Asia/Taipei"
        | "Asia/Singapore" | "Asia/Kuala_Lumpur" | "Asia/Manila" | "Asia/Perth" => 8 * 3600,
        "Asia/Tokyo" | "Asia/Seoul" => 9 * 3600,
        "Australia/Brisbane" => 10 * 3600,
        "Australia/Sydney" | "Australia/Melbourne" => 10 * 3600,
        "Pacific/Auckland" => 12 * 3600,
        "America/New_York" | "America/Toronto" => -5 * 3600,
        "America/Chicago" => -6 * 3600,
        "America/Denver" => -7 * 3600,
        "America/Los_Angeles" | "America/Vancouver" => -8 * 3600,
        "America/Sao_Paulo" => -3 * 3600,
        _ => 8 * 3600,
    }
}

/// 本地时间 `(自 1970-01-01 起的天数, 当天分钟数)`。
pub fn local_day_minute(ts_ms: i64, tz: &str) -> (i64, u32) {
    let local_ms = ts_ms + i64::from(tz_offset_seconds(tz)) * 1000;
    let day = local_ms.div_euclid(86_400_000);
    let minute = (local_ms.rem_euclid(86_400_000) / 60_000) as u32;
    (day, minute)
}

/// 判断 `now_minute` 是否落在时间窗内（`start <= now < end`，start > end 表示跨午夜）。
pub fn in_window(now_minute: u32, start: u32, end: u32) -> bool {
    if start == end {
        true
    } else if start < end {
        now_minute >= start && now_minute < end
    } else {
        now_minute >= start || now_minute < end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hhmm_validation() {
        assert_eq!(parse_hhmm("23:30"), Some(23 * 60 + 30));
        assert_eq!(parse_hhmm("00:00"), Some(0));
        assert_eq!(parse_hhmm("24:00"), None);
        assert_eq!(parse_hhmm("9:05"), None);
        assert_eq!(parse_hhmm("12:60"), None);
    }

    #[test]
    fn compare_ops() {
        let n = serde_json::json!(28.5);
        assert!(CompareOp::Gt.eval(&n, &serde_json::json!(28.0)));
        assert!(!CompareOp::Gt.eval(&n, &serde_json::json!(28.5)));
        assert!(CompareOp::Gte.eval(&n, &serde_json::json!(28.5)));
        assert!(CompareOp::Lt.eval(&serde_json::json!(5), &serde_json::json!(10)));
        assert!(CompareOp::Eq.eval(&serde_json::json!(true), &serde_json::json!(true)));
        assert!(!CompareOp::Eq.eval(&serde_json::json!(true), &serde_json::json!(false)));
        assert!(CompareOp::Ne.eval(&serde_json::json!("a"), &serde_json::json!("b")));
        // 类型不匹配的数字比较返回 false，而不是 panic。
        assert!(!CompareOp::Gt.eval(&serde_json::json!("hot"), &serde_json::json!(28)));
    }

    #[test]
    fn local_time_and_window() {
        // 2026-12-31 23:30 Asia/Shanghai = 2026-12-31 15:30 UTC
        let ts = 1_798_731_000_000_i64;
        let (_, minute) = local_day_minute(ts, "Asia/Shanghai");
        assert_eq!(minute, 23 * 60 + 30);
        let (_, utc_minute) = local_day_minute(ts, "UTC");
        assert_eq!(utc_minute, 15 * 60 + 30);
        assert!(in_window(23 * 60 + 30, 18 * 60, 23 * 60 + 59));
        assert!(!in_window(23 * 60 + 59, 18 * 60, 23 * 60 + 30));
        // 跨午夜 22:00–06:00
        assert!(in_window(23 * 60, 22 * 60, 6 * 60));
        assert!(in_window(5 * 60 + 59, 22 * 60, 6 * 60));
        assert!(!in_window(12 * 60, 22 * 60, 6 * 60));
    }

    #[test]
    fn demo_state_is_valid_and_only_references_sim_devices() {
        let app = AppState::demo();
        for s in &app.scenes {
            validate_scene(s.clone()).expect("demo scene valid");
        }
        for a in &app.automations {
            validate_automation(a.clone()).expect("demo automation valid");
        }
        let ids = dwell_sim_ids();
        for s in &app.scenes {
            for act in &s.actions {
                assert!(
                    ids.contains(&act.id.as_str()),
                    "unknown demo device {}",
                    act.id
                );
            }
        }
    }

    fn dwell_sim_ids() -> Vec<&'static str> {
        vec![
            "mijia:100000000001",
            "mijia:100000000002",
            "mijia:100000000003",
            "midea:151234567890123",
            "midea:151234567890124",
            "gree:00005e005301",
        ]
    }

    #[test]
    fn validation_rejects_bad_input() {
        let mut s = AppState::demo().scenes.remove(0);
        s.actions[0]
            .fields
            .insert("hack".into(), serde_json::json!(1));
        assert!(matches!(validate_scene(s), Err(AppError::Invalid(_))));
        let mut s = AppState::demo().scenes.remove(0);
        s.id = "../etc".into();
        assert!(validate_scene(s).is_err());
        let mut a = AppState::demo().automations.remove(0);
        a.trigger = Trigger::Time { at: "25:00".into() };
        assert!(validate_automation(a).is_err());
    }

    #[test]
    fn messages_are_newest_first_and_capped() {
        let mut app = AppState::empty();
        for i in 0..(MAX_MESSAGES + 5) {
            app.push_message(Message::new(
                format!("m{i}"),
                MessageKind::System,
                "t",
                "b",
                i as i64,
                "bell",
                "#000000",
                "#ffffff",
            ));
        }
        assert_eq!(app.messages.len(), MAX_MESSAGES);
        assert_eq!(app.messages[0].id, format!("m{}", MAX_MESSAGES + 4));
    }

    #[test]
    fn json_shape_matches_frontend() {
        let app = AppState::demo();
        let v = serde_json::to_value(&app).unwrap();
        assert_eq!(v["scenes"][0]["id"], "home");
        assert_eq!(v["scenes"][0]["actions"][0]["id"], "mijia:100000000001");
        assert_eq!(v["scenes"][0]["actions"][0]["bri"], 80);
        assert_eq!(v["scenes"][0]["security"], "home");
        assert_eq!(v["automations"][0]["whenIcon"], "door");
        assert_eq!(v["automations"][0]["trigger"]["kind"], "sensor");
        assert_eq!(
            v["automations"][0]["trigger"]["deviceId"],
            "mijia:100000000003"
        );
        assert_eq!(v["security"], "home");
    }
}
