# dwell-store

栖居（Dwell-Hub）Hub 的本地持久化层：SQLite（`rusqlite`，`bundled`，WAL）+ 凭证静态加密（XChaCha20-Poly1305）。

- **设备影子**：`devices` 表保存 `dwell_core::model::Device`，`capabilities` / `properties` 以 JSON 文本存储。
- **凭证**：`secrets` 表只保存 `nonce` 与密文；明文不落盘、不进日志。
- **应用设置**：`settings` 表为简单字符串键值。
- **主密钥**：32 字节，来自环境变量 `DWELL_MASTER_KEY` 或数据目录下的 `master.key`（首次自动生成，`0600`）。

## 表结构（schema v1，`PRAGMA user_version = 1`）

```sql
CREATE TABLE IF NOT EXISTS devices (
    id           TEXT PRIMARY KEY NOT NULL,
    home_id      TEXT NOT NULL DEFAULT '',
    room_id      TEXT,
    name         TEXT NOT NULL,
    "type"       TEXT NOT NULL,          -- DeviceType 的 serde 字符串：light / ac / water_heater / sensor / ...
    subtype      TEXT,
    eco          TEXT NOT NULL,          -- Eco 的 serde 字符串：mijia / midea / gree / tuya / mercury / esp32
    proto        TEXT NOT NULL DEFAULT '',
    model        TEXT,
    firmware     TEXT,
    online       INTEGER NOT NULL DEFAULT 0,
    capabilities TEXT NOT NULL DEFAULT '[]',   -- JSON 数组：["power","brightness",...]
    properties   TEXT NOT NULL DEFAULT '{}',   -- JSON 对象：{"on":true,"bri":78,...}
    updated_at   INTEGER NOT NULL DEFAULT 0    -- Unix 毫秒
);

CREATE TABLE IF NOT EXISTS secrets (
    name       TEXT PRIMARY KEY NOT NULL,  -- 条目名（如 "mijia.token"），参与 AAD
    nonce      BLOB NOT NULL,              -- 24 字节 XChaCha20-Poly1305 nonce，每次写入重新随机
    ciphertext BLOB NOT NULL,              -- 密文 || 16 字节 Poly1305 tag
    updated_at INTEGER NOT NULL            -- 写入时的 Unix 毫秒
);

CREATE TABLE IF NOT EXISTS settings (
    "key" TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);
```

- `type` / `key` 是 SQL 关键字，DDL 与所有 SQL 中都加了双引号。
- 打开文件库时设置 `journal_mode=WAL`、`synchronous=NORMAL`、`foreign_keys=ON`、`busy_timeout=5000ms`。
  内存库（`open_in_memory`）不支持 WAL，SQLite 自动保持 `memory` 模式。
- 迁移：`user_version < 1` 时在单个事务内建表并写回 `user_version = 1`；`user_version` 高于当前支持版本时拒绝打开（`InvalidData`），不会改动数据。
- 打开时的列读取是严格的：库中若存在无法解析的 `type` / `eco` / JSON，`load_devices` 返回 `StoreError::InvalidData`，不静默跳过。

## 主密钥

32 字节（64 位十六进制）。来源优先级：

1. **环境变量 `DWELL_MASTER_KEY`**：64 位十六进制（允许首尾空白）。设置了但格式非法（空串、长度不对、非十六进制、非 UTF-8）→ `StoreError::BadKey`，**不会**回退到文件。
2. **数据目录下的 `master.key`**：数据目录 = 数据库文件的父目录（无父目录时为当前目录）。
   - 存在：读取并解析；格式非法 → `StoreError::BadKey`。
   - 不存在：用 OS 随机源（`getrandom`）生成 32 字节，写成 64 位十六进制 + 换行；数据目录不存在时以 `0700` 递归创建。
   - 文件以 `0600` 创建（`OpenOptionsExt::mode` + 显式 `set_permissions`）；读取到已存在但组/其他用户可读的密钥文件时记一条 `tracing::warn`（不打印内容）。
   - 原子发布：先写同目录临时文件 `.master.key.tmp-<随机>`（`0600` + `fsync`），再 `hard_link` 为 `master.key` 并清理临时文件。并发启动时只有一个进程创建成功，其余回读已有文件；崩溃不会留下半截的 `master.key`。文件系统不支持硬链接时退化为 `create_new` 直接写入。
   - 已存在的 `master.key` 永远不会被改写或删除。

`Store::open_in_memory` 每次调用生成一把随机临时密钥，不读写任何文件。

`MasterKey` 的 `Debug` 输出固定为 `MasterKey([REDACTED])`；`Drop` 时清零密钥内存；`XChaCha20Poly1305` 实例启用 `zeroize` 特性，析构时清零其密钥副本。错误信息只含长度等元数据，不回显密钥内容。

## 凭证加密

- 算法：**XChaCha20-Poly1305**（`chacha20poly1305` 0.11，`zeroize` 特性）。
- nonce：24 字节，每次 `put_secret` 都从 OS 随机源重新取；相同明文重复写入得到不同 nonce 与密文。
- 落盘：`secrets.nonce` + `secrets.ciphertext`（密文后附 16 字节 tag）。
- AAD：`b"dwell-store:secret:v1:" || 条目名(UTF-8)`。把密文从条目 A 搬到条目 B 名下，解密会失败（`StoreError::Crypto`）。
- 解密失败（错误主密钥、密文/nonce 被改动、密文被截断、AAD 不匹配）统一返回 `StoreError::Crypto`；存储的 nonce 长度不是 24 字节返回 `StoreError::InvalidData`。
- **不做密钥轮换**：`put_secret` 覆盖写入只是用当前主密钥重新加密该条目。替换 `master.key` 或更换 `DWELL_MASTER_KEY` 后，旧密文全部无法解密（返回 `Crypto`，不会 panic）；需要轮换时用新密钥对所有条目重新 `put_secret`。设备表与设置表不受主密钥影响。

## 威胁模型

**能防住**

- 数据库文件、WAL 文件或其备份/磁盘镜像单独泄露：攻击者只看到 `devices`、`settings`、凭证条目名与密文，看不到凭证明文（密文与 tag 经 AEAD 认证，无法离线篡改后仍被接受）。
- 密文在条目间调换、局部篡改、截断：AEAD 认证失败并返回 `Crypto`。
- 主密钥文件在磁盘上的其他用户读取：`master.key` 为 `0600`，新建数据目录为 `0700`（受宿主 umask 与文件系统 ACL 约束）。

**不能防住**

- 以 root 运行或能读取 `master.key` / 环境变量 `DWELL_MASTER_KEY` 的本机进程（同用户进程可通过 `/proc/<pid>/environ` 读取环境变量）。
- 内存转储、调试器、`ptrace`、核心转储（明文在加解密期间存在于进程内存；密钥在 `Drop` 时清零但无法保证不留副本，例如被换出的页）。
- 已被入侵的 Hub 进程本身、侧信道、供应链攻击。
- **元数据不加密**：设备信息（名称、房间、属性）和凭证条目名（`secrets.name`）、写入时间是明文存储的；只有凭证的**值**被加密。

**运维提醒**

- **主密钥与数据库分开备份**：`master.key`（或 `DWELL_MASTER_KEY` 的值）与 `dwell.db*` 放在不同位置、不同权限域。只泄露数据库备份不会泄露凭证；只泄露主密钥不会泄露凭证。两者一起泄露等于凭证泄露。
- 丢失 `master.key` 且没有环境变量密钥 = 所有凭证不可恢复（设备与设置仍在）。备份时请同时备份 `master.key`（加密保存）与数据库；恢复时两者必须配套。
- 不要把 `master.key` 提交进版本库；`DWELL_MASTER_KEY` 建议通过容器 secret / systemd `EnvironmentFile`（权限 `0600`）注入，而不是写进命令行参数或日志。
- WAL 模式下数据库由 `dwell.db`、`dwell.db-wal`、`dwell.db-shm` 三个文件组成；热备份请用 SQLite 在线备份或先正常关闭 `Store`。
- 日志：库代码不打印密钥或明文；打开时只有一条 `debug` 日志（数据库路径与 schema 版本），密钥文件权限过宽时有一条 `warn`（路径与权限位）。

## 公开 API 摘要

```rust
pub mod vault;

pub use vault::{MASTER_KEY_ENV, MASTER_KEY_FILE}; // "DWELL_MASTER_KEY" / "master.key"
pub const SCHEMA_VERSION: i64 = 1;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    Io(std::io::Error),        // 文件系统错误
    Sql(rusqlite::Error),      // SQLite 错误
    Crypto(String),            // 密钥不匹配 / 密文被篡改 / 认证失败
    BadKey(String),            // 主密钥格式非法（环境变量或 master.key）
    InvalidData(String),       // 库中数据无法解析、schema 过新、连接锁中毒等
}

pub struct Store { /* Mutex<rusqlite::Connection> + MasterKey */ } // Send + Sync + Debug

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Store, StoreError>;
    pub fn open_in_memory() -> Result<Store, StoreError>;

    pub fn load_devices(&self) -> Result<Vec<Device>, StoreError>;          // 按 id 升序
    pub fn save_device(&self, d: &Device) -> Result<(), StoreError>;        // UPSERT
    pub fn save_devices(&self, devices: &[Device]) -> Result<(), StoreError>; // 单事务批量 UPSERT
    pub fn delete_device(&self, id: &str) -> Result<bool, StoreError>;

    pub fn put_secret(&self, name: &str, plaintext: &[u8]) -> Result<(), StoreError>;
    pub fn get_secret(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError>;
    pub fn delete_secret(&self, name: &str) -> Result<bool, StoreError>;
    pub fn list_secret_names(&self) -> Result<Vec<String>, StoreError>;     // 只返回名字，升序

    pub fn get_setting(&self, key: &str) -> Result<Option<String>, StoreError>;
    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), StoreError>;
    pub fn delete_setting(&self, key: &str) -> Result<bool, StoreError>;
    pub fn list_settings(&self) -> Result<BTreeMap<String, String>, StoreError>;
    pub fn settings(&self) -> AppSettings<'_>;
}

pub struct AppSettings<'a>; // Debug + Clone + Copy
impl AppSettings<'_> {
    pub fn get_setting(&self, key: &str) -> Result<Option<String>, StoreError>;
    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), StoreError>;
    pub fn delete_setting(&self, key: &str) -> Result<bool, StoreError>;
    pub fn all(&self) -> Result<BTreeMap<String, String>, StoreError>;
}

// vault 模块（通常无需直接调用）
pub struct MasterKey; // Debug 脱敏，Drop 清零
impl MasterKey {
    pub fn generate() -> Result<Self, StoreError>;
    pub fn parse_hex(text: &str) -> Result<Self, StoreError>;
    pub fn from_env() -> Result<Option<Self>, StoreError>;
    pub fn load_or_create(data_dir: &Path) -> Result<Self, StoreError>;
    pub fn encrypt(&self, secret_name: &str, plaintext: &[u8])
        -> Result<([u8; 24], Vec<u8>), StoreError>; // (nonce, ciphertext || tag)
    pub fn decrypt(&self, secret_name: &str, nonce: &[u8], ciphertext: &[u8])
        -> Result<Vec<u8>, StoreError>;
}
```

### 使用示例

```rust
use dwell_store::Store;

let store = Store::open("/var/lib/dwell/dwell.db")?; // 自动处理 /var/lib/dwell/master.key
store.save_device(&device)?;
let devices = store.load_devices()?;

store.put_secret("mijia.token", b"opaque-token-bytes")?;
if let Some(token) = store.get_secret("mijia.token")? {
    // 仅在内存中使用明文
}
```

- `Store` 的所有方法是同步阻塞的（内部 `Mutex<Connection>` 串行化）。在 async 运行时（`dwelld`）中建议用 `tokio::task::spawn_blocking` 调用，避免阻塞执行器；单次操作在本地 SQLite 上是微秒到毫秒级。
- 进程内多线程共享一个 `Store` 即可（`Send + Sync`）；跨进程同时写同一数据库由 SQLite WAL + `busy_timeout` 处理。
- `open()` 需要真实文件路径；`:memory:` 与空路径返回 `InvalidData`，内存库请用 `open_in_memory()`。

## 依赖

| crate | 版本 | 说明 |
|---|---|---|
| `rusqlite` | 0.40 | `bundled` 特性：内置 SQLite 源码，由工具链 C 编译器（conda gcc）编译，不依赖系统 libsqlite3 |
| `chacha20poly1305` | 0.11 | XChaCha20-Poly1305 AEAD，启用 `zeroize` 特性 |
| `getrandom` | 0.4 | OS 随机源（主密钥、nonce、临时文件名） |
| `hex` | 0.4 | 主密钥十六进制编解码 |
| `zeroize` | 1.9 | `MasterKey` 析构清零 |
| `thiserror` / `serde` / `serde_json` / `tracing` | workspace | 错误类型、JSON 列、日志 |
| `tempfile`（dev） | 3 | 文件库测试用临时目录 |

未引入依赖系统库（OpenSSL / libsqlite3 等）的 crate。

## 测试

```bash
cd hub && source ./env.sh
cargo test -p dwell-store
cargo clippy -p dwell-store --all-targets -- -D warnings
cargo fmt -p dwell-store -- --check
```

- 单元测试（`src/vault.rs`，5 个）：十六进制解析与错误不回显密钥、`Debug` 脱敏、加解密往返与 AAD/篡改/截断/错密钥检测、nonce 每次不同、随机密钥可重解析。
- 集成测试（`tests/store.rs`，20 个）：设备往返与按 id 排序、全部 `DeviceType`/`Eco` 往返、覆盖保存、删除、文件库重开后数据仍在、WAL 与 `user_version`、损坏行 / 过新 schema 返回 `InvalidData`、内存库隔离、secret 往返/覆盖/列表/删除、覆盖后 nonce 与密文变化、错误主密钥（文件密钥与环境变量密钥两条路径）、篡改密文 / nonce / 截断 / 条目间调换密文、数据库及 WAL/SHM 原始字节中不含明文（随机长明文及其分块检索）、`master.key` 0600 与目录 0700、环境变量优先级与非法值 `BadKey`、损坏的 `master.key` 返回 `BadKey`、不同目录生成不同密钥、设置表、`Send + Sync` 与多线程并发读写。
- 涉及 `DWELL_MASTER_KEY` 的测试与文件库测试通过全局互斥锁串行执行，并在结束时清除环境变量。

## 已知限制 / 未做

- 未实现主密钥轮换 / 重加密工具（替换密钥后旧密文返回 `Crypto`，需重新 `put_secret`）。
- 未实现凭证的版本历史、访问审计或按条目的 TTL。
- 单机 SQLite 文件，不含多副本同步；`settings` 的值仅为字符串，结构化设置由调用方自行序列化。
- 仅支持 schema v1；后续迁移应在 `migrate()` 中按 `user_version` 递增追加。
