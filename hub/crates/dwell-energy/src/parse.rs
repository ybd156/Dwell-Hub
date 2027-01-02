//! 导入解析：JSON 数组 / CSV 文本 → 规范读数。
//!
//! 时间戳接受：Unix 毫秒、Unix 秒、`YYYY-MM-DD`、`YYYY/MM/DD`、`YYYY年M月D日`、`YYYY-MM`、
//! `YYYY-MM-DD HH:MM[:SS]`、`YYYY-MM-DDTHH:MM[:SS][Z|±HH:MM]`；未带时区的按北京时间（UTC+8）。

use serde_json::Value;

use crate::model::{normalize_unit, EnergyKind, Reading, DAY_MS, SOURCE_MANUAL, TZ_OFFSET_MS};

/// 单次导入的读数条数上限（防止误粘贴超大文件把设置项撑爆）。
pub const MAX_READINGS_PER_IMPORT: usize = 20_000;

/// 能源导入/解析错误（中文说明，可直接展示给用户）。
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum EnergyError {
    /// CSV 行级错误：带行号。
    #[error("第 {line} 行：{message}")]
    Line {
        /// 1 起始的行号。
        line: usize,
        /// 错误说明。
        message: String,
    },
    /// 整体性错误（空内容、JSON 语法错误、条数超限等）。
    #[error("{0}")]
    Message(String),
}

impl EnergyError {
    fn line(line: usize, message: impl Into<String>) -> Self {
        Self::Line {
            line,
            message: message.into(),
        }
    }
}

/// 自动识别 JSON 或 CSV 并解析为规范读数。
pub fn parse_import(text: &str) -> Result<Vec<Reading>, EnergyError> {
    let t = text.trim_start_matches('\u{feff}').trim();
    if t.is_empty() {
        return Err(EnergyError::Message("导入内容为空".to_string()));
    }
    let readings = if t.starts_with('[') || t.starts_with('{') {
        parse_json(t)?
    } else {
        parse_csv(t)?
    };
    if readings.is_empty() {
        return Err(EnergyError::Message("没有解析到任何读数".to_string()));
    }
    if readings.len() > MAX_READINGS_PER_IMPORT {
        return Err(EnergyError::Message(format!(
            "单次最多导入 {MAX_READINGS_PER_IMPORT} 条读数，当前 {} 条",
            readings.len()
        )));
    }
    Ok(readings)
}

/// 解析 JSON：读数数组、`{"readings":[...]}`、单条读数对象，或 `{"csv":"..."}` / `{"text":"..."}`。
pub fn parse_json(text: &str) -> Result<Vec<Reading>, EnergyError> {
    let value: Value = serde_json::from_str(text)
        .map_err(|e| EnergyError::Message(format!("JSON 解析失败：{e}")))?;
    let items: Vec<Value> = match value {
        Value::Array(items) => items,
        Value::Object(mut map) => {
            if let Some(Value::String(csv)) = map.get("csv") {
                return parse_csv(csv);
            }
            if let Some(Value::String(inner)) = map.get("text") {
                return parse_import(inner);
            }
            match map.remove("readings") {
                Some(Value::Array(items)) => items,
                Some(_) => {
                    return Err(EnergyError::Message(
                        "JSON 的 readings 字段必须是数组".to_string(),
                    ))
                }
                None if map.contains_key("kind") && map.contains_key("value") => {
                    vec![Value::Object(map)]
                }
                None => {
                    return Err(EnergyError::Message(
                        "JSON 需要是读数数组，或包含 readings 数组 / csv 文本".to_string(),
                    ))
                }
            }
        }
        _ => {
            return Err(EnergyError::Message(
                "JSON 需要是读数数组，或包含 readings 数组 / csv 文本".to_string(),
            ))
        }
    };
    let mut out = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        out.push(reading_from_value(item).map_err(|msg| {
            EnergyError::Message(format!("第 {} 条读数：{msg}", idx + 1))
        })?);
    }
    Ok(out)
}

fn value_as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            let t = s.trim().trim_start_matches('¥').trim_start_matches('￥').trim();
            if t.is_empty() {
                None
            } else {
                t.parse::<f64>().ok()
            }
        }
        _ => None,
    }
}

fn optional_f64(v: Option<&Value>) -> Result<Option<f64>, String> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
        Some(val) => match value_as_f64(val) {
            Some(n) => Ok(Some(n)),
            None => Err("费用 cost 必须是数字".to_string()),
        },
    }
}

fn reading_from_value(item: &Value) -> Result<Reading, String> {
    let obj = item
        .as_object()
        .ok_or_else(|| "每条读数必须是 JSON 对象".to_string())?;
    let ts_raw = obj
        .get("ts")
        .or_else(|| obj.get("time"))
        .or_else(|| obj.get("date"))
        .ok_or_else(|| "缺少时间 ts".to_string())?;
    let kind_raw = match obj.get("kind").or_else(|| obj.get("type")) {
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err("kind 必须是字符串（electricity / water / gas）".to_string()),
        None => return Err("缺少种类 kind（electricity / water / gas）".to_string()),
    };
    let value_raw = obj
        .get("value")
        .or_else(|| obj.get("usage"))
        .ok_or_else(|| "缺少用量 value".to_string())?;
    let value = value_as_f64(value_raw).ok_or_else(|| "用量 value 必须是数字".to_string())?;
    let unit = match obj.get("unit") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err("单位 unit 必须是字符串".to_string()),
    };
    let cost = optional_f64(obj.get("cost"))?;
    let source = obj
        .get("source")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let note = obj
        .get("note")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    build_reading(ts_raw, &kind_raw, value, &unit, cost, source.as_deref(), note)
}

fn build_reading(
    ts_raw: &Value,
    kind_raw: &str,
    value: f64,
    unit_raw: &str,
    cost: Option<f64>,
    source: Option<&str>,
    note: Option<String>,
) -> Result<Reading, String> {
    let kind = EnergyKind::parse(kind_raw).ok_or_else(|| {
        format!("未知的能源种类「{kind_raw}」，仅支持 electricity / water / gas（电/水/燃气）")
    })?;
    if !value.is_finite() || value < 0.0 {
        return Err(format!("用量 value 必须是非负数字，当前为 {value}"));
    }
    let (value, unit) = normalize_unit(kind, unit_raw, value)?;
    if let Some(c) = cost {
        if !c.is_finite() || c < 0.0 {
            return Err(format!("费用 cost 必须是非负数字，当前为 {c}"));
        }
    }
    let ts = parse_ts_value(ts_raw)?;
    Ok(Reading {
        ts,
        kind,
        value: round6(value),
        unit: unit.to_string(),
        cost: cost.map(round6),
        source: source.unwrap_or(SOURCE_MANUAL).to_string(),
        note,
    })
}

fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

/// 解析任意 JSON 值形式的时间戳为 Unix 毫秒。
pub fn parse_ts_value(v: &Value) -> Result<i64, String> {
    match v {
        Value::Number(n) => {
            let raw = n.as_f64().ok_or_else(|| "时间戳不是有效数字".to_string())?;
            if !raw.is_finite() || raw <= 0.0 {
                return Err(format!("时间戳无效：{raw}"));
            }
            let ms = if raw >= 100_000_000_000.0 {
                raw.round() as i64
            } else if raw >= 100_000_000.0 {
                (raw * 1000.0).round() as i64
            } else {
                return Err(format!(
                    "时间戳 {raw} 过小，请使用 Unix 毫秒/秒或日期字符串（如 2027-01-01）"
                ));
            };
            check_ts_range(ms)?;
            Ok(ms)
        }
        Value::String(s) => parse_ts_str(s),
        _ => Err("时间 ts 必须是数字或日期字符串".to_string()),
    }
}

fn check_ts_range(ms: i64) -> Result<(), String> {
    // 2000-01-01 .. 2100-01-01（UTC）
    const MIN_TS: i64 = 946_684_800_000;
    const MAX_TS: i64 = 4_102_444_800_000;
    if !(MIN_TS..=MAX_TS).contains(&ms) {
        return Err(format!("时间戳 {ms} 超出支持范围（2000–2100 年）"));
    }
    Ok(())
}

/// 解析日期/时间字符串为 Unix 毫秒（无时区信息时按 UTC+8）。
pub fn parse_ts_str(raw: &str) -> Result<i64, String> {
    let mut s = raw.trim().to_string();
    if s.is_empty() {
        return Err("时间 ts 不能为空".to_string());
    }
    // 纯数字：YYYYMMDD 或 Unix 秒/毫秒
    if s.chars().all(|c| c.is_ascii_digit()) {
        return match s.len() {
            8 => parse_date_parts(&s[0..4], &s[4..6], &s[6..8]).map(|d| d * DAY_MS - TZ_OFFSET_MS),
            10 | 13 => {
                let n: i64 = s.parse().map_err(|_| format!("时间戳「{raw}」无效"))?;
                let ms = if s.len() == 10 { n * 1000 } else { n };
                check_ts_range(ms)?;
                Ok(ms)
            }
            _ => Err(format!(
                "无法识别的时间「{raw}」，请使用 YYYY-MM-DD、ISO 时间或 Unix 时间戳"
            )),
        };
    }
    s = s
        .replace('年', "-")
        .replace('月', "-")
        .replace('日', "")
        .replace('/', "-")
        .replace('.', "-");
    let s = s.trim().to_string();
    // 提取时区后缀
    let mut tz: Option<i64> = None; // 相对 UTC 的偏移毫秒
    let mut body = s.as_str();
    if let Some(stripped) = body.strip_suffix('Z').or_else(|| body.strip_suffix('z')) {
        tz = Some(0);
        body = stripped;
    } else if body.len() > 19 {
        // 查找时间部分之后的 +HH:MM / -HH:MM
        let tail = &body[10..];
        let pos = tail.rfind(['+', '-']);
        if let Some(p) = pos {
            let tz_part = &tail[p..];
            let sign = if tz_part.starts_with('-') { -1 } else { 1 };
            let digits: String = tz_part.chars().filter(|c| c.is_ascii_digit()).collect();
            if digits.len() == 4 {
                let hh: i64 = digits[0..2].parse().unwrap_or(0);
                let mm: i64 = digits[2..4].parse().unwrap_or(0);
                if hh <= 14 && mm < 60 {
                    tz = Some(sign * (hh * 3600 + mm * 60) * 1000);
                    body = &body[..10 + p];
                }
            }
        }
    }
    let body = body.trim();
    let (date_part, time_part) = match body.find(['T', 't', ' ']) {
        Some(i) => (&body[..i], body[i + 1..].trim()),
        None => (body, ""),
    };
    let parts: Vec<&str> = date_part.split('-').filter(|p| !p.is_empty()).collect();
    if parts.len() != 2 && parts.len() != 3 {
        return Err(format!(
            "无法识别的时间「{raw}」，请使用 YYYY-MM-DD 或 YYYY-MM-DD HH:MM"
        ));
    }
    let y: i64 = parts[0]
        .parse()
        .map_err(|_| format!("年份无效「{raw}」"))?;
    let m: i64 = parts[1]
        .parse()
        .map_err(|_| format!("月份无效「{raw}」"))?;
    let d: i64 = if parts.len() == 3 {
        parts[2].parse().map_err(|_| format!("日期无效「{raw}」"))?
    } else {
        1
    };
    let days = parse_date_parts_i64(y, m, d).map_err(|e| format!("{e}「{raw}」"))?;
    let mut secs = days * 86_400;
    if !time_part.is_empty() {
        let tp: Vec<&str> = time_part.split(':').collect();
        if tp.len() < 2 || tp.len() > 3 {
            return Err(format!("时间部分无效「{raw}」"));
        }
        let hh: i64 = tp[0].parse().map_err(|_| format!("小时无效「{raw}」"))?;
        let mm: i64 = tp[1].parse().map_err(|_| format!("分钟无效「{raw}」"))?;
        let ss_raw = tp.get(2).copied().unwrap_or("0");
        let ss_str = ss_raw.split('.').next().unwrap_or("0");
        let ss: i64 = ss_str.parse().unwrap_or(0);
        if hh > 23 || mm > 59 || ss > 60 {
            return Err(format!("时间超出范围「{raw}」"));
        }
        secs += hh * 3600 + mm * 60 + ss.min(59);
    }
    let offset = tz.unwrap_or(TZ_OFFSET_MS);
    let ms = secs * 1000 - offset;
    check_ts_range(ms)?;
    Ok(ms)
}

fn parse_date_parts(y: &str, m: &str, d: &str) -> Result<i64, String> {
    let y: i64 = y.parse().map_err(|_| "年份无效".to_string())?;
    let m: i64 = m.parse().map_err(|_| "月份无效".to_string())?;
    let d: i64 = d.parse().map_err(|_| "日期无效".to_string())?;
    parse_date_parts_i64(y, m, d)
}

fn parse_date_parts_i64(y: i64, m: i64, d: i64) -> Result<i64, String> {
    if !(2000..=2100).contains(&y) {
        return Err("年份需在 2000–2100 之间".to_string());
    }
    if !(1..=12).contains(&m) {
        return Err("月份需在 1–12 之间".to_string());
    }
    let dim = days_in_month(y, m);
    if !(1..=dim).contains(&d) {
        return Err(format!("{y}-{m:02} 没有 {d} 日"));
    }
    Ok(days_from_civil(y, m, d))
}

/// 公历 → 自 1970-01-01 起的天数（Howard Hinnant 算法）。
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// 自 1970-01-01 起的天数 → 公历 `(年, 月, 日)`。
pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(y) => 29,
        2 => 28,
        _ => 0,
    }
}

/// 本地日（UTC+8）的 `(年, 月, 日)` 与日序号（自 1970-01-01 本地时间起）。
pub fn local_day(ts: i64) -> (i64, i64, i64) {
    let days = (ts + TZ_OFFSET_MS).div_euclid(DAY_MS);
    let (y, m, d) = civil_from_days(days);
    (y, m, d)
}

/// 本地日序号（UTC+8）。
pub fn local_day_index(ts: i64) -> i64 {
    (ts + TZ_OFFSET_MS).div_euclid(DAY_MS)
}

/// 某本地日（UTC+8 零点）的 Unix 毫秒。
pub fn local_day_start(day_index: i64) -> i64 {
    day_index * DAY_MS - TZ_OFFSET_MS
}

// ---------------------------------------------------------------------------
// CSV
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Columns {
    ts: usize,
    kind: usize,
    value: usize,
    unit: Option<usize>,
    cost: Option<usize>,
    source: Option<usize>,
    note: Option<usize>,
}

impl Default for Columns {
    fn default() -> Self {
        Self {
            ts: 0,
            kind: 1,
            value: 2,
            unit: Some(3),
            cost: Some(4),
            source: None,
            note: None,
        }
    }
}

fn split_csv_line(line: &str, delim: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    cur.push('"');
                    chars.next();
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(c);
            }
        } else if c == '"' {
            in_quotes = true;
        } else if c == delim {
            out.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    out.push(cur.trim().to_string());
    out
}

fn detect_delimiter(line: &str) -> char {
    if line.contains('\t') {
        '\t'
    } else if line.contains(';') && !line.contains(',') {
        ';'
    } else {
        ','
    }
}

fn normalize_header(h: &str) -> String {
    let lower = h.trim().to_ascii_lowercase().replace(' ', "");
    // 去掉括号里的单位说明：value(kwh) -> value
    let cut = lower
        .find(['(', '（', '[', '【'])
        .map(|i| lower[..i].to_string())
        .unwrap_or(lower);
    cut.trim_end_matches(':').to_string()
}

fn header_index(fields: &[String], aliases: &[&str]) -> Option<usize> {
    fields.iter().position(|f| {
        let n = normalize_header(f);
        aliases.iter().any(|a| *a == n)
    })
}

fn looks_like_header(fields: &[String]) -> bool {
    const TS: &[&str] = &["ts", "time", "date", "timestamp", "datetime", "日期", "时间"];
    const KIND: &[&str] = &["kind", "type", "类型", "能源", "能源类型", "品类"];
    header_index(fields, TS).is_some()
        || header_index(fields, KIND).is_some()
        || fields.iter().any(|f| {
            let n = normalize_header(f);
            ["value", "usage", "cost", "unit", "用量", "单位", "费用", "金额", "备注", "note", "source"]
                .contains(&n.as_str())
        })
}

fn columns_from_header(fields: &[String]) -> Result<Columns, String> {
    let ts = header_index(fields, &["ts", "time", "date", "timestamp", "datetime", "日期", "时间"])
        .ok_or_else(|| "表头缺少时间列（ts / date / 日期）".to_string())?;
    let kind = header_index(fields, &["kind", "type", "类型", "能源", "能源类型", "品类"])
        .ok_or_else(|| "表头缺少种类列（kind / type / 类型）".to_string())?;
    let value = header_index(fields, &["value", "usage", "amount", "reading", "用量", "数值", "读数", "数量"])
        .ok_or_else(|| "表头缺少用量列（value / usage / 用量）".to_string())?;
    let unit = header_index(fields, &["unit", "单位"]);
    let cost = header_index(fields, &["cost", "fee", "price", "费用", "金额", "花费"]);
    let source = header_index(fields, &["source", "来源"]);
    let note = header_index(fields, &["note", "remark", "memo", "备注"]);
    Ok(Columns {
        ts,
        kind,
        value,
        unit,
        cost,
        source,
        note,
    })
}

fn parse_number_field(raw: &str, what: &str) -> Result<f64, String> {
    let cleaned = raw
        .trim()
        .trim_start_matches('¥')
        .trim_start_matches('￥')
        .replace(',', "");
    cleaned
        .parse::<f64>()
        .map_err(|_| format!("{what}「{raw}」不是有效数字"))
}

/// 解析 CSV 文本（逗号 / 制表符 / 分号分隔，首行可为表头）。
///
/// 无表头时列顺序为：`ts, kind, value[, unit[, cost[, note]]]`。
/// 以 `#` 开头的行与空行会被忽略。
pub fn parse_csv(text: &str) -> Result<Vec<Reading>, EnergyError> {
    let mut out = Vec::new();
    let mut columns: Option<Columns> = None;
    let mut header_checked = false;
    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let delim = detect_delimiter(line);
        let fields = split_csv_line(line, delim);
        if !header_checked {
            header_checked = true;
            if looks_like_header(&fields) {
                columns = Some(columns_from_header(&fields).map_err(|m| EnergyError::line(line_no, m))?);
                continue;
            }
        }
        let cols = columns.clone().unwrap_or_default();
        let field = |i: Option<usize>| -> Option<&str> {
            i.and_then(|i| fields.get(i)).map(|s| s.trim()).filter(|s| !s.is_empty())
        };
        let ts = fields
            .get(cols.ts)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| EnergyError::line(line_no, "缺少时间"))?;
        let kind = fields
            .get(cols.kind)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| EnergyError::line(line_no, "缺少能源种类（electricity / water / gas）"))?;
        let value_raw = fields
            .get(cols.value)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| EnergyError::line(line_no, "缺少用量数值"))?;
        let value = parse_number_field(value_raw, "用量").map_err(|m| EnergyError::line(line_no, m))?;
        let unit = field(cols.unit).unwrap_or("");
        let cost = match field(cols.cost) {
            Some(c) => Some(parse_number_field(c, "费用").map_err(|m| EnergyError::line(line_no, m))?),
            None => None,
        };
        let source = field(cols.source);
        let note = field(cols.note).map(str::to_string);
        let reading = build_reading(
            &Value::String(ts.to_string()),
            kind,
            value,
            unit,
            cost,
            source,
            note,
        )
        .map_err(|m| EnergyError::line(line_no, m))?;
        out.push(reading);
        if out.len() > MAX_READINGS_PER_IMPORT {
            return Err(EnergyError::line(
                line_no,
                format!("单次最多导入 {MAX_READINGS_PER_IMPORT} 条读数"),
            ));
        }
    }
    Ok(out)
}
