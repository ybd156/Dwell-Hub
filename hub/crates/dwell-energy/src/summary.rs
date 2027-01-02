//! 能源汇总：按日 / 按月分桶，分种类合计，数据来源说明。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::model::{EnergyKind, Reading};
use crate::parse::{civil_from_days, local_day, local_day_index, local_day_start};

/// 连续补零的日序列上限（超过则只返回有读数的日子）。
const MAX_FILLED_DAYS: i64 = 400;
/// 连续补零的月序列上限。
const MAX_FILLED_MONTHS: i64 = 240;

/// 单个能源种类的合计。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KindSummary {
    /// 种类。
    pub kind: EnergyKind,
    /// 规范单位（`kWh` / `m³`）。
    pub unit: String,
    /// 合计用量。
    pub total: f64,
    /// 合计费用（仅统计提供了 `cost` 的读数）。
    pub cost: f64,
    /// 是否至少有一条读数带费用；为 false 时前端不应显示金额。
    pub has_cost: bool,
    /// 读数条数。
    pub readings: usize,
    /// 有读数的天数。
    pub days: usize,
    /// 最近一条读数的时间。
    pub latest_ts: Option<i64>,
    /// 有费用且用量大于 0 时的平均单价（元 / 单位）。
    pub cost_per_unit: Option<f64>,
}

/// 按日或按月的分桶（补零后没有读数的桶各字段为 0，`has_cost=false`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Bucket {
    /// `YYYY-MM-DD`（日）或 `YYYY-MM`（月）。
    pub key: String,
    /// 该周期起点（北京时间零点）的 Unix 毫秒。
    pub start_ts: i64,
    /// 用电 kWh。
    pub electricity_kwh: f64,
    /// 用水 m³。
    pub water_m3: f64,
    /// 燃气 m³。
    pub gas_m3: f64,
    /// 费用合计（元，仅统计带费用的读数）。
    pub cost: f64,
    /// 本周期是否有任何读数带费用。
    pub has_cost: bool,
    /// 本周期读数条数。
    pub readings: usize,
}

/// 数据覆盖范围。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Range {
    /// 最早读数时间。
    pub start_ts: i64,
    /// 最晚读数时间。
    pub end_ts: i64,
    /// 最早读数所在本地日 `YYYY-MM-DD`。
    pub start_date: String,
    /// 最晚读数所在本地日 `YYYY-MM-DD`。
    pub end_date: String,
}

/// 数据来源说明（诚实标注：哪些有数据、哪些没有公开接口）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceNote {
    /// 标识。
    pub id: String,
    /// 展示名。
    pub label: String,
    /// 类别：`manual`（导入）/ `device`（设备上报）/ `platform`（官方平台）。
    pub kind: String,
    /// 说明。
    pub detail: String,
    /// 当前是否可用作本页数据来源。
    pub available: bool,
}

/// `GET /api/v1/energy` 的响应。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnergySummary {
    /// 是否有任何读数；false 时前端显示真实空态。
    pub has_data: bool,
    /// 读数总条数。
    pub readings: usize,
    /// 币种（人民币）。
    pub currency: String,
    /// 统计口径时区。
    pub timezone: String,
    /// 数据覆盖范围；无数据时为 None。
    pub range: Option<Range>,
    /// 用电合计。
    pub electricity: KindSummary,
    /// 用水合计。
    pub water: KindSummary,
    /// 燃气合计。
    pub gas: KindSummary,
    /// 按日序列（升序）。
    pub daily: Vec<Bucket>,
    /// 按月序列（升序）。
    pub monthly: Vec<Bucket>,
    /// 数据来源说明。
    pub sources: Vec<SourceNote>,
    /// 最近一条读数时间；无数据时为 None。
    pub latest_ts: Option<i64>,
}

/// 数据来源说明（固定文案，不随读数变化）。
pub fn source_notes() -> Vec<SourceNote> {
    vec![
        SourceNote {
            id: "manual".to_string(),
            label: "手工导入 / 本地抄表".to_string(),
            kind: "manual".to_string(),
            detail: "在下方粘贴或上传 CSV / JSON（字段：ts, kind, value, unit, cost），数据只保存在本机中枢，不做任何估算。"
                .to_string(),
            available: true,
        },
        SourceNote {
            id: "grid".to_string(),
            label: "国网 / 南网 / 燃气 / 自来水 官方接口".to_string(),
            kind: "platform".to_string(),
            detail: "这些单位目前没有面向个人的公开实时数据 API，中枢无法自动拉取；请从官方 App 或账单导出用量后手工导入。"
                .to_string(),
            available: false,
        },
        SourceNote {
            id: "diy-meter".to_string(),
            label: "自研计量设备（ESP32 / ESP8266）".to_string(),
            kind: "device".to_string(),
            detail: "自研设备上报的 power_w / energy_total_kwh 等属性目前只显示在设备详情，尚未自动汇入能源统计。"
                .to_string(),
            available: false,
        },
    ]
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn empty_kind(kind: EnergyKind) -> KindSummary {
    KindSummary {
        kind,
        unit: kind.canonical_unit().to_string(),
        total: 0.0,
        cost: 0.0,
        has_cost: false,
        readings: 0,
        days: 0,
        latest_ts: None,
        cost_per_unit: None,
    }
}

/// 空汇总（没有任何读数）。
pub fn empty_summary() -> EnergySummary {
    EnergySummary {
        has_data: false,
        readings: 0,
        currency: "CNY".to_string(),
        timezone: "Asia/Shanghai (UTC+8)".to_string(),
        range: None,
        electricity: empty_kind(EnergyKind::Electricity),
        water: empty_kind(EnergyKind::Water),
        gas: empty_kind(EnergyKind::Gas),
        daily: Vec::new(),
        monthly: Vec::new(),
        sources: source_notes(),
        latest_ts: None,
    }
}

#[derive(Default)]
struct Acc {
    electricity: f64,
    water: f64,
    gas: f64,
    cost: f64,
    has_cost: bool,
    readings: usize,
}

impl Acc {
    fn add(&mut self, r: &Reading) {
        match r.kind {
            EnergyKind::Electricity => self.electricity += r.value,
            EnergyKind::Water => self.water += r.value,
            EnergyKind::Gas => self.gas += r.value,
        }
        if let Some(c) = r.cost {
            self.cost += c;
            self.has_cost = true;
        }
        self.readings += 1;
    }

    fn into_bucket(self, key: String, start_ts: i64) -> Bucket {
        Bucket {
            key,
            start_ts,
            electricity_kwh: round4(self.electricity),
            water_m3: round4(self.water),
            gas_m3: round4(self.gas),
            cost: round4(self.cost),
            has_cost: self.has_cost,
            readings: self.readings,
        }
    }
}

/// 汇总读数：按北京时间切分日 / 月，输出分种类合计与序列。
///
/// 不修改输入；对空切片返回 [`empty_summary`]。同一天多条同类读数会相加。
pub fn summarize(readings: &[Reading]) -> EnergySummary {
    if readings.is_empty() {
        return empty_summary();
    }
    let mut totals: [KindSummary; 3] = [
        empty_kind(EnergyKind::Electricity),
        empty_kind(EnergyKind::Water),
        empty_kind(EnergyKind::Gas),
    ];
    let mut kind_days: [std::collections::BTreeSet<i64>; 3] = [Default::default(), Default::default(), Default::default()];
    let mut by_day: BTreeMap<i64, Acc> = BTreeMap::new();
    let mut by_month: BTreeMap<(i64, i64), Acc> = BTreeMap::new();
    let mut min_ts = i64::MAX;
    let mut max_ts = i64::MIN;
    let mut min_day = i64::MAX;
    let mut max_day = i64::MIN;

    for r in readings {
        if !r.value.is_finite() || r.value < 0.0 {
            continue;
        }
        let ki = match r.kind {
            EnergyKind::Electricity => 0,
            EnergyKind::Water => 1,
            EnergyKind::Gas => 2,
        };
        let k = &mut totals[ki];
        k.total += r.value;
        k.readings += 1;
        k.latest_ts = Some(k.latest_ts.map_or(r.ts, |t| t.max(r.ts)));
        if let Some(c) = r.cost {
            k.cost += c;
            k.has_cost = true;
        }
        let day_idx = local_day_index(r.ts);
        kind_days[ki].insert(day_idx);
        min_day = min_day.min(day_idx);
        max_day = max_day.max(day_idx);
        min_ts = min_ts.min(r.ts);
        max_ts = max_ts.max(r.ts);
        by_day.entry(day_idx).or_default().add(r);
        let (y, m, _) = civil_from_days(day_idx);
        by_month.entry((y, m)).or_default().add(r);
    }
    for (i, k) in totals.iter_mut().enumerate() {
        k.total = round4(k.total);
        k.cost = round4(k.cost);
        k.days = kind_days[i].len();
        if k.has_cost && k.total > 0.0 {
            k.cost_per_unit = Some(round4(k.cost / k.total));
        }
    }

    // 日序列：跨度不超过上限时补零，保证图表 X 轴连续。
    let mut daily = Vec::new();
    let fill_days = max_day - min_day <= MAX_FILLED_DAYS;
    if fill_days {
        for d in min_day..=max_day {
            let (y, m, dd) = civil_from_days(d);
            let key = format!("{y:04}-{m:02}-{dd:02}");
            let acc = by_day.remove(&d).unwrap_or_default();
            daily.push(acc.into_bucket(key, local_day_start(d)));
        }
    } else {
        for (d, acc) in by_day {
            let (y, m, dd) = civil_from_days(d);
            daily.push(acc.into_bucket(format!("{y:04}-{m:02}-{dd:02}"), local_day_start(d)));
        }
    }

    // 月序列：总是连续（上限内），便于年度对比。
    let mut monthly = Vec::new();
    let mut keys: Vec<(i64, i64)> = by_month.keys().copied().collect();
    keys.sort();
    if let (Some(first), Some(last)) = (keys.first().copied(), keys.last().copied()) {
        let span = (last.0 - first.0) * 12 + (last.1 - first.1);
        if span <= MAX_FILLED_MONTHS {
            let (mut y, mut m) = first;
            loop {
                let acc = by_month.remove(&(y, m)).unwrap_or_default();
                let start_ts = crate::parse::days_from_civil(y, m, 1) * crate::model::DAY_MS
                    - crate::model::TZ_OFFSET_MS;
                monthly.push(acc.into_bucket(format!("{y:04}-{m:02}"), start_ts));
                if (y, m) == last {
                    break;
                }
                m += 1;
                if m > 12 {
                    m = 1;
                    y += 1;
                }
            }
        } else {
            for ((y, m), acc) in by_month {
                let start_ts = crate::parse::days_from_civil(y, m, 1) * crate::model::DAY_MS
                    - crate::model::TZ_OFFSET_MS;
                monthly.push(acc.into_bucket(format!("{y:04}-{m:02}"), start_ts));
            }
        }
    }

    let (sy, sm, sd) = local_day(min_ts);
    let (ey, em, ed) = local_day(max_ts);
    let [electricity, water, gas] = totals;
    EnergySummary {
        has_data: true,
        readings: readings.len(),
        currency: "CNY".to_string(),
        timezone: "Asia/Shanghai (UTC+8)".to_string(),
        range: Some(Range {
            start_ts: min_ts,
            end_ts: max_ts,
            start_date: format!("{sy:04}-{sm:02}-{sd:02}"),
            end_date: format!("{ey:04}-{em:02}-{ed:02}"),
        }),
        electricity,
        water,
        gas,
        daily,
        monthly,
        sources: source_notes(),
        latest_ts: Some(max_ts),
    }
}
