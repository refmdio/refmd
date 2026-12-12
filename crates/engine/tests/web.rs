//! Tests of the web client's engine in a dedicated worker of a browser:
//!
//! ```text
//! CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER=wasm-bindgen-test-runner \
//!   cargo test -p refmd-engine --target wasm32-unknown-unknown --test web
//! ```
#![cfg(target_arch = "wasm32")]

use std::path::PathBuf;

use refmd_engine::store::{DatabaseKey, Store, StoreError};
use refmd_engine::web::messages::{WorkerMessage, decode_id, encode_id};
use refmd_engine::web::{keys, opfs};
use refmd_engine::{Engine, Id};
use wasm_bindgen_test::*;

wasm_bindgen_test_configure!(run_in_dedicated_worker);

fn random_name(prefix: &str) -> String {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).unwrap();
    format!(
        "{prefix}-{}",
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    )
}

#[wasm_bindgen_test]
async fn the_store_persists_in_the_origin_private_file_system() {
    opfs::install().await.unwrap();
    opfs::reserve(2).await.unwrap();
    let path = format!("/{}.db", random_name("store"));
    let key = DatabaseKey::generate().unwrap();
    {
        let mut store = Store::open(&PathBuf::from(&path), &key).unwrap();
        store
            .transaction(|transaction| {
                transaction.execute_batch(
                    "CREATE TABLE notes (body TEXT); INSERT INTO notes VALUES ('kept');",
                )
            })
            .unwrap();
    }
    assert!(opfs::exists(&path));
    let store = Store::open(&PathBuf::from(&path), &key).unwrap();
    let body: String = store
        .connection()
        .query_row("SELECT body FROM notes", [], |row| row.get(0))
        .unwrap();
    assert_eq!(body, "kept");
    drop(store);

    let wrong = DatabaseKey::generate().unwrap();
    assert!(matches!(
        Store::open(&PathBuf::from(&path), &wrong),
        Err(StoreError::WrongKey)
    ));
    opfs::remove(&path).unwrap();
    assert!(!opfs::exists(&path));
}

#[wasm_bindgen_test]
async fn database_keys_are_wrapped_and_kept_in_indexed_db() {
    let name = random_name("key");
    assert!(keys::load(&name).await.unwrap().is_none());
    let created = keys::load_or_create(&name).await.unwrap();
    let loaded = keys::load(&name).await.unwrap().unwrap();
    assert_eq!(created.as_bytes(), loaded.as_bytes());
    let again = keys::load_or_create(&name).await.unwrap();
    assert_eq!(again.as_bytes(), created.as_bytes());
    keys::delete(&name).await.unwrap();
    assert!(keys::load(&name).await.unwrap().is_none());
}

#[wasm_bindgen_test]
async fn an_account_created_in_memory_is_written_to_its_file() {
    opfs::install().await.unwrap();
    opfs::reserve(2).await.unwrap();
    let mut engine =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    let created = engine.create_account(1_700_000_000_000).unwrap();
    let workspace = engine.create_workspace("Notes", 1_700_000_000_001).unwrap();
    let name = encode_id(&created.account);
    let key = keys::load_or_create(&name).await.unwrap();
    let path = PathBuf::from(format!("/{name}.db"));
    engine.store().export(&path, &key).unwrap();
    drop(engine);

    let engine = Engine::open(Store::open(&path, &key).unwrap()).unwrap();
    assert_eq!(engine.account().unwrap(), Some(created.account));
    let summaries = engine.workspaces().unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].workspace, workspace);
    assert!(summaries[0].pending, "the creation waits in the outbox");
    drop(engine);
    opfs::remove(&format!("/{name}.db")).unwrap();
    keys::delete(&name).await.unwrap();
}

#[wasm_bindgen_test]
fn changes_are_reported_with_encoded_identifiers() {
    let workspace = Id([7; 16]);
    let resource = Id([8; 16]);
    let changes = refmd_engine::Changes {
        workspaces: [workspace].into(),
        documents: [(workspace, resource)].into(),
        account_messages: true,
        ..Default::default()
    };
    let WorkerMessage::Changed {
        workspaces,
        documents,
        accounts,
        account_messages,
    } = refmd_engine::web::messages::changed(&changes)
    else {
        panic!("not a change report");
    };
    assert_eq!(workspaces, vec![encode_id(&workspace)]);
    assert_eq!(
        documents,
        vec![(encode_id(&workspace), encode_id(&resource))]
    );
    assert!(accounts.is_empty());
    assert!(account_messages);
    assert_eq!(decode_id(&encode_id(&workspace)), Some(workspace));
}

#[wasm_bindgen_test]
async fn one_worker_at_a_time_holds_the_store() {
    use refmd_engine::web::tabs;
    assert!(tabs::acquire(false).await.unwrap());
    assert!(tabs::held());
    tabs::release();
    assert!(!tabs::held());
    assert!(tabs::acquire(true).await.unwrap());
    tabs::release();
}

#[wasm_bindgen_test]
async fn tabs_creating_a_key_at_once_agree_on_one() {
    let name = random_name("race");
    let (first, second) = futures::join!(keys::load_or_create(&name), keys::load_or_create(&name));
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_eq!(first.as_bytes(), second.as_bytes());
    assert_eq!(
        keys::load(&name).await.unwrap().unwrap().as_bytes(),
        first.as_bytes()
    );
    keys::delete(&name).await.unwrap();
}
