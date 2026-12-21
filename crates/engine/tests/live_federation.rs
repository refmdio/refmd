//! Live two-server decentralized federation integration test.
//!
//! Exercises the real cross-server S2S lifecycle against two independently
//! running Phoenix servers (`REFMD_LIVE_SERVER_A` and `REFMD_LIVE_SERVER_B`,
//! e.g. `http://alpha.localhost:4101` and `http://beta.localhost:4102`):
//!
//! 1. Server discovery (`/.well-known/refmd/server`, `/_refmd/key/v1/server`, `/api/server`).
//! 2. Account creation + handle claiming (`@alice:alpha...`, `@bob:beta...`) with signed `HomeServerRecord`.
//! 3. Cross-server S2S handle lookup with cryptographic `AccountLog.home_server()` verification.
//! 4. Stage-1 `FederatedInvite` with HPKE workspace-name preview decryption on Server B.
//! 5. Stage-2 `AcceptInvite` S2S join, backfill, and automatic `WorkspaceKeyDeliveryV2`.
//! 6. Bidirectional cross-server encrypted CRDT document sync (`Server B -> Server A` and `Server A -> Server B`).
//! 7. Cross-server member removal with workspace-key rotation and removal proof enforcement.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64ct::{Base64UrlUnpadded, Encoding};
use refmd_engine::document::KIND_MARKDOWN;
use refmd_engine::keystore::MemoryKeyStorage;
use refmd_engine::session::{
    Paths, Server, Session, SessionEvent, SessionOptions, SignIn, SyncStatus, auth, http,
    run_blocking,
};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn wait_until<F: FnMut() -> bool>(timeout: Duration, mut check: F, msg: &str) {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if check() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for: {msg}");
}

fn settle_outbox(session: &Session, label: &str) {
    wait_until(
        Duration::from_secs(20),
        || {
            session
                .engine()
                .lock()
                .unwrap()
                .scopes_with_outbox()
                .unwrap()
                .is_empty()
        },
        &format!("{label} outbox empty"),
    );
}

fn create_user_session(
    server_url: &str,
    dir: &tempfile::TempDir,
) -> (
    Session,
    refmd_engine::session::tokio_mpsc::UnboundedReceiver<SessionEvent>,
    String,
) {
    let (cookie, email) = run_blocking(new_named_user(server_url)).unwrap();
    let options = SessionOptions {
        paths: Paths::at(dir.path()),
        keys: Arc::new(MemoryKeyStorage::default()),
        client: auth::DESKTOP_CLIENT,
    };
    let sign_in = SignIn::begin(options, Server::parse(server_url).unwrap()).unwrap();
    let url = url::Url::parse(sign_in.url()).unwrap();
    let loc = run_blocking(location(&url, &cookie)).unwrap();
    run_blocking(async {
        let callback = url::Url::parse(&loc).unwrap();
        let resp = http::request("GET", &callback, &[], None).await.unwrap();
        assert_eq!(resp.status, 200, "oauth callback");
    })
    .unwrap();
    let signed_in = run_blocking(sign_in.finish()).unwrap().unwrap();
    let (mut session, _recovery) = signed_in.create_account(now()).unwrap();
    let mut events = session.take_events().unwrap();
    wait_until(
        Duration::from_secs(20),
        || loop {
            match events.try_recv() {
                Ok(SessionEvent::Status(SyncStatus::Online)) => return true,
                Ok(_) => {}
                Err(_) => return false,
            }
        },
        &format!("session online on {server_url}"),
    );
    settle_outbox(&session, server_url);
    (session, events, email)
}

#[test]
#[ignore = "needs two running federated servers"]
fn two_server_federated_invite_sync_and_removal() {
    let Ok(server_a) = std::env::var("REFMD_LIVE_SERVER_A") else {
        return;
    };
    let Ok(server_b) = std::env::var("REFMD_LIVE_SERVER_B") else {
        return;
    };

    // 1. Verify federation discovery & server info on both live servers.
    for url in [&server_a, &server_b] {
        let base = url::Url::parse(url).unwrap();
        let (st, _, body) = run_blocking(raw_get(&base.join("/api/server").unwrap(), "")).unwrap();
        assert_eq!(st, 200, "/api/server on {url}");
        let info: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(info["federation_enabled"], true, "{url}: {info}");
        let caps: Vec<&str> = info["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(caps.contains(&"dag_v2"), "{url} missing dag_v2: {caps:?}");
        assert!(
            caps.contains(&"federation_v1"),
            "{url} missing federation_v1: {caps:?}"
        );

        let (wk_st, _, wk_body) = run_blocking(raw_get(
            &base.join("/.well-known/refmd/server").unwrap(),
            "",
        ))
        .unwrap();
        assert_eq!(wk_st, 200, "/.well-known/refmd/server on {url}: {wk_body}");

        let (key_st, _, key_body) =
            run_blocking(raw_get(&base.join("/_refmd/key/v1/server").unwrap(), "")).unwrap();
        assert_eq!(key_st, 200, "/_refmd/key/v1/server on {url}: {key_body}");
    }

    // 2. Register Alice on Server A and Bob on Server B.
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let (alice, _alice_events, _alice_email) = create_user_session(&server_a, &dir_a);
    let (bob, _bob_events, _bob_email) = create_user_session(&server_b, &dir_b);

    // 3. Claim federated handles on each homeserver and sync HomeServerRecord.
    let mut rnd = [0u8; 4];
    getrandom::fill(&mut rnd).unwrap();
    let suffix: String = rnd.iter().map(|b| format!("{b:02x}")).collect();
    let alice_local = format!("alice_{suffix}");
    let bob_local = format!("bob_{suffix}");

    let alice_handle = run_blocking(alice.api().claim_handle(&alice_local))
        .unwrap()
        .expect("alice claim_handle");
    alice.changed();
    settle_outbox(&alice, "alice home_server");
    eprintln!("[fed-e2e] Alice claimed handle: {alice_handle}");

    let bob_handle = run_blocking(bob.api().claim_handle(&bob_local))
        .unwrap()
        .expect("bob claim_handle");
    bob.changed();
    settle_outbox(&bob, "bob home_server");
    eprintln!("[fed-e2e] Bob claimed handle: {bob_handle}");

    // 4. Alice creates a native v2 workspace + document on Server A.
    let workspace = alice
        .engine()
        .lock()
        .unwrap()
        .create_workspace("Cross-Server Alpha", now())
        .unwrap();
    alice.changed();
    settle_outbox(&alice, "alice create workspace");
    wait_until(
        Duration::from_secs(20),
        || {
            alice
                .engine()
                .lock()
                .unwrap()
                .workspace(&workspace)
                .is_some_and(|v| v.is_v2())
        },
        "alice workspace stored as v2",
    );

    let doc = alice
        .engine()
        .lock()
        .unwrap()
        .create_document(workspace, "Federation Plan", KIND_MARKDOWN, None, now())
        .unwrap();
    alice
        .engine()
        .lock()
        .unwrap()
        .set_document_text(workspace, doc, "# Initial from Alpha\n", now())
        .unwrap();
    alice.changed();
    settle_outbox(&alice, "alice create doc");
    eprintln!("[fed-e2e] Alice created v2 workspace & doc");

    // 5. Alice resolves Bob's handle over real S2S HTTP and sends Stage-1 FederatedInvite.
    let (bob_account, bob_server) = run_blocking(alice.api().lookup_handle(&bob_handle, workspace))
        .unwrap()
        .expect("S2S lookup_handle")
        .expect("bob handle found");
    assert_eq!(bob_account, bob.account());
    eprintln!("[fed-e2e] S2S handle lookup verified: {bob_handle} -> {bob_server}");

    let editor_role = alice
        .engine()
        .lock()
        .unwrap()
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .expect("Editor role")
        .0;

    let raw_invite = {
        let engine = alice.engine().lock().unwrap();
        let bob_log = engine
            .account_log(&bob_account)
            .expect("bob account log ingested")
            .clone();
        let heads = engine.workspace(&workspace).unwrap().dag().current_heads();
        let created = now();
        let invite = engine
            .create_federated_invite(refmd_engine::federation::FederatedInviteParams {
                workspace,
                invitee_account: bob_account,
                invitee_log: &bob_log,
                invitee_home_server: Some(&bob_server),
                role: editor_role,
                workspace_name_preview: "Cross-Server Alpha",
                authorization: heads,
                expires: created + 24 * 60 * 60 * 1000,
                created,
            })
            .expect("sign federated invite");
        refmd_protocol::wire::encode(&invite)
    };
    run_blocking(
        alice
            .api()
            .send_federated_invite(workspace, &bob_server, &raw_invite),
    )
    .unwrap()
    .expect("send_federated_invite over S2S");
    eprintln!("[fed-e2e] Stage-1 FederatedInvite delivered Server A -> Server B");

    // 6. Bob sees the pending invite on Server B with HPKE-decrypted workspace name preview, then accepts.
    let mut received_invite = None;
    let workspace_b64 = Base64UrlUnpadded::encode_string(&workspace.0);
    wait_until(
        Duration::from_secs(20),
        || {
            let list = run_blocking(bob.api().list_federated_invites())
                .unwrap()
                .expect("list_federated_invites");
            if let Some(item) = list.into_iter().find(|i| i.workspace == workspace_b64) {
                received_invite = Some(item);
                true
            } else {
                false
            }
        },
        "bob receives Stage-1 federated invite on Server B",
    );
    let invite_item = received_invite.unwrap();
    assert_eq!(
        invite_item.preview_name.as_deref(),
        Some("Cross-Server Alpha"),
        "HPKE workspace preview must decrypt on Bob's client"
    );
    eprintln!(
        "[fed-e2e] Bob decrypted HPKE preview: {:?}",
        invite_item.preview_name
    );

    let joined_ws = run_blocking(
        bob.api()
            .accept_federated_invite_b64(&invite_item.id, &invite_item.invite),
    )
    .unwrap()
    .expect("Stage-2 accept_federated_invite_b64");
    assert_eq!(joined_ws, workspace);
    bob.changed();
    eprintln!("[fed-e2e] Stage-2 AcceptInvite relayed Server B -> Server A");

    // 7. Alice observes Bob's membership and delivers WorkspaceKeyDeliveryV2 -> S2S -> Server B;
    //    Bob joins the workspace on Server B and decrypts Alice's document!
    wait_until(
        Duration::from_secs(30),
        || {
            let has_bob = alice
                .engine()
                .lock()
                .unwrap()
                .workspace(&workspace)
                .is_some_and(|v| v.current_state().members.contains_key(&bob_account));
            if has_bob {
                alice.changed();
            }
            has_bob
        },
        "alice sees bob as member after AcceptInvite",
    );
    eprintln!("[fed-e2e] Alice observed Bob's AcceptInvite; waiting for Bob to receive keys + doc");

    wait_until(
        Duration::from_secs(30),
        || {
            let engine = bob.engine().lock().unwrap();
            engine
                .document_text(workspace, doc)
                .ok()
                .is_some_and(|t| t == "# Initial from Alpha\n")
        },
        "bob receives federated workspace keys and decrypts Alice's document",
    );
    eprintln!("[fed-e2e] Bob decrypted Alice's document across servers!");

    // 8. Bidirectional cross-server editing: Bob -> Server B -> S2S -> Server A -> Alice.
    bob.engine()
        .lock()
        .unwrap()
        .set_document_text(
            workspace,
            doc,
            "# Initial from Alpha\n\nEdited from Beta by Bob.\n",
            now(),
        )
        .unwrap();
    bob.changed();
    settle_outbox(&bob, "bob cross-server edit");

    wait_until(
        Duration::from_secs(30),
        || {
            alice
                .engine()
                .lock()
                .unwrap()
                .document_text(workspace, doc)
                .ok()
                .is_some_and(|t| t.contains("Edited from Beta by Bob."))
        },
        "alice receives Bob's cross-server edit",
    );
    eprintln!("[fed-e2e] Alice received Bob's edit across servers (B -> A)!");

    // Alice -> Server A -> S2S -> Server B -> Bob.
    alice
        .engine()
        .lock()
        .unwrap()
        .set_document_text(
            workspace,
            doc,
            "# Initial from Alpha\n\nEdited from Beta by Bob.\nConfirmed from Alpha by Alice.\n",
            now(),
        )
        .unwrap();
    alice.changed();
    settle_outbox(&alice, "alice cross-server edit");

    wait_until(
        Duration::from_secs(30),
        || {
            bob.engine()
                .lock()
                .unwrap()
                .document_text(workspace, doc)
                .ok()
                .is_some_and(|t| t.contains("Confirmed from Alpha by Alice."))
        },
        "bob receives Alice's cross-server edit",
    );
    eprintln!("[fed-e2e] Bob received Alice's edit across servers (A -> B)!");

    // 8b. Cross-server display name + comment thread (B -> A -> B).
    bob.engine()
        .lock()
        .unwrap()
        .set_display_name("Bob on Beta", now())
        .unwrap();
    let bob_comment = bob
        .engine()
        .lock()
        .unwrap()
        .post_comment(workspace, doc, None, Some(0..10), "Hello from Beta", now())
        .unwrap();
    bob.changed();
    settle_outbox(&bob, "bob cross-server display name and comment");

    wait_until(
        Duration::from_secs(30),
        || {
            let engine = alice.engine().lock().unwrap();
            let name_ok = engine.person_name(bob_account).as_deref() == Some("Bob on Beta");
            let comment_ok = engine.comments(workspace, doc).ok().is_some_and(|threads| {
                threads.iter().any(|t| {
                    t.comments
                        .iter()
                        .any(|c| c.comment == bob_comment && c.text == "Hello from Beta")
                })
            });
            name_ok && comment_ok
        },
        "alice receives Bob's cross-server display name and comment",
    );
    eprintln!("[fed-e2e] Cross-server display name + comment verified (B -> A)!");

    // 9. Cross-server member removal & forward secrecy.
    alice
        .engine()
        .lock()
        .unwrap()
        .change_members(
            workspace,
            refmd_engine::Intent::RemoveMember {
                account: bob_account,
            },
            now(),
        )
        .unwrap();
    alice.changed();
    settle_outbox(&alice, "alice remove bob");

    wait_until(
        Duration::from_secs(30),
        || {
            let engine = bob.engine().lock().unwrap();
            engine.workspace(&workspace).is_none()
        },
        "bob loses access and forgets workspace after cross-server removal",
    );
    eprintln!("[fed-e2e] Cross-server removal verified: Bob cleanly forgot workspace!");
}

// --- HTTP / dev registration helpers (matching live_server.rs) ---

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
    let form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("_csrf_token", &field("_csrf_token"))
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
    let cookie = header(&headers, "set-cookie")
        .map(|value| value.split(';').next().unwrap_or("").to_owned())
        .unwrap_or(cookie);
    let (_, headers, _) = raw_get(&next, &cookie).await;
    header(&headers, "location").expect("a redirect to the loopback address")
}

async fn new_named_user(server: &str) -> (String, String) {
    let base = url::Url::parse(server).unwrap();
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).unwrap();
    let suffix: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let email = format!("fed-{suffix}@example.com");
    let password = "correct horse battery staple";

    let login = base.join("/register").unwrap();
    let (status, headers, body) = raw_get(&login, "").await;
    assert_eq!(status, 200, "registration page on {server}");
    let mut cookie = session_cookie(&headers, "");
    let form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("_csrf_token", &field(&body, "/register", "_csrf_token"))
        .append_pair("email", &email)
        .append_pair("password", password)
        .append_pair("password_confirmation", password)
        .finish();
    let (status, headers, _) = raw_request(&login, &cookie, "POST", Some(&form)).await;
    assert_eq!(status, 302, "registration");
    cookie = session_cookie(&headers, &cookie);

    let mailbox = base.join("/dev/mailbox/json").unwrap();
    let mut code = None;
    for _ in 0..50 {
        let (status, _, body) = raw_get(&mailbox, "").await;
        assert_eq!(status, 200, "dev mailbox at {mailbox}");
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
    let code = code.expect("confirmation code");

    let page = base
        .join(&format!("/login/code?email={}", url_encode(&email)))
        .unwrap();
    let (status, headers, body) = raw_get(&page, &cookie).await;
    assert_eq!(status, 200, "login code page");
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

fn session_cookie(headers: &str, previous: &str) -> String {
    header(headers, "set-cookie")
        .map(|value| value.split(';').next().unwrap_or("").to_owned())
        .unwrap_or_else(|| previous.to_owned())
}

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
    let mut socket = tcp;
    socket.write_all(request.as_bytes()).await.unwrap();
    socket.flush().await.unwrap();
    socket.read_to_end(&mut raw).await.unwrap();
    let response = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = response.split_once("\r\n\r\n").unwrap_or((&response, ""));
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|status| status.parse().ok())
        .unwrap_or(0);
    (status, head.to_owned(), body.to_owned())
}
