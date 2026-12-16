//! Tests of sessions without a reachable server.

use std::sync::Arc;
use std::time::Duration;

use super::*;
use crate::keystore::MemoryKeyStorage;

/// A server address on which nothing listens.
fn unreachable_server() -> Server {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    Server::parse(&format!("http://127.0.0.1:{port}")).unwrap()
}

fn options(directory: &std::path::Path, keys: Arc<MemoryKeyStorage>) -> SessionOptions {
    SessionOptions {
        paths: Paths::at(directory),
        keys,
        client: auth::DESKTOP_CLIENT,
    }
}

/// A user who has signed in and has no account yet.
fn signed_in(options: SessionOptions, server: Server) -> SignedIn {
    // As SignedIn::with_tokens does, without asking the server first.
    let refresh = RefreshToken::new(Some("refresh-1"));
    let latest = refresh.clone();
    let credentials = Arc::new(Credentials::new(
        server.clone(),
        auth::DESKTOP_CLIENT,
        Tokens::from_refresh_token("refresh-1"),
        move |token| latest.rotated(token),
    ));
    let server_name = server.url().host_str().unwrap_or_default().to_owned();
    SignedIn {
        options,
        server,
        refresh,
        credentials,
        account: None,
        federation_enabled: false,
        server_name,
    }
}

fn next_status(events: &mut mpsc::UnboundedReceiver<SessionEvent>) -> SyncStatus {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        match events.try_recv() {
            Ok(SessionEvent::Status(status)) => return status,
            Ok(_) => {}
            Err(mpsc::error::TryRecvError::Empty) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(error) => panic!("no status: {error}"),
        }
    }
}

#[test]
fn creates_an_account_store_and_resumes_it() {
    let directory = tempfile::tempdir().unwrap();
    let keys = Arc::new(MemoryKeyStorage::default());
    let server = unreachable_server();
    let user = signed_in(options(directory.path(), keys.clone()), server.clone());
    assert!(!user.has_account_here());

    let (mut session, recovery_key) = user.create_account(1_700_000_000_000).unwrap();
    assert_eq!(recovery_key.split('-').count(), 14);
    let account = session.account();
    let paths = Paths::at(directory.path());
    assert!(paths.database(&server, &account).exists());
    assert!(
        keys.load(&Paths::key_name(&server, &account))
            .unwrap()
            .is_some()
    );
    assert_eq!(
        paths.profiles(),
        vec![Profile {
            server: server.origin(),
            account
        }]
    );
    {
        let engine = session.engine().lock().unwrap();
        assert_eq!(engine.account().unwrap(), Some(account));
        // The account's first records wait in the outbox for the server.
        assert_eq!(
            engine.scopes_with_outbox().unwrap(),
            vec![crate::Scope::Account(account)]
        );
    }

    // Without a reachable server, the session reports that it is offline and
    // keeps the local data.
    let mut events = session.take_events().unwrap();
    assert_eq!(next_status(&mut events), SyncStatus::Connecting);
    assert!(matches!(next_status(&mut events), SyncStatus::Offline(_)));
    drop(session);

    let profile = paths.profiles().remove(0);
    let session = resume(options(directory.path(), keys.clone()), &profile).unwrap();
    assert_eq!(session.account(), account);
    let engine = session.engine().lock().unwrap();
    assert_eq!(engine.account().unwrap(), Some(account));
    let stored = crate::secrets::get(engine.store().connection(), REFRESH_TOKEN)
        .unwrap()
        .unwrap();
    assert_eq!(stored.as_slice(), b"refresh-1");
}

#[test]
fn signing_out_deletes_the_device_data() {
    let directory = tempfile::tempdir().unwrap();
    let keys = Arc::new(MemoryKeyStorage::default());
    let server = unreachable_server();
    let user = signed_in(options(directory.path(), keys.clone()), server.clone());
    let (session, _) = user.create_account(1).unwrap();
    let account = session.account();
    let paths = Paths::at(directory.path());
    session.sign_out().unwrap();
    assert!(!paths.database(&server, &account).exists());
    assert!(
        keys.load(&Paths::key_name(&server, &account))
            .unwrap()
            .is_none()
    );
    assert!(paths.profiles().is_empty());
}

#[test]
fn an_account_of_another_device_is_not_opened() {
    let directory = tempfile::tempdir().unwrap();
    let keys = Arc::new(MemoryKeyStorage::default());
    let mut user = signed_in(options(directory.path(), keys), unreachable_server());
    user.account = Some(Id([3; 16]));
    assert!(!user.has_account_here());
    assert!(matches!(user.open(), Err(SessionError::OtherDevice(_))));
}

#[test]
fn a_new_device_of_an_existing_account_waits_to_be_added() {
    let directory = tempfile::tempdir().unwrap();
    let keys = Arc::new(MemoryKeyStorage::default());
    let server = unreachable_server();
    let mut user = signed_in(options(directory.path(), keys.clone()), server.clone());
    user.account = Some(Id([4; 16]));
    let session = user.add_this_device().unwrap();
    assert!(!session.is_full_device());
    assert_eq!(session.account(), Id([4; 16]));
    let paths = Paths::at(directory.path());
    assert!(paths.database(&server, &Id([4; 16])).exists());
    assert!(matches!(
        session.restore_with_recovery_key("not a key"),
        Err(SessionError::Engine(_))
    ));
    drop(session);
    // The next start resumes waiting.
    let profile = paths.profiles().remove(0);
    let session = resume(options(directory.path(), keys), &profile).unwrap();
    assert!(!session.is_full_device());
}

/// What the token endpoint of [`token_server`] has seen.
#[derive(Default)]
struct TokenState {
    /// The refresh token the server accepts next.
    current: String,
    /// Refresh tokens already used.
    spent: Vec<String>,
    /// Whether a spent token was presented again, which revokes them all.
    reused: bool,
    refreshes: usize,
    /// Socket connections held open, never answered.
    held: Vec<std::net::TcpStream>,
    /// The first line of each request.
    requests: Vec<String>,
}

/// A server whose token endpoint rotates refresh tokens and revokes them
/// all when a spent one comes back, as the server does; it issues socket
/// tokens, and accepts the socket's connection without ever answering, so
/// that the session stays connecting.
fn token_server() -> (Server, Arc<Mutex<TokenState>>) {
    use std::io::{Read as _, Write as _};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let state = Arc::new(Mutex::new(TokenState {
        current: "refresh-1".into(),
        ..TokenState::default()
    }));
    let shared = state.clone();
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let Ok(mut socket) = socket else { return };
            // The head, then as much body as it announces.
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 4096];
            let request = loop {
                let read = socket.read(&mut chunk).unwrap_or(0);
                buffer.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&buffer).to_string();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                    if body.len() >= length || read == 0 {
                        break text;
                    }
                } else if read == 0 {
                    break text;
                }
            };
            let mut state = shared.lock().unwrap();
            state
                .requests
                .push(request.lines().next().unwrap_or_default().to_owned());
            let (status, body) = if request.starts_with("POST /oauth/token") {
                let presented = request
                    .split("refresh_token=")
                    .nth(1)
                    .map(|rest| rest.split('&').next().unwrap_or("").trim().to_owned())
                    .unwrap_or_default();
                if !state.reused && presented == state.current {
                    state.refreshes += 1;
                    let next = format!("refresh-{}", state.refreshes + 1);
                    let spent = std::mem::replace(&mut state.current, next.clone());
                    state.spent.push(spent);
                    (
                        "200 OK",
                        format!(
                            r#"{{"access_token":"access-{}","expires_in":900,"refresh_token":"{next}"}}"#,
                            state.refreshes
                        ),
                    )
                } else {
                    if state.spent.contains(&presented) {
                        state.reused = true;
                    }
                    ("400 Bad Request", r#"{"error":"invalid_grant"}"#.to_owned())
                }
            } else if request.starts_with("POST /api/socket-token") {
                (
                    "200 OK",
                    r#"{"token":"socket-1","expires_in":3600}"#.to_owned(),
                )
            } else if request.starts_with("GET /socket") {
                state.held.push(socket);
                continue;
            } else {
                ("404 Not Found", "{}".to_owned())
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes());
        }
    });
    let server = Server::parse(&format!("http://127.0.0.1:{port}")).unwrap();
    (server, state)
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The refresh token a session's store holds, read as a client starting
/// afresh would.
fn stored_refresh_token(options: &SessionOptions, server: &Server, account: &Id) -> String {
    let store = open_store(options, server, account).unwrap();
    let token = crate::secrets::get(store.connection(), REFRESH_TOKEN)
        .unwrap()
        .unwrap();
    String::from_utf8(token.to_vec()).unwrap()
}

/// A refresh token the server rotates while the session is connected is
/// stored at once, so that a client killed while connected resumes with it:
/// presenting the spent one would revoke the whole authorization.
#[test]
fn a_rotated_refresh_token_is_stored_before_the_connection_ends() {
    let directory = tempfile::tempdir().unwrap();
    let keys = Arc::new(MemoryKeyStorage::default());
    let (server, state) = token_server();
    let options = options(directory.path(), keys.clone());
    let user = signed_in(options.clone(), server.clone());
    let (session, _) = user.create_account(1_700_000_000_000).unwrap();
    let account = session.account();

    // The session refreshes its access token and connects, and the
    // connection stays open.
    wait_until("the session connects", || {
        !state.lock().unwrap().held.is_empty()
    });
    assert_eq!(state.lock().unwrap().current, "refresh-2");
    assert_eq!(
        stored_refresh_token(&options, &server, &account),
        "refresh-2"
    );

    // The client is killed while connected: the session never closes.
    std::mem::forget(session);

    // Started again, it presents the token the server expects.
    let profile = Paths::at(directory.path()).profiles().remove(0);
    let session = resume(options.clone(), &profile).unwrap();
    wait_until("the resumed session refreshes", || {
        let state = state.lock().unwrap();
        state.refreshes == 2 || state.reused
    });
    assert!(
        !state.lock().unwrap().reused,
        "no token was presented twice"
    );
    wait_until("the resumed session connects", || {
        state.lock().unwrap().held.len() == 2
    });
    assert_eq!(
        stored_refresh_token(&options, &server, &account),
        "refresh-3"
    );
    std::mem::forget(session);
}

#[test]
fn create_account_with_profile_requires_name_and_creates_personal_workspace() {
    let directory = tempfile::tempdir().unwrap();
    let keys = Arc::new(MemoryKeyStorage::default());
    let (server, _state) = token_server();
    let options = options(directory.path(), keys.clone());

    let rejected = signed_in(options.clone(), server.clone()).create_account_with_profile(
        "   ",
        "Personal",
        Some("en"),
        None,
        1_700_000_000_000,
    );
    assert!(rejected.is_err());

    let recovery = refmd_protocol::account::RecoveryKey::generate().unwrap();
    let expected_key = recovery.to_text();
    let (session, actual_key) = signed_in(options, server)
        .create_account_with_profile(
            "Ada Lovelace",
            "Personal",
            Some("ja"),
            Some(recovery),
            1_700_000_000_000,
        )
        .unwrap();
    assert_eq!(actual_key.as_str(), expected_key.as_str());
    let welcome = session.welcome_document().expect("welcome document");
    let engine = session.engine();
    let engine = engine.lock().unwrap();
    assert_eq!(
        engine.own_display_name().unwrap().as_deref(),
        Some("Ada Lovelace")
    );
    let workspaces = engine.workspaces().unwrap();
    assert_eq!(workspaces.len(), 1);
    assert_eq!(workspaces[0].name.as_deref(), Some("Personal"));
    let docs = engine.documents(workspaces[0].workspace).unwrap();
    assert_eq!(docs.len(), 2);
    assert!(
        docs.iter()
            .any(|d| d.resource == welcome && d.title == "ようこそ RefMD へ")
    );
    assert!(docs.iter().any(|d| d.title == "Markdown 記法ガイド"));
    drop(engine);
    std::mem::forget(session);
}
