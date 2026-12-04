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

#[test]
fn a_newer_schema_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("refmd.db");
    let key = DatabaseKey::generate().unwrap();
    Store::open(&path, &key)
        .unwrap()
        .connection()
        .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();
    assert!(matches!(
        Store::open(&path, &key),
        Err(StoreError::NewerSchema(_))
    ));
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
