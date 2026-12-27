//! Tests against a running RefMD server, skipped unless they are given one:
//!
//! ```text
//! REFMD_LIVE_SERVER=http://127.0.0.1:4000 \
//!   cargo test -p refmd-engine --test live_server -- --ignored
//! ```
//!
//! Each test registers a new user through the server's sign-in pages,
//! reading the confirmation code from the development server's mailbox
//! (`/dev/mailbox/json`), and so needs a development server with open
//! registration, as CI runs. Against another server, give a user without an
//! account instead: its socket token as `REFMD_LIVE_TOKEN`, or the session
//! cookie of a browser signed in as it as `REFMD_LIVE_COOKIE`.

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
    let Ok(server) = std::env::var("REFMD_LIVE_SERVER") else {
        return;
    };
    let token = match std::env::var("REFMD_LIVE_TOKEN") {
        Ok(token) => token,
        Err(_) => socket_token(&server, &new_user(&server).await).await,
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

/// Signs in through the authorization code flow as a browser signed in as a
/// new user would, creates the account, and checks that the session's loop
/// reports being online and sends a workspace and a document, that trash,
/// restore, and publication requests are accepted.
#[test]
#[ignore = "needs a running server and a signed-in browser session"]
fn signs_in_creates_an_account_and_synchronizes() {
    use refmd_engine::keystore::MemoryKeyStorage;
    use refmd_engine::session::{
        Paths, SessionEvent, SessionOptions, SignIn, SyncStatus, auth, http, resume, run_blocking,
    };

    let Ok(server) = std::env::var("REFMD_LIVE_SERVER") else {
        return;
    };
    let cookie = match std::env::var("REFMD_LIVE_COOKIE") {
        Ok(cookie) => cookie,
        Err(_) => run_blocking(new_user(&server)).unwrap(),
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
    {
        let engine = session.engine().lock().unwrap();
        assert!(engine.scopes_with_outbox().unwrap().is_empty());
        assert_eq!(engine.documents(workspace).unwrap()[0].resource, document);
        assert!(!engine.workspaces().unwrap()[0].pending);
    }

    // Trash and restore travel as requests this device signs.
    session
        .engine()
        .lock()
        .unwrap()
        .trash_document(workspace, document, now())
        .unwrap();
    session.changed();
    for _ in 0..100 {
        if session
            .engine()
            .lock()
            .unwrap()
            .pending_requests()
            .unwrap()
            .is_empty()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        session
            .engine()
            .lock()
            .unwrap()
            .pending_requests()
            .unwrap()
            .is_empty()
    );
    session
        .engine()
        .lock()
        .unwrap()
        .restore_document(workspace, document, now())
        .unwrap();
    session.changed();

    // Publishing signs a request that binds the published text.
    session
        .engine()
        .lock()
        .unwrap()
        .set_document_text(workspace, document, "# Published", now())
        .unwrap();
    session.changed();
    let api = session.api();
    let url = run_blocking(api.publish(workspace, document))
        .unwrap()
        .unwrap();
    assert!(url.contains("/p/"), "{url}");
    run_blocking(api.withdraw(workspace, document))
        .unwrap()
        .unwrap();
    assert!(
        !wait_for(&mut events, &|event| matches!(
            event,
            SessionEvent::Rejected(_)
        )),
        "nothing refused"
    );

    // Each start refreshes the access token, which rotates the refresh
    // token. A client killed while connected must start again with the
    // rotated one: presenting the spent one revokes the authorization.
    drop(session);
    let profile = options.paths.profiles().remove(0);
    let mut first = resume(options.clone(), &profile).unwrap();
    let mut events = first.take_events().unwrap();
    assert!(wait_for(&mut events, &|event| {
        *event == SessionEvent::Status(SyncStatus::Online)
    }));
    // Killed: the session never closes. The server accepts a spent token
    // again for a minute after its rotation, the default of
    // :refresh_token_rotation_grace_seconds, in case the client lost the
    // answer; the client starts again after that.
    std::mem::forget(first);
    std::thread::sleep(Duration::from_secs(65));
    let mut again = resume(options.clone(), &profile).unwrap();
    let mut events = again.take_events().unwrap();
    assert!(
        wait_for(&mut events, &|event| {
            *event == SessionEvent::Status(SyncStatus::Online)
        }),
        "online again after a restart while connected"
    );
}

#[test]
#[ignore = "needs a running server"]
fn a_user_who_lost_every_device_starts_over_with_a_new_account() {
    use refmd_engine::keystore::MemoryKeyStorage;
    use refmd_engine::session::{
        Paths, SessionEvent, SessionOptions, SignIn, SignedIn, SyncStatus, auth, http, run_blocking,
    };

    let Ok(server) = std::env::var("REFMD_LIVE_SERVER") else {
        return;
    };
    let (cookie, email) = run_blocking(new_named_user(&server)).unwrap();
    let owner_cookie = run_blocking(new_user(&server)).unwrap();
    // A device of its own: a directory and a key store, signed in through
    // the browser session of `cookie`.
    let device = |directory: &tempfile::TempDir, cookie: &str| -> (SessionOptions, SignedIn) {
        let options = SessionOptions {
            paths: Paths::at(directory.path()),
            keys: Arc::new(MemoryKeyStorage::default()),
            client: auth::DESKTOP_CLIENT,
        };
        let sign_in = SignIn::begin(options.clone(), Server::parse(&server).unwrap()).unwrap();
        let url = url::Url::parse(sign_in.url()).unwrap();
        let location = run_blocking(location(&url, cookie)).unwrap();
        run_blocking(async {
            let callback = url::Url::parse(&location).unwrap();
            http::request("GET", &callback, &[], None).await.unwrap();
        })
        .unwrap();
        let signed_in = run_blocking(sign_in.finish()).unwrap().unwrap();
        (options, signed_in)
    };
    let online =
        |events: &mut refmd_engine::session::tokio_mpsc::UnboundedReceiver<SessionEvent>| {
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            while std::time::Instant::now() < deadline {
                match events.try_recv() {
                    Ok(SessionEvent::Status(SyncStatus::Online)) => return true,
                    Ok(_) => {}
                    Err(_) => std::thread::sleep(Duration::from_millis(50)),
                }
            }
            false
        };

    // The first device creates the account, then is lost with the recovery
    // key.
    let first_directory = tempfile::tempdir().unwrap();
    let (_, signed_in) = device(&first_directory, &cookie);
    let (mut first, _lost_key) = signed_in.create_account(now()).unwrap();
    let previous = first.account();
    let mut events = first.take_events().unwrap();
    assert!(online(&mut events));

    // Another user owns a workspace and adds the user to it.
    let owner_directory = tempfile::tempdir().unwrap();
    let (_, signed_in) = device(&owner_directory, &owner_cookie);
    let (mut owner, _) = signed_in.create_account(now()).unwrap();
    let mut owner_events = owner.take_events().unwrap();
    assert!(online(&mut owner_events));
    let team = owner
        .engine()
        .lock()
        .unwrap()
        .create_workspace("Team", now())
        .unwrap();
    owner.changed();
    let settle = |session: &refmd_engine::session::Session| {
        for _ in 0..200 {
            if session
                .engine()
                .lock()
                .unwrap()
                .scopes_with_outbox()
                .unwrap()
                .is_empty()
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("the outbox was not sent");
    };
    // Until the server's copy of the creation is taken in, the workspace
    // can be absent for a moment.
    let stored = |session: &refmd_engine::session::Session, workspace: refmd_engine::Id| {
        for _ in 0..200 {
            let held = session
                .engine()
                .lock()
                .unwrap()
                .workspaces()
                .unwrap()
                .iter()
                .any(|summary| summary.workspace == workspace && !summary.pending);
            if held {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("the workspace was not stored");
    };
    settle(&owner);
    stored(&owner, team);
    let editor = owner
        .engine()
        .lock()
        .unwrap()
        .roles(team)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    let add = |owner: &refmd_engine::session::Session, expected: refmd_engine::Id| {
        let api = owner.api();
        let found = run_blocking(api.invite(&email, team, editor))
            .unwrap()
            .unwrap();
        assert_eq!(
            found,
            refmd_engine::session::api::Invited::Account(expected)
        );
        let mut engine = owner.engine().lock().unwrap();
        let previous = engine.other_account_for_email(&email, expected);
        engine
            .change_members(
                team,
                refmd_engine::Intent::AddMember {
                    account: expected,
                    role: editor,
                },
                now(),
            )
            .unwrap();
        engine.remember_member_email(expected, &email).unwrap();
        drop(engine);
        owner.changed();
        settle(owner);
        previous
    };
    assert_eq!(add(&owner, previous), None, "a first addition");

    // The user's only device and recovery key are lost.
    drop(first);
    drop(first_directory);

    // A new device signs in, finds the account it cannot join, and starts
    // over: the user is bound to a new account.
    let second_directory = tempfile::tempdir().unwrap();
    let (_, signed_in) = device(&second_directory, &cookie);
    assert_eq!(signed_in.account(), Some(previous));
    let waiting = signed_in.add_this_device().unwrap();
    let (mut session, recovery_key) = waiting
        .reset_account("Alice", "Personal", None, now())
        .unwrap();
    assert_eq!(recovery_key.split('-').count(), 14);
    let account = session.account();
    assert_ne!(account, previous);
    let mut events = session.take_events().unwrap();
    assert!(online(&mut events), "the new account is bound and online");
    // Bound to the user, it no longer claims the binding.
    let reset_flag = session.engine().lock().unwrap().account_reset();
    assert!(!reset_flag);
    let workspace = session
        .engine()
        .lock()
        .unwrap()
        .create_workspace("Again", now())
        .unwrap();
    session.changed();
    // It works like any account: the workspace is stored.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut stored = false;
    while std::time::Instant::now() < deadline && !stored {
        if let Ok(SessionEvent::Changed(changes)) = events.try_recv()
            && changes.workspaces.contains(&workspace)
        {
            stored = session
                .engine()
                .lock()
                .unwrap()
                .workspaces()
                .unwrap()
                .iter()
                .any(|summary| summary.workspace == workspace && !summary.pending);
        } else {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    assert!(stored, "the new account's workspace is stored");

    // The owner adds the user again: the address now belongs to another
    // account, which the owner's device notices as an identity change, and
    // the new account becomes a member.
    assert_eq!(add(&owner, account), Some(previous), "an identity change");
    assert!(
        owner
            .engine()
            .lock()
            .unwrap()
            .workspace(&team)
            .unwrap()
            .current_state()
            .members
            .contains_key(&account)
    );
    assert!(!owner.engine().lock().unwrap().identity_verified(account));
}

/// The `Location` header of the redirect to the loopback address: after the
/// consent page, when the server asks for consent, by approving it.
async fn location(url: &url::Url, cookie: &str) -> String {
    let mut url = url.clone();
    let (headers, body) = loop {
        let (status, headers, body) = raw_get(&url, cookie).await;
        if status == 200 {
            break (headers, body);
        }
        let next = url
            .join(&header(&headers, "location").expect("a redirect"))
            .unwrap();
        if next.path() == "/oauth/callback" {
            return next.to_string();
        }
        url = next;
    };
    let url = &url;
    // The consent page: approve with its first form.
    // The value of the first input named `name`, whatever the order of its
    // attributes.
    let field = |name: &str| -> String {
        let marker = format!("name=\"{name}\"");
        let at = body.find(&marker).expect("a consent field");
        let tag_start = body[..at].rfind('<').unwrap();
        let tag_end = body[at..].find('>').unwrap() + at;
        let tag = &body[tag_start..tag_end];
        let start = tag.find("value=\"").expect("a value") + 7;
        let end = tag[start..].find('"').unwrap() + start;
        tag[start..end].replace("&amp;", "&")
    };
    let csrf = field("_csrf_token");
    let form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("_csrf_token", &csrf)
        .append_pair("digest", &field("digest"))
        .append_pair("return_to", &field("return_to"))
        .append_pair("decision", "approve")
        .finish();
    let cookie = header(&headers, "set-cookie")
        .map(|value| value.split(';').next().unwrap_or("").to_owned())
        .unwrap_or_else(|| cookie.to_owned());
    let consent = url.join("/oauth/consent").unwrap();
    let (status, headers, _) = raw_request(&consent, &cookie, "POST", Some(&form)).await;
    assert_eq!(status, 302, "consent");
    let next = url.join(&header(&headers, "location").unwrap()).unwrap();
    if next.host_str() == Some("127.0.0.1") && next.path() == "/oauth/callback" {
        return next.to_string();
    }
    // The decision is in the session cookie the consent response sets.
    let cookie = header(&headers, "set-cookie")
        .map(|value| value.split(';').next().unwrap_or("").to_owned())
        .unwrap_or(cookie);
    let (_, headers, _) = raw_get(&next, &cookie).await;
    header(&headers, "location").expect("a redirect to the loopback address")
}

/// Registers a new user with a password through the sign-in pages, confirms
/// its address with the code the development server's mailbox shows, and
/// returns the session cookie of the browser it signed in.
async fn new_user(server: &str) -> String {
    new_named_user(server).await.0
}

/// A new confirmed user, as its session cookie and its email address.
async fn new_named_user(server: &str) -> (String, String) {
    let base = url::Url::parse(server).unwrap();
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).unwrap();
    let suffix: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let email = format!("live-{suffix}@example.com");
    let password = "correct horse battery staple";

    let login = base.join("/register").unwrap();
    let (status, headers, body) = raw_get(&login, "").await;
    assert_eq!(status, 200, "the registration page");
    let mut cookie = session_cookie(&headers, "");
    let form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("_csrf_token", &field(&body, "/register", "_csrf_token"))
        .append_pair("email", &email)
        .append_pair("password", password)
        .append_pair("password_confirmation", password)
        .finish();
    let register = base.join("/register").unwrap();
    let (status, headers, _) = raw_request(&register, &cookie, "POST", Some(&form)).await;
    assert_eq!(status, 302, "registration");
    cookie = session_cookie(&headers, &cookie);

    // The confirmation email, in the development server's mailbox.
    let mailbox = base.join("/dev/mailbox/json").unwrap();
    let mut code = None;
    for _ in 0..50 {
        let (status, _, body) = raw_get(&mailbox, "").await;
        assert_eq!(status, 200, "the development mailbox at {mailbox}");
        let mails: serde_json::Value = serde_json::from_str(&body).unwrap();
        code = mails["data"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|mail| mail["to"].to_string().contains(&email))
            .and_then(|mail| mail["text_body"].as_str())
            .and_then(|text| {
                text.split(|c: char| !c.is_ascii_digit())
                    .find(|digits| digits.len() >= 6)
                    .map(str::to_owned)
            });
        if code.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let code = code.expect("a confirmation code");

    let page = base
        .join(&format!("/login/code?email={}", url_encode(&email)))
        .unwrap();
    let (status, headers, body) = raw_get(&page, &cookie).await;
    assert_eq!(status, 200, "the login code page");
    cookie = session_cookie(&headers, &cookie);
    let form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("_csrf_token", &field(&body, "/login/code", "_csrf_token"))
        .append_pair("email", &email)
        .append_pair("code", &code)
        .finish();
    let confirm = base.join("/login/code").unwrap();
    let (status, headers, _) = raw_request(&confirm, &cookie, "POST", Some(&form)).await;
    assert_eq!(status, 302, "confirmation");
    (session_cookie(&headers, &cookie), email)
}

/// A socket token for the user signed in with `cookie`.
async fn socket_token(server: &str, cookie: &str) -> String {
    let url = url::Url::parse(server)
        .unwrap()
        .join("/api/socket-token")
        .unwrap();
    let (status, _, body) = raw_request(&url, cookie, "POST", None).await;
    assert_eq!(status, 200, "a socket token: {body}");
    let answer: serde_json::Value = serde_json::from_str(&body).unwrap();
    answer["token"].as_str().unwrap().to_owned()
}

/// The session cookie a response sets, or `previous`.
fn session_cookie(headers: &str, previous: &str) -> String {
    header(headers, "set-cookie")
        .map(|value| value.split(';').next().unwrap_or("").to_owned())
        .unwrap_or_else(|| previous.to_owned())
}

/// The value of the input named `name` in the form posting to `action`.
fn field(body: &str, action: &str, name: &str) -> String {
    let form = body
        .find(&format!("action=\"{action}\""))
        .unwrap_or_else(|| panic!("a form posting to {action}"));
    let body = &body[form..];
    let marker = format!("name=\"{name}\"");
    let at = body.find(&marker).expect("the field");
    let tag_start = body[..at].rfind('<').unwrap();
    let tag_end = body[at..].find('>').unwrap() + at;
    let tag = &body[tag_start..tag_end];
    let start = tag.find("value=\"").expect("a value") + 7;
    let end = tag[start..].find('"').unwrap() + start;
    tag[start..end].replace("&amp;", "&")
}

fn url_encode(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

fn header(headers: &str, name: &str) -> Option<String> {
    headers.lines().find_map(|line| {
        line.split_once(':')
            .filter(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim().to_owned())
    })
}

async fn raw_get(url: &url::Url, cookie: &str) -> (u16, String, String) {
    raw_request(url, cookie, "GET", None).await
}

async fn raw_request(
    url: &url::Url,
    cookie: &str,
    method: &str,
    form: Option<&str>,
) -> (u16, String, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let host = url.host_str().unwrap().trim_matches(['[', ']']).to_owned();
    let port = url.port_or_known_default().unwrap();
    let tcp = tokio::net::TcpStream::connect((host.as_str(), port))
        .await
        .unwrap();
    let body = form.unwrap_or("");
    let target = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    };
    let content_type_header = if form.is_some() {
        "Content-Type: application/x-www-form-urlencoded\r\n"
    } else {
        ""
    };
    let request = format!(
        "{method} {target} HTTP/1.1\r\nHost: {host}:{port}\r\nCookie: {cookie}\r\n{content_type_header}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut raw = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    if url.scheme() == "https" {
        let name = rustls::pki_types::ServerName::try_from(host).unwrap();
        let connector = tokio_rustls::TlsConnector::from(refmd_engine::session::http::server_tls());
        let mut tls = connector.connect(name, tcp).await.unwrap();
        tls.write_all(request.as_bytes()).await.unwrap();
        tls.flush().await.unwrap();
        loop {
            match tls.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => raw.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(e) => panic!("tls read: {e}"),
            }
        }
    } else {
        let mut socket = tcp;
        socket.write_all(request.as_bytes()).await.unwrap();
        socket.flush().await.unwrap();
        socket.read_to_end(&mut raw).await.unwrap();
    }
    let response = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = response.split_once("\r\n\r\n").unwrap_or((&response, ""));
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|status| status.parse().ok())
        .unwrap_or(0);
    (status, head.to_owned(), body.to_owned())
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs a running server"]
async fn guest_link_session_and_cli_work_against_live_server() {
    use refmd_engine::session::guest::GuestLinkSession;
    use refmd_engine::session::http;
    use refmd_protocol::authorization::ShareLevel;
    use refmd_protocol::keys::ShareLinkUrl;

    let Ok(server) = std::env::var("REFMD_LIVE_SERVER") else {
        return;
    };
    let parsed_server = Server::parse(&server).unwrap();
    let origin = parsed_server.origin();
    let use_tls = origin.starts_with("https://");

    // 1. Register a fresh user via the dev server's registration + mailbox flow.
    let token = socket_token(&origin, &new_user(&origin).await).await;

    // 2. Create account, workspace, document, and edit-level share link as a member.
    let engine = Arc::new(Mutex::new(
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap(),
    ));
    let account = engine
        .lock()
        .unwrap()
        .create_account(now())
        .unwrap()
        .account;
    let tls = use_tls.then(http::server_tls);
    let tok_arc = Arc::new(token.clone());
    let loader: refmd_engine::client::TokenLoader = {
        let tok = tok_arc.clone();
        Arc::new(move || {
            let tok = tok.clone();
            Box::pin(async move { Ok((*tok).clone()) })
        })
    };
    let client = Client::connect_with(
        &parsed_server.socket_url(),
        loader.clone(),
        tls.clone(),
        engine.clone(),
    )
    .await
    .unwrap();
    let acc_scope = client.join(Scope::Account(account)).await.unwrap();
    let sent = client.flush(&acc_scope).await.unwrap();
    assert!(matches!(sent.as_slice(), [Sent::Stored(_)]), "{sent:?}");
    client.shutdown().await.unwrap();

    // Reconnect so the socket token binds to the new account.
    let client = Client::connect_with(&parsed_server.socket_url(), loader, tls, engine.clone())
        .await
        .unwrap();
    let mut acc_scope = client.join(Scope::Account(account)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), acc_scope.caught_up())
        .await
        .unwrap();

    let workspace = engine
        .lock()
        .unwrap()
        .create_workspace("Live Share Test", now())
        .unwrap();
    let acc_sent = client.flush(&acc_scope).await.unwrap();
    assert!(
        acc_sent.iter().all(|s| matches!(s, Sent::Stored(_))),
        "{acc_sent:?}"
    );
    let mut ws_scope = client.join(Scope::Workspace(workspace)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), ws_scope.caught_up())
        .await
        .unwrap();
    assert!(!client.flush(&ws_scope).await.unwrap().is_empty());

    let doc = engine
        .lock()
        .unwrap()
        .create_document(workspace, "Agent Doc", KIND_MARKDOWN, None, now())
        .unwrap();
    engine
        .lock()
        .unwrap()
        .set_document_text(
            workspace,
            doc,
            "# Hello\n\nOriginal line from member.\n",
            now(),
        )
        .unwrap();
    let link_id = engine
        .lock()
        .unwrap()
        .create_share_link_with(
            workspace,
            doc,
            ShareLevel::Edit,
            refmd_engine::LinkOptions {
                expires: None,
                guest_limit: Some(1),
                invitee_name: None,
            },
            now(),
        )
        .unwrap();
    let sent = client.flush(&ws_scope).await.unwrap();
    assert!(
        !sent.is_empty(),
        "expected workspace submissions to be stored"
    );

    let host = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
        .unwrap();
    let share_url = engine
        .lock()
        .unwrap()
        .share_link_url(workspace, link_id, host)
        .unwrap()
        .expect("share link url");
    let share_url = if use_tls {
        (*share_url).clone()
    } else {
        share_url.replacen("https://", "http://", 1)
    };

    // 3. Test GuestLinkSession directly (open_path -> sync -> read -> comment -> edit -> sync).
    let dir = tempfile::tempdir().unwrap();
    let parsed_link = ShareLinkUrl::parse(&share_url).unwrap();
    let db_key = DatabaseKey::generate().unwrap();
    let db_path = dir.path().join("guest.sqlite");
    let mut guest = GuestLinkSession::open_path(&db_path, &db_key, &parsed_link)
        .await
        .unwrap();
    guest.sync(Duration::from_secs(15)).await.unwrap();
    let docs = guest.engine().documents().unwrap();
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].title, "Agent Doc");
    assert_eq!(
        guest.engine().document_text(doc).unwrap(),
        "# Hello\n\nOriginal line from member.\n"
    );

    guest
        .engine_mut()
        .set_display_name("AI Agent", now())
        .unwrap();
    guest
        .engine_mut()
        .post_comment(doc, None, None, "Looks good from CLI guest.", now())
        .unwrap();
    guest
        .engine_mut()
        .set_document_text(doc, "# Hello\n\nEdited by AI guest.\n", now())
        .unwrap();
    guest.sync(Duration::from_secs(15)).await.unwrap();

    // 4. Verify member receives the guest's edit and comment over live sync.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if engine
            .lock()
            .unwrap()
            .document_text(workspace, doc)
            .unwrap()
            == "# Hello\n\nEdited by AI guest.\n"
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "member did not receive guest edit in time"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let threads = engine.lock().unwrap().comments(workspace, doc).unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].comments[0].text, "Looks good from CLI guest.");

    // 5. If REFMD_CLI_BIN is set, also test the actual `refmd share` binary on a second link.
    if let Ok(cli_bin) = std::env::var("REFMD_CLI_BIN") {
        let cli_link = engine
            .lock()
            .unwrap()
            .create_share_link_with(
                workspace,
                doc,
                ShareLevel::Edit,
                refmd_engine::LinkOptions {
                    expires: None,
                    guest_limit: Some(1),
                    invitee_name: None,
                },
                now(),
            )
            .unwrap();
        let sent = client.flush(&ws_scope).await.unwrap();
        assert!(
            !sent
                .iter()
                .any(|s| matches!(s, refmd_engine::session::client::Sent::Rejected(_))),
            "unexpected rejection flushing share link: {sent:?}"
        );
        let cli_url = engine
            .lock()
            .unwrap()
            .share_link_url(workspace, cli_link, host)
            .unwrap()
            .unwrap();
        let cli_url = if use_tls {
            (*cli_url).clone()
        } else {
            cli_url.replacen("https://", "http://", 1)
        };
        let cli_dir = tempfile::tempdir().unwrap();
        let run_cli = |args: &[&str]| {
            let out = std::process::Command::new(&cli_bin)
                .arg("--data-dir")
                .arg(cli_dir.path())
                .arg("share")
                .args(args)
                .env("REFMD_SHARE_LINK", &cli_url)
                .output()
                .expect("spawn refmd cli");
            assert!(
                out.status.success(),
                "refmd share {:?} failed:\nstdout: {}\nstderr: {}",
                args,
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap()
        };

        let info = run_cli(&["info", "--json"]);
        assert!(info.contains("\"level\":\"edit\""), "{info}");
        let read = run_cli(&["read"]);
        assert!(read.contains("Edited by AI guest."), "{read}");
        let _ = run_cli(&[
            "edit",
            "--old",
            "Edited by AI guest.",
            "--new",
            "Edited by refmd CLI binary.",
            "--name",
            "CLI Tester",
        ]);
        let _ = run_cli(&["comment", "Comment from refmd CLI binary."]);
        let comments_out = run_cli(&["comments"]);
        assert!(
            comments_out.contains("Comment from refmd CLI binary."),
            "{comments_out}"
        );

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            if engine
                .lock()
                .unwrap()
                .document_text(workspace, doc)
                .unwrap()
                == "# Hello\n\nEdited by refmd CLI binary.\n"
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "member did not receive CLI edit in time"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    client.shutdown().await.unwrap();
}
