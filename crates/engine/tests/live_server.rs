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

/// Signs in through the authorization code flow with the session cookie of a
/// signed-in browser (`REFMD_LIVE_COOKIE`, such as `_refmd_key=...`) for a
/// user without an account, creates the account, and checks that the
/// session's loop sends a workspace and a document and reports being online.
#[test]
#[ignore = "needs a running server and a signed-in browser session"]
fn signs_in_creates_an_account_and_synchronizes() {
    use refmd_engine::keystore::MemoryKeyStorage;
    use refmd_engine::session::{
        Paths, SessionEvent, SessionOptions, SignIn, SyncStatus, auth, http, run_blocking,
    };

    let (Ok(server), Ok(cookie)) = (
        std::env::var("REFMD_LIVE_SERVER"),
        std::env::var("REFMD_LIVE_COOKIE"),
    ) else {
        return;
    };
    let directory = tempfile::tempdir().unwrap();
    let options = SessionOptions {
        paths: Paths::at(directory.path()),
        keys: Arc::new(MemoryKeyStorage::default()),
        client: auth::DESKTOP_CLIENT,
    };
    let sign_in = SignIn::begin(options.clone(), Server::parse(&server).unwrap()).unwrap();

    // Play the browser: the signed-in session authorizes the client, and
    // the server redirects to the loopback address.
    let url = url::Url::parse(sign_in.url()).unwrap();
    let location = run_blocking(location(&url, &cookie)).unwrap();
    run_blocking(async {
        let callback = url::Url::parse(&location).unwrap();
        assert_eq!(
            http::request("GET", &callback, &[], None)
                .await
                .unwrap()
                .status,
            200
        );
    })
    .unwrap();

    let signed_in = run_blocking(sign_in.finish()).unwrap().unwrap();
    assert!(
        signed_in.account().is_none(),
        "use a user without an account"
    );
    let (mut session, recovery_key) = signed_in.create_account(now()).unwrap();
    assert_eq!(recovery_key.split('-').count(), 14);
    let mut events = session.take_events().unwrap();

    let wait_for =
        |events: &mut refmd_engine::session::tokio_mpsc::UnboundedReceiver<SessionEvent>,
         done: &dyn Fn(&SessionEvent) -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            while std::time::Instant::now() < deadline {
                match events.try_recv() {
                    Ok(event) if done(&event) => return true,
                    Ok(_) => {}
                    Err(_) => std::thread::sleep(Duration::from_millis(50)),
                }
            }
            false
        };
    assert!(wait_for(&mut events, &|event| {
        *event == SessionEvent::Status(SyncStatus::Online)
    }));

    let workspace = session
        .engine()
        .lock()
        .unwrap()
        .create_workspace("Synced", now())
        .unwrap();
    session.changed();
    assert!(wait_for(&mut events, &|event| matches!(
        event,
        SessionEvent::Changed(changes) if changes.workspaces.contains(&workspace)
    )));
    let document = session
        .engine()
        .lock()
        .unwrap()
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, now())
        .unwrap();
    session.changed();
    for _ in 0..100 {
        if session
            .engine()
            .lock()
            .unwrap()
            .scopes_with_outbox()
            .unwrap()
            .is_empty()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let engine = session.engine().lock().unwrap();
    assert!(engine.scopes_with_outbox().unwrap().is_empty());
    assert_eq!(engine.documents(workspace).unwrap()[0].resource, document);
    assert!(!engine.workspaces().unwrap()[0].pending);
}

/// The `Location` header of a redirect.
async fn location(url: &url::Url, cookie: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut socket = tokio::net::TcpStream::connect((
        url.host_str().unwrap(),
        url.port_or_known_default().unwrap(),
    ))
    .await
    .unwrap();
    let request = format!(
        "GET {}?{} HTTP/1.1\r\nHost: {}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n",
        url.path(),
        url.query().unwrap_or(""),
        url.host_str().unwrap()
    );
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).await.unwrap();
    response
        .lines()
        .find_map(|line| {
            line.split_once(':')
                .filter(|(name, _)| name.eq_ignore_ascii_case("location"))
                .map(|(_, value)| value.trim().to_owned())
        })
        .expect("a redirect")
}
