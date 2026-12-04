//! A test against a running RefMD server, skipped unless it is given one:
//!
//! ```text
//! REFMD_LIVE_SERVER=http://127.0.0.1:4000 REFMD_LIVE_TOKEN=<socket token> \
//!   cargo test -p refmd-engine --test live_server -- --ignored
//! ```
//!
//! The socket token must name a user without an account; the test creates
//! the account, a workspace, and a document, and checks that the server
//! stores and returns them.

#![cfg(not(target_arch = "wasm32"))]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use refmd_engine::client::{Client, Sent};
use refmd_engine::document::KIND_MARKDOWN;
use refmd_engine::session::Server;
use refmd_engine::store::{DatabaseKey, Store};
use refmd_engine::{Engine, Scope};

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs a running server"]
async fn creates_an_account_workspace_and_document_on_a_server() {
    let (Ok(server), Ok(token)) = (
        std::env::var("REFMD_LIVE_SERVER"),
        std::env::var("REFMD_LIVE_TOKEN"),
    ) else {
        return;
    };
    let socket = Server::parse(&server).unwrap().socket_url();
    let engine = Arc::new(Mutex::new(
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap(),
    ));
    let account = engine
        .lock()
        .unwrap()
        .create_account(now())
        .unwrap()
        .account;

    // The first stored submission binds the account to the user.
    let client = Client::connect(&socket, &token, engine.clone())
        .await
        .unwrap();
    let joined = client.join(Scope::Account(account)).await.unwrap();
    let sent = client.flush(&joined).await.unwrap();
    assert!(matches!(sent.as_slice(), [Sent::Stored(_)]), "{sent:?}");
    client.shutdown().await.unwrap();

    // A new connection carries the account.
    let client = Client::connect(&socket, &token, engine.clone())
        .await
        .unwrap();
    let mut joined = client.join(Scope::Account(account)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), joined.caught_up())
        .await
        .unwrap();
    assert!(joined.workspaces().is_empty());
    assert_eq!(
        engine
            .lock()
            .unwrap()
            .cursor(Scope::Account(account))
            .unwrap(),
        5
    );

    let workspace = engine
        .lock()
        .unwrap()
        .create_workspace("Live", now())
        .unwrap();
    let mut joined_workspace = client.join(Scope::Workspace(workspace)).await.unwrap();
    let sent = client.flush(&joined_workspace).await.unwrap();
    assert!(matches!(sent.as_slice(), [Sent::Stored(_)]), "{sent:?}");
    tokio::time::timeout(Duration::from_secs(10), joined_workspace.caught_up())
        .await
        .unwrap();
    // The server pushes what it stored; wait until the engine has verified it.
    for _ in 0..100 {
        if engine.lock().unwrap().workspace(&workspace).is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let listed = engine.lock().unwrap().workspaces().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name.as_deref(), Some("Live"));
    assert!(!listed[0].pending);

    let document = engine
        .lock()
        .unwrap()
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, now())
        .unwrap();
    engine
        .lock()
        .unwrap()
        .set_document_text(workspace, document, "Hello from the engine", now())
        .unwrap();
    let sent = client.flush(&joined_workspace).await.unwrap();
    assert!(
        sent.iter().all(|sent| matches!(sent, Sent::Stored(_))),
        "{sent:?}"
    );
    assert!(
        engine
            .lock()
            .unwrap()
            .scopes_with_outbox()
            .unwrap()
            .is_empty()
    );
    for _ in 0..100 {
        if engine
            .lock()
            .unwrap()
            .cursor(Scope::Workspace(workspace))
            .unwrap()
            >= 4
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        engine
            .lock()
            .unwrap()
            .cursor(Scope::Workspace(workspace))
            .unwrap()
            >= 4
    );
    client.shutdown().await.unwrap();
}
