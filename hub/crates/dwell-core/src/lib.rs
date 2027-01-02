//! dwell-core — 栖居 Dwell-Hub 的统一物模型、适配器契约与设备影子。
//!
//! 所有生态适配器（小米中枢 MIPS、美的 M-Smart、格力 UDP、ESP32 MQTT…）都只依赖本 crate：
//! 把品牌协议翻译成 [`AdapterEvent`] 与 [`DeviceCommand`]，上层（影子、API、自动化）不感知品牌。
//!
//! 属性名与前端原型 `assets/js/data.js` 保持一致（`on` / `bri` / `ct` / `target` / `mode` /
//! `fan` / `swing` / `indoor` / `open` / `battery` …），便于原型直接对接真实 Hub。

pub mod adapter;
pub mod app;
pub mod homes;
pub mod model;
pub mod registry;

pub use adapter::*;
pub use app::*;
pub use homes::*;
pub use model::*;
pub use registry::*;

/// 当前 Unix 毫秒时间戳。
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serde_shapes_are_stable() {
        let cmd: DeviceCommand = serde_json::from_str(
            r#"{"msg_id":"c-1","device_id":"mijia:lamp","capability":"power","value":true,"ts":1798685474000}"#,
        )
        .unwrap();
        assert_eq!(cmd.capability, cap::POWER);
        assert_eq!(cmd.value, serde_json::json!(true));

        let ack = Ack::ok(&cmd, 123);
        let v = serde_json::to_value(&ack).unwrap();
        assert_eq!(v["code"], "ok");
        assert_eq!(v["ok"], true);
        assert_eq!(v["msg_id"], "c-1");

        let eco: Eco = serde_json::from_str(r#""mijia""#).unwrap();
        assert_eq!(eco, Eco::Mijia);
        let t: DeviceType = serde_json::from_str(r#""water_heater""#).unwrap();
        assert_eq!(t, DeviceType::WaterHeater);
    }
}
