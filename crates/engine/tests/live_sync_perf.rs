//! Layer 3 (`L3_e2e` / `suite: "live-sync"`) measurements against a running
//! Phoenix server over real WebSockets (SLO targets: 250 ms remote edit
//! visibility, 2 s uncached 100 KiB open, 10k key rotation, 50-member burst).
//!
//! Needs `REFMD_PERF_SERVER` and `REFMD_PERF_TOKENS` (generated via
//! `test/perf/refmd/scripts/tokens.exs`). Skipped when unset.

#![cfg(not(target_arch = "wasm32"))]

#[path = "perf/common.rs"]
mod common;

use std::time::Duration;

use common::{grow_document, ms, now, report, role};
use refmd_perf_support::{Corpus, MetricSpec, Rng, emit_durations, is_full_mode, time};

fn emit_metric(
    name: &str,
    label: &str,
    samples: Vec<Duration>,
    target_ms: Option<f64>,
    meta: serde_json::Value,
) -> f64 {
    emit_durations(
        MetricSpec {
            suite: "live-sync",
            layer: "L3_e2e",
            perspective: "e2e",
            platform: "native",
            scenario: None,
            name,
            label,
            target: target_ms,
            meta,
        },
        samples,
    )
}

//   REFMD_PERF_SERVER  the server, such as http://127.0.0.1:4157
//   REFMD_PERF_TOKENS  a file of socket tokens of users without accounts, one
//                      per line (test/perf/refmd/scripts/tokens.exs prints them)

mod live {
    use std::collections::VecDeque;
    pub use std::time::Duration;
    use std::time::Instant;

    pub use std::sync::{Arc, Mutex};

    use refmd_engine::client::{Client, JoinedScope, Sent};
    use refmd_engine::document::KIND_MARKDOWN;
    use refmd_engine::session::Server;
    use refmd_engine::store::{DatabaseKey, Store};
    pub use refmd_engine::{Engine, Id, Scope};

    pub(crate) use super::now;
    pub(crate) use super::role;
    use super::{Corpus, Rng, grow_document, ms, report, time};

    pub struct Setup {
        socket: String,
        path: String,
        tokens: Mutex<VecDeque<String>>,
    }

    pub fn setup() -> Option<Setup> {
        let server = std::env::var("REFMD_PERF_SERVER").ok()?;
        let path = std::env::var("REFMD_PERF_TOKENS").ok()?;
        let tokens = std::fs::read_to_string(&path).ok()?;
        Some(Setup {
            socket: Server::parse(&server).unwrap().socket_url(),
            path,
            tokens: Mutex::new(
                tokens
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                    .map(str::to_owned)
                    .collect(),
            ),
        })
    }

    pub struct Participant {
        pub token: String,
        pub engine: Arc<Mutex<Engine>>,
        pub account: Id,
        pub client: Client,
        /// Kept joined so that account records keep arriving.
        pub _account_scope: JoinedScope,
        pub _dir: tempfile::TempDir,
    }

    impl Setup {
        /// A user with a new account, bound and connected again with it,
        /// backed by on-disk SQLCipher (matching desktop persistence).
        pub async fn participant(&self) -> Participant {
            // A token's user is bound once used, so the file keeps only the
            // tokens that remain.
            let token = {
                let mut tokens = self.tokens.lock().unwrap();
                let token = tokens.pop_front().expect("enough socket tokens");
                let rest: Vec<&str> = tokens.iter().map(String::as_str).collect();
                std::fs::write(&self.path, rest.join("\n")).unwrap();
                token
            };
            let dir = tempfile::tempdir().unwrap();
            let engine = Arc::new(Mutex::new(
                Engine::open(
                    Store::open(
                        &dir.path().join("client.db"),
                        &DatabaseKey::generate().unwrap(),
                    )
                    .unwrap(),
                )
                .unwrap(),
            ));
            let account = engine
                .lock()
                .unwrap()
                .create_account(now())
                .unwrap()
                .account;
            let client = Client::connect(&self.socket, &token, engine.clone())
                .await
                .unwrap();
            let joined = client.join(Scope::Account(account)).await.unwrap();
            let sent = client.flush(&joined).await.unwrap();
            assert!(matches!(sent.as_slice(), [Sent::Stored(_)]), "{sent:?}");
            client.shutdown().await.unwrap();
            let client = Client::connect(&self.socket, &token, engine.clone())
                .await
                .unwrap();
            let mut account_scope = client.join(Scope::Account(account)).await.unwrap();
            account_scope.caught_up().await;
            Participant {
                token,
                engine,
                account,
                client,
                _account_scope: account_scope,
                _dir: dir,
            }
        }
    }

    /// Teaches `engine` the account log of `other`, as the account_records
    /// request does.
    pub fn learn(engine: &Mutex<Engine>, other: &Mutex<Engine>) {
        let other = other.lock().unwrap();
        let account = other.account().unwrap().unwrap();
        let records = other.account_records(account).unwrap();
        let mut engine = engine.lock().unwrap();
        for record in records {
            engine.add_account_record(account, &record).unwrap();
        }
    }

    pub async fn flush_all(participant: &Participant, joined: &JoinedScope) -> Duration {
        let started = Instant::now();
        let sent = participant.client.flush(joined).await.unwrap();
        assert!(
            sent.iter().all(|sent| matches!(sent, Sent::Stored(_))),
            "{sent:?}"
        );
        started.elapsed()
    }

    /// Flushes like [`flush_all`], then waits until the engine has received
    /// back the authorization entry it stored, so that the next change is
    /// built on the new head of the log. (Objects addressed to other
    /// accounts, such as key deliveries, never come back.)
    pub async fn flush_and_settle(
        participant: &Participant,
        joined: &JoinedScope,
        scope: Scope,
    ) -> Duration {
        let Scope::Workspace(workspace) = scope else {
            return flush_all(participant, joined).await;
        };
        let head = |participant: &Participant| {
            participant
                .engine
                .lock()
                .unwrap()
                .workspace(&workspace)
                .map(|view| view.dag().current_heads())
        };
        let before = head(participant);
        let started = Instant::now();
        flush_all(participant, joined).await;
        wait_until("own entry", Duration::from_secs(60), || {
            head(participant) != before
        })
        .await;
        started.elapsed()
    }

    /// Flushes and returns the greatest position the server stored.
    pub async fn flush_positions(participant: &Participant, joined: &JoinedScope) -> u64 {
        let sent = participant.client.flush(joined).await.unwrap();
        let mut last = 0;
        for sent in &sent {
            match sent {
                Sent::Stored(positions) => {
                    last = last.max(positions.iter().copied().max().unwrap_or(0))
                }
                other => panic!("{other:?}"),
            }
        }
        last
    }

    /// Waits until the engine has received a scope up to `position`.
    pub async fn receive_up_to(participant: &Participant, scope: Scope, position: u64) {
        wait_until("own objects", Duration::from_secs(600), || {
            participant.engine.lock().unwrap().cursor(scope).unwrap() >= position
        })
        .await;
    }

    pub async fn wait_until(
        what: &str,
        timeout: Duration,
        mut done: impl FnMut() -> bool,
    ) -> Duration {
        let started = Instant::now();
        while !done() {
            assert!(started.elapsed() < timeout, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_micros(250)).await;
        }
        started.elapsed()
    }

    /// A workspace of `owner` with `members` added as editors, joined by all.
    pub async fn workspace(owner: &Participant, members: &[&Participant]) -> (Id, JoinedScope) {
        for member in members {
            learn(&owner.engine, &member.engine);
            learn(&member.engine, &owner.engine);
        }
        let workspace = owner
            .engine
            .lock()
            .unwrap()
            .create_workspace("Perf", now())
            .unwrap();
        let mut joined = owner
            .client
            .join(Scope::Workspace(workspace))
            .await
            .unwrap();
        flush_all(owner, &joined).await;
        joined.caught_up().await;
        wait_until("the workspace", Duration::from_secs(30), || {
            owner.engine.lock().unwrap().workspace(&workspace).is_some()
        })
        .await;
        let editor = role(&owner.engine.lock().unwrap(), workspace, "Editor");
        for member in members {
            let log = owner
                .engine
                .lock()
                .unwrap()
                .account_log(&member.account)
                .unwrap()
                .clone();
            owner
                .engine
                .lock()
                .unwrap()
                .add_member(workspace, &log, editor, now())
                .unwrap();
            flush_and_settle(owner, &joined, Scope::Workspace(workspace)).await;
        }
        (workspace, joined)
    }

    pub async fn join(participant: &Participant, workspace: Id) -> JoinedScope {
        let mut joined = participant
            .client
            .join(Scope::Workspace(workspace))
            .await
            .unwrap();
        joined.caught_up().await;
        joined
    }

    /// A member that has the workspace open without working on it: a plain
    /// channel client that receives what the server pushes and counts it,
    /// so that the measurement includes the server's work for every member
    /// without simulating each member's device.
    pub async fn passive_member(
        setup: &Setup,
        token: &str,
        workspace: Id,
    ) -> (
        phoenix_channel_runtime_native::NativeSocket,
        phoenix_channel_runtime_native::NativeChannel,
        Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use phoenix_channel_client::{ConnectionConfig, SubscriptionEvent};
        use phoenix_channel_runtime_native::NativeSocket;
        let socket =
            NativeSocket::spawn(&setup.socket, ConnectionConfig::default().auth_token(token))
                .unwrap();
        socket.connect().await.unwrap();
        let channel = socket
            .channel(
                refmd_engine::client::topic(Scope::Workspace(workspace)),
                serde_json::json!({ "after": 0 }),
            )
            .await
            .unwrap();
        let mut objects = channel.subscribe("objects");
        channel.join().await.unwrap();
        let received = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = received.clone();
        tokio::spawn(async move {
            while let Ok(event) = objects.next().await {
                if let SubscriptionEvent::Message(_) = event {
                    counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
        });
        (socket, channel, received)
    }

    pub fn text_len_of(engine: &Mutex<Engine>, workspace: Id, document: Id) -> usize {
        engine
            .lock()
            .unwrap()
            .document_text(workspace, document)
            .map(|text| text.len())
            .unwrap_or(0)
    }

    pub fn text_len(participant: &Participant, workspace: Id, document: Id) -> usize {
        participant
            .engine
            .lock()
            .unwrap()
            .document_text(workspace, document)
            .map(|text| text.len())
            .unwrap_or(0)
    }

    pub fn corpus() -> (Corpus, Rng) {
        let mut rng = Rng(0x5eed_1234_abcd_0004);
        (Corpus::new(&mut rng), rng)
    }

    pub use refmd_engine::members::Intent;
    pub use refmd_protocol::authorization::KeyReplacementReason;

    pub fn kind() -> &'static str {
        KIND_MARKDOWN
    }

    pub fn print(label: &str, value: Duration) {
        println!("{label}: {:.1} ms", ms(value));
    }

    pub fn summary(label: &str, samples: Vec<Duration>) {
        report(label, samples);
    }

    pub fn timed<T>(f: impl FnOnce() -> T) -> (T, Duration) {
        time(f)
    }

    pub fn grow(
        participant: &Participant,
        workspace: Id,
        document: Id,
        corpus: &Corpus,
        rng: &mut Rng,
        size: usize,
        edits: usize,
    ) {
        grow_document(
            &mut participant.engine.lock().unwrap(),
            workspace,
            document,
            corpus,
            rng,
            size,
            edits,
        );
    }
}

/// (c) and (d): an edit through the server, and opening an uncached document
/// from it.
#[tokio::test(flavor = "current_thread")]
#[ignore = "a measurement against a running server"]
async fn edits_and_opening_through_a_server() {
    use live::*;
    let Some(setup) = setup() else { return };
    let alice = setup.participant().await;
    let bob = setup.participant().await;
    let carol = setup.participant().await;
    let dave = setup.participant().await;
    let (workspace, alice_scope) = workspace(&alice, &[&bob, &carol, &dave]).await;
    let (corpus, mut rng) = corpus();

    // (d) A 10 KiB document that Bob has open while Alice types into it.
    let document = alice
        .engine
        .lock()
        .unwrap()
        .create_document(workspace, "Shared", kind(), None, now())
        .unwrap();
    grow(
        &alice,
        workspace,
        document,
        &corpus,
        &mut rng,
        10 * 1024,
        10,
    );
    flush_all(&alice, &alice_scope).await;
    let _bob_scope = join(&bob, workspace).await;
    let expected = text_len(&alice, workspace, document);
    wait_until("Bob's copy", Duration::from_secs(30), || {
        text_len(&bob, workspace, document) == expected
    })
    .await;

    let edit_iters = if is_full_mode() { 200 } else { 30 };
    let mut local = Vec::new();
    let mut submit = Vec::new();
    let mut visible = Vec::new();
    for i in 0..edit_iters {
        let started = std::time::Instant::now();
        let (_, took) = timed(|| {
            alice
                .engine
                .lock()
                .unwrap()
                .edit_document(workspace, document, now(), |document| {
                    document
                        .body()
                        .insert(i * 13 % 9000, "x")
                        .map_err(|_| refmd_engine::Error::Internal("insert"))
                })
                .unwrap()
        });
        local.push(took);
        submit.push(flush_all(&alice, &alice_scope).await);
        let target = expected + i + 1;
        wait_until("the edit at Bob", Duration::from_secs(10), || {
            text_len(&bob, workspace, document) == target
        })
        .await;
        visible.push(started.elapsed());
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    emit_metric(
        "engine.live_remote_edit_250ms",
        "Live WebSocket edit visible at second editor (req 2.3 p95 <= 250 ms)",
        visible.clone(),
        Some(250.0),
        serde_json::json!({"bytes": expected}),
    );
    summary("edit: local change, signed and queued", local);
    summary(
        "edit: submission round trip (server evaluation and storage)",
        submit,
    );
    summary(
        "edit: keystroke to visible at another editor (local server)",
        visible,
    );

    // (c) A 100 KiB document of 400 update batches that Carol opens without
    // having it cached.
    let large = alice
        .engine
        .lock()
        .unwrap()
        .create_document(workspace, "Large", kind(), None, now())
        .unwrap();
    grow(&alice, workspace, large, &corpus, &mut rng, 100 * 1024, 400);
    let last = flush_positions(&alice, &alice_scope).await;
    // Alice's client writes a snapshot once her changes come back, and sends
    // it as her session does after taking them in.
    receive_up_to(&alice, Scope::Workspace(workspace), last).await;
    flush_all(&alice, &alice_scope).await;
    let size = text_len(&alice, workspace, large);
    let started = std::time::Instant::now();
    let _carol_scope = join(&carol, workspace).await;
    let caught_up = started.elapsed();
    wait_until("Carol's copy", Duration::from_secs(600), || {
        text_len(&carol, workspace, large) == size
    })
    .await;
    let uncached_total = started.elapsed();
    emit_metric(
        "engine.live_uncached_100kib_open",
        "Live WebSocket uncached 100 KiB doc catch-up (SLO <= 2000 ms)",
        vec![uncached_total],
        Some(2000.0),
        serde_json::json!({"bytes": size}),
    );
    println!(
        "open an uncached document of {} KiB made of 400 update batches through the server: \
         {:.0} ms (caught up after {:.0} ms; the workspace also holds the 10 KiB document and its 210 batches)",
        size / 1024,
        ms(uncached_total),
        ms(caught_up)
    );

    // Dave opens it as soon as he has joined, before his catch-up reaches it:
    // his client requests the document's objects.
    let started = std::time::Instant::now();
    let dave_scope = dave.client.join(Scope::Workspace(workspace)).await.unwrap();
    dave.client
        .fetch_resource(&dave_scope, large)
        .await
        .unwrap();
    assert_eq!(text_len(&dave, workspace, large), size);
    let fetch_took = started.elapsed();
    emit_metric(
        "engine.live_fetch_resource_100kib",
        "Live WebSocket on-demand fetch_resource(100 KiB)",
        vec![fetch_took],
        Some(2000.0),
        serde_json::json!({"bytes": size}),
    );
    println!(
        "open the same document through a resource request right after joining: {:.0} ms",
        ms(fetch_took)
    );
}

/// Replacing every key of a workspace of `REFMD_PERF_RESOURCES` resources
/// (10,000 in full mode, 200 in quick mode) through the server.
#[tokio::test(flavor = "current_thread")]
#[ignore = "a measurement against a running server"]
async fn key_replacement_through_a_server() {
    use live::*;
    let Some(setup) = setup() else { return };
    let full = is_full_mode();
    let mode_str = if full { "full" } else { "quick" };
    let count: usize = std::env::var("REFMD_PERF_RESOURCES")
        .map(|count| count.parse().unwrap())
        .unwrap_or(if full { 10_000 } else { 200 });
    let alice = setup.participant().await;
    let bob = setup.participant().await;
    let (workspace, alice_scope) = workspace(&alice, &[&bob]).await;
    let started = std::time::Instant::now();
    let mut last = 0;
    for i in 0..count {
        alice
            .engine
            .lock()
            .unwrap()
            .create_document(workspace, &format!("Document {i}"), kind(), None, now())
            .unwrap();
        if i % 500 == 499 {
            last = last.max(flush_positions(&alice, &alice_scope).await);
            println!(
                "  {} resources created and stored, {:.1} s",
                i + 1,
                started.elapsed().as_secs_f64()
            );
        }
    }
    last = last.max(flush_positions(&alice, &alice_scope).await);
    receive_up_to(&alice, Scope::Workspace(workspace), last).await;
    println!("  received back, {:.1} s", started.elapsed().as_secs_f64());

    let (result, build) = timed(|| {
        alice.engine.lock().unwrap().change_members(
            workspace,
            Intent::ReplaceKeys {
                reason: KeyReplacementReason::Manual,
            },
            now(),
        )
    });
    if let Err(error) = result {
        let engine = alice.engine.lock().unwrap();
        let mut statement = engine
            .store()
            .connection()
            .prepare(
                "SELECT object_type, status, count(*) FROM objects GROUP BY object_type, status",
            )
            .unwrap();
        let rows: Vec<(i64, i64, i64)> = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let mut statement = engine
            .store()
            .connection()
            .prepare("SELECT position FROM objects WHERE scope_kind = 1 ORDER BY position")
            .unwrap();
        let positions: Vec<i64> = statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let missing: Vec<i64> = (1..=*positions.last().unwrap())
            .filter(|position| positions.binary_search(position).is_err())
            .collect();
        panic!(
            "{error}: local objects by type and status {rows:?}; workspace positions missing locally: {missing:?}; cursor {}",
            engine.cursor(Scope::Workspace(workspace)).unwrap()
        );
    }
    let submit = flush_all(&alice, &alice_scope).await;
    emit_metric(
        "engine.live_key_rotation",
        &format!("Live WebSocket key rotation across {count} resources ({mode_str})"),
        vec![build + submit],
        Some(2000.0),
        serde_json::json!({
            "resource_count": count,
            "mode": mode_str,
            "build_ms": (ms(build) * 100.0).round() / 100.0,
            "submit_ms": (ms(submit) * 100.0).round() / 100.0,
        }),
    );
    print(
        &format!("replace every key of {count} resources: build and sign"),
        build,
    );
    print(
        "  submission round trip (server evaluation in the core, storage, and reply)",
        submit,
    );
}

/// Multi-member concurrent editing burst through a live server (50 members /
/// 10 editors in full mode; scaled in quick mode).
#[test]
#[ignore = "a measurement against a running server"]
fn fifty_members_ten_editors_through_a_server() {
    use live::*;
    use std::sync::mpsc;

    let Some(setup) = setup() else { return };
    let full = is_full_mode();
    let mode_str = if full { "full" } else { "quick" };
    let active_editors: usize = if full { 10 } else { 2 };
    let passive_count: usize = if full { 38 } else { 2 };
    let edits: usize = if full { 100 } else { 10 };
    let total_members = active_editors + 2 + passive_count;
    let setup = Arc::new(setup);
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };

    enum Command {
        Join(Id, Id),
        Edit {
            at: std::time::Instant,
            edits: usize,
            index: usize,
        },
        Stop,
    }
    enum Reply {
        Ready(Arc<Mutex<Engine>>, Id),
        Joined,
        Submits(Vec<Duration>),
    }

    // Active editors plus one watcher on their own threads.
    let mut members = Vec::new();
    for _ in 0..(active_editors + 1) {
        let (commands, receive_commands) = mpsc::channel::<Command>();
        let (send_replies, replies) = mpsc::channel::<Reply>();
        let setup = setup.clone();
        let handle = std::thread::spawn(move || {
            runtime().block_on(async move {
                let member = setup.participant().await;
                send_replies
                    .send(Reply::Ready(member.engine.clone(), member.account))
                    .unwrap();
                let mut scope = None;
                loop {
                    match receive_commands.try_recv() {
                        Ok(Command::Join(workspace, document)) => {
                            let joined = join(&member, workspace).await;
                            wait_until("the member's copy", Duration::from_secs(300), || {
                                text_len(&member, workspace, document) > 0
                            })
                            .await;
                            scope = Some((joined, workspace, document));
                            send_replies.send(Reply::Joined).unwrap();
                        }
                        Ok(Command::Edit { at, edits, index }) => {
                            let (joined, workspace, document) = scope.as_ref().unwrap();
                            let mut submits = Vec::new();
                            for i in 0..edits {
                                let next = at + Duration::from_millis(200 * i as u64);
                                tokio::time::sleep_until(next.into()).await;
                                member
                                    .engine
                                    .lock()
                                    .unwrap()
                                    .edit_document(*workspace, *document, now(), |document| {
                                        document
                                            .body()
                                            .insert((i * 31 + index * 7) % 5000, "y")
                                            .map_err(|_| refmd_engine::Error::Internal("insert"))
                                    })
                                    .unwrap();
                                submits.push(flush_all(&member, joined).await);
                            }
                            send_replies.send(Reply::Submits(submits)).unwrap();
                        }
                        Ok(Command::Stop) | Err(mpsc::TryRecvError::Disconnected) => break,
                        Err(mpsc::TryRecvError::Empty) => {
                            tokio::time::sleep(Duration::from_millis(2)).await;
                        }
                    }
                }
            });
        });
        members.push((commands, replies, handle));
    }
    let mut engines = Vec::new();
    for (_, replies, _) in &members {
        match replies.recv().unwrap() {
            Reply::Ready(engine, account) => engines.push((engine, account)),
            _ => unreachable!(),
        }
    }

    let runtime = runtime();
    runtime.block_on(async {
        let owner = setup.participant().await;
        // The passive members create their accounts like the others.
        let mut passive = Vec::new();
        for _ in 0..passive_count {
            passive.push(setup.participant().await);
        }
        let mut accounts: Vec<(Arc<Mutex<Engine>>, Id)> = engines.clone();
        accounts.extend(passive.iter().map(|member| (member.engine.clone(), member.account)));
        for (engine, _) in &accounts {
            learn(&owner.engine, engine);
            learn(engine, &owner.engine);
        }
        for (engine, _) in &engines {
            for (other, _) in &accounts {
                if !Arc::ptr_eq(engine, other) {
                    learn(engine, other);
                }
            }
        }
        let workspace = owner
            .engine
            .lock()
            .unwrap()
            .create_workspace("Perf", now())
            .unwrap();
        let mut owner_scope = owner.client.join(Scope::Workspace(workspace)).await.unwrap();
        flush_all(&owner, &owner_scope).await;
        owner_scope.caught_up().await;
        wait_until("the workspace", Duration::from_secs(30), || {
            owner.engine.lock().unwrap().workspace(&workspace).is_some()
        })
        .await;
        let editor = role(&owner.engine.lock().unwrap(), workspace, "Editor");
        let started = std::time::Instant::now();
        let mut adds = Vec::new();
        for (_, account) in &accounts {
            let log = owner
                .engine
                .lock()
                .unwrap()
                .account_log(account)
                .unwrap()
                .clone();
            owner
                .engine
                .lock()
                .unwrap()
                .add_member(workspace, &log, editor, now())
                .unwrap();
            adds.push(flush_and_settle(&owner, &owner_scope, Scope::Workspace(workspace)).await);
        }
        println!(
            "added 49 members in {:.1} s",
            started.elapsed().as_secs_f64()
        );
        summary("add a member: submission round trip", adds);

        let (corpus, mut rng) = corpus();
        let document = owner
            .engine
            .lock()
            .unwrap()
            .create_document(workspace, "Busy", kind(), None, now())
            .unwrap();
        grow(&owner, workspace, document, &corpus, &mut rng, 10 * 1024, 10);
        flush_all(&owner, &owner_scope).await;
        let base = text_len(&owner, workspace, document);

        let started = std::time::Instant::now();
        let mut passive_channels = Vec::new();
        for member in &passive {
            passive_channels.push(passive_member(&setup, &member.token, workspace).await);
        }
        for (commands, _, _) in &members {
            commands.send(Command::Join(workspace, document)).unwrap();
        }
        for (_, replies, _) in &members {
            assert!(matches!(replies.recv().unwrap(), Reply::Joined));
        }
        println!(
            "49 members joined: {:.1} s",
            started.elapsed().as_secs_f64()
        );
        let before: usize = passive_channels
            .iter()
            .map(|(_, _, received)| received.load(std::sync::atomic::Ordering::Relaxed))
            .sum();

        // Active editors type an edit each every 200 ms; the last active
        // thread watches.
        if let Ok(start) = std::env::var("REFMD_PERF_START") {
            std::fs::write(start, b"").unwrap();
        }
        let at = std::time::Instant::now() + Duration::from_millis(500);
        for (index, (commands, _, _)) in members.iter().take(active_editors).enumerate() {
            commands.send(Command::Edit { at, edits, index }).unwrap();
        }
        // The update batches the watcher has stored count the edits it has
        // taken in; other objects, such as snapshots, are interleaved with
        // them. Counting is cheap, so watching does not slow its engine down.
        let watcher = &engines[active_editors].0;
        let cursor = || {
            watcher
                .lock()
                .unwrap()
                .store()
                .connection()
                .query_row(
                    "SELECT count(*) FROM objects WHERE scope_kind = 1 AND scope_id = ?1 AND object_type = 25",
                    [workspace.0.to_vec()],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap() as usize
        };
        let start_cursor = cursor();
        let total = active_editors * edits;
        let mut last = 0;
        let mut lag = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(180);
        while last < total && std::time::Instant::now() < deadline {
            let seen = cursor() - start_cursor;
            if seen != last {
                // The k-th edit of every editor is issued at `at + 200 ms * k`.
                for n in (last + 1)..=seen {
                    let k = (n - 1) / active_editors;
                    let issued = at + Duration::from_millis(200 * k as u64);
                    lag.push(std::time::Instant::now().saturating_duration_since(issued));
                }
                last = seen;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let complete = last == total
            && text_len_of(watcher, workspace, document) == base + total;
        let burst = at.elapsed();
        if let Ok(stop) = std::env::var("REFMD_PERF_STOP") {
            std::fs::write(stop, b"").unwrap();
        }
        let mut submits = Vec::new();
        for (_, replies, _) in members.iter().take(active_editors) {
            match replies.recv().unwrap() {
                Reply::Submits(list) => submits.extend(list),
                _ => unreachable!(),
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        let after: usize = passive_channels
            .iter()
            .map(|(_, _, received)| received.load(std::sync::atomic::Ordering::Relaxed))
            .sum();
        if !submits.is_empty() {
            emit_metric(
                "engine.live_burst_submit",
                &format!(
                    "Live WebSocket burst submission ({total_members} members, {active_editors} editors, {mode_str})"
                ),
                submits.clone(),
                None,
                serde_json::json!({
                    "members": total_members,
                    "editors": active_editors,
                    "edits_per_editor": edits,
                    "mode": mode_str,
                    "complete": complete,
                }),
            );
        }
        if !lag.is_empty() {
            emit_metric(
                "engine.live_burst_watcher_lag",
                &format!(
                    "Live WebSocket burst watcher lag ({total_members} members, {active_editors} editors, {mode_str})"
                ),
                lag.clone(),
                Some(250.0),
                serde_json::json!({
                    "members": total_members,
                    "editors": active_editors,
                    "edits_per_editor": edits,
                    "mode": mode_str,
                    "complete": complete,
                }),
            );
        }
        summary("burst: submission round trip of edits by active editors", submits);
        summary("burst: edit issued to stored and imported by the watching member", lag);
        println!(
            "burst: {:.1} s; the watching member {} the final text; the {passive_count} passive members received {} pushes",
            burst.as_secs_f64(),
            if complete { "reached" } else { "did NOT reach" },
            after - before
        );
    });
    for (commands, _, handle) in members {
        let _ = commands.send(Command::Stop);
        handle.join().unwrap();
    }
}
