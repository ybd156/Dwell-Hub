//! 栖居模拟家居：在进程内启动三套**本机回环**的模拟网关/设备，使用与真实适配器相同的协议栈：
//!
//! - 米家：回环 mTLS MQTT 5 模拟中枢（`dwell_xiaomi::mock::MockHub`），下挂台灯、灯控、门窗传感器；
//! - 美的：回环 TCP 模拟 M-Smart v3 设备（`dwell_midea::mock::MockMidea`），空调 + 电热水器；
//! - 格力：回环 UDP 模拟格力空调（`dwell_gree::MockGree`），V2 加密，运行时绑定取 key。
//!
//! 设备清单与命名对齐用户家里的真实设备（见 `docs/rust团队.md`），但**这是模拟器**：
//! 协议行为按开源资料实现，尚未在真实硬件上验证。

use anyhow::anyhow;
use serde_json::json;

use dwell_gree::{
    GreeConfig, GreeEncryption, GreeFanSpeed, GreeMode, MockGree, MockGreeDevice, MockState,
};
use dwell_midea::adapter::MideaConfig;
use dwell_midea::mock::{MockMidea, MockMideaDevice};
use dwell_xiaomi::mock::{MockDevice, MockHub};
use dwell_xiaomi::XiaomiConfig;

/// 模拟家居使用的家庭 ID，与 `dwell-core` 的 `HomeInfo::default()` 一致。
pub const DEMO_HOME_ID: &str = "home-1";

/// 一套运行中的模拟家居。字段公开，便于端到端测试直接注入事件（如 `home.xiaomi.push_property(...)`）。
pub struct DemoHome {
    pub home_id: String,
    pub xiaomi: MockHub,
    pub midea: MockMidea,
    pub gree: MockGree,
}

impl DemoHome {
    /// 启动全部模拟网关/设备（仅监听 127.0.0.1 的随机端口，不触达外网）。
    pub async fn start() -> anyhow::Result<Self> {
        let xiaomi = MockHub::start(demo_xiaomi_devices())
            .await
            .map_err(|e| anyhow!("start mock xiaomi hub: {e}"))?;
        let midea = MockMidea::start(demo_midea_devices());
        let gree = MockGree::start(demo_gree_devices())
            .await
            .map_err(|e| anyhow!("start mock gree ac: {e}"))?;
        Ok(Self {
            home_id: DEMO_HOME_ID.to_string(),
            xiaomi,
            midea,
            gree,
        })
    }

    /// 交给 `XiaomiAdapter::connect` 的配置（回环地址 + 自签 mTLS 证书 + 内置 profiles）。
    pub fn xiaomi_config(&self) -> XiaomiConfig {
        let mut cfg = self.xiaomi.config();
        cfg.home_id = self.home_id.clone();
        cfg
    }

    /// 交给 `MideaAdapter::connect` 的配置（回环地址 + Mock 设备 token/key）。
    pub fn midea_config(&self) -> MideaConfig {
        let mut cfg = self.midea.config();
        cfg.home_id = self.home_id.clone();
        cfg
    }

    /// 交给 `GreeAdapter::connect` 的配置（回环地址，key 为空 → 运行时 bind 获取）。
    pub fn gree_config(&self) -> GreeConfig {
        let mut cfg = self.gree.config();
        cfg.home_id = self.home_id.clone();
        cfg
    }

    /// 停止全部模拟网关。
    pub async fn shutdown(self) {
        let DemoHome {
            xiaomi,
            midea,
            gree,
            ..
        } = self;
        xiaomi.shutdown().await;
        gree.shutdown().await;
        midea.shutdown();
    }
}

/// 米家：米家台灯、客厅灯控（墙面开关）、阳台门窗传感器。
/// 型号取自 `dwell-xiaomi` 内置 profile（均标 UNVERIFIED，待按真机型号核对）。
pub fn demo_xiaomi_devices() -> Vec<MockDevice> {
    vec![
        // 台灯：开、亮度 60%、色温 4000K（siid 2: on/brightness/color-temperature）。
        MockDevice::new(
            "100000000001",
            "米家台灯",
            "yeelink.light.lamp1",
            "urn:miot-spec-v2:device:light:0000A001:yeelight-lamp1:1",
        )
        .with_property(2, 1, json!(true))
        .with_property(2, 2, json!(60))
        .with_property(2, 3, json!(4000)),
        // 灯控：开（siid 2 piid 1）。
        MockDevice::new(
            "100000000002",
            "客厅灯控",
            "lumi.switch.b1nacn02",
            "urn:miot-spec-v2:device:switch:0000A003:lumi-b1nacn02:1",
        )
        .with_property(2, 1, json!(true)),
        // 门窗传感器：原始 contact 值 true = 闭合（profile 里 open = !contact），电量 92%。
        MockDevice::new(
            "100000000003",
            "阳台门窗",
            "lumi.sensor_magnet.v2",
            "urn:miot-spec-v2:device:magnet-sensor:0000A016:lumi-v2:1",
        )
        .with_property(2, 1, json!(true))
        .with_property(3, 1003, json!(92)),
    ]
}

/// 美的：客厅空调（AC）+ 电热水器（E2）。
/// 真实热水器可能是燃气（E3）或其它型号，到货后按 `dwell-midea` README 调整。
pub fn demo_midea_devices() -> Vec<MockMideaDevice> {
    vec![
        MockMideaDevice::ac("151234567890123")
            .with_name("美的空调")
            .with_model("KFR-35GW/MOCK")
            .with_initial([
                ("on", json!(true)),
                ("mode", json!("cool")),
                ("target", json!(26)),
                ("fan", json!("auto")),
                ("indoor", json!(28.5)),
            ]),
        MockMideaDevice::electric_water_heater("151234567890124")
            .with_name("美的热水器")
            .with_model("F60-21MOCK")
            .with_initial([
                ("on", json!(true)),
                ("target", json!(55)),
                ("heating", json!(true)),
                ("water_temp", json!(42.0)),
                ("remain_min", json!(95)),
                ("power_w", json!(2000)),
            ]),
    ]
}

/// 格力：主卧空调，V2（AES-GCM），不预置 key，由适配器运行时 bind 获取。
pub fn demo_gree_devices() -> Vec<MockGreeDevice> {
    vec![MockGreeDevice::new("00005e005301", GreeEncryption::V2)
        .with_name("格力空调")
        .with_model("KFR-35GW/(35592)MOCK")
        .with_initial(MockState {
            power: true,
            mode: GreeMode::Cool,
            target_temp: 26,
            fan_speed: GreeFanSpeed::Auto,
            indoor_temp: 28.0,
            ..MockState::default()
        })]
}

/// 模拟设备的生态与类型清单（供 README / 演示脚本引用）。
pub fn demo_inventory() -> Vec<(&'static str, &'static str, &'static str)> {
    vec![
        ("mijia", "米家台灯", "Light"),
        ("mijia", "客厅灯控", "Switch"),
        ("mijia", "阳台门窗", "Sensor/door"),
        ("midea", "美的空调", "Ac"),
        ("midea", "美的热水器", "WaterHeater (E2)"),
        ("gree", "格力空调", "Ac (V2)"),
    ]
}

/// 便捷构造：返回所有模拟设备 ID，用于端到端断言。
pub fn demo_device_ids() -> Vec<&'static str> {
    vec![
        "mijia:100000000001",
        "mijia:100000000002",
        "mijia:100000000003",
        "midea:151234567890123",
        "midea:151234567890124",
        "gree:00005e005301",
    ]
}
