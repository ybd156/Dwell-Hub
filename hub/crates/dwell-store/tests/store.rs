//! dwell-store 集成测试：设备 / 凭证 / 设置持久化、主密钥来源、篡改检测与落盘字节检查。
//!
//! 说明：涉及 `DWELL_MASTER_KEY` 环境变量的测试与所有文件库测试共用一把全局锁
//! （[`EnvGuard`]），避免并行测试互相干扰。内存库不读环境变量，可并行运行。
//! 文中的固定密钥仅为测试向量，不是真实凭据。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

use dwell_core::model::{cap, prop, Device, DeviceType, Eco};
use dwell_store::{Store, StoreError, MASTER_KEY_ENV, MASTER_KEY_FILE};
use rusqlite::Connection;
use serde_json::json;
use tempfile::TempDir;

const KEY_A: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
const KEY_B: &str = "ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100";

static ENV_LOCK: Mutex<()> = Mutex::new(());

/// 持有环境变量锁，并在创建 / 销毁时清除 `DWELL_MASTER_KEY`，保证测试结束后环境干净。
struct EnvGuard {
    _lock: MutexGuard<'static, ()>,
}

impl EnvGuard {
    fn clean() -> Self {
        let lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::env::remove_var(MASTER_KEY_ENV);
        Self { _lock: lock }
    }

    fn set(key: &str) -> Self {
        let guard = Self::clean();
        std::env::set_var(MASTER_KEY_ENV, key);
        guard
    }

    fn set_key(&self, key: &str) {
        std::env::set_var(MASTER_KEY_ENV, key);
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        std::env::remove_var(MASTER_KEY_ENV);
    }
}

fn temp_db() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = dir.path().join("dwell.db");
    (dir, db)
}

fn sample_light() -> Device {
    let mut d = Device::new(
        "mijia:lamp-1",
        "客厅灯带",
        DeviceType::Light,
        Eco::Mijia,
        "mips",
    )
    .with_capabilities([cap::POWER, cap::BRIGHTNESS, cap::COLOR_TEMP])
    .with_properties([
        (prop::ON, json!(true)),
        (prop::BRI, json!(78)),
        (prop::CT, json!(3800)),
    ]);
    d.home_id = "home-1".into();
    d.room_id = Some("living".into());
    d.model = Some("MJYD02YL".into());
    d.firmware = Some("1.2.3".into());
    d.online = true;
    d.updated_at = 1_798_685_474_000;
    d
}

fn sample_ac() -> Device {
    let mut d = Device::new(
        "midea:ac-01",
        "主卧空调",
        DeviceType::Ac,
        Eco::Midea,
        "m-smart",
    )
    .with_capabilities([
        cap::POWER,
        cap::TARGET_TEMP,
        cap::MODE,
        cap::FAN_SPEED,
        cap::SWING,
    ])
    .with_properties([
        (prop::ON, json!(true)),
        (prop::TARGET, json!(24)),
        (prop::MODE, json!("heat")),
        (prop::INDOOR, json!(24.5)),
    ]);
    d.home_id = "home-1".into();
    d.online = false;
    d.updated_at = 42;
    d
}

fn sample_sensor() -> Device {
    let mut d = Device::new(
        "mijia:door-9",
        "入户门磁",
        DeviceType::Sensor,
        Eco::Mijia,
        "mips",
    )
    .with_properties([(prop::OPEN, json!(false)), (prop::BATTERY, json!(87))]);
    d.home_id = "home-1".into();
    d.subtype = Some("door".into());
    d
}

fn raw_secret(db: &Path, name: &str) -> (Vec<u8>, Vec<u8>) {
    let conn = Connection::open(db).expect("open raw db");
    conn.query_row(
        "SELECT nonce, ciphertext FROM secrets WHERE name = ?1",
        rusqlite::params![name],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .expect("secret row")
}

fn write_raw_secret(db: &Path, name: &str, nonce: &[u8], ciphertext: &[u8]) {
    let conn = Connection::open(db).expect("open raw db");
    conn.execute(
        "INSERT INTO secrets (name, nonce, ciphertext, updated_at) VALUES (?3, ?1, ?2, 0) \
         ON CONFLICT(name) DO UPDATE SET nonce = excluded.nonce, ciphertext = excluded.ciphertext",
        rusqlite::params![nonce, ciphertext, name],
    )
    .expect("write secret row");
}

fn read_db_artifacts(db: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut os = db.as_os_str().to_os_string();
        os.push(suffix);
        let path = PathBuf::from(os);
        if let Ok(bytes) = fs::read(&path) {
            out.push((path, bytes));
        }
    }
    out
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

// ---------------------------------------------------------------------- devices

#[test]
fn device_roundtrip_sorted_by_id_in_memory() {
    let store = Store::open_in_memory().expect("open");
    assert!(store.load_devices().expect("load").is_empty());

    // 乱序写入
    store.save_device(&sample_light()).expect("save light");
    store.save_device(&sample_ac()).expect("save ac");
    store.save_device(&sample_sensor()).expect("save sensor");

    let loaded = store.load_devices().expect("load");
    assert_eq!(loaded, vec![sample_ac(), sample_sensor(), sample_light()]);
    assert_eq!(loaded[2], sample_light());
}

#[test]
fn all_device_types_and_ecos_roundtrip() {
    let store = Store::open_in_memory().expect("open");
    let types = [
        DeviceType::Light,
        DeviceType::Ac,
        DeviceType::WaterHeater,
        DeviceType::Sensor,
        DeviceType::Switch,
        DeviceType::Plug,
        DeviceType::Curtain,
        DeviceType::Camera,
        DeviceType::Nvr,
    ];
    let ecos = [
        Eco::Mijia,
        Eco::Midea,
        Eco::Gree,
        Eco::Tuya,
        Eco::Mercury,
        Eco::Esp32,
    ];

    let mut expected = Vec::new();
    for (i, device_type) in types.iter().enumerate() {
        let mut d = Device::new(
            format!("dev:{i:02}"),
            format!("设备 {i}"),
            *device_type,
            ecos[i % ecos.len()],
            "test",
        );
        d.home_id = "home-1".into();
        d.room_id = Some("room-1".into());
        d.subtype = Some("th".into());
        d.model = Some("M1".into());
        d.firmware = Some("0.1".into());
        d.online = i % 2 == 0;
        d.capabilities = vec![cap::POWER.into(), format!("cap-{i}")];
        d.properties.insert(
            "nested".into(),
            json!({"a": [1, 2.5, null, "x"], "b": true, "c": {"d": -7}}),
        );
        d.updated_at = i as i64;
        expected.push(d);
    }

    // 逆序批量写入，load 仍按 id 升序
    let reversed: Vec<Device> = expected.iter().rev().cloned().collect();
    store.save_devices(&reversed).expect("bulk save");
    assert_eq!(store.load_devices().expect("load"), expected);
}

#[test]
fn device_overwrite_and_delete() {
    let store = Store::open_in_memory().expect("open");
    let mut d = sample_light();
    store.save_device(&d).expect("save");

    d.name = "餐厅灯带".into();
    d.online = false;
    d.room_id = None;
    d.subtype = Some("strip".into());
    d.capabilities.push("color".into());
    d.properties.insert(prop::ON.into(), json!(false));
    d.properties.remove(prop::CT);
    d.updated_at = 1_798_685_500_000;
    store.save_device(&d).expect("overwrite");

    let loaded = store.load_devices().expect("load");
    assert_eq!(loaded.len(), 1, "UPSERT must not create a duplicate row");
    assert_eq!(loaded, vec![d.clone()]);

    assert!(store.delete_device(&d.id).expect("delete"));
    assert!(!store.delete_device(&d.id).expect("delete again"));
    assert!(!store
        .delete_device("no:such-device")
        .expect("delete missing"));
    assert!(store.load_devices().expect("load").is_empty());
}

#[test]
fn data_survives_reopen_from_file() {
    let _env = EnvGuard::clean();
    let (_dir, db) = temp_db();
    // 预先存在的空文件也应能初始化
    fs::write(&db, b"").expect("create empty file");

    {
        let store = Store::open(&db).expect("open");
        assert!(store.load_devices().expect("load").is_empty());
        assert!(store.list_secret_names().expect("names").is_empty());
        store
            .save_devices(&[sample_light(), sample_ac(), sample_sensor()])
            .expect("save devices");
        store
            .put_secret("mijia.token", b"opaque-token-1")
            .expect("put secret");
        store
            .put_secret("gree.token", b"opaque-token-2")
            .expect("put secret");
        store.set_setting("home.id", "home-1").expect("set setting");
    }
    assert!(db.is_file());

    let store = Store::open(&db).expect("reopen");
    assert_eq!(
        store.load_devices().expect("load"),
        vec![sample_ac(), sample_sensor(), sample_light()]
    );
    assert_eq!(
        store.get_secret("mijia.token").expect("get").as_deref(),
        Some(&b"opaque-token-1"[..])
    );
    assert_eq!(
        store.get_secret("gree.token").expect("get").as_deref(),
        Some(&b"opaque-token-2"[..])
    );
    assert_eq!(
        store.list_secret_names().expect("names"),
        vec!["gree.token".to_string(), "mijia.token".to_string()]
    );
    assert_eq!(
        store
            .get_setting("home.id")
            .expect("get setting")
            .as_deref(),
        Some("home-1")
    );
}

#[test]
fn file_store_uses_wal_and_sets_schema_version() {
    let _env = EnvGuard::clean();
    let (_dir, db) = temp_db();
    {
        let store = Store::open(&db).expect("open");
        store.save_device(&sample_light()).expect("save");
    }
    let conn = Connection::open(&db).expect("raw open");
    let mode: String = conn
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .expect("journal_mode");
    assert_eq!(mode.to_ascii_lowercase(), "wal");
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("user_version");
    assert_eq!(version, dwell_store::SCHEMA_VERSION);
}

#[test]
fn invalid_rows_and_newer_schema_are_invalid_data() {
    let _env = EnvGuard::clean();
    let (_dir, db) = temp_db();
    {
        let store = Store::open(&db).expect("open");
        store.save_device(&sample_light()).expect("save light");
        store.save_device(&sample_ac()).expect("save ac");
    }

    let corrupt = |sql: &str| {
        let conn = Connection::open(&db).expect("raw open");
        conn.execute(sql, []).expect("corrupt row");
    };
    let expect_invalid = || {
        let store = Store::open(&db).expect("reopen");
        assert!(matches!(
            store.load_devices(),
            Err(StoreError::InvalidData(_))
        ));
    };

    corrupt("UPDATE devices SET capabilities = 'not json' WHERE id = 'mijia:lamp-1'");
    expect_invalid();

    corrupt(
        "UPDATE devices SET capabilities = '[]', properties = '{\"on\":' WHERE id = 'mijia:lamp-1'",
    );
    expect_invalid();

    corrupt("UPDATE devices SET properties = '{}', eco = 'unknown-eco' WHERE id = 'mijia:lamp-1'");
    expect_invalid();

    corrupt("UPDATE devices SET eco = 'mijia', \"type\" = 'toaster' WHERE id = 'mijia:lamp-1'");
    expect_invalid();

    // 修复后可以正常读取
    corrupt("UPDATE devices SET \"type\" = 'light' WHERE id = 'mijia:lamp-1'");
    {
        let store = Store::open(&db).expect("reopen");
        assert_eq!(store.load_devices().expect("load").len(), 2);
    }

    // schema 版本比当前支持的更新：拒绝打开
    corrupt("PRAGMA user_version = 99");
    assert!(matches!(Store::open(&db), Err(StoreError::InvalidData(_))));
}

#[test]
fn open_rejects_memory_path_and_open_in_memory_is_isolated() {
    let _env = EnvGuard::clean();
    assert!(matches!(
        Store::open(":memory:"),
        Err(StoreError::InvalidData(_))
    ));
    assert!(matches!(Store::open(""), Err(StoreError::InvalidData(_))));

    let a = Store::open_in_memory().expect("open a");
    let b = Store::open_in_memory().expect("open b");
    a.put_secret("token", b"in-memory").expect("put");
    a.save_device(&sample_light()).expect("save");
    assert_eq!(
        a.get_secret("token").expect("get").as_deref(),
        Some(&b"in-memory"[..])
    );
    assert_eq!(b.get_secret("token").expect("get"), None);
    assert!(b.load_devices().expect("load").is_empty());
}

// ---------------------------------------------------------------------- secrets

#[test]
fn secret_roundtrip_overwrite_listing_and_delete() {
    let store = Store::open_in_memory().expect("open");
    assert_eq!(store.get_secret("missing").expect("get missing"), None);
    assert!(store.list_secret_names().expect("names").is_empty());

    let binary: Vec<u8> = (0..=255u8).collect();
    store.put_secret("mijia.token", b"token-1").expect("put");
    store.put_secret("midea.token", b"token-2").expect("put");
    store.put_secret("gree.binary", &binary).expect("put");
    store.put_secret("esp32.empty", b"").expect("put");

    assert_eq!(
        store.get_secret("mijia.token").expect("get").as_deref(),
        Some(&b"token-1"[..])
    );
    assert_eq!(
        store.get_secret("midea.token").expect("get").as_deref(),
        Some(&b"token-2"[..])
    );
    assert_eq!(
        store.get_secret("gree.binary").expect("get").as_deref(),
        Some(&binary[..])
    );
    assert_eq!(
        store.get_secret("esp32.empty").expect("get").as_deref(),
        Some(&b""[..])
    );
    assert_eq!(
        store.list_secret_names().expect("names"),
        vec!["esp32.empty", "gree.binary", "midea.token", "mijia.token"]
    );

    // 覆盖旧值
    store
        .put_secret("mijia.token", b"token-1-rotated")
        .expect("overwrite");
    assert_eq!(
        store.get_secret("mijia.token").expect("get").as_deref(),
        Some(&b"token-1-rotated"[..])
    );
    assert_eq!(store.list_secret_names().expect("names").len(), 4);

    // 删除
    assert!(store.delete_secret("midea.token").expect("delete"));
    assert!(!store.delete_secret("midea.token").expect("delete again"));
    assert_eq!(store.get_secret("midea.token").expect("get deleted"), None);
    assert_eq!(
        store.list_secret_names().expect("names"),
        vec!["esp32.empty", "gree.binary", "mijia.token"]
    );
}

#[test]
fn secret_overwrite_uses_fresh_nonce_and_changes_ciphertext() {
    let _env = EnvGuard::clean();
    let (_dir, db) = temp_db();
    let plaintext = b"refresh-token-same-value";

    {
        let store = Store::open(&db).expect("open");
        store.put_secret("mijia.token", plaintext).expect("put");
    }
    let (n1, c1) = raw_secret(&db, "mijia.token");
    assert_eq!(n1.len(), 24);
    assert_eq!(c1.len(), plaintext.len() + 16);
    assert!(!contains_subslice(&c1, plaintext));

    {
        let store = Store::open(&db).expect("reopen");
        store
            .put_secret("mijia.token", plaintext)
            .expect("overwrite same plaintext");
        assert_eq!(
            store.get_secret("mijia.token").expect("get").as_deref(),
            Some(&plaintext[..])
        );
    }
    let (n2, c2) = raw_secret(&db, "mijia.token");
    assert_ne!(n1, n2, "nonce must be fresh for every write");
    assert_ne!(c1, c2, "ciphertext must change when the nonce changes");

    // 相同明文写在不同条目下也使用不同 nonce
    let store = Store::open(&db).expect("reopen");
    store
        .put_secret("midea.token", plaintext)
        .expect("put other name");
    drop(store);
    let (n3, c3) = raw_secret(&db, "midea.token");
    assert_ne!(n2, n3);
    assert_ne!(c2, c3);
}

#[test]
fn tampered_ciphertext_or_nonce_is_rejected() {
    let _env = EnvGuard::clean();
    let (_dir, db) = temp_db();
    {
        let store = Store::open(&db).expect("open");
        store
            .put_secret("mijia.token", b"secret-material")
            .expect("put");
    }
    let (nonce, ct) = raw_secret(&db, "mijia.token");

    // 翻转密文首字节
    let mut bad_ct = ct.clone();
    bad_ct[0] ^= 0x01;
    write_raw_secret(&db, "mijia.token", &nonce, &bad_ct);
    {
        let store = Store::open(&db).expect("reopen");
        assert!(matches!(
            store.get_secret("mijia.token"),
            Err(StoreError::Crypto(_))
        ));
    }

    // 截断密文（去掉 tag 最后一个字节）
    write_raw_secret(&db, "mijia.token", &nonce, &ct[..ct.len() - 1]);
    {
        let store = Store::open(&db).expect("reopen");
        assert!(matches!(
            store.get_secret("mijia.token"),
            Err(StoreError::Crypto(_))
        ));
    }

    // 篡改 nonce
    let mut bad_nonce = nonce.clone();
    bad_nonce[0] ^= 0x80;
    write_raw_secret(&db, "mijia.token", &bad_nonce, &ct);
    {
        let store = Store::open(&db).expect("reopen");
        assert!(matches!(
            store.get_secret("mijia.token"),
            Err(StoreError::Crypto(_))
        ));
    }

    // nonce 长度损坏
    write_raw_secret(&db, "mijia.token", &nonce[..10], &ct);
    {
        let store = Store::open(&db).expect("reopen");
        assert!(matches!(
            store.get_secret("mijia.token"),
            Err(StoreError::InvalidData(_))
        ));
    }

    // 还原后仍可解密，证明上面的失败不是密钥 / 环境问题
    write_raw_secret(&db, "mijia.token", &nonce, &ct);
    let store = Store::open(&db).expect("reopen");
    assert_eq!(
        store.get_secret("mijia.token").expect("get").as_deref(),
        Some(&b"secret-material"[..])
    );
}

#[test]
fn ciphertext_cannot_be_moved_between_secret_names() {
    let _env = EnvGuard::clean();
    let (_dir, db) = temp_db();
    {
        let store = Store::open(&db).expect("open");
        store
            .put_secret("mijia.token", b"mijia-secret")
            .expect("put");
        store
            .put_secret("midea.token", b"midea-secret")
            .expect("put");
    }
    // 把 mijia.token 的 nonce + 密文原样搬到 midea.token 名下
    let (n_a, c_a) = raw_secret(&db, "mijia.token");
    write_raw_secret(&db, "midea.token", &n_a, &c_a);

    let store = Store::open(&db).expect("reopen");
    assert_eq!(
        store.get_secret("mijia.token").expect("get").as_deref(),
        Some(&b"mijia-secret"[..])
    );
    assert!(
        matches!(store.get_secret("midea.token"), Err(StoreError::Crypto(_))),
        "AAD binds ciphertext to the entry name"
    );
    assert_eq!(store.get_secret("gree.token").expect("get missing"), None);
}

#[test]
fn db_bytes_never_contain_plaintext_secret() {
    let _env = EnvGuard::clean();
    let (_dir, db) = temp_db();

    let mut raw = [0u8; 96];
    getrandom::fill(&mut raw).expect("os rng");
    let plaintext = format!("Dwell-Hub-REFRESH-TOKEN-{}", hex::encode(raw));
    let pt = plaintext.as_bytes();
    assert!(pt.len() > 200);

    {
        let store = Store::open(&db).expect("open");
        store.put_secret("mijia.token", pt).expect("put");
    }

    let artifacts = read_db_artifacts(&db);
    assert!(
        artifacts.iter().any(|(p, _)| p == &db),
        "db file must exist"
    );
    for (path, bytes) in &artifacts {
        assert!(
            !contains_subslice(bytes, pt),
            "full plaintext leaked into {}",
            path.display()
        );
        assert!(
            !contains_subslice(bytes, &pt[..64]),
            "plaintext prefix leaked into {}",
            path.display()
        );
        for chunk in pt.chunks(16) {
            assert!(
                !contains_subslice(bytes, chunk),
                "plaintext chunk leaked into {}",
                path.display()
            );
        }
    }

    // 重开后仍能解密
    let store = Store::open(&db).expect("reopen");
    assert_eq!(
        store.get_secret("mijia.token").expect("get").as_deref(),
        Some(pt)
    );
}

#[test]
fn file_key_replacement_makes_old_secrets_undecryptable() {
    let _env = EnvGuard::clean();
    let (dir, db) = temp_db();
    let key_path = dir.path().join(MASTER_KEY_FILE);
    {
        let store = Store::open(&db).expect("open");
        store.put_secret("mijia.token", b"old-secret").expect("put");
        store.save_device(&sample_light()).expect("save");
    }

    // 模拟主密钥被替换 / 丢失后重新生成
    fs::write(&key_path, format!("{KEY_B}\n")).expect("replace key");

    let store = Store::open(&db).expect("reopen with other key");
    assert!(matches!(
        store.get_secret("mijia.token"),
        Err(StoreError::Crypto(_))
    ));
    // 设备表不依赖主密钥
    assert_eq!(store.load_devices().expect("load"), vec![sample_light()]);
    // 用新密钥覆盖写入后可正常读取
    store
        .put_secret("mijia.token", b"new-secret")
        .expect("overwrite");
    assert_eq!(
        store.get_secret("mijia.token").expect("get").as_deref(),
        Some(&b"new-secret"[..])
    );
    // 删除不受影响
    assert!(store.delete_secret("mijia.token").expect("delete"));
    assert_eq!(store.get_secret("mijia.token").expect("get"), None);
}

// ---------------------------------------------------------------------- master key

#[test]
fn file_master_key_generated_with_0600_and_reused() {
    let _env = EnvGuard::clean();
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().join("var").join("lib").join("dwell");
    let db = data_dir.join("dwell.db");

    {
        let store = Store::open(&db).expect("open");
        store.save_device(&sample_light()).expect("save");
        store
            .put_secret("gree.token", b"file-key-secret")
            .expect("put");
    }

    let key_path = data_dir.join(MASTER_KEY_FILE);
    assert!(
        key_path.is_file(),
        "master.key must be created next to the db"
    );
    let text = fs::read_to_string(&key_path).expect("read key file");
    let trimmed = text.trim();
    assert_eq!(trimmed.len(), 64);
    assert_eq!(hex::decode(trimmed).expect("hex").len(), 32);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&key_path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "master.key must be 0600");
        let dir_mode = fs::metadata(&data_dir).expect("meta").permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "newly created data dir should be 0700");
    }

    // 不遗留临时文件
    let leftovers: Vec<String> = fs::read_dir(&data_dir)
        .expect("read dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".tmp-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp files left behind: {leftovers:?}"
    );

    // 重开：沿用同一 master.key，数据仍可读，密钥文件不被改写
    let store = Store::open(&db).expect("reopen");
    assert_eq!(store.load_devices().expect("load"), vec![sample_light()]);
    assert_eq!(
        store.get_secret("gree.token").expect("get").as_deref(),
        Some(&b"file-key-secret"[..])
    );
    drop(store);
    assert_eq!(
        fs::read_to_string(&key_path).expect("read key file"),
        text,
        "existing master.key must not be rewritten"
    );
}

#[test]
fn env_master_key_takes_priority_and_is_validated() {
    let env = EnvGuard::set(KEY_A);
    let (dir, db) = temp_db();

    let store = Store::open(&db).expect("open with env key");
    store.put_secret("midea.token", b"token-a").expect("put");
    drop(store);
    assert!(
        !dir.path().join(MASTER_KEY_FILE).exists(),
        "env key path must not create master.key"
    );

    // 同一环境变量重开：可解密
    let store = Store::open(&db).expect("reopen with env key");
    assert_eq!(
        store.get_secret("midea.token").expect("get").as_deref(),
        Some(&b"token-a"[..])
    );
    drop(store);

    // 换一把环境变量密钥：旧条目解密失败（Crypto），新写入可读；仍不创建 master.key
    env.set_key(KEY_B);
    let store = Store::open(&db).expect("reopen with other env key");
    assert!(matches!(
        store.get_secret("midea.token"),
        Err(StoreError::Crypto(_))
    ));
    store.put_secret("midea.token", b"token-b").expect("put");
    assert_eq!(
        store.get_secret("midea.token").expect("get").as_deref(),
        Some(&b"token-b"[..])
    );
    drop(store);
    assert!(!dir.path().join(MASTER_KEY_FILE).exists());

    // 非法环境变量：BadKey（空串 / 过短 / 过长 / 非十六进制）
    let bad_hex = format!("zz{}", &KEY_A[2..]);
    let too_long = format!("{KEY_A}0");
    for bad in [
        "",
        "1234",
        &KEY_A[..63],
        too_long.as_str(),
        bad_hex.as_str(),
    ] {
        env.set_key(bad);
        match Store::open(&db) {
            Err(StoreError::BadKey(msg)) => assert!(!msg.contains("zzzz")),
            other => panic!("expected BadKey for {bad:?}, got {other:?}"),
        }
    }

    // 非 UTF-8 的环境变量值
    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        std::env::set_var(MASTER_KEY_ENV, OsString::from_vec(vec![0xff, 0xfe]));
        assert!(matches!(Store::open(&db), Err(StoreError::BadKey(_))));
    }
}

#[test]
fn corrupt_master_key_file_is_reported_as_bad_key() {
    let _env = EnvGuard::clean();
    let (dir, db) = temp_db();
    let key_path = dir.path().join(MASTER_KEY_FILE);

    let bad_hex = format!("zz{}", &KEY_A[2..]);
    let too_long = format!("{KEY_A}0");
    for bad in [
        "",
        "not-a-key",
        &KEY_A[..63],
        too_long.as_str(),
        bad_hex.as_str(),
    ] {
        fs::write(&key_path, bad).expect("write key");
        match Store::open(&db) {
            Err(StoreError::BadKey(msg)) => assert!(!msg.contains("zzzz")),
            other => panic!("expected BadKey for {bad:?}, got {other:?}"),
        }
    }

    // 非 UTF-8 内容
    fs::write(&key_path, [0xff, 0xfe, 0x00, 0x01]).expect("write key");
    assert!(matches!(Store::open(&db), Err(StoreError::BadKey(_))));

    // 数据库文件不应在密钥校验失败时被创建
    assert!(!db.exists());
}

#[test]
fn generated_master_key_is_stable_across_reopens_and_unique_per_dir() {
    let _env = EnvGuard::clean();
    let dir = tempfile::tempdir().expect("tempdir");
    let db1 = dir.path().join("a").join("dwell.db");
    let db2 = dir.path().join("b").join("dwell.db");

    let s1 = Store::open(&db1).expect("open a");
    let s2 = Store::open(&db2).expect("open b");
    // 各自生成不同主密钥：a 的密文在 b 下不可解（跨库搬移也失败）
    s1.put_secret("shared.name", b"value-from-a").expect("put");
    let (n, c) = raw_secret(&db1, "shared.name");
    write_raw_secret(&db2, "shared.name", &n, &c);
    assert!(matches!(
        s2.get_secret("shared.name"),
        Err(StoreError::Crypto(_))
    ));
    drop(s1);
    drop(s2);

    let key_a = fs::read_to_string(dir.path().join("a").join(MASTER_KEY_FILE)).expect("key a");
    let key_b = fs::read_to_string(dir.path().join("b").join(MASTER_KEY_FILE)).expect("key b");
    assert_ne!(key_a, key_b);
}

// ---------------------------------------------------------------------- settings

#[test]
fn settings_roundtrip_upsert_and_delete() {
    let store = Store::open_in_memory().expect("open");
    assert_eq!(store.get_setting("home.name").expect("get"), None);

    store.set_setting("home.name", "我的家").expect("set");
    store.set_setting("notify.dnd", "true").expect("set");
    store.set_setting("home.name", "新家").expect("overwrite");
    assert_eq!(
        store.get_setting("home.name").expect("get").as_deref(),
        Some("新家")
    );

    let all = store.list_settings().expect("list");
    assert_eq!(all.len(), 2);
    assert_eq!(all.get("notify.dnd").map(String::as_str), Some("true"));

    let view = store.settings();
    assert_eq!(
        view.get_setting("notify.dnd").expect("get").as_deref(),
        Some("true")
    );
    view.set_setting("tz", "Asia/Shanghai").expect("set");
    assert_eq!(view.all().expect("all").len(), 3);
    assert!(view.delete_setting("notify.dnd").expect("delete"));
    assert!(!view.delete_setting("notify.dnd").expect("delete again"));
    assert!(store.delete_setting("home.name").expect("delete"));
    assert!(!store.delete_setting("home.name").expect("delete again"));
    assert_eq!(store.list_settings().expect("list").len(), 1);
}

// ---------------------------------------------------------------------- misc

#[test]
fn store_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Store>();
}

#[test]
fn shared_store_handles_concurrent_secret_writes() {
    let _env = EnvGuard::clean();
    let (_dir, db) = temp_db();
    let store = Arc::new(Store::open(&db).expect("open"));

    let mut handles = Vec::new();
    for i in 0..8u8 {
        let store = Arc::clone(&store);
        handles.push(thread::spawn(move || {
            let name = format!("eco-{i}.token");
            let plaintext = vec![i; 32 + usize::from(i)];
            for _ in 0..20 {
                store.put_secret(&name, &plaintext).expect("put");
                assert_eq!(
                    store.get_secret(&name).expect("get"),
                    Some(plaintext.clone())
                );
            }
            let device = Device::new(
                format!("esp32:dev-{i}"),
                format!("设备 {i}"),
                DeviceType::Switch,
                Eco::Esp32,
                "mqtt",
            );
            store.save_device(&device).expect("save");
        }));
    }
    for handle in handles {
        handle.join().expect("thread panicked");
    }

    assert_eq!(store.list_secret_names().expect("names").len(), 8);
    assert_eq!(store.load_devices().expect("load").len(), 8);
    for i in 0..8u8 {
        let name = format!("eco-{i}.token");
        assert_eq!(
            store.get_secret(&name).expect("get"),
            Some(vec![i; 32 + usize::from(i)])
        );
    }
}
