//! dwell-store — 栖居 Dwell-Hub 的本地持久化（SQLite，WAL）。
//!
//! - [`Store`]：设备影子（`devices` 表）、静态加密凭证（`secrets` 表）与应用设置（`settings` 表）。
//! - [`vault`]：主密钥加载 / 生成（环境变量 `DWELL_MASTER_KEY` → 数据目录 `master.key`）与
//!   XChaCha20-Poly1305 凭证加密，AAD 绑定条目名。
//! - [`AppSettings`]：设置表的便捷视图；等价于直接调用 [`Store::get_setting`] / [`Store::set_setting`]。
//!
//! 表结构、密钥来源、威胁模型与备份注意事项见 `README.md`。

pub mod vault;

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dwell_core::model::{Device, DeviceType, Eco};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{Map, Value};

use vault::MasterKey;
pub use vault::{MASTER_KEY_ENV, MASTER_KEY_FILE};

/// 当前 schema 版本，写入 `PRAGMA user_version`。
pub const SCHEMA_VERSION: i64 = 4;

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

const SCHEMA_V1: &str = r#"
CREATE TABLE IF NOT EXISTS devices (
    id           TEXT PRIMARY KEY NOT NULL,
    home_id      TEXT NOT NULL DEFAULT '',
    room_id      TEXT,
    name         TEXT NOT NULL,
    "type"       TEXT NOT NULL,
    subtype      TEXT,
    eco          TEXT NOT NULL,
    proto        TEXT NOT NULL DEFAULT '',
    model        TEXT,
    firmware     TEXT,
    online       INTEGER NOT NULL DEFAULT 0,
    capabilities TEXT NOT NULL DEFAULT '[]',
    properties   TEXT NOT NULL DEFAULT '{}',
    updated_at   INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS secrets (
    name       TEXT PRIMARY KEY NOT NULL,
    nonce      BLOB NOT NULL,
    ciphertext BLOB NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS settings (
    "key" TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);
"#;

const SELECT_DEVICES_SQL: &str =
    "SELECT id, home_id, room_id, room_name, name, \"type\", subtype, eco, proto, \
     model, firmware, online, capabilities, properties, updated_at, ip, gateway_ip FROM devices ORDER BY id ASC";

const UPSERT_DEVICE_SQL: &str = "INSERT INTO devices \
     (id, home_id, room_id, room_name, name, \"type\", subtype, eco, proto, model, firmware, online, \
      capabilities, properties, updated_at, ip, gateway_ip) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17) \
     ON CONFLICT(id) DO UPDATE SET \
      home_id = excluded.home_id, room_id = excluded.room_id, room_name = excluded.room_name, name = excluded.name, \
      \"type\" = excluded.\"type\", subtype = excluded.subtype, eco = excluded.eco, \
      proto = excluded.proto, model = excluded.model, firmware = excluded.firmware, \
      online = excluded.online, capabilities = excluded.capabilities, \
      properties = excluded.properties, updated_at = excluded.updated_at, \
      ip = excluded.ip, gateway_ip = excluded.gateway_ip";

const UPSERT_SECRET_SQL: &str = "INSERT INTO secrets (name, nonce, ciphertext, updated_at) \
     VALUES (?1, ?2, ?3, ?4) \
     ON CONFLICT(name) DO UPDATE SET \
      nonce = excluded.nonce, ciphertext = excluded.ciphertext, updated_at = excluded.updated_at";

/// `dwell-store` 的错误类型。
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// 文件系统错误（读写数据库 / 主密钥文件、创建目录等）。
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// SQLite 错误。
    #[error("sqlite error: {0}")]
    Sql(#[from] rusqlite::Error),
    /// 认证失败：主密钥不匹配，或密文 / nonce / 条目绑定被篡改。
    #[error("crypto error: {0}")]
    Crypto(String),
    /// 主密钥格式非法（不是 64 位十六进制、文件损坏、环境变量非 UTF-8 等）。
    #[error("bad master key: {0}")]
    BadKey(String),
    /// 数据不合法：库中已有数据无法按当前模型解析、schema 版本过新、连接锁中毒等。
    #[error("invalid data: {0}")]
    InvalidData(String),
}

/// 持久化仓库。内部为 `Mutex<rusqlite::Connection>`，可跨线程共享（`Send + Sync`）。
///
/// 所有方法都是同步阻塞调用；在 async 运行时中请用 `tokio::task::spawn_blocking` 包裹，
/// 或接受其在本地 SQLite 上的短耗时。
pub struct Store {
    conn: Mutex<Connection>,
    key: MasterKey,
    path: Option<PathBuf>,
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// 打开（或创建）位于 `path` 的真实数据库文件，自动设置 WAL、建表 / 迁移，
    /// 并按 [`vault`] 的优先级加载或生成主密钥。
    ///
    /// 数据目录（`path` 的父目录，缺省为当前目录）不存在时会被创建；
    /// `master.key` 位于同一目录。路径 `":memory:"` 会被拒绝，请改用 [`Store::open_in_memory`]。
    pub fn open(path: impl AsRef<Path>) -> Result<Store, StoreError> {
        let path = path.as_ref();
        if path.as_os_str().is_empty() || path.as_os_str() == ":memory:" {
            return Err(StoreError::InvalidData(
                "open() needs a real database file path; use open_in_memory() for an in-memory store"
                    .into(),
            ));
        }
        let data_dir = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        vault::create_data_dir(data_dir)?;
        let key = MasterKey::load_or_create(data_dir)?;
        let conn = Connection::open(path)?;
        Self::finish_open(conn, key, Some(path.to_path_buf()))
    }

    /// 打开内存数据库（仅用于测试 / 临时用途），使用随机临时主密钥，不读写任何文件。
    pub fn open_in_memory() -> Result<Store, StoreError> {
        let key = MasterKey::generate()?;
        let conn = Connection::open_in_memory()?;
        Self::finish_open(conn, key, None)
    }

    fn finish_open(
        mut conn: Connection,
        key: MasterKey,
        path: Option<PathBuf>,
    ) -> Result<Store, StoreError> {
        conn.busy_timeout(BUSY_TIMEOUT)?;
        // WAL：读写不互相阻塞。内存库不支持 WAL（返回 "memory"），忽略返回值即可。
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        migrate(&mut conn)?;
        if let Some(p) = &path {
            tracing::debug!(path = %p.display(), schema_version = SCHEMA_VERSION, "dwell-store opened");
        }
        Ok(Store {
            conn: Mutex::new(conn),
            key,
            path,
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, StoreError> {
        self.conn
            .lock()
            .map_err(|_| StoreError::InvalidData("store connection mutex poisoned".into()))
    }

    // ------------------------------------------------------------------ devices

    /// 返回全部设备，按 `id` 升序（字节序）。
    pub fn load_devices(&self) -> Result<Vec<Device>, StoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(SELECT_DEVICES_SQL)?;
        let rows = stmt.query_map([], RawDevice::from_row)?;
        let mut devices = Vec::new();
        for row in rows {
            devices.push(row?.into_device()?);
        }
        Ok(devices)
    }

    /// 新增或整体覆盖一台设备（UPSERT，按 `id`）。`capabilities` / `properties` 以 JSON 文本保存。
    pub fn save_device(&self, d: &Device) -> Result<(), StoreError> {
        let conn = self.lock()?;
        save_device_locked(&conn, d)
    }

    /// 批量 UPSERT（单个事务内完成，要么全部成功要么全部回滚）。
    pub fn save_devices(&self, devices: &[Device]) -> Result<(), StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        for d in devices {
            save_device_locked(&tx, d)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// 删除设备；返回是否确实删除了行（不存在返回 `false`）。
    pub fn delete_device(&self, id: &str) -> Result<bool, StoreError> {
        let conn = self.lock()?;
        let affected = conn.execute("DELETE FROM devices WHERE id = ?1", params![id])?;
        Ok(affected > 0)
    }

    // ------------------------------------------------------------------ device rooms

    /// 读取用户手动指定的设备房间（覆盖云端房间）：`device_id -> (room_id, room_name)`。
    pub fn load_device_rooms(&self) -> Result<BTreeMap<String, (Option<String>, String)>, StoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare("SELECT device_id, room_id, room_name FROM device_rooms")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                (row.get::<_, Option<String>>(1)?, row.get::<_, String>(2)?),
            ))
        })?;
        let mut out = BTreeMap::new();
        for row in rows {
            let (id, room) = row?;
            out.insert(id, room);
        }
        Ok(out)
    }

    /// 保存用户手动指定的设备房间；空房间名视为撤销手动指定。
    pub fn save_device_room(
        &self,
        device_id: &str,
        room_id: Option<&str>,
        room_name: &str,
    ) -> Result<(), StoreError> {
        let conn = self.lock()?;
        if room_name.is_empty() {
            conn.execute("DELETE FROM device_rooms WHERE device_id = ?1", params![device_id])?;
        } else {
            conn.execute(
                "INSERT INTO device_rooms (device_id, room_id, room_name) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(device_id) DO UPDATE SET room_id = excluded.room_id, room_name = excluded.room_name",
                params![device_id, room_id, room_name],
            )?;
        }
        Ok(())
    }

    // ------------------------------------------------------------------ secrets

    /// 写入或覆盖一条凭证。明文只进入加密函数，落盘为 `nonce` + 密文；
    /// 每次调用使用新的随机 nonce，因此相同明文两次写入的密文不同。
    pub fn put_secret(&self, name: &str, plaintext: &[u8]) -> Result<(), StoreError> {
        let (nonce, ciphertext) = self.key.encrypt(name, plaintext)?;
        let conn = self.lock()?;
        conn.execute(
            UPSERT_SECRET_SQL,
            params![name, nonce.as_slice(), ciphertext.as_slice(), now_ms()],
        )?;
        Ok(())
    }

    /// 读取并解密一条凭证。不存在返回 `Ok(None)`；主密钥不匹配或密文被篡改返回
    /// [`StoreError::Crypto`]。
    pub fn get_secret(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let stored: Option<(Vec<u8>, Vec<u8>)> = {
            let conn = self.lock()?;
            conn.query_row(
                "SELECT nonce, ciphertext FROM secrets WHERE name = ?1",
                params![name],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
        };
        let Some((nonce, ciphertext)) = stored else {
            return Ok(None);
        };
        self.key.decrypt(name, &nonce, &ciphertext).map(Some)
    }

    /// 删除一条凭证；返回是否确实删除了行。
    pub fn delete_secret(&self, name: &str) -> Result<bool, StoreError> {
        let conn = self.lock()?;
        let affected = conn.execute("DELETE FROM secrets WHERE name = ?1", params![name])?;
        Ok(affected > 0)
    }

    /// 列出所有凭证条目名（按名称升序），不返回密文或明文。
    pub fn list_secret_names(&self) -> Result<Vec<String>, StoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare("SELECT name FROM secrets ORDER BY name ASC")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut names = Vec::new();
        for row in rows {
            names.push(row?);
        }
        Ok(names)
    }

    // ------------------------------------------------------------------ settings

    /// 读取一项设置；不存在返回 `Ok(None)`。
    pub fn get_setting(&self, key: &str) -> Result<Option<String>, StoreError> {
        let conn = self.lock()?;
        let value = conn
            .query_row(
                "SELECT value FROM settings WHERE \"key\" = ?1",
                params![key],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(value)
    }

    /// 写入或覆盖一项设置（UTF-8 字符串值）。
    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), StoreError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO settings (\"key\", value) VALUES (?1, ?2) \
             ON CONFLICT(\"key\") DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// 删除一项设置；返回是否确实删除了行。
    pub fn delete_setting(&self, key: &str) -> Result<bool, StoreError> {
        let conn = self.lock()?;
        let affected = conn.execute("DELETE FROM settings WHERE \"key\" = ?1", params![key])?;
        Ok(affected > 0)
    }

    /// 全部设置（按键升序）。
    pub fn list_settings(&self) -> Result<BTreeMap<String, String>, StoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare("SELECT \"key\", value FROM settings ORDER BY \"key\" ASC")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = BTreeMap::new();
        for row in rows {
            let (k, v) = row?;
            out.insert(k, v);
        }
        Ok(out)
    }

    /// 设置表的便捷视图（等价于 [`Store::get_setting`] / [`Store::set_setting`] 等）。
    pub fn settings(&self) -> AppSettings<'_> {
        AppSettings { store: self }
    }
}

/// 应用设置的借用视图，由 [`Store::settings`] 获得。
#[derive(Debug, Clone, Copy)]
pub struct AppSettings<'a> {
    store: &'a Store,
}

impl AppSettings<'_> {
    /// 读取一项设置；不存在返回 `Ok(None)`。
    pub fn get_setting(&self, key: &str) -> Result<Option<String>, StoreError> {
        self.store.get_setting(key)
    }

    /// 写入或覆盖一项设置。
    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), StoreError> {
        self.store.set_setting(key, value)
    }

    /// 删除一项设置；返回是否确实删除了行。
    pub fn delete_setting(&self, key: &str) -> Result<bool, StoreError> {
        self.store.delete_setting(key)
    }

    /// 全部设置（按键升序）。
    pub fn all(&self) -> Result<BTreeMap<String, String>, StoreError> {
        self.store.list_settings()
    }
}

// ---------------------------------------------------------------------- internals

fn migrate(conn: &mut Connection) -> Result<(), StoreError> {
    let current: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if current > SCHEMA_VERSION {
        return Err(StoreError::InvalidData(format!(
            "database schema version {current} is newer than supported version {SCHEMA_VERSION}"
        )));
    }
    if current == SCHEMA_VERSION {
        return Ok(());
    }
    let tx = conn.transaction()?;
    if current < 1 {
        tx.execute_batch(SCHEMA_V1)?;
    }
    if current < 2 {
        tx.execute_batch("ALTER TABLE devices ADD COLUMN room_name TEXT;")?;
    }
    if current < 3 {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS device_rooms (\
                 device_id TEXT PRIMARY KEY NOT NULL,\
                 room_id   TEXT,\
                 room_name TEXT NOT NULL\
             );",
        )?;
    }
    if current < 4 {
        tx.execute_batch(
            "ALTER TABLE devices ADD COLUMN ip TEXT;\
             ALTER TABLE devices ADD COLUMN gateway_ip TEXT;",
        )?;
    }
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit()?;
    Ok(())
}

fn save_device_locked(conn: &Connection, d: &Device) -> Result<(), StoreError> {
    let device_type = enum_to_db(&d.device_type, "device.type")?;
    let eco = enum_to_db(&d.eco, "device.eco")?;
    let capabilities = serde_json::to_string(&d.capabilities).map_err(|e| {
        StoreError::InvalidData(format!("device {}: serialize capabilities: {e}", d.id))
    })?;
    let properties = serde_json::to_string(&d.properties).map_err(|e| {
        StoreError::InvalidData(format!("device {}: serialize properties: {e}", d.id))
    })?;
    conn.execute(
        UPSERT_DEVICE_SQL,
        params![
            d.id,
            d.home_id,
            d.room_id,
            d.room_name,
            d.name,
            device_type,
            d.subtype,
            eco,
            d.proto,
            d.model,
            d.firmware,
            d.online,
            capabilities,
            properties,
            d.updated_at,
            d.ip,
            d.gateway_ip
        ],
    )?;
    Ok(())
}

/// 把 `DeviceType` / `Eco` 序列化为它们在 JSON 中的字符串形式（`light` / `water_heater` / `mijia` …）。
fn enum_to_db<T: serde::Serialize>(value: &T, field: &str) -> Result<String, StoreError> {
    match serde_json::to_value(value)
        .map_err(|e| StoreError::InvalidData(format!("serialize {field}: {e}")))?
    {
        Value::String(s) => Ok(s),
        other => Err(StoreError::InvalidData(format!(
            "{field} did not serialize to a string: {other}"
        ))),
    }
}

/// 从数据库读出的原始行（全部为 SQLite 可读类型），随后再解析 JSON / 枚举。
struct RawDevice {
    id: String,
    home_id: String,
    room_id: Option<String>,
    room_name: Option<String>,
    name: String,
    device_type: String,
    subtype: Option<String>,
    eco: String,
    proto: String,
    model: Option<String>,
    firmware: Option<String>,
    online: bool,
    capabilities: String,
    properties: String,
    updated_at: i64,
    ip: Option<String>,
    gateway_ip: Option<String>,
}

impl RawDevice {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            home_id: row.get(1)?,
            room_id: row.get(2)?,
            room_name: row.get(3)?,
            name: row.get(4)?,
            device_type: row.get(5)?,
            subtype: row.get(6)?,
            eco: row.get(7)?,
            proto: row.get(8)?,
            model: row.get(9)?,
            firmware: row.get(10)?,
            online: row.get::<_, i64>(11)? != 0,
            capabilities: row.get(12)?,
            properties: row.get(13)?,
            updated_at: row.get(14)?,
            ip: row.get(15)?,
            gateway_ip: row.get(16)?,
        })
    }

    fn into_device(self) -> Result<Device, StoreError> {
        let device_type: DeviceType =
            serde_json::from_value(Value::String(self.device_type.clone())).map_err(|e| {
                StoreError::InvalidData(format!(
                    "device {}: invalid type {:?}: {e}",
                    self.id, self.device_type
                ))
            })?;
        let eco: Eco = serde_json::from_value(Value::String(self.eco.clone())).map_err(|e| {
            StoreError::InvalidData(format!(
                "device {}: invalid eco {:?}: {e}",
                self.id, self.eco
            ))
        })?;
        let capabilities: Vec<String> = serde_json::from_str(&self.capabilities).map_err(|e| {
            StoreError::InvalidData(format!(
                "device {}: invalid capabilities JSON: {e}",
                self.id
            ))
        })?;
        let properties: Map<String, Value> =
            serde_json::from_str(&self.properties).map_err(|e| {
                StoreError::InvalidData(format!("device {}: invalid properties JSON: {e}", self.id))
            })?;
        Ok(Device {
            id: self.id,
            home_id: self.home_id,
            room_id: self.room_id,
            room_name: self.room_name,
            name: self.name,
            device_type,
            subtype: self.subtype,
            eco,
            proto: self.proto,
            model: self.model,
            firmware: self.firmware,
            ip: self.ip,
            gateway_ip: self.gateway_ip,
            online: self.online,
            capabilities,
            properties,
            updated_at: self.updated_at,
        })
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}
