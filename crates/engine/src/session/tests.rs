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
        move |token| match token {
            Some(token) => latest.rotated(token),
            None => latest.clear(),
        },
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

fn read_http_request(socket: &mut std::net::TcpStream) -> String {
    use std::io::Read as _;
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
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
                return text;
            }
        } else if read == 0 {
            return text;
        }
    }
}

/// Minimal RFC 3174 SHA-1 for `Sec-WebSocket-Accept` in test WebSocket handshakes.
fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for block in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, word) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }
    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

fn read_ws_frame(socket: &mut std::net::TcpStream) -> Option<(u8, Vec<u8>)> {
    use std::io::Read as _;
    let mut header = [0u8; 2];
    socket.read_exact(&mut header).ok()?;
    let masked = (header[1] & 0x80) != 0;
    let mut len = (header[1] & 0x7F) as usize;
    if len == 126 {
        let mut ext = [0u8; 2];
        socket.read_exact(&mut ext).ok()?;
        len = u16::from_be_bytes(ext) as usize;
    } else if len == 127 {
        let mut ext = [0u8; 8];
        socket.read_exact(&mut ext).ok()?;
        len = u64::from_be_bytes(ext) as usize;
    }
    let mut mask = [0u8; 4];
    if masked {
        socket.read_exact(&mut mask).ok()?;
    }
    let mut payload = vec![0u8; len];
    socket.read_exact(&mut payload).ok()?;
    if masked {
        for (i, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[i % 4];
        }
    }
    Some((header[0] & 0x0F, payload))
}

fn write_ws_text_frame(socket: &mut std::net::TcpStream, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let bytes = text.as_bytes();
    let mut frame = vec![0x81];
    if bytes.len() < 126 {
        frame.push(bytes.len() as u8);
    } else {
        frame.push(126);
        frame.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    }
    frame.extend_from_slice(bytes);
    socket.write_all(&frame)
}

#[test]
fn resume_clears_invalid_grant_refresh_token_preserving_local_docs_and_stops_retrying() {
    use std::io::Write as _;

    let directory = tempfile::tempdir().unwrap();
    let keys = Arc::new(MemoryKeyStorage::default());

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_requests = requests.clone();
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let Ok(mut socket) = socket else { return };
            let request = read_http_request(&mut socket);
            let first_line = request.lines().next().unwrap_or_default().to_owned();
            if first_line.is_empty() {
                continue;
            }
            seen_requests.lock().unwrap().push(first_line.clone());
            let (status, extra_headers, body) = if request.starts_with("GET /api/server") {
                (
                    "200 OK",
                    "",
                    r#"{"retention":{},"max_attachment_bytes":10485760}"#.to_owned(),
                )
            } else if request.starts_with("POST /oauth/token") {
                let has_nonce = request
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.eq_ignore_ascii_case("dpop").then(|| v.trim())
                    })
                    .and_then(|proof| proof.split('.').nth(1))
                    .and_then(|b64| {
                        use base64ct::{Base64UrlUnpadded, Encoding as _};
                        Base64UrlUnpadded::decode_vec(b64).ok()
                    })
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                    .and_then(|json| json["nonce"].as_str().map(str::to_owned));
                if has_nonce.as_deref() != Some("dpop-nonce-1") {
                    (
                        "400 Bad Request",
                        "DPoP-Nonce: dpop-nonce-1\r\n",
                        r#"{"error":"use_dpop_nonce"}"#.to_owned(),
                    )
                } else {
                    (
                        "400 Bad Request",
                        "DPoP-Nonce: dpop-nonce-2\r\n",
                        r#"{"error":"invalid_grant","error_description":"refresh token revoked"}"#
                            .to_owned(),
                    )
                }
            } else {
                ("404 Not Found", "", "{}".to_owned())
            };
            let response = format!(
                "HTTP/1.1 {status}\r\n{extra_headers}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes());
        }
    });

    // Seed local account + workspace + Markdown document + outbox against an
    // unreachable port first, then update the profile to point at `server`.
    let offline_server = unreachable_server();
    let opts = options(directory.path(), keys.clone());
    let (session, _) = signed_in(opts.clone(), offline_server.clone())
        .create_account(1_700_000_000_000)
        .unwrap();
    let account = session.account();
    let (workspace, doc_id) = {
        let mut engine = session.engine().lock().unwrap();
        let ws = engine.create_workspace("Important Local Notes", 2).unwrap();
        let doc = engine
            .create_document(ws, "Draft", crate::document::KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(ws, doc, "Must never be lost on invalid_grant!", 4)
            .unwrap();
        (ws, doc)
    };
    drop(session);

    // Move database + key under `server`'s origin so `resume` connects to `server`.
    let server = Server::parse(&format!("http://127.0.0.1:{port}")).unwrap();
    let paths = Paths::at(directory.path());
    let old_db = paths.database(&offline_server, &account);
    let new_db = paths.database(&server, &account);
    std::fs::create_dir_all(new_db.parent().unwrap()).unwrap();
    std::fs::rename(&old_db, &new_db).unwrap();
    let db_key = keys
        .load(&Paths::key_name(&offline_server, &account))
        .unwrap()
        .unwrap();
    keys.store(&Paths::key_name(&server, &account), &db_key)
        .unwrap();
    let profile = Profile {
        server: server.origin(),
        account,
    };
    paths.remember(&profile).unwrap();

    requests.lock().unwrap().clear();
    let mut session = resume(opts.clone(), &profile).unwrap();
    let mut events = session.take_events().unwrap();
    assert_eq!(next_status(&mut events), SyncStatus::Connecting);
    assert_eq!(next_status(&mut events), SyncStatus::SignedOut);

    // Wait past RETRY_DELAYS[0] (1s) to prove the background session is parked
    // and makes 0 further HTTP requests.
    let count_at_sign_out = requests.lock().unwrap().len();
    assert_eq!(
        *requests.lock().unwrap(),
        vec![
            "GET /api/server HTTP/1.1".to_owned(),
            "POST /oauth/token HTTP/1.1".to_owned(),
            "POST /oauth/token HTTP/1.1".to_owned(),
        ]
    );
    std::thread::sleep(Duration::from_millis(1250));
    assert_eq!(
        requests.lock().unwrap().len(),
        count_at_sign_out,
        "session must make 0 further HTTP requests after SignedOut"
    );
    drop(session);

    // Verify `oauth.refresh-token` was durably deleted from SQLite `secrets`,
    // while local documents, database, KeyStorage key, Profile, and queued outbox
    // are 100% intact!
    assert!(paths.database(&server, &account).exists());
    assert!(
        keys.load(&Paths::key_name(&server, &account))
            .unwrap()
            .is_some()
    );
    assert!(paths.profiles().contains(&profile));
    {
        let store = open_store(&opts, &server, &account).unwrap();
        assert_eq!(
            crate::secrets::get(store.connection(), REFRESH_TOKEN).unwrap(),
            None,
            "oauth.refresh-token must be durably deleted from secrets"
        );
        let engine = Engine::open(store).unwrap();
        assert_eq!(
            engine.document_text(workspace, doc_id).unwrap(),
            "Must never be lost on invalid_grant!"
        );
        assert!(
            engine
                .has_outbox(crate::Scope::Workspace(workspace))
                .unwrap()
        );
    }

    // A subsequent `session::resume` must fail immediately with `AuthError::SignedOut`
    // making 0 HTTP requests!
    let before_resume = requests.lock().unwrap().len();
    let resumed = resume(opts, &profile);
    assert!(
        matches!(resumed, Err(SessionError::Auth(AuthError::SignedOut))),
        "expected SignedOut on subsequent resume"
    );
    assert_eq!(
        requests.lock().unwrap().len(),
        before_resume,
        "subsequent resume must make 0 HTTP requests"
    );
}

#[test]
fn live_connected_session_shuts_down_socket_immediately_on_token_loader_invalid_grant() {
    use base64ct::{Base64, Encoding as _};
    use std::io::Write as _;

    let directory = tempfile::tempdir().unwrap();
    let keys = Arc::new(MemoryKeyStorage::default());
    let account = Id([0x42; 16]);

    // Prepare an account store with empty outbox so `joined_loop` reaches
    // `SyncStatus::Online` as soon as the account channel `phx_join` succeeds.
    let offline_server = unreachable_server();
    let opts = options(directory.path(), keys.clone());
    let mut user = signed_in(opts.clone(), offline_server.clone());
    user.account = Some(account);
    let session = user.add_this_device().unwrap();
    drop(session);

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = Server::parse(&format!("http://127.0.0.1:{port}")).unwrap();

    let paths = Paths::at(directory.path());
    let old_db = paths.database(&offline_server, &account);
    let new_db = paths.database(&server, &account);
    std::fs::create_dir_all(new_db.parent().unwrap()).unwrap();
    std::fs::rename(&old_db, &new_db).unwrap();
    let db_key = keys
        .load(&Paths::key_name(&offline_server, &account))
        .unwrap()
        .unwrap();
    keys.store(&Paths::key_name(&server, &account), &db_key)
        .unwrap();
    let profile = Profile {
        server: server.origin(),
        account,
    };
    paths.remember(&profile).unwrap();

    let revoked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ws_sockets = Arc::new(Mutex::new(Vec::<std::net::TcpStream>::new()));
    let post_revocation_requests = Arc::new(Mutex::new(Vec::<String>::new()));

    let srv_revoked = revoked.clone();
    let srv_sockets = ws_sockets.clone();
    let srv_post_reqs = post_revocation_requests.clone();
    let account_b64 = auth::encode_id(&account);

    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let Ok(mut socket) = socket else { return };
            let request = read_http_request(&mut socket);
            let first_line = request.lines().next().unwrap_or_default().to_owned();
            if first_line.is_empty() {
                continue;
            }
            let is_revoked = srv_revoked.load(std::sync::atomic::Ordering::Acquire);
            if is_revoked {
                srv_post_reqs.lock().unwrap().push(first_line.clone());
            }

            if request.starts_with("GET /socket") {
                let ws_key = request
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.eq_ignore_ascii_case("sec-websocket-key")
                            .then(|| v.trim().to_owned())
                    })
                    .unwrap();
                let mut accept_input = ws_key.into_bytes();
                accept_input.extend_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
                let accept = Base64::encode_string(&sha1_digest(&accept_input));
                let handshake = format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: phoenix\r\n\r\n"
                );
                let _ = socket.write_all(handshake.as_bytes());
                let mut reader = socket.try_clone().unwrap();
                srv_sockets.lock().unwrap().push(socket);
                std::thread::spawn(move || {
                    while let Some((opcode, payload)) = read_ws_frame(&mut reader) {
                        if opcode == 0x08 {
                            break;
                        }
                        if opcode == 0x01
                            && let Ok(text) = std::str::from_utf8(&payload)
                            && let Ok(arr) = serde_json::from_str::<Vec<serde_json::Value>>(text)
                            && arr.len() == 5
                        {
                            let event = arr[3].as_str().unwrap_or_default();
                            if event == "phx_join" {
                                let reply = serde_json::json!([
                                    arr[0],
                                    arr[1],
                                    arr[2],
                                    "phx_reply",
                                    { "status": "ok", "response": { "workspaces": [] } }
                                ])
                                .to_string();
                                let _ = write_ws_text_frame(&mut reader, &reply);
                            } else if event == "heartbeat" {
                                let reply = serde_json::json!([
                                    serde_json::Value::Null,
                                    arr[1],
                                    "phoenix",
                                    "phx_reply",
                                    { "status": "ok", "response": {} }
                                ])
                                .to_string();
                                let _ = write_ws_text_frame(&mut reader, &reply);
                            }
                        }
                    }
                });
                continue;
            }

            let (status, body) = if request.starts_with("GET /api/server") {
                ("200 OK", r#"{"retention":{}}"#.to_owned())
            } else if request.starts_with("POST /oauth/token") {
                if !is_revoked {
                    (
                        "200 OK",
                        r#"{"access_token":"access-live","expires_in":900,"refresh_token":"refresh-live"}"#
                            .to_owned(),
                    )
                } else {
                    ("400 Bad Request", r#"{"error":"invalid_grant"}"#.to_owned())
                }
            } else if request.starts_with("POST /api/socket-token") {
                if !is_revoked {
                    (
                        "200 OK",
                        format!(
                            r#"{{"token":"socket-live","account":"{account_b64}","expires_in":3600}}"#
                        ),
                    )
                } else {
                    // Force `authorized_request` to refresh the access token via `/oauth/token`.
                    ("401 Unauthorized", r#"{"error":"unauthorized"}"#.to_owned())
                }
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

    let mut session = resume(opts.clone(), &profile).unwrap();
    let mut events = session.take_events().unwrap();
    assert_eq!(next_status(&mut events), SyncStatus::Connecting);
    assert_eq!(next_status(&mut events), SyncStatus::Online);
    assert_eq!(
        stored_refresh_token(&opts, &server, &account),
        "refresh-live"
    );

    // Revoke the refresh token on the server and drop the live WebSocket!
    revoked.store(true, std::sync::atomic::Ordering::Release);
    for sock in ws_sockets.lock().unwrap().drain(..) {
        let _ = sock.shutdown(std::net::Shutdown::Both);
    }

    // `NativeSocket` triggers `TokenLoader` -> `socket_token()` -> 401 ->
    // `POST /oauth/token` -> `400 invalid_grant` -> `SignedOut` aborts `enroll`/`joined_loop`,
    // shuts down `NativeSocket`, deletes `oauth.refresh-token`, and stops retrying!
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let status = next_status(&mut events);
        if status == SyncStatus::SignedOut {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for SyncStatus::SignedOut, last={status:?}"
        );
    }

    let observed = post_revocation_requests.lock().unwrap().clone();
    let reqs_after_sign_out = observed.len();
    // Under heavy CPU contention, `enroll`/`joined_loop` may observe the socket
    // close and re-enter `connection()` (sending a single `GET /api/server`
    // before `POST /api/socket-token` -> `401` -> `POST /oauth/token` -> `400
    // invalid_grant`) rather than `NativeSocket`'s internal `TokenLoader`
    // running first.
    let stripped = observed
        .strip_prefix(&["GET /api/server HTTP/1.1".to_owned()])
        .unwrap_or(observed.as_slice());
    assert_eq!(
        stripped,
        &[
            "POST /api/socket-token HTTP/1.1".to_owned(),
            "POST /oauth/token HTTP/1.1".to_owned(),
        ],
        "unexpected post-revocation HTTP requests: {observed:?}"
    );
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(
        post_revocation_requests.lock().unwrap().len(),
        reqs_after_sign_out,
        "NativeSocket must be shut down with 0 reconnect retries after SignedOut"
    );
    drop(session);

    let store = open_store(&opts, &server, &account).unwrap();
    assert_eq!(
        crate::secrets::get(store.connection(), REFRESH_TOKEN).unwrap(),
        None,
        "oauth.refresh-token must be deleted after TokenLoader invalid_grant"
    );
}

#[test]
fn transient_oauth_token_failures_keep_refresh_token_intact() {
    use std::io::Write as _;

    for (mode_name, status, extra_headers, body) in [
        (
            "503",
            "503 Service Unavailable",
            "",
            r#"{"error":"temporarily_unavailable"}"#,
        ),
        (
            "invalid_dpop_proof",
            "400 Bad Request",
            "",
            r#"{"error":"invalid_dpop_proof"}"#,
        ),
        (
            "double_use_dpop_nonce",
            "400 Bad Request",
            "DPoP-Nonce: rotating-nonce\r\n",
            r#"{"error":"use_dpop_nonce"}"#,
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let keys = Arc::new(MemoryKeyStorage::default());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let Ok(mut socket) = socket else { return };
                let request = read_http_request(&mut socket);
                if request.is_empty() {
                    continue;
                }
                let (st, hdr, bd) = if request.starts_with("GET /api/server") {
                    ("200 OK", "", r#"{"retention":{}}"#)
                } else {
                    (status, extra_headers, body)
                };
                let response = format!(
                    "HTTP/1.1 {st}\r\n{hdr}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{bd}",
                    bd.len()
                );
                let _ = socket.write_all(response.as_bytes());
            }
        });

        let server = Server::parse(&format!("http://127.0.0.1:{port}")).unwrap();
        let opts = options(directory.path(), keys.clone());
        let (mut session, _) = signed_in(opts.clone(), server.clone())
            .create_account(1_700_000_000_000)
            .unwrap();
        let account = session.account();
        let mut events = session.take_events().unwrap();
        assert_eq!(next_status(&mut events), SyncStatus::Connecting);
        let offline = next_status(&mut events);
        assert!(
            matches!(offline, SyncStatus::Offline(_)),
            "mode {mode_name}: expected Offline(_), got {offline:?}"
        );
        drop(session);

        assert_eq!(
            stored_refresh_token(&opts, &server, &account),
            "refresh-1",
            "mode {mode_name}: refresh token must NOT be deleted on transient error"
        );
    }
}

fn write_ws_binary_frame(socket: &mut std::net::TcpStream, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut frame = vec![0x82];
    if bytes.len() < 126 {
        frame.push(bytes.len() as u8);
    } else if bytes.len() <= u16::MAX as usize {
        frame.push(126);
        frame.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    }
    frame.extend_from_slice(bytes);
    socket.write_all(&frame)
}

fn encode_phx_broadcast_binary(topic: &str, event: &str, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(3 + topic.len() + event.len() + payload.len());
    out.push(2); // broadcast
    out.push(topic.len() as u8);
    out.push(event.len() as u8);
    out.extend_from_slice(topic.as_bytes());
    out.extend_from_slice(event.as_bytes());
    out.extend_from_slice(payload);
    out
}

fn encode_phx_reply_binary(
    join_ref: &str,
    msg_ref: &str,
    topic: &str,
    status: &str,
    payload: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(
        5 + join_ref.len() + msg_ref.len() + topic.len() + status.len() + payload.len(),
    );
    out.push(1); // reply
    out.push(join_ref.len() as u8);
    out.push(msg_ref.len() as u8);
    out.push(topic.len() as u8);
    out.push(status.len() as u8);
    out.extend_from_slice(join_ref.as_bytes());
    out.extend_from_slice(msg_ref.as_bytes());
    out.extend_from_slice(topic.as_bytes());
    out.extend_from_slice(status.as_bytes());
    out.extend_from_slice(payload);
    out
}

fn decode_phx_push_binary(bytes: &[u8]) -> Option<(String, String, String, String, Vec<u8>)> {
    if bytes.len() < 5 || bytes[0] != 0 {
        return None;
    }
    let jr_len = bytes[1] as usize;
    let r_len = bytes[2] as usize;
    let t_len = bytes[3] as usize;
    let e_len = bytes[4] as usize;
    let mut off = 5;
    let jr = std::str::from_utf8(bytes.get(off..off + jr_len)?)
        .ok()?
        .to_owned();
    off += jr_len;
    let r = std::str::from_utf8(bytes.get(off..off + r_len)?)
        .ok()?
        .to_owned();
    off += r_len;
    let t = std::str::from_utf8(bytes.get(off..off + t_len)?)
        .ok()?
        .to_owned();
    off += t_len;
    let e = std::str::from_utf8(bytes.get(off..off + e_len)?)
        .ok()?
        .to_owned();
    off += e_len;
    Some((jr, r, t, e, bytes[off..].to_vec()))
}

struct GuestMockState {
    server: crate::testing::LocalServer,
    link_level: &'static str,
    link_error: Option<(&'static str, &'static str)>,
    submit_reject: Option<&'static str>,
    send_removed: bool,
    uploaded_chunks: Vec<String>,
    guest_cert_hash: Option<refmd_protocol::wire::Hash>,
    admitted_certs: std::collections::BTreeSet<refmd_protocol::wire::Hash>,
    workspace: Id,
    link: Id,
}

fn spawn_guest_mock_server(state: Arc<Mutex<GuestMockState>>) -> String {
    use base64ct::{Base64, Base64UrlUnpadded, Encoding as _};
    use refmd_protocol::keys::GuestCertificate;
    use refmd_protocol::sync::{AnyObject, ObjectBatch, StoredObject, Submission};
    use refmd_protocol::wire::{decode, encode};
    use std::io::Write as _;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let Ok(mut socket) = socket else { return };
            let request = read_http_request(&mut socket);
            if request.is_empty() {
                continue;
            }
            if request.starts_with("GET /guest_socket") {
                let ws_key = request
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.eq_ignore_ascii_case("sec-websocket-key")
                            .then(|| v.trim().to_owned())
                    })
                    .unwrap();
                let mut accept_input = ws_key.into_bytes();
                accept_input.extend_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
                let accept = Base64::encode_string(&sha1_digest(&accept_input));
                let handshake = format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: phoenix\r\n\r\n"
                );
                let _ = socket.write_all(handshake.as_bytes());
                let state = state.clone();
                std::thread::spawn(move || {
                    while let Some((opcode, payload)) = read_ws_frame(&mut socket) {
                        if opcode == 0x08 {
                            break;
                        }
                        if opcode == 0x01
                            && let Ok(text) = std::str::from_utf8(&payload)
                            && let Ok(arr) = serde_json::from_str::<Vec<serde_json::Value>>(text)
                            && arr.len() == 5
                        {
                            let event = arr[3].as_str().unwrap_or_default();
                            let topic = arr[2].as_str().unwrap_or_default();
                            if event == "phx_join" {
                                let after = arr[4]["after"].as_u64().unwrap_or(0);
                                let reply = serde_json::json!([
                                    arr[0],
                                    arr[1],
                                    topic,
                                    "phx_reply",
                                    { "status": "ok", "response": {} }
                                ])
                                .to_string();
                                let _ = write_ws_text_frame(&mut socket, &reply);
                                let (send_removed, batch_bytes) = {
                                    let st = state.lock().unwrap();
                                    let cert = st
                                        .guest_cert_hash
                                        .unwrap_or(refmd_protocol::wire::Hash::ZERO);
                                    let batch =
                                        st.server.guest_batch(st.workspace, st.link, cert, after);
                                    (st.send_removed, encode(&batch))
                                };
                                if send_removed {
                                    let removed_msg = serde_json::json!([
                                        arr[0],
                                        serde_json::Value::Null,
                                        topic,
                                        "removed",
                                        {}
                                    ])
                                    .to_string();
                                    let _ = write_ws_text_frame(&mut socket, &removed_msg);
                                } else {
                                    let frame =
                                        encode_phx_broadcast_binary(topic, "objects", &batch_bytes);
                                    let _ = write_ws_binary_frame(&mut socket, &frame);
                                }
                            } else if event == "heartbeat" {
                                let reply = serde_json::json!([
                                    serde_json::Value::Null,
                                    arr[1],
                                    "phoenix",
                                    "phx_reply",
                                    { "status": "ok", "response": {} }
                                ])
                                .to_string();
                                let _ = write_ws_text_frame(&mut socket, &reply);
                            }
                        } else if opcode == 0x02
                            && let Some((jr, r, topic, event, body)) =
                                decode_phx_push_binary(&payload)
                        {
                            if event == "account_records" && body.len() >= 24 {
                                let mut id_bytes = [0u8; 16];
                                id_bytes.copy_from_slice(&body[..16]);
                                let account = Id(id_bytes);
                                let records = state.lock().unwrap().server.account_records(account);
                                let batch = ObjectBatch {
                                    objects: records
                                        .into_iter()
                                        .enumerate()
                                        .map(|(i, rec)| StoredObject {
                                            position: i as u64 + 1,
                                            stored: 1,
                                            object: AnyObject::AccountRecord(rec).to_object(),
                                        })
                                        .collect(),
                                    caught_up: true,
                                };
                                let frame =
                                    encode_phx_reply_binary(&jr, &r, &topic, "ok", &encode(&batch));
                                let _ = write_ws_binary_frame(&mut socket, &frame);
                            } else if event == "submit" {
                                let reject = state.lock().unwrap().submit_reject;
                                if let Some(reason) = reject {
                                    let reply = serde_json::json!([
                                        jr,
                                        r,
                                        topic,
                                        "phx_reply",
                                        { "status": "error", "response": { "reason": reason } }
                                    ])
                                    .to_string();
                                    let _ = write_ws_text_frame(&mut socket, &reply);
                                } else {
                                    let sub: Submission = decode(&body).unwrap();
                                    let ok = {
                                        let mut st = state.lock().unwrap();
                                        let ws = st.workspace;
                                        st.server.submit(crate::Scope::Workspace(ws), &sub)
                                    };
                                    let reply = if ok {
                                        serde_json::json!([
                                            jr,
                                            r,
                                            topic,
                                            "phx_reply",
                                            { "status": "ok", "response": {} }
                                        ])
                                    } else {
                                        serde_json::json!([
                                            jr,
                                            r,
                                            topic,
                                            "phx_reply",
                                            { "status": "error", "response": { "reason": "invalid" } }
                                        ])
                                    }
                                    .to_string();
                                    let _ = write_ws_text_frame(&mut socket, &reply);
                                }
                            }
                        }
                    }
                });
                continue;
            }

            let first_line = request.lines().next().unwrap_or_default().to_owned();
            let body_str = request.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
            let (status, resp_body) = if first_line.starts_with("POST /api/guests/link") {
                let st = state.lock().unwrap();
                if let Some((err_status, err_body)) = st.link_error {
                    (err_status, err_body.to_owned())
                } else {
                    (
                        "200 OK",
                        format!(r#"{{"level":"{}","expires":null}}"#, st.link_level),
                    )
                }
            } else if first_line.starts_with("POST /api/guests") {
                let json: serde_json::Value = serde_json::from_str(body_str).unwrap_or_default();
                if let Some(cert_b64) = json["certificate"].as_str()
                    && let Ok(cert_bytes) = Base64UrlUnpadded::decode_vec(cert_b64)
                    && let Ok(cert) = decode::<GuestCertificate>(&cert_bytes)
                {
                    let cert_hash = refmd_protocol::keys::guest_certificate_hash(&cert);
                    let mut st = state.lock().unwrap();
                    st.guest_cert_hash = Some(cert_hash);
                    if st.admitted_certs.insert(cert_hash) {
                        let ws = st.workspace;
                        assert!(
                            st.server.submit(
                                crate::Scope::Workspace(ws),
                                &Submission {
                                    objects: vec![AnyObject::GuestCertificate(cert).to_object()],
                                },
                            ),
                            "LocalServer must admit newly registered GuestCertificate"
                        );
                    }
                }
                ("200 OK", r#"{"token":"guest-token-1"}"#.to_owned())
            } else if first_line.starts_with("PUT /api/guests/workspaces/") {
                state.lock().unwrap().uploaded_chunks.push(first_line);
                ("200 OK", "{}".to_owned())
            } else {
                ("404 Not Found", r#"{"error":"not_found"}"#.to_owned())
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                resp_body.len()
            );
            let _ = socket.write_all(response.as_bytes());
        }
    });
    format!("http://127.0.0.1:{port}")
}

#[test]
fn guest_link_session_syncs_edits_uploads_chunks_reopens_and_handles_errors() {
    use refmd_protocol::authorization::ShareLevel;
    use refmd_protocol::keys::ShareLinkUrl;

    let mut local_server = crate::testing::LocalServer::default();
    let (mut alice, _) = crate::testing::person(&mut local_server);
    let workspace = alice.create_workspace("Shared", 2).unwrap();
    local_server.sync(&mut alice).unwrap();
    let doc = alice
        .create_document(workspace, "Plan", crate::document::KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(workspace, doc, "Initial text", 4)
        .unwrap();
    local_server.sync(&mut alice).unwrap();
    let link = alice
        .create_share_link(workspace, doc, ShareLevel::Edit, None, 5)
        .unwrap();
    local_server.sync(&mut alice).unwrap();

    let state = Arc::new(Mutex::new(GuestMockState {
        server: local_server,
        link_level: "edit",
        link_error: None,
        submit_reject: None,
        send_removed: false,
        uploaded_chunks: Vec::new(),
        guest_cert_hash: None,
        admitted_certs: std::collections::BTreeSet::new(),
        workspace,
        link,
    }));
    let origin = spawn_guest_mock_server(state.clone());
    let share_url_str = alice
        .share_link_url(workspace, link, &origin)
        .unwrap()
        .unwrap();
    let share_url = ShareLinkUrl::parse(&share_url_str).unwrap();

    block_on(async {
        // 1. Ephemeral in-memory guest session: open, catch up, edit, attach chunk, sync!
        let mut mem_session = guest::GuestLinkSession::open_in_memory(&share_url)
            .await
            .unwrap();
        assert_eq!(mem_session.origin(), origin);
        mem_session.sync(Duration::from_secs(30)).await.unwrap();
        assert_eq!(
            mem_session.engine().document_text(doc).unwrap(),
            "Initial text"
        );

        mem_session
            .engine_mut()
            .set_document_text(doc, "Edited by guest", 10)
            .unwrap();
        let (_att, _path) = mem_session
            .engine_mut()
            .add_named_attachment(doc, "hello.txt", b"guest attachment", 11)
            .unwrap();
        mem_session.sync(Duration::from_secs(30)).await.unwrap();
        assert_eq!(state.lock().unwrap().uploaded_chunks.len(), 1);

        // Alice syncs from the mock server and sees the guest's edit.
        state.lock().unwrap().server.sync(&mut alice).unwrap();
        assert_eq!(
            alice.document_text(workspace, doc).unwrap(),
            "Edited by guest"
        );

        // 2. Retryable rejection keeps the item in the outbox and converges once
        //    cleared; permanent submit rejection clears the blocked outbox item
        //    and surfaces the refusal directly without masking it behind a retry.
        state.lock().unwrap().submit_reject = Some("rate_limited");
        mem_session
            .engine_mut()
            .set_document_text(doc, "Rate limited edit", 12)
            .unwrap();
        let err = mem_session.sync(Duration::from_secs(30)).await.unwrap_err();
        assert!(err.contains("rate_limited"), "got: {err}");
        assert!(
            !crate::outbox::pending(
                mem_session.engine().store().connection(),
                crate::Scope::Workspace(workspace),
            )
            .unwrap()
            .is_empty(),
            "retryable rejection must preserve the queued outbox item"
        );
        state.lock().unwrap().submit_reject = None;
        // Now that rate_limited clears, the preserved outbox item flushes cleanly
        // and converges across both member and subsequent guest sessions.
        mem_session.sync(Duration::from_secs(30)).await.unwrap();
        state.lock().unwrap().server.sync(&mut alice).unwrap();
        assert_eq!(
            alice.document_text(workspace, doc).unwrap(),
            "Rate limited edit"
        );

        state.lock().unwrap().submit_reject = Some("forbidden");
        mem_session
            .engine_mut()
            .set_document_text(doc, "Rejected edit", 13)
            .unwrap();
        let forbidden_err = mem_session.sync(Duration::from_secs(30)).await.unwrap_err();
        assert!(forbidden_err.contains("forbidden"), "got: {forbidden_err}");
        assert!(
            crate::outbox::pending(
                mem_session.engine().store().connection(),
                crate::Scope::Workspace(workspace),
            )
            .unwrap()
            .is_empty(),
            "non-retryable rejection must drop the blocked outbox item"
        );
        state.lock().unwrap().submit_reject = None;

        // 3. Persistent open_path: create, reopen, and reject mismatched ShareLinkUrl.
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("guest.db");
        let db_key = DatabaseKey::generate().unwrap();
        let mut disk_session = guest::GuestLinkSession::open_path(&db_path, &db_key, &share_url)
            .await
            .unwrap();
        disk_session.sync(Duration::from_secs(30)).await.unwrap();
        assert_eq!(
            disk_session.engine().document_text(doc).unwrap(),
            "Rate limited edit"
        );
        drop(disk_session);

        // Reopen existing store without re-fetching link_info.
        let reopened = guest::GuestLinkSession::open_path(&db_path, &db_key, &share_url)
            .await
            .unwrap();
        assert_eq!(
            reopened.engine().document_text(doc).unwrap(),
            "Rate limited edit"
        );
        drop(reopened);

        // Mismatched share link URL fails cleanly.
        let mut wrong_url = share_url.clone();
        wrong_url.link = Id([0xEE; 16]);
        let mismatch = guest::GuestLinkSession::open_path(&db_path, &db_key, &wrong_url).await;
        assert!(mismatch.is_err());

        // 4. `removed` event on channel reports turned-off link.
        state.lock().unwrap().send_removed = true;
        let removed_err = mem_session.sync(Duration::from_secs(30)).await.unwrap_err();
        assert!(removed_err.contains("turned off"), "got: {removed_err}");
        state.lock().unwrap().send_removed = false;

        // 5. Link error mapping from POST /api/guests/link.
        state.lock().unwrap().link_error = Some(("410 Gone", r#"{"error":"expired"}"#));
        let expired = guest::GuestLinkSession::open_in_memory(&share_url).await;
        assert!(expired.err().unwrap().contains("expired"));
    })
    .unwrap();
}
