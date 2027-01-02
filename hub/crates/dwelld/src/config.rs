//! 真机模式配置文件（JSON）。字段全部可选或按生态分节：只配置哪个生态就只启动哪个适配器。
//! 凭据只从文件读取，不出现在命令行参数里；字段说明见 `hub/README.md` 第 4 节，可用 `scripts/real-doctor.mjs --init` 生成模板。

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use serde::Deserialize;

use dwell_core::registry::HomeInfo;
use crate::relay_client::RemoteAccessFileConfig;
use dwell_gree::{GreeConfig, GreeDeviceConfig, GreeEncryption};
use dwell_midea::adapter::{MideaConfig, MideaDeviceConfig, MideaKind};
use dwell_xiaomi::{XiaomiConfig, XiaomiCredentials};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileConfig {
    #[serde(default)]
    pub home: HomeSection,
    /// 监听地址；缺省 0.0.0.0:8787。
    pub bind: Option<String>,
    /// 前端静态目录；相对路径按配置文件所在目录解析。
    pub static_dir: Option<PathBuf>,
    /// 数据目录（SQLite 与 master.key）；相对路径按配置文件所在目录解析。缺省 `./data`。
    pub data_dir: Option<PathBuf>,
    pub xiaomi: Option<XiaomiSection>,
    pub midea: Option<MideaSection>,
    pub gree: Option<GreeSection>,
    /// 远程访问（自托管反向中继）配置；字段缺省时沿用 SQLite 中已保存的值，环境变量 `DWELL_RELAY_*` 优先级最高。
    #[serde(default)]
    pub remote_access: Option<RemoteAccessFileConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HomeSection {
    #[serde(default = "default_home_id")]
    pub id: String,
    #[serde(default = "default_home_name")]
    pub name: String,
    #[serde(default = "default_timezone")]
    pub timezone: String,
}

impl Default for HomeSection {
    fn default() -> Self {
        Self {
            id: default_home_id(),
            name: default_home_name(),
            timezone: default_timezone(),
        }
    }
}

fn default_home_id() -> String {
    "home-1".to_string()
}
fn default_home_name() -> String {
    "我的家".to_string()
}
fn default_timezone() -> String {
    "Asia/Shanghai".to_string()
}

impl HomeSection {
    pub fn to_info(&self) -> HomeInfo {
        HomeInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            timezone: self.timezone.clone(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XiaomiSection {
    pub uid: String,
    pub virtual_did: String,
    pub group_id: String,
    /// 小米云签发的客户端证书 PEM 文件（Ed25519，CN=mips.<uid>.<sha1(virtual_did)>.2）。
    pub client_cert_pem_file: PathBuf,
    pub client_key_pem_file: PathBuf,
    /// Mijia CA 证书 PEM 文件。
    pub ca_pem_file: PathBuf,
    /// 中枢局域网 IP；缺省时用 mDNS（`_miot-central._tcp.local.`）发现 group_id 匹配的 primary 中枢。
    pub hub_ip: Option<Ipv4Addr>,
    pub hub_port: Option<u16>,
    /// 可选：额外的设备 profile JSON 数组（追加在内置 profiles 之后）。
    pub profiles_file: Option<PathBuf>,
    #[serde(default = "default_xiaomi_timeout_ms")]
    pub request_timeout_ms: u64,
}

fn default_xiaomi_timeout_ms() -> u64 {
    10_000
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MideaSection {
    #[serde(default = "default_midea_poll_ms")]
    pub poll_interval_ms: u64,
    pub devices: Vec<MideaDeviceSection>,
}

fn default_midea_poll_ms() -> u64 {
    10_000
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MideaDeviceSection {
    /// 美的 applianceId（十进制或 0x 十六进制）；也接受带 `midea:` 前缀。
    pub id: String,
    pub ip: String,
    #[serde(default = "default_midea_port")]
    pub port: u16,
    /// 64 字节本地 token 的十六进制（美居账号登录换取，由云端适配层提供）。
    pub token_hex: String,
    /// 32 字节本地 key 的十六进制。
    pub key_hex: String,
    /// `ac` / `e2`（电热水器）/ `e3`（燃气热水器）。
    pub kind: String,
    pub name: Option<String>,
    pub model: Option<String>,
}

fn default_midea_port() -> u16 {
    6444
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GreeSection {
    #[serde(default = "default_gree_poll_ms")]
    pub poll_interval_ms: u64,
    pub devices: Vec<GreeDeviceSection>,
}

fn default_gree_poll_ms() -> u64 {
    15_000
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GreeDeviceSection {
    /// 12 位十六进制 MAC（冒号/短横线写法也接受）。
    pub mac: String,
    pub ip: String,
    #[serde(default = "default_gree_port")]
    pub port: u16,
    /// 16 字节设备 key 的十六进制；缺省时运行时用通用密钥 bind 获取。
    pub key_hex: Option<String>,
    /// `auto` / `v1` / `v2`；缺省 auto。
    pub encryption: Option<String>,
    pub name: Option<String>,
    pub model: Option<String>,
}

fn default_gree_port() -> u16 {
    7000
}

fn resolve(base: &Path, p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

fn decode_hex(field: &str, text: &str) -> anyhow::Result<Vec<u8>> {
    let trimmed: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if trimmed.len() % 2 != 0 {
        bail!("{field}: 十六进制长度必须为偶数");
    }
    let mut out = Vec::with_capacity(trimmed.len() / 2);
    let bytes = trimmed.as_bytes();
    for pair in bytes.chunks(2) {
        let s = std::str::from_utf8(pair).map_err(|_| anyhow!("{field}: 非 ASCII 十六进制"))?;
        let b = u8::from_str_radix(s, 16).map_err(|_| anyhow!("{field}: 非法十六进制字符"))?;
        out.push(b);
    }
    Ok(out)
}

fn read_secret_file(base: &Path, field: &str, path: &Path) -> anyhow::Result<String> {
    let full = resolve(base, path);
    std::fs::read_to_string(&full).with_context(|| format!("读取 {field} 失败：{}", full.display()))
}

impl FileConfig {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("读取配置文件失败：{}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("解析配置文件失败：{}", path.display()))
    }

    pub fn xiaomi_config(
        &self,
        base: &Path,
        home_id: &str,
    ) -> anyhow::Result<Option<XiaomiConfig>> {
        let Some(x) = &self.xiaomi else {
            return Ok(None);
        };
        let creds = XiaomiCredentials {
            uid: x.uid.clone(),
            virtual_did: x.virtual_did.clone(),
            group_id: x.group_id.clone(),
            client_cert_pem: read_secret_file(
                base,
                "xiaomi.client_cert_pem_file",
                &x.client_cert_pem_file,
            )?,
            client_key_pem: read_secret_file(
                base,
                "xiaomi.client_key_pem_file",
                &x.client_key_pem_file,
            )?,
            ca_pem: read_secret_file(base, "xiaomi.ca_pem_file", &x.ca_pem_file)?,
            hub_ip: x.hub_ip,
            hub_port: x.hub_port.unwrap_or(8883),
        };
        let mut cfg = XiaomiConfig::new(creds);
        cfg.home_id = home_id.to_string();
        cfg.request_timeout = Duration::from_millis(x.request_timeout_ms.max(1));
        if let Some(pf) = &x.profiles_file {
            let full = resolve(base, pf);
            let text = std::fs::read_to_string(&full)
                .with_context(|| format!("读取 profiles 文件失败：{}", full.display()))?;
            let extra: Vec<dwell_xiaomi::DeviceProfile> = serde_json::from_str(&text)
                .with_context(|| format!("解析 profiles 文件失败：{}", full.display()))?;
            cfg.profiles.extend(extra);
        }
        Ok(Some(cfg))
    }

    pub fn midea_config(&self, home_id: &str) -> anyhow::Result<Option<MideaConfig>> {
        let Some(m) = &self.midea else {
            return Ok(None);
        };
        let mut devices = Vec::with_capacity(m.devices.len());
        for (i, d) in m.devices.iter().enumerate() {
            let kind = match d.kind.to_ascii_lowercase().as_str() {
                "ac" | "air_conditioner" => MideaKind::Ac,
                "e2" | "electric_water_heater" | "electric" => MideaKind::ElectricWaterHeater,
                "e3" | "gas_water_heater" | "gas" => MideaKind::GasWaterHeater,
                other => bail!("midea.devices[{i}].kind 不支持：{other}（可选 ac/e2/e3）"),
            };
            devices.push(MideaDeviceConfig {
                id: d.id.clone(),
                ip: d.ip.clone(),
                port: d.port,
                token: decode_hex(&format!("midea.devices[{i}].token_hex"), &d.token_hex)?,
                key: decode_hex(&format!("midea.devices[{i}].key_hex"), &d.key_hex)?,
                kind,
                name: d.name.clone(),
                model: d.model.clone(),
            });
        }
        let mut cfg = MideaConfig::new(home_id, devices);
        cfg.poll_interval = Duration::from_millis(m.poll_interval_ms.max(200));
        Ok(Some(cfg))
    }

    pub fn gree_config(&self, home_id: &str) -> anyhow::Result<Option<GreeConfig>> {
        let Some(g) = &self.gree else { return Ok(None) };
        let mut devices = Vec::with_capacity(g.devices.len());
        for (i, d) in g.devices.iter().enumerate() {
            let key = match &d.key_hex {
                Some(h) => Some(decode_hex(&format!("gree.devices[{i}].key_hex"), h)?),
                None => None,
            };
            let encryption = match &d.encryption {
                Some(s) => s
                    .parse::<GreeEncryption>()
                    .map_err(|e| anyhow!("gree.devices[{i}].encryption 非法：{e}"))?,
                None => GreeEncryption::Auto,
            };
            devices.push(GreeDeviceConfig {
                mac: d.mac.clone(),
                ip: d.ip.clone(),
                port: d.port,
                name: d.name.clone(),
                key,
                encryption,
                model: d.model.clone(),
            });
        }
        let cfg = GreeConfig::new(devices)
            .with_home_id(home_id.to_string())
            .with_poll_interval(Duration::from_millis(g.poll_interval_ms.max(500)));
        Ok(Some(cfg))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_decoding_is_checked() {
        assert_eq!(decode_hex("k", "00ff10").unwrap(), vec![0x00, 0xff, 0x10]);
        assert!(decode_hex("k", "0f0").is_err());
        assert!(decode_hex("k", "zz").is_err());
    }
}
