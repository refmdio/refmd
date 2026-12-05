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

#[test]
fn version_six_moves_document_states_and_keeps_search_entries() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("refmd.db");
    let key = DatabaseKey::generate().unwrap();
    {
        // A store of schema version 4 with an indexed document and one whose
        // entry is missing.
        let mut connection = Connection::open(&path).unwrap();
        connection.execute_batch(&key.pragma()).unwrap();
        schema::migrate_to(&mut connection, 4).unwrap();
        for (resource, title, indexed) in [(1u8, "Plan", true), (2, "Notes", false)] {
            connection
                .execute(
                    "INSERT INTO documents (workspace, resource, state, title) VALUES (x'00', ?1, ?2, ?3)",
                    rusqlite::params![vec![resource], vec![resource; 3], title],
                )
                .unwrap();
            if indexed {
                connection
                    .execute(
                        "INSERT INTO search (title, body, tags, workspace, resource) VALUES (?1, 'body', '', x'00', ?2)",
                        rusqlite::params![title, vec![resource]],
                    )
                    .unwrap();
            }
        }
    }
    let store = Store::open(&path, &key).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    let connection = store.connection();
    let state: Vec<u8> = connection
        .query_row(
            "SELECT state FROM document_states WHERE resource = x'01'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(state, vec![1; 3]);
    let (title, rowid): (String, Option<i64>) = connection
        .query_row(
            "SELECT title, search_rowid FROM documents WHERE resource = x'01'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(title, "Plan");
    let indexed: String = connection
        .query_row(
            "SELECT title FROM search WHERE rowid = ?1",
            [rowid.unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(indexed, "Plan");
    // The document without an entry waits to be indexed.
    let pending: Vec<Vec<u8>> = connection
        .prepare("SELECT resource FROM search_pending")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(pending, vec![vec![2]]);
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

#[test]
fn version_seven_keeps_objects_with_their_encoding_last() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("refmd.db");
    let key = DatabaseKey::generate().unwrap();
    {
        let mut connection = Connection::open(&path).unwrap();
        connection.execute_batch(&key.pragma()).unwrap();
        schema::migrate_to(&mut connection, 6).unwrap();
        connection
            .execute(
                "INSERT INTO objects (scope_kind, scope_id, position, object_type, object, stored_at, resource, status, reason, unread)
                 VALUES (1, x'00', 7, 25, x'0102', 5, x'01', 0, 'pending', 1)",
                [],
            )
            .unwrap();
    }
    let store = Store::open(&path, &key).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    let row: (i64, i64, Vec<u8>, i64, Vec<u8>, i64, String, i64) = store
        .connection()
        .query_row(
            "SELECT position, object_type, object, stored_at, resource, status, reason, unread FROM objects",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(
        row,
        (7, 25, vec![1, 2], 5, vec![1], 0, "pending".to_owned(), 1)
    );
    let columns: Vec<String> = store
        .connection()
        .prepare("SELECT name FROM pragma_table_info('objects') ORDER BY cid")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(columns.last().map(String::as_str), Some("object"));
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

/// A new store records its format; a store of another format, or written
/// before formats were recorded, is refused as incompatible rather than
/// read in the wrong encodings.
#[test]
fn a_store_of_another_format_is_incompatible() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("refmd.db");
    let key = DatabaseKey::generate().unwrap();
    drop(Store::open(&path, &key).unwrap());
    assert!(Store::open(&path, &key).is_ok(), "a new store opens again");
    let set = |value: Option<u32>| {
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch(&key.pragma()).unwrap();
        connection
            .execute("DELETE FROM settings WHERE name = 'store.format'", [])
            .unwrap();
        if let Some(value) = value {
            connection
                .execute(
                    "INSERT INTO settings (name, value) VALUES ('store.format', ?1)",
                    [value.to_be_bytes().to_vec()],
                )
                .unwrap();
        }
    };
    for format in [
        None,
        Some(super::FORMAT_VERSION - 1),
        Some(super::FORMAT_VERSION + 1),
    ] {
        set(format);
        assert!(
            matches!(Store::open(&path, &key), Err(StoreError::Incompatible)),
            "{format:?}"
        );
    }
}
