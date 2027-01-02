//! # dwell-energy — 栖居能源模块（纯逻辑）
//!
//! 国网 / 南网 / 水电燃气没有面向个人的公开实时数据 API，因此本模块**不伪造实时读数**，
//! 只做真实数据的本地闭环：
//!
//! - [`parse_import`]：把手工粘贴 / 上传的 JSON 数组或 CSV 文本解析成规范 [`Reading`]；
//! - [`normalize_unit`]：单位归一化（电 → kWh，水/燃气 → m³）；
//! - [`summarize`]：按北京时间（UTC+8）分日 / 分月汇总，给出分种类合计、费用（仅统计实际提供的费用）
//!   与数据来源说明。
//!
//! 持久化由调用方（`dwelld` 的 `Hub`）负责：读数数组直接以 JSON 存入 settings `energy.readings`。

pub mod model;
pub mod parse;
pub mod summary;

pub use model::{normalize_unit, EnergyKind, Reading, DAY_MS, SOURCE_MANUAL, TZ_OFFSET_MS};
pub use parse::{
    civil_from_days, days_from_civil, local_day, parse_csv, parse_import, parse_json, parse_ts_str,
    EnergyError, MAX_READINGS_PER_IMPORT,
};
pub use summary::{empty_summary, source_notes, summarize, Bucket, EnergySummary, KindSummary, Range, SourceNote};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse_ts_value;

    fn ms(date: &str) -> i64 {
        parse_ts_str(date).unwrap()
    }

    #[test]
    fn date_parsing_uses_utc8_and_supports_common_formats() {
        let expected = ms("2027-01-01");
        // 北京时间 2027-01-01 00:00 == UTC 2026-12-31 16:00
        assert_eq!(expected, 1_798_732_800_000);
        assert_eq!(ms("2027/01/01"), expected);
        assert_eq!(ms("2027年1月1日"), expected);
        assert_eq!(ms("2027-01-01 00:00"), expected);
        assert_eq!(ms("2027-01-01T00:00:00+08:00"), expected);
        assert_eq!(ms("2026-12-31T16:00:00Z"), expected);
        assert_eq!(ms("20270101"), expected);
        assert_eq!(ms("2027-01"), expected);
        // Unix 秒 / 毫秒
        assert_eq!(parse_ts_value(&serde_json::json!(expected)).unwrap(), expected);
        assert_eq!(parse_ts_value(&serde_json::json!(expected / 1000)).unwrap(), expected);
        // 带时间的本地时间戳按 UTC+8
        assert_eq!(ms("2027-01-01 08:30:00"), expected + (8 * 3600 + 30 * 60) * 1000);
        // 非法日期
        assert!(parse_ts_str("2027-02-30").is_err());
        assert!(parse_ts_str("2027-13-01").is_err());
        assert!(parse_ts_str("not-a-date").is_err());
        assert!(parse_ts_value(&serde_json::json!(12345)).is_err());
    }

    #[test]
    fn csv_with_header_parses_and_normalizes_units() {
        let csv = "\
# 2027 年 1 月抄表
date,kind,value,unit,cost,note
2027-01-01,electricity,12.5,kWh,8.125,元
2027-01-01,water,120,L,,洗车
2027-01-02,燃气,3.2,m³,9.6,
2027-01-02,电,800,Wh,,
";
        let list = parse_import(csv).unwrap();
        assert_eq!(list.len(), 4);
        assert_eq!(list[0].kind, EnergyKind::Electricity);
        assert_eq!(list[0].value, 12.5);
        assert_eq!(list[0].unit, "kWh");
        assert_eq!(list[0].cost, Some(8.125));
        assert_eq!(list[0].note.as_deref(), Some("元"));
        assert_eq!(list[0].source, "manual");
        assert_eq!(list[1].kind, EnergyKind::Water);
        assert_eq!(list[1].value, 0.12);
        assert_eq!(list[1].unit, "m³");
        assert_eq!(list[1].cost, None);
        assert_eq!(list[2].kind, EnergyKind::Gas);
        assert_eq!(list[2].value, 3.2);
        assert_eq!(list[2].cost, Some(9.6));
        assert_eq!(list[3].value, 0.8);
        assert_eq!(list[0].ts, ms("2027-01-01"));
    }

    #[test]
    fn csv_without_header_uses_positional_columns_and_tabs() {
        let csv = "2027-01-01,electricity,10,kWh,6\n2027-01-02\twater\t0.5\tm3\t2.1\n";
        let list = parse_csv(csv).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].cost, Some(6.0));
        assert_eq!(list[1].kind, EnergyKind::Water);
        assert_eq!(list[1].value, 0.5);
        assert_eq!(list[1].cost, Some(2.1));
    }

    #[test]
    fn csv_reports_line_numbers_and_bad_rows() {
        let csv = "ts,kind,value,unit,cost\n2027-01-01,electricity,10,kWh,6\n2027-01-02,electricity,-3,kWh,\n";
        let err = parse_csv(csv).unwrap_err();
        match err {
            EnergyError::Line { line, message } => {
                assert_eq!(line, 3);
                assert!(message.contains("非负"), "{message}");
            }
            other => panic!("unexpected error: {other}"),
        }
        let bad_kind = parse_csv("2027-01-01,oil,3,L,\n").unwrap_err();
        assert!(matches!(bad_kind, EnergyError::Line { line: 1, .. }));
        let bad_header = parse_csv("date,foo,bar\n2027-01-01,1,2\n").unwrap_err();
        assert!(matches!(bad_header, EnergyError::Line { line: 1, .. }));
    }

    #[test]
    fn json_array_and_wrapped_forms_parse() {
        let json = r#"[
            {"ts":"2027-01-01","kind":"electricity","value":12.5,"unit":"kWh","cost":8.1},
            {"ts":1798761600000,"kind":"water","value":"0.3","unit":"m³"},
            {"ts":1798761600,"kind":"gas","value":1.2,"unit":"方","cost":"3.5"}
        ]"#;
        let list = parse_import(json).unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].ts, ms("2027-01-01"));
        assert_eq!(list[1].cost, None);
        assert_eq!(list[2].unit, "m³");
        assert_eq!(list[2].cost, Some(3.5));

        let wrapped = parse_import(r#"{"readings":[{"ts":"2027-01-01","kind":"electricity","value":1}]}"#).unwrap();
        assert_eq!(wrapped.len(), 1);
        let single = parse_import(r#"{"ts":"2027-01-01","kind":"electricity","value":1}"#).unwrap();
        assert_eq!(single.len(), 1);
        let csv_in_json = parse_import(r#"{"csv":"2027-01-01,water,2,m3\n"}"#).unwrap();
        assert_eq!(csv_in_json.len(), 1);

        let err = parse_import(r#"[{"ts":"2027-01-01","kind":"electricity","value":-1}]"#).unwrap_err();
        assert!(err.to_string().contains("第 1 条"), "{err}");
        let err = parse_import(r#"[{"kind":"electricity","value":1}]"#).unwrap_err();
        assert!(err.to_string().contains("ts"), "{err}");
        assert!(parse_import("   ").is_err());
    }

    #[test]
    fn summarize_empty_is_honest_empty_state() {
        let s = summarize(&[]);
        assert!(!s.has_data);
        assert_eq!(s.readings, 0);
        assert!(s.range.is_none());
        assert!(s.daily.is_empty() && s.monthly.is_empty());
        assert!(!s.electricity.has_cost);
        assert_eq!(s.electricity.total, 0.0);
        assert!(s.sources.iter().any(|n| n.id == "manual" && n.available));
        assert!(s.sources.iter().any(|n| n.id == "grid" && !n.available));
    }

    #[test]
    fn summarize_buckets_by_day_and_month_and_only_counts_given_cost() {
        let csv = "\
ts,kind,value,unit,cost
2027-01-30,electricity,10,kWh,6
2027-01-30,water,0.5,m³,
2027-01-31,electricity,5,kWh,
2027-01-31,gas,2,m³,4
2027-02-01,electricity,7,kWh,4.2
2027-02-01,water,0.2,m³,
2027-03-01,electricity,3,kWh,
";
        let readings = parse_import(csv).unwrap();
        let s = summarize(&readings);
        assert!(s.has_data);
        assert_eq!(s.readings, 7);
        assert_eq!(s.electricity.total, 25.0);
        assert_eq!(s.electricity.cost, 10.2);
        assert!(s.electricity.has_cost);
        assert_eq!(s.electricity.days, 4);
        assert_eq!(s.electricity.cost_per_unit, Some(0.408));
        assert_eq!(s.water.total, 0.7);
        assert!(!s.water.has_cost);
        assert_eq!(s.water.cost, 0.0);
        assert_eq!(s.gas.total, 2.0);
        assert_eq!(s.gas.cost, 4.0);
        assert_eq!(s.gas.cost_per_unit, Some(2.0));
        let r = s.range.as_ref().unwrap();
        assert_eq!(r.start_date, "2027-01-30");
        assert_eq!(r.end_date, "2027-03-01");

        // 日序列：1/30..3/1 连续补零，共 31 天（1 月 2 天 + 2 月 28 天 + 3 月 1 天）
        assert_eq!(s.daily.len(), 31);
        assert_eq!(s.daily.first().unwrap().key, "2027-01-30");
        assert_eq!(s.daily.first().unwrap().start_ts, ms("2027-01-30"));
        assert_eq!(s.daily[0].electricity_kwh, 10.0);
        assert_eq!(s.daily[0].water_m3, 0.5);
        assert_eq!(s.daily[0].cost, 6.0);
        assert!(s.daily[0].has_cost);
        assert_eq!(s.daily[1].key, "2027-01-31");
        assert_eq!(s.daily[1].electricity_kwh, 5.0);
        assert_eq!(s.daily[1].gas_m3, 2.0);
        assert_eq!(s.daily[1].cost, 4.0);
        assert!(s.daily[1].has_cost);
        // 2/2 没有读数 → 补零且不带费用
        let gap = s.daily.iter().find(|b| b.key == "2027-02-02").unwrap();
        assert_eq!(gap.readings, 0);
        assert_eq!(gap.electricity_kwh, 0.0);
        assert!(!gap.has_cost);

        // 月序列：1 月、2 月、3 月
        assert_eq!(s.monthly.len(), 3);
        assert_eq!(s.monthly[0].key, "2027-01");
        assert_eq!(s.monthly[0].start_ts, ms("2027-01-01"));
        assert_eq!(s.monthly[0].electricity_kwh, 15.0);
        assert_eq!(s.monthly[0].water_m3, 0.5);
        assert_eq!(s.monthly[0].gas_m3, 2.0);
        assert_eq!(s.monthly[0].cost, 10.0);
        assert_eq!(s.monthly[1].key, "2027-02");
        assert_eq!(s.monthly[1].electricity_kwh, 7.0);
        assert_eq!(s.monthly[1].cost, 4.2);
        assert_eq!(s.monthly[2].key, "2027-03");
        assert_eq!(s.monthly[2].electricity_kwh, 3.0);
        assert!(!s.monthly[2].has_cost);
    }

    #[test]
    fn late_evening_utc_timestamp_still_counts_as_next_local_day() {
        // UTC 2027-01-01 16:30 == 北京时间 2027-01-02 00:30
        let readings = vec![Reading::new(ms("2027-01-01T16:30:00Z"), EnergyKind::Electricity, 1.0, None)];
        let s = summarize(&readings);
        assert_eq!(s.range.as_ref().unwrap().start_date, "2027-01-02");
        assert_eq!(s.daily[0].key, "2027-01-02");
        assert_eq!(s.monthly[0].key, "2027-01");
    }

    #[test]
    fn summary_roundtrips_through_json_for_api_and_storage() {
        let readings = parse_import("2027-01-01,electricity,1,kWh,0.6\n").unwrap();
        let stored = serde_json::to_string(&readings).unwrap();
        let back: Vec<Reading> = serde_json::from_str(&stored).unwrap();
        assert_eq!(back, readings);
        let s = summarize(&back);
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["has_data"], true);
        assert_eq!(json["electricity"]["total"], 1.0);
        assert_eq!(json["daily"][0]["key"], "2027-01-01");
        let again: EnergySummary = serde_json::from_value(json).unwrap();
        assert_eq!(again, s);
    }

    #[test]
    fn unit_normalization_rejects_unknown_units() {
        assert!(normalize_unit(EnergyKind::Electricity, "加仑", 1.0).is_err());
        assert!(normalize_unit(EnergyKind::Gas, "L", 1.0).is_err());
        assert_eq!(normalize_unit(EnergyKind::Water, "吨", 2.0).unwrap(), (2.0, "m³"));
        assert_eq!(normalize_unit(EnergyKind::Electricity, "MWh", 0.5).unwrap(), (500.0, "kWh"));
    }
}
