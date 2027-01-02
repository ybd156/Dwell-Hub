//! 设备影子与注册表：内存中的权威状态，所有变化以 [`RegistryEvent`] 广播。

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::model::{Ack, Device, DeviceId, PropertyPatch};

/// 家庭基础信息。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HomeInfo {
    pub id: String,
    pub name: String,
    pub timezone: String,
}

impl Default for HomeInfo {
    fn default() -> Self {
        Self {
            id: "home-1".into(),
            name: "我的家".into(),
            timezone: "Asia/Shanghai".into(),
        }
    }
}

/// 全量快照（App 首次连接或断线重连后对齐用）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HomeSnapshot {
    pub home: HomeInfo,
    pub devices: Vec<Device>,
    pub seq: u64,
    pub server_time: i64,
    /// 设备显示方式偏好：设备 id → `split`（多路开关每路拆成独立设备）或 `merged`（合并为一个多路设备）。
    /// 注册表本身不感知该偏好，由中枢在返回前填充。
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub display_prefs: HashMap<String, String>,
}

/// 影子变化事件。`seq` 单调递增，客户端可据此判断是否漏事件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RegistryEvent {
    DeviceUpserted {
        device: Device,
        seq: u64,
    },
    DeviceRemoved {
        device_id: DeviceId,
        seq: u64,
    },
    StateChanged {
        patch: PropertyPatch,
        seq: u64,
    },
    OnlineChanged {
        device_id: DeviceId,
        online: bool,
        ts: i64,
        seq: u64,
    },
    CommandAck {
        ack: Ack,
    },
    /// 应用层数据（消息中心、安防、摄像头事件等）有变化，客户端应重新拉取 `/app`。
    AppChanged {
        seq: u64,
    },
    /// 多家庭列表 / 当前家庭 / 设备归属有变化，客户端应刷新家庭、快照与应用状态。
    HomesChanged {
        seq: u64,
    },
}

struct Inner {
    home: HomeInfo,
    devices: BTreeMap<DeviceId, Device>,
}

/// 线程安全的设备注册表 + 影子。
pub struct DeviceRegistry {
    inner: RwLock<Inner>,
    events: broadcast::Sender<RegistryEvent>,
    seq: AtomicU64,
}

impl DeviceRegistry {
    pub fn new(home: HomeInfo) -> Arc<Self> {
        Self::with_capacity(home, 512)
    }

    pub fn with_capacity(home: HomeInfo, event_capacity: usize) -> Arc<Self> {
        let (events, _) = broadcast::channel(event_capacity.max(16));
        Arc::new(Self {
            inner: RwLock::new(Inner {
                home,
                devices: BTreeMap::new(),
            }),
            events,
            seq: AtomicU64::new(0),
        })
    }

    /// 订阅影子事件（每个 WebSocket 连接一个订阅者）。
    pub fn subscribe(&self) -> broadcast::Receiver<RegistryEvent> {
        self.events.subscribe()
    }

    pub fn seq(&self) -> u64 {
        self.seq.load(Ordering::SeqCst)
    }

    pub fn home(&self) -> HomeInfo {
        self.inner.read().unwrap().home.clone()
    }

    /// 更新家庭基础信息（首次配置引导里保存的名称/时区）。
    pub fn set_home(&self, home: HomeInfo) {
        self.inner.write().unwrap().home = home;
    }

    /// 全量快照，按 id 排序，保证输出稳定。
    pub fn snapshot(&self) -> HomeSnapshot {
        let guard = self.inner.read().unwrap();
        HomeSnapshot {
            home: guard.home.clone(),
            devices: guard.devices.values().cloned().collect(),
            seq: self.seq.load(Ordering::SeqCst),
            server_time: crate::now_ms(),
            display_prefs: HashMap::new(),
        }
    }

    pub fn get(&self, id: &str) -> Option<Device> {
        self.inner.read().unwrap().devices.get(id).cloned()
    }

    pub fn devices(&self) -> Vec<Device> {
        self.inner
            .read()
            .unwrap()
            .devices
            .values()
            .cloned()
            .collect()
    }

    pub fn len(&self) -> usize {
        self.inner.read().unwrap().devices.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 新增或更新设备元数据。
    ///
    /// 已存在时：保留原有属性（新设备对象里为空的属性不覆盖），`updated_at` 取较大者，
    /// 名称/房间等由用户配置的字段在调用方未提供时保留旧值。
    pub fn upsert_device(&self, device: Device) -> bool {
        let id = device.id.clone();
        let mut guard = self.inner.write().unwrap();
        let changed = match guard.devices.get_mut(&id) {
            Some(old) => {
                let mut merged = device;
                merged.home_id = if merged.home_id.is_empty() {
                    old.home_id.clone()
                } else {
                    merged.home_id
                };
                merged.room_id = merged.room_id.or_else(|| old.room_id.clone());
                merged.name = if merged.name.is_empty() {
                    old.name.clone()
                } else {
                    merged.name
                };
                merged.model = merged.model.or_else(|| old.model.clone());
                merged.firmware = merged.firmware.or_else(|| old.firmware.clone());
                merged.ip = merged.ip.or_else(|| old.ip.clone());
                merged.gateway_ip = merged.gateway_ip.or_else(|| old.gateway_ip.clone());
                merged.subtype = merged.subtype.or_else(|| old.subtype.clone());
                if merged.capabilities.is_empty() {
                    merged.capabilities = old.capabilities.clone();
                }
                if merged.properties.is_empty() {
                    merged.properties = old.properties.clone();
                }
                merged.updated_at = merged.updated_at.max(old.updated_at);
                let changed = *old != merged;
                *old = merged;
                changed
            }
            None => {
                guard.devices.insert(id.clone(), device);
                true
            }
        };
        if !changed {
            return false;
        }
        let updated = guard.devices.get(&id).cloned();
        drop(guard);
        if let Some(device) = updated {
            let seq = self.bump();
            let _ = self
                .events
                .send(RegistryEvent::DeviceUpserted { device, seq });
        }
        true
    }

    pub fn remove_device(&self, id: &str) -> Option<Device> {
        let mut guard = self.inner.write().unwrap();
        let removed = guard.devices.remove(id)?;
        drop(guard);
        let seq = self.bump();
        let _ = self.events.send(RegistryEvent::DeviceRemoved {
            device_id: removed.id.clone(),
            seq,
        });
        Some(removed)
    }

    /// 应用属性增量。设备不存在时返回 `None`；成功返回 `Some(seq)`（无实际变化也返回 seq）。
    pub fn apply_patch(&self, patch: PropertyPatch) -> Option<u64> {
        let mut guard = self.inner.write().unwrap();
        let device = guard.devices.get_mut(&patch.device_id)?;
        for (k, v) in &patch.properties {
            device.properties.insert(k.clone(), v.clone());
        }
        let ts = if patch.ts > 0 {
            patch.ts
        } else {
            crate::now_ms()
        };
        device.updated_at = device.updated_at.max(ts);
        drop(guard);
        let seq = self.bump();
        let _ = self.events.send(RegistryEvent::StateChanged { patch, seq });
        Some(seq)
    }

    pub fn set_online(&self, id: &str, online: bool, ts: i64) -> bool {
        let mut guard = self.inner.write().unwrap();
        let Some(device) = guard.devices.get_mut(id) else {
            return false;
        };
        if device.online == online {
            return false;
        }
        device.online = online;
        drop(guard);
        let ts = if ts > 0 { ts } else { crate::now_ms() };
        let seq = self.bump();
        let _ = self.events.send(RegistryEvent::OnlineChanged {
            device_id: id.to_string(),
            online,
            ts,
            seq,
        });
        true
    }

    /// 广播一条指令回执（不进入影子，仅实时通道可见）。
    pub fn publish_ack(&self, ack: Ack) {
        let _ = self.events.send(RegistryEvent::CommandAck { ack });
    }

    /// 广播“应用层数据已变化”。不携带数据本身，客户端收到后重新拉取 `/api/v1/app`。
    pub fn publish_app_changed(&self) -> u64 {
        let seq = self.bump();
        let _ = self.events.send(RegistryEvent::AppChanged { seq });
        seq
    }

    /// 广播“家庭状态已变化”。
    pub fn publish_homes_changed(&self) -> u64 {
        let seq = self.bump();
        let _ = self.events.send(RegistryEvent::HomesChanged { seq });
        seq
    }

    fn bump(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::SeqCst) + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{cap, prop, DeviceType, Eco};
    use serde_json::json;

    fn lamp() -> Device {
        Device::new("mijia:lamp", "台灯", DeviceType::Light, Eco::Mijia, "mips")
            .with_capabilities([cap::POWER, cap::BRIGHTNESS])
            .with_properties([(prop::ON, json!(false)), (prop::BRI, json!(50))])
    }

    #[test]
    fn upsert_patch_and_events() {
        let reg = DeviceRegistry::new(HomeInfo::default());
        let mut rx = reg.subscribe();
        assert!(reg.upsert_device(lamp()));
        // 重复 upsert 同一对象不产生事件
        assert!(!reg.upsert_device(lamp()));
        let ev = rx.try_recv().unwrap();
        assert!(matches!(ev, RegistryEvent::DeviceUpserted { .. }));

        let patch = PropertyPatch::new("mijia:lamp", 1000).set(prop::ON, json!(true));
        let seq = reg.apply_patch(patch.clone()).unwrap();
        assert!(seq > 0);
        let ev = rx.try_recv().unwrap();
        match ev {
            RegistryEvent::StateChanged { patch: p, seq: s } => {
                assert_eq!(p.properties["on"], json!(true));
                assert_eq!(s, seq);
            }
            other => panic!("unexpected event: {other:?}"),
        }
        let d = reg.get("mijia:lamp").unwrap();
        assert_eq!(d.properties["on"], json!(true));
        assert_eq!(d.properties["bri"], json!(50));
        assert_eq!(d.updated_at, 1000);
        assert!(reg.apply_patch(PropertyPatch::new("nope", 1)).is_none());
    }

    #[test]
    fn online_toggles_only_on_change() {
        let reg = DeviceRegistry::new(HomeInfo::default());
        reg.upsert_device(lamp());
        assert!(reg.set_online("mijia:lamp", false, 1));
        assert!(!reg.set_online("mijia:lamp", false, 2));
        assert!(!reg.get("mijia:lamp").unwrap().online);
    }
}
