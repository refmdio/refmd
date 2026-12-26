//! Tests of the encrypted store.

use super::*;
use crate::keystore::{KeyStorage, MemoryKeyStorage, load_or_create};

#[test]
fn a_database_opens_only_with_its_key_and_keeps_its_data() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("refmd.db");
    let key = DatabaseKey::generate().unwrap();
    {
        let mut store = Store::open(&path, &key).unwrap();
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        store
            .transaction(|transaction| {
                transaction.execute(
                    "INSERT INTO settings (name, value) VALUES ('layout', x'01')",
                    [],
                )
            })
            .unwrap();
    }
    let wrong = DatabaseKey::generate().unwrap();
    assert!(matches!(
        Store::open(&path, &wrong),
        Err(StoreError::WrongKey)
    ));
    let store = Store::open(&path, &key).unwrap();
    let value: Vec<u8> = store
        .connection()
        .query_row(
            "SELECT value FROM settings WHERE name = 'layout'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(value, vec![1]);
    drop(store);

    let bytes = std::fs::read(&path).unwrap();
    assert!(
        !bytes.starts_with(b"SQLite format 3"),
        "the file is encrypted"
    );
}

#[test]
fn search_uses_the_trigram_tokenizer() {
    let store = Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap();
    store
        .connection()
        .execute("INSERT INTO search (title, body, tags, workspace, resource) VALUES ('会議メモ', '暗号化されたワークスペース', '', x'00', x'01')", [])
        .unwrap();
    let hits: i64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM search WHERE search MATCH '\"されたワーク\"'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(hits, 1);
}

/// A store of another version, older or newer, is refused as incompatible
/// rather than read in tables or encodings this client does not know.
#[test]
fn a_store_of_another_version_is_incompatible() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("refmd.db");
    let key = DatabaseKey::generate().unwrap();
    drop(Store::open(&path, &key).unwrap());
    assert!(Store::open(&path, &key).is_ok(), "a new store opens again");
    for version in [SCHEMA_VERSION + 1, SCHEMA_VERSION + 7] {
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch(&key.pragma()).unwrap();
        connection
            .pragma_update(None, "user_version", version)
            .unwrap();
        drop(connection);
        assert!(
            matches!(Store::open(&path, &key), Err(StoreError::Incompatible)),
            "{version}"
        );
    }
}

#[test]
fn migrates_v1_store_to_v2_in_place_and_resets_skipped_cursors() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("v1.db");
    let key = DatabaseKey::generate().unwrap();
    {
        let mut store = Store::open(&path, &key).unwrap();
        store
            .transaction(|tx| {
                tx.execute("DROP TABLE workspace_keys_v2", [])?;
                tx.execute("DROP TABLE resource_keys_v2", [])?;
                tx.execute("DROP TABLE federation_warnings", [])?;
                tx.execute(
                    "INSERT INTO cursors (scope_kind, scope_id, position) VALUES (1, x'0102030405060708090a0b0c0d0e0f10', 42)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO settings (name, value) VALUES ('skipped-objects', x'01')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO settings (name, value) VALUES ('user-pref', x'ab')",
                    [],
                )?;
                tx.pragma_update(None, "user_version", 1u32)?;
                Ok::<(), rusqlite::Error>(())
            })
            .unwrap();
    }

    let migrated = Store::open(&path, &key).unwrap();
    assert_eq!(migrated.schema_version().unwrap(), SCHEMA_VERSION);

    // Existing user data is preserved.
    let pref: Vec<u8> = migrated
        .connection()
        .query_row(
            "SELECT value FROM settings WHERE name = 'user-pref'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(pref, vec![0xab]);

    // Cursor was reset to 0 because skipped-objects was present.
    let cursor: i64 = migrated
        .connection()
        .query_row(
            "SELECT position FROM cursors WHERE scope_kind = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cursor, 0);

    // V2 tables exist and accept writes.
    migrated
        .connection()
        .execute(
            "INSERT INTO workspace_keys_v2 (workspace, key_id, key, poisoned) VALUES (x'01', x'02', x'03', 0)",
            [],
        )
        .unwrap();
}

#[test]
fn keys_are_created_once_and_reloaded() {
    let storage = MemoryKeyStorage::default();
    let first = load_or_create(&storage, "server-account").unwrap();
    let again = load_or_create(&storage, "server-account").unwrap();
    assert_eq!(first.as_bytes(), again.as_bytes());
    storage.delete("server-account").unwrap();
    assert!(storage.load("server-account").unwrap().is_none());
}

#[cfg(unix)]
#[test]
fn file_keys_are_private_to_the_user() {
    use std::os::unix::fs::PermissionsExt;

    use crate::keystore::FileKeyStorage;

    let directory = tempfile::tempdir().unwrap();
    let storage = FileKeyStorage::new(directory.path().join("keys")).unwrap();
    let key = load_or_create(&storage, "server-account").unwrap();
    let path = directory.path().join("keys/server-account.key");
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        storage.load("server-account").unwrap().unwrap().as_bytes(),
        key.as_bytes()
    );
    assert!(storage.load("../escape").is_err());
}

#[test]
fn exports_to_a_new_encrypted_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("exported.db");
    let memory = Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap();
    memory
        .connection()
        .execute("INSERT INTO settings (name, value) VALUES ('a', x'01')", [])
        .unwrap();
    memory
        .connection()
        .execute(
            "INSERT INTO search (title, body, tags, workspace, resource) VALUES ('Plan', 'hello world', '', x'00', x'00')",
            [],
        )
        .unwrap();
    let key = DatabaseKey::generate().unwrap();
    memory.export(&path, &key).unwrap();
    assert!(
        memory.export(&path, &key).is_err(),
        "an existing file is kept"
    );

    let reopened = Store::open(&path, &key).unwrap();
    assert_eq!(reopened.schema_version().unwrap(), SCHEMA_VERSION);
    let value: Vec<u8> = reopened
        .connection()
        .query_row("SELECT value FROM settings WHERE name = 'a'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(value, vec![1]);
    let hits: i64 = reopened
        .connection()
        .query_row(
            "SELECT count(*) FROM search WHERE search MATCH '\"lo wo\"'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(hits, 1);
    assert!(matches!(
        Store::open(&path, &DatabaseKey::generate().unwrap()),
        Err(StoreError::WrongKey)
    ));
}

/// Stores open on many threads at once, as tests and workers do; each keys
/// its own database without changing SQLCipher's settings for the others.
#[test]
fn stores_open_on_many_threads_at_once() {
    let threads: Vec<_> = (0..8)
        .map(|_| {
            std::thread::spawn(|| {
                (0..25)
                    .map(|_| Store::open_in_memory(&DatabaseKey::generate().unwrap()))
                    .collect::<Result<Vec<_>, _>>()
                    .map(|stores| stores.len())
            })
        })
        .collect();
    for thread in threads {
        assert_eq!(thread.join().unwrap().unwrap(), 25);
    }
}

/// Stores opened on many threads at once as the first use of SQLite in a
/// process key their databases only after SQLCipher has initialized. Each
/// round runs in a new process of this test binary, since initialization
/// happens once per process.
#[test]
fn stores_open_at_once_as_the_first_in_a_process() {
    const CHILD: &str = "REFMD_STORE_FIRST_OPEN";
    if std::env::var_os(CHILD).is_some() {
        let threads: Vec<_> = (0..16)
            .map(|_| {
                std::thread::spawn(|| Store::open_in_memory(&DatabaseKey::generate().unwrap()))
            })
            .collect();
        for thread in threads {
            if let Err(error) = thread.join().unwrap() {
                panic!("a store did not open: {error}");
            }
        }
        return;
    }
    let name = "store::tests::stores_open_at_once_as_the_first_in_a_process";
    for round in 0..20 {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--test-threads", "1", "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "round {round}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}
