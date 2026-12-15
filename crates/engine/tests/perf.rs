//! Measurements of the scale and performance targets of the requirements
//! (sections 2.2 and 2.3). They are slow and print their results, so they are
//! ignored by default:
//!
//! ```text
//! cargo test -p refmd-engine --features test-support --release --test perf \
//!   -- --ignored --nocapture --test-threads 1
//! ```
//!
//! The measurements that need a running server read its address and socket
//! tokens of users without accounts from the environment (see `live`), and
//! are skipped without them; `test/perf/tokens.exs` creates such users.

#![cfg(all(feature = "test-support", not(target_arch = "wasm32")))]

use std::path::Path;
use std::time::{Duration, Instant};

use refmd_engine::document::{KIND_FOLDER, KIND_MARKDOWN};
use refmd_engine::members::Intent;
use refmd_engine::store::{DatabaseKey, Store};
use refmd_engine::testing::LocalServer;
use refmd_engine::{Engine, Id, Scope};
use refmd_protocol::authorization::KeyReplacementReason;

// ---------------------------------------------------------------------------
// Helpers

pub(crate) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

/// A deterministic generator, so that every run measures the same content.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Words for generated text: syllable compounds, plus fixed words that the
/// search queries look for at known frequencies.
struct Corpus {
    words: Vec<String>,
}

const SYLLABLES: &[&str] = &[
    "ka", "ri", "to", "men", "sa", "lo", "ver", "en", "tion", "al", "pro", "con", "de", "in", "ex",
    "per", "ma", "ne", "ri", "ty", "an", "or", "us", "is", "ble", "ment", "ing", "er",
];

const JAPANESE: &[&str] = &[
    "暗号化された文書を共同で編集します。",
    "会議の議事録は来週までに共有してください。",
    "設計の方針について意見をまとめました。",
    "検索の性能を測定し、結果を記録します。",
];

impl Corpus {
    fn new(rng: &mut Rng) -> Self {
        let mut words = Vec::with_capacity(4000);
        for _ in 0..4000 {
            let mut word = String::new();
            for _ in 0..(2 + rng.below(3)) {
                word.push_str(SYLLABLES[rng.below(SYLLABLES.len())]);
            }
            words.push(word);
        }
        Self { words }
    }

    fn word(&self, rng: &mut Rng) -> &str {
        // Zipf-like: earlier words are much more frequent.
        let index = (rng.below(self.words.len()) * rng.below(self.words.len())) / self.words.len();
        &self.words[index]
    }

    fn sentence(&self, rng: &mut Rng) -> String {
        let length = 6 + rng.below(14);
        let mut sentence = String::new();
        for i in 0..length {
            if i > 0 {
                sentence.push(' ');
            }
            sentence.push_str(self.word(rng));
        }
        sentence.push('.');
        sentence
    }

    /// A Markdown document of about `target` bytes, with headings, lists,
    /// code, and links; `marker` words are placed at given rates.
    fn document(&self, rng: &mut Rng, index: usize, target: usize) -> String {
        let mut text = format!("# Notes {index}\n\n");
        while text.len() < target {
            match rng.below(10) {
                0 => text.push_str(&format!("## {}\n\n", self.sentence(rng))),
                1 => {
                    for _ in 0..(2 + rng.below(4)) {
                        text.push_str(&format!("- {}\n", self.sentence(rng)));
                    }
                    text.push('\n');
                }
                2 => text.push_str(&format!(
                    "```rust\nfn {}() -> u32 {{ {} }}\n```\n\n",
                    self.word(rng),
                    rng.below(1000)
                )),
                3 if index.is_multiple_of(5) => {
                    text.push_str(JAPANESE[rng.below(JAPANESE.len())]);
                    text.push_str("\n\n");
                }
                _ => {
                    for _ in 0..(2 + rng.below(4)) {
                        text.push_str(&self.sentence(rng));
                        text.push(' ');
                    }
                    text.push_str("\n\n");
                }
            }
        }
        // Fixed words for queries: one in every document, one in 1%, one in
        // a single document.
        text.push_str("Status: reviewed.\n");
        if index % 100 == 7 {
            text.push_str("Contains the quarterly encryption audit.\n");
        }
        if index == 4242 {
            text.push_str("The needle is zanzibarquux.\n");
        }
        text
    }
}

fn open_engine(path: &Path, key: &DatabaseKey) -> Engine {
    Engine::open(Store::open(path, key).unwrap()).unwrap()
}

/// An engine with an account stored by the server.
fn person(server: &mut LocalServer, path: &Path) -> (Engine, Id, DatabaseKey) {
    let key = DatabaseKey::generate().unwrap();
    let mut engine = open_engine(path, &key);
    let account = engine.create_account(now()).unwrap().account;
    server.sync(&mut engine).unwrap();
    (engine, account, key)
}

/// Teaches `engine` the account log of `other`.
fn learn(engine: &mut Engine, other: &Engine) {
    let account = other.account().unwrap().unwrap();
    for record in other.account_records(account).unwrap() {
        engine.add_account_record(account, &record).unwrap();
    }
}

pub(crate) fn role(engine: &Engine, workspace: Id, name: &str) -> Id {
    engine
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, role, _)| role == name)
        .unwrap()
        .0
}

/// Median, 95th percentile, and maximum of durations.
fn summary(mut samples: Vec<Duration>) -> (Duration, Duration, Duration) {
    samples.sort();
    let at = |q: f64| samples[((samples.len() as f64 - 1.0) * q).round() as usize];
    (at(0.5), at(0.95), *samples.last().unwrap())
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

fn report(name: &str, samples: Vec<Duration>) {
    let count = samples.len();
    let (p50, p95, max) = summary(samples);
    println!(
        "{name:<58} n={count:<4} p50={:>9.2} ms  p95={:>9.2} ms  max={:>9.2} ms",
        ms(p50),
        ms(p95),
        ms(max)
    );
}

/// Enables or disables a profiler around the measured part, when one waits
/// on the control FIFO named by `REFMD_PERF_CTL` (as with
/// `perf record --control fifo:CTL,ACK -D -1`).
fn profile(on: bool) {
    let Ok(path) = std::env::var("REFMD_PERF_CTL") else {
        return;
    };
    use std::io::Write;
    if let Ok(mut fifo) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = fifo.write_all(if on { b"enable\n" } else { b"disable\n" });
    }
    if let Ok(ack) = std::env::var("REFMD_PERF_ACK") {
        let mut buffer = [0u8; 5];
        if let Ok(mut fifo) = std::fs::File::open(ack) {
            use std::io::Read;
            let _ = fifo.read(&mut buffer);
        }
    }
}

/// Profiles one named phase, the one `REFMD_PERF_PHASE` names.
fn phase(name: &str, on: bool) {
    if std::env::var("REFMD_PERF_PHASE").is_ok_and(|phase| phase == name) {
        profile(on);
    }
}

fn time<T>(f: impl FnOnce() -> T) -> (T, Duration) {
    let started = Instant::now();
    let value = f();
    (value, started.elapsed())
}

/// Builds a document of about `size` bytes by `edits` appended edits, as
/// typing paragraphs produces, so that its state carries a history.
fn grow_document(
    engine: &mut Engine,
    workspace: Id,
    document: Id,
    corpus: &Corpus,
    rng: &mut Rng,
    size: usize,
    edits: usize,
) {
    let mut text = String::new();
    let step = size / edits;
    for i in 0..edits {
        while text.len() < (i + 1) * step {
            text.push_str(&corpus.sentence(rng));
            text.push(if rng.below(4) == 0 { '\n' } else { ' ' });
        }
        engine
            .set_document_text(workspace, document, &text, now())
            .unwrap();
    }
}

// ---------------------------------------------------------------------------
// Server-free measurements: search, opening documents, and key replacement
// over a workspace of 10,000 resources.

#[test]
#[ignore = "a measurement; run with --ignored --release"]
fn workspace_of_ten_thousand_resources() {
    let directory = tempfile::tempdir().unwrap();
    let mut rng = Rng(0x5eed_1234_abcd_0001);
    let corpus = Corpus::new(&mut rng);
    let mut server = LocalServer::default();
    let (mut alice, _a, alice_key) = person(&mut server, &directory.path().join("alice.db"));
    let (mut bob, b, _) = person(&mut server, &directory.path().join("bob.db"));
    learn(&mut alice, &bob);

    let workspace = alice.create_workspace("Perf", now()).unwrap();
    server.sync(&mut alice).unwrap();
    let editor = role(&alice, workspace, "Editor");
    let bob_log = alice.account_log(&b).unwrap().clone();
    alice
        .add_member(workspace, &bob_log, editor, now())
        .unwrap();
    server.sync(&mut alice).unwrap();

    // 100 folders, of which 20 hold 10 subfolders each, and documents spread
    // over all of them: 10,000 resources in all.
    let started = Instant::now();
    let mut folders = Vec::new();
    for i in 0..100 {
        folders.push(
            alice
                .create_document(workspace, &format!("Folder {i}"), KIND_FOLDER, None, now())
                .unwrap(),
        );
    }
    for i in 0..200 {
        let parent = folders[i % 20];
        folders.push(
            alice
                .create_document(
                    workspace,
                    &format!("Subfolder {i}"),
                    KIND_FOLDER,
                    Some(parent),
                    now(),
                )
                .unwrap(),
        );
    }
    let mut documents = Vec::new();
    let mut create = Vec::new();
    let mut body_bytes = 0usize;
    let total: usize = std::env::var("REFMD_PERF_DOCUMENTS")
        .map(|count| count.parse().unwrap())
        .unwrap_or(10_000);
    let mut batch_started = Instant::now();
    for i in 0..(total - folders.len()) {
        if i > 0 && i % 1000 == 0 {
            println!(
                "  {i} documents; the last 1,000 took {:.1} s",
                batch_started.elapsed().as_secs_f64()
            );
            batch_started = Instant::now();
        }
        let parent = folders[rng.below(folders.len())];
        let size = 1024 + rng.below(5 * 1024);
        let text = corpus.document(&mut rng, i, size);
        body_bytes += text.len();
        if i == 400 {
            phase("create", true);
        }
        if i == 500 {
            phase("create", false);
        }
        let ((), took) = time(|| {
            let document = alice
                .create_document(
                    workspace,
                    &format!("Notes {i} {}", corpus.word(&mut rng)),
                    KIND_MARKDOWN,
                    Some(parent),
                    now(),
                )
                .unwrap();
            alice
                .set_document_text(workspace, document, &text, now())
                .unwrap();
            documents.push(document);
        });
        create.push(took);
    }
    println!(
        "created {} folders and {} documents ({:.1} KiB average body) in {:.1} s",
        folders.len(),
        documents.len(),
        body_bytes as f64 / documents.len() as f64 / 1024.0,
        started.elapsed().as_secs_f64()
    );
    report("create a document with its text (local)", create);

    phase("evaluate", true);
    let (_, took) = time(|| server.sync(&mut alice).unwrap());
    phase("evaluate", false);
    println!(
        "server evaluation of the submissions creating them (core, in memory): {:.1} s",
        took.as_secs_f64()
    );

    // (a) Search across 10,000 documents.
    let queries = [
        ("reviewed", "word in every document"),
        ("encryption audit", "phrase in 1% of documents"),
        ("zanzibarquux", "word in one document"),
        ("notfoundanywhere", "no match"),
        ("暗号化", "Japanese, in 20% of documents"),
        ("No", "two characters (titles only)"),
    ];
    for (query, label) in queries {
        let mut engine_samples = Vec::new();
        let mut index_samples = Vec::new();
        let mut hits = 0;
        for _ in 0..20 {
            let (result, took) = time(|| alice.search(query).unwrap());
            hits = result.len();
            engine_samples.push(took);
            if query.chars().count() >= 3 {
                let (_, took) = time(|| {
                    refmd_engine::document::search(alice.store().connection(), query).unwrap()
                });
                index_samples.push(took);
            }
        }
        report(
            &format!("search {query:?} ({label}), {hits} hits"),
            engine_samples,
        );
        if !index_samples.is_empty() {
            report("  of which the trigram index query", index_samples);
        }
    }
    let (_, took) = time(|| alice.documents(workspace).unwrap());
    println!("list the documents of the workspace: {:.2} ms", ms(took));

    // (b) Opening a cached document of 100 KiB, after reopening the store.
    let big = alice
        .create_document(workspace, "Large", KIND_MARKDOWN, None, now())
        .unwrap();
    grow_document(
        &mut alice,
        workspace,
        big,
        &corpus,
        &mut rng,
        100 * 1024,
        400,
    );
    let size = alice.document_text(workspace, big).unwrap().len();
    let ((), took) = time(|| {
        alice
            .set_document_text(
                workspace,
                big,
                &format!("{}.", alice.document_text(workspace, big).unwrap()),
                now(),
            )
            .map(|_| ())
            .unwrap()
    });
    println!(
        "append one character to the 100 KiB document through set_document_text: {:.1} ms",
        ms(took)
    );
    let size = size + 1;
    drop(alice);
    phase("open", true);
    let (mut alice, took) = time(|| open_engine(&directory.path().join("alice.db"), &alice_key));
    phase("open", false);
    println!(
        "open the engine on a store of {total} resources: {:.1} ms",
        ms(took)
    );
    let mut open = Vec::new();
    for _ in 0..20 {
        let (text, took) = time(|| alice.document_text(workspace, big).unwrap());
        assert_eq!(text.len(), size);
        open.push(took);
    }
    report(
        &format!("open a cached document of {} KiB (400 edits)", size / 1024),
        open,
    );
    let mut edit = Vec::new();
    for i in 0..20 {
        let (_, took) = time(|| {
            alice
                .edit_document(workspace, big, now(), |document| {
                    document
                        .body()
                        .insert(i * 7, "x")
                        .map_err(|_| refmd_engine::Error::Internal("insert"))
                })
                .unwrap()
        });
        edit.push(took);
    }
    report("one keystroke in the 100 KiB document (local)", edit);
    server.sync(&mut alice).unwrap();

    // Bob catches up on the whole workspace once.
    phase("catch-up", true);
    let (_, took) = time(|| server.sync(&mut bob).unwrap());
    phase("catch-up", false);
    println!(
        "a member's first catch-up of the workspace ({total} resources): {:.1} s",
        took.as_secs_f64()
    );
    assert_eq!(bob.document_text(workspace, big).unwrap().len(), size + 20);

    // (e) Replacing every key of the workspace.
    let ((), build) = time(|| {
        alice
            .change_members(
                workspace,
                Intent::ReplaceKeys {
                    reason: KeyReplacementReason::Manual,
                },
                now(),
            )
            .unwrap()
    });
    let pending =
        refmd_engine::outbox::pending(alice.store().connection(), Scope::Workspace(workspace))
            .unwrap();
    let encoded: usize = pending
        .iter()
        .map(|item| refmd_protocol::wire::encode(&item.submission).len())
        .sum();
    let ((), evaluate) = time(|| {
        server
            .flush(&mut alice, Scope::Workspace(workspace))
            .unwrap()
    });
    phase("receive-keys", true);
    let (_, receive) = time(|| server.sync(&mut bob).unwrap());
    phase("receive-keys", false);
    println!(
        "replace every key of {total} resources: build and sign {:.0} ms, server evaluation {:.0} ms, \
         a member's verification and unwrapping {:.0} ms ({:.1} MB)",
        ms(build),
        ms(evaluate),
        ms(receive),
        encoded as f64 / 1e6
    );
    assert!(
        bob.workspace(&workspace)
            .unwrap()
            .frozen_legacy_v1()
            .unwrap()
            .log()
            .current()
            .epoch()
            >= 1
    );
}

/// (c) Opening a document of 100 KiB that this device has not cached: a new
/// member catches up on a workspace holding it, with the server in memory.
#[test]
#[ignore = "a measurement; run with --ignored --release"]
fn uncached_document_of_100_kib() {
    let directory = tempfile::tempdir().unwrap();
    let mut rng = Rng(0x5eed_1234_abcd_0002);
    let corpus = Corpus::new(&mut rng);
    let counts: Vec<usize> = std::env::var("REFMD_PERF_EDITS")
        .unwrap_or_else(|_| "40,400,2000".into())
        .split(',')
        .map(|count| count.trim().parse().unwrap())
        .collect();
    for edits in counts {
        let mut server = LocalServer::default();
        let (mut alice, _, _) = person(
            &mut server,
            &directory.path().join(format!("alice{edits}.db")),
        );
        let (mut bob, b, _) = person(
            &mut server,
            &directory.path().join(format!("bob{edits}.db")),
        );
        learn(&mut alice, &bob);
        let workspace = alice.create_workspace("Open", now()).unwrap();
        server.sync(&mut alice).unwrap();
        let document = alice
            .create_document(workspace, "Large", KIND_MARKDOWN, None, now())
            .unwrap();
        grow_document(
            &mut alice,
            workspace,
            document,
            &corpus,
            &mut rng,
            100 * 1024,
            edits,
        );
        // Alice's changes come back from the server, after which her client
        // writes a snapshot and sends it with its next submission.
        server.sync(&mut alice).unwrap();
        let editor = role(&alice, workspace, "Editor");
        let bob_log = alice.account_log(&b).unwrap().clone();
        alice
            .add_member(workspace, &bob_log, editor, now())
            .unwrap();
        server.sync(&mut alice).unwrap();
        let size = alice.document_text(workspace, document).unwrap().len();

        profile(true);
        let ((), took) = time(|| {
            server.sync(&mut bob).unwrap();
            assert_eq!(bob.document_text(workspace, document).unwrap().len(), size);
        });
        profile(false);
        println!(
            "open an uncached document of {} KiB made of {edits} update batches: {:.0} ms",
            size / 1024,
            ms(took)
        );
    }
}

/// The work a device does to take in one remote edit of a document that
/// another editor makes: verifying, decrypting, importing, and storing it,
/// with the server in memory. With ten editors each sending five changes a
/// second, every device takes in about fifty a second.
#[test]
#[ignore = "a measurement; run with --ignored --release"]
fn taking_in_remote_edits() {
    let directory = tempfile::tempdir().unwrap();
    let mut rng = Rng(0x5eed_1234_abcd_0005);
    let corpus = Corpus::new(&mut rng);
    for size in [10 * 1024, 100 * 1024] {
        let mut server = LocalServer::default();
        let (mut alice, _, _) = person(&mut server, &directory.path().join(format!("a{size}.db")));
        let (mut bob, b, _) = person(&mut server, &directory.path().join(format!("b{size}.db")));
        learn(&mut alice, &bob);
        let workspace = alice.create_workspace("Edits", now()).unwrap();
        server.sync(&mut alice).unwrap();
        let editor = role(&alice, workspace, "Editor");
        let bob_log = alice.account_log(&b).unwrap().clone();
        alice
            .add_member(workspace, &bob_log, editor, now())
            .unwrap();
        server.sync(&mut alice).unwrap();
        let document = alice
            .create_document(workspace, "Shared", KIND_MARKDOWN, None, now())
            .unwrap();
        grow_document(&mut alice, workspace, document, &corpus, &mut rng, size, 10);
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        let mut take_in = Vec::new();
        if size > 10 * 1024 {
            phase("take-in", true);
        }
        for i in 0..200 {
            alice
                .edit_document(workspace, document, now(), |document| {
                    document
                        .body()
                        .insert(i * 13 % (size - 100), "x")
                        .map_err(|_| refmd_engine::Error::Internal("insert"))
                })
                .unwrap();
            server
                .flush(&mut alice, Scope::Workspace(workspace))
                .unwrap();
            let (_, took) = time(|| {
                server
                    .catch_up(&mut bob, Scope::Workspace(workspace))
                    .unwrap()
            });
            take_in.push(took);
        }
        if size > 10 * 1024 {
            phase("take-in", false);
        }
        report(
            &format!("take in one remote edit of a {} KiB document", size / 1024),
            take_in,
        );
    }
}

/// (a) Search across 10,000 documents. The local tables are filled as
/// saving documents fills them (title, Markdown body, kind, and parent),
/// because creating 10,000 documents through the engine takes long; the
/// workspace measurement above checks the same queries over documents the
/// engine created.
#[test]
#[ignore = "a measurement; run with --ignored --release"]
fn search_ten_thousand_documents() {
    let directory = tempfile::tempdir().unwrap();
    let mut rng = Rng(0x5eed_1234_abcd_0003);
    let corpus = Corpus::new(&mut rng);
    let key = DatabaseKey::generate().unwrap();
    let mut engine = open_engine(&directory.path().join("search.db"), &key);
    engine.create_account(now()).unwrap();
    let workspace = Id([7; 16]);
    let random_id = |rng: &mut Rng| {
        let mut id = [0u8; 16];
        for chunk in id.chunks_mut(8) {
            chunk.copy_from_slice(&rng.next().to_le_bytes());
        }
        Id(id)
    };
    let mut folders: Vec<Id> = Vec::new();
    let mut rows: Vec<(Id, String, &str, Option<Id>, String)> = Vec::new();
    for i in 0..300 {
        let id = random_id(&mut rng);
        let parent = (i >= 100).then(|| folders[i % 20]);
        folders.push(id);
        rows.push((
            id,
            format!("Folder {i}"),
            KIND_FOLDER,
            parent,
            String::new(),
        ));
    }
    let mut body_bytes = 0;
    for i in 0..9_700 {
        let size = 1024 + rng.below(5 * 1024);
        let body = corpus.document(&mut rng, i, size);
        body_bytes += body.len();
        let parent = folders[rng.below(folders.len())];
        let title = format!("Notes {i} {}", corpus.word(&mut rng));
        rows.push((
            random_id(&mut rng),
            title,
            KIND_MARKDOWN,
            Some(parent),
            body,
        ));
    }
    let ((), took) = time(|| {
        engine
            .store_mut()
            .transaction(|transaction| -> Result<(), refmd_engine::Error> {
                for (resource, title, kind, parent, body) in &rows {
                    transaction.execute(
                        "INSERT INTO search (title, body, tags, workspace, resource)
                         VALUES (?1, ?2, '', ?3, ?4)",
                        rusqlite::params![title, body, workspace.0.to_vec(), resource.0.to_vec()],
                    )?;
                    transaction.execute(
                        "INSERT INTO documents (workspace, resource, title, kind, parent, search_rowid)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        rusqlite::params![
                            workspace.0.to_vec(),
                            resource.0.to_vec(),
                            title,
                            kind,
                            parent.map(|parent| parent.0.to_vec()),
                            transaction.last_insert_rowid()
                        ],
                    )?;
                }
                Ok(())
            })
            .unwrap()
    });
    println!(
        "indexed 10,000 resources ({:.1} KiB average body, {:.1} MiB) in {:.1} s",
        body_bytes as f64 / 9_700.0 / 1024.0,
        body_bytes as f64 / 1_048_576.0,
        took.as_secs_f64()
    );
    let queries = [
        ("reviewed", "word in every document"),
        ("encryption audit", "phrase in 1% of documents"),
        ("zanzibarquux", "word in one document"),
        ("notfoundanywhere", "no match"),
        ("暗号化", "Japanese, in 20% of documents"),
        ("No", "two characters (titles only)"),
    ];
    for (query, label) in queries {
        let mut engine_samples = Vec::new();
        let mut index_samples = Vec::new();
        let mut hits = 0;
        for _ in 0..20 {
            let (result, took) = time(|| engine.search(query).unwrap());
            hits = result.len();
            engine_samples.push(took);
            if query.chars().count() >= 3 {
                let (_, took) = time(|| {
                    refmd_engine::document::search(engine.store().connection(), query).unwrap()
                });
                index_samples.push(took);
            }
        }
        report(
            &format!("search {query:?} ({label}), {hits} hits"),
            engine_samples,
        );
        if !index_samples.is_empty() {
            report("  of which the trigram index query", index_samples);
        }
    }
    let mut listing = Vec::new();
    for _ in 0..5 {
        listing.push(time(|| engine.documents(workspace).unwrap()).1);
    }
    report("list the documents of the workspace (tree)", listing);
    let mut all = Vec::new();
    for _ in 0..5 {
        all.push(time(|| engine.all_documents(workspace).unwrap()).1);
    }
    report("  of which reading the rows (all_documents)", all);
}

// ---------------------------------------------------------------------------
// Measurements through a running server. They need:
//
//   REFMD_PERF_SERVER  the server, such as http://127.0.0.1:4157
//   REFMD_PERF_TOKENS  a file of socket tokens of users without accounts, one
//                      per line (test/perf/tokens.exs prints them)
//   REFMD_PERF_START,  optional: files created when a burst starts and ends,
//   REFMD_PERF_STOP    for test/perf/stats.exs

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
    }

    impl Setup {
        /// A user with a new account, bound and connected again with it.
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
            let engine = Arc::new(Mutex::new(
                Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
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

    let mut local = Vec::new();
    let mut submit = Vec::new();
    let mut visible = Vec::new();
    for i in 0..200 {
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
    println!(
        "open an uncached document of {} KiB made of 400 update batches through the server: \
         {:.0} ms (caught up after {:.0} ms; the workspace also holds the 10 KiB document and its 210 batches)",
        size / 1024,
        ms(started.elapsed()),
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
    println!(
        "open the same document through a resource request right after joining: {:.0} ms",
        ms(started.elapsed())
    );
}

/// (e) Replacing every key of a workspace of `REFMD_PERF_RESOURCES`
/// resources (10,000 by default) through the server.
#[tokio::test(flavor = "current_thread")]
#[ignore = "a measurement against a running server"]
async fn key_replacement_through_a_server() {
    use live::*;
    let Some(setup) = setup() else { return };
    let count: usize = std::env::var("REFMD_PERF_RESOURCES")
        .map(|count| count.parse().unwrap())
        .unwrap_or(10_000);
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
    print(
        &format!("replace every key of {count} resources: build and sign"),
        build,
    );
    print(
        "  submission round trip (server evaluation in the core, storage, and reply)",
        submit,
    );
}

/// (f) A workspace of 50 members, of whom 10 edit one document at once while
/// the others have it open. The editors and one watching member run full
/// engines, each on its own thread as on its own device; the other 38 members
/// are plain channel clients (see `passive_member`). Run test/perf/stats.exs
/// against the server node meanwhile; it samples between the files
/// `REFMD_PERF_START` and `REFMD_PERF_STOP`.
#[test]
#[ignore = "a measurement against a running server"]
fn fifty_members_ten_editors_through_a_server() {
    use live::*;
    use std::sync::mpsc;

    let Some(setup) = setup() else { return };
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

    // Ten editors and a watcher on their own threads.
    let mut members = Vec::new();
    for _ in 0..11 {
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
        for _ in 0..38 {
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

        // Ten editors type for 20 seconds, an edit each every 200 ms; the
        // eleventh member watches.
        let edits = 100;
        if let Ok(start) = std::env::var("REFMD_PERF_START") {
            std::fs::write(start, b"").unwrap();
        }
        let at = std::time::Instant::now() + Duration::from_millis(500);
        for (index, (commands, _, _)) in members.iter().take(10).enumerate() {
            commands.send(Command::Edit { at, edits, index }).unwrap();
        }
        // The update batches the watcher has stored count the edits it has
        // taken in; other objects, such as snapshots, are interleaved with
        // them. Counting is cheap, so watching does not slow its engine down.
        let watcher = &engines[10].0;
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
        let total = 10 * edits;
        let mut last = 0;
        let mut lag = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(180);
        while last < total && std::time::Instant::now() < deadline {
            let seen = cursor() - start_cursor;
            if seen != last {
                // The k-th edit of every editor is issued at `at + 200 ms * k`.
                for n in (last + 1)..=seen {
                    let k = (n - 1) / 10;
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
        for (_, replies, _) in members.iter().take(10) {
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
        summary("burst: submission round trip of 1,000 edits by 10 editors", submits);
        summary("burst: edit issued to stored and imported by the watching member", lag);
        println!(
            "burst: {:.1} s; the watching member {} the final text; the 38 other members received {} pushes",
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
