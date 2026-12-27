//! Equivalence Partitioning (EP), Boundary Value Analysis (BVA), and
//! cross-language fixture integrity tests for `refmd-engine`.

use base64ct::{Base64, Encoding};
use refmd_protocol::content::CHUNK_SIZE;
use refmd_protocol::sync::{AnyObject, Submission};
use refmd_protocol::wire::{Id, decode};
use rstest::rstest;

use crate::account::preferences::MAX_SYNCED_THEME_BYTES;
use crate::document::KIND_MARKDOWN;
use crate::enrollment::DeviceAccess;
use crate::testing::{LocalServer, engine, enroll_device, person};
use crate::{DayBounds, Error, Retention, Scope};

// ============================================================================
// 1. HOT_DOC_CACHE_CAP (4 vs 5 documents) LRU Eviction & Invalidation
// ============================================================================

#[test]
fn hot_doc_cache_cap_4_vs_5_evicts_lru_and_invalidates_on_delete_and_mutation() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let workspace = alice.create_workspace("Cache", 2).unwrap();
    server.sync(&mut alice).unwrap();

    // Create 5 distinct markdown documents with unique content.
    let mut docs = Vec::new();
    for i in 0..5 {
        let id = alice
            .create_document(workspace, &format!("Doc {i}"), KIND_MARKDOWN, None, 10 + i)
            .unwrap();
        alice
            .set_document_text(workspace, id, &format!("Body number {i}"), 20 + i)
            .unwrap();
        docs.push(id);
    }
    server.sync(&mut alice).unwrap();
    // Clear cache before measuring exact 1..=4 fill and 5th-doc LRU eviction.
    alice.invalidate_hot_workspace(workspace);
    assert_eq!(alice.hot_docs.borrow().len(), 0);

    // Reading documents 0..4 fills the hot cache up to HOT_DOC_CACHE_CAP = 4.
    for (i, &doc) in docs[..4].iter().enumerate() {
        assert_eq!(
            alice.document_text(workspace, doc).unwrap(),
            format!("Body number {i}")
        );
        assert_eq!(alice.hot_docs.borrow().len(), i + 1);
    }
    assert_eq!(
        alice.hot_docs.borrow().len(),
        super::super::HOT_DOC_CACHE_CAP
    );

    // Touching doc 0 promotes it to MRU so doc 1 becomes the LRU victim.
    assert_eq!(
        alice.document_text(workspace, docs[0]).unwrap(),
        "Body number 0"
    );
    assert_eq!(alice.hot_docs.borrow().len(), 4);

    // Opening the 5th document evicts LRU (doc 1) while preserving cap = 4
    // and retaining persisted state for doc 1 on subsequent reload.
    assert_eq!(
        alice.document_text(workspace, docs[4]).unwrap(),
        "Body number 4"
    );
    assert_eq!(alice.hot_docs.borrow().len(), 4);
    let cached_ids: Vec<Id> = alice.hot_docs.borrow().iter().map(|e| e.resource).collect();
    assert!(
        !cached_ids.contains(&docs[1]),
        "LRU doc 1 should be evicted"
    );
    assert!(
        cached_ids.contains(&docs[0]),
        "MRU-promoted doc 0 should remain"
    );
    assert!(
        cached_ids.contains(&docs[4]),
        "newly opened doc 4 should be cached"
    );

    // Re-reading evicted doc 1 reloads cleanly from SQLite with zero data loss.
    assert_eq!(
        alice.document_text(workspace, docs[1]).unwrap(),
        "Body number 1"
    );

    // Mutating a cached document updates persisted state and never serves stale text.
    alice
        .set_document_text(workspace, docs[0], "Updated body 0", 40)
        .unwrap();
    assert_eq!(
        alice.document_text(workspace, docs[0]).unwrap(),
        "Updated body 0"
    );

    // Trashing + purging a document invalidates its hot cache entry cleanly.
    alice.trash_document(workspace, docs[0], 50).unwrap();
    alice.purge_document(workspace, docs[0]).unwrap();
    let cached_after_purge: Vec<Id> = alice.hot_docs.borrow().iter().map(|e| e.resource).collect();
    assert!(!cached_after_purge.contains(&docs[0]));
}

// ============================================================================
// 2. Attachment Size BVA & Synced Theme Package Size BVA
// ============================================================================

#[rstest]
#[case::empty_0b(0, 1)]
#[case::one_byte_1b(1, 1)]
#[case::chunk_minus_1(CHUNK_SIZE - 1, 1)]
#[case::exact_chunk(CHUNK_SIZE, 1)]
#[case::chunk_plus_1(CHUNK_SIZE + 1, 2)]
fn add_attachment_splits_payload_at_chunk_size_boundaries(
    #[case] len: usize,
    #[case] expected_chunks: usize,
) {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let workspace = alice.create_workspace("Files", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let doc = alice
        .create_document(workspace, "Spec", KIND_MARKDOWN, None, 3)
        .unwrap();

    let payload: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
    let attachment = alice.add_attachment(workspace, doc, &payload, 4).unwrap();
    let pending = alice.pending_chunks().unwrap();
    let for_this: Vec<_> = pending
        .iter()
        .filter(|c| c.attachment == attachment)
        .collect();
    assert_eq!(for_this.len(), expected_chunks);

    let round_tripped = alice
        .attachment_data(workspace, attachment)
        .unwrap()
        .expect("cached locally");
    assert_eq!(round_tripped.as_slice(), payload.as_slice());
}

#[test]
fn attachment_max_size_cap_boundary_enforced() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let workspace = alice.create_workspace("Files", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let doc = alice
        .create_document(workspace, "Spec", KIND_MARKDOWN, None, 3)
        .unwrap();

    // Configure server attachment limit to CHUNK_SIZE (1 MiB) so we test
    // exact limit vs limit + 1 without allocating 100 MiB in unit tests.
    alice.set_max_attachment_bytes(CHUNK_SIZE as u64).unwrap();
    assert_eq!(alice.max_attachment_bytes(), CHUNK_SIZE);

    let exact = vec![0xabu8; CHUNK_SIZE];
    assert!(alice.add_attachment(workspace, doc, &exact, 4).is_ok());

    let over = vec![0xabu8; CHUNK_SIZE + 1];
    assert!(matches!(
        alice.add_attachment(workspace, doc, &over, 5),
        Err(Error::Refused(_))
    ));
}

#[test]
fn synced_theme_package_size_cap_exact_vs_plus_one() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let max_encoded = MAX_SYNCED_THEME_BYTES.div_ceil(3) * 4;

    // Exact cap allowed.
    let exact = "A".repeat(max_encoded);
    assert!(alice.set_ui_setting("theme_package", &exact, 10).unwrap());

    // Cap + 1 refused.
    let over = "A".repeat(max_encoded + 1);
    assert!(matches!(
        alice.set_ui_setting("theme_package", &over, 11),
        Err(Error::Refused("theme_package_too_large"))
    ));
}

// ============================================================================
// 3. FTS5 Trigram & Short-Query Fallback BVA (ASCII, CJK, Special Chars)
// ============================================================================

#[rstest]
#[case::empty_query("", &[])]
#[case::ascii_len_1("Z", &["Zephyr Guide"])]
#[case::ascii_len_2("Ze", &["Zephyr Guide"])]
#[case::ascii_len_3_trigram("Zep", &["Zephyr Guide"])]
#[case::cjk_len_1("東", &["東京ノート"])]
#[case::cjk_len_2("東京", &["東京ノート"])]
#[case::cjk_len_3_trigram("東京都", &["東京ノート"])]
#[case::special_percent("%", &["Percent 100% Note"])]
#[case::special_underscore("_", &["Snake_Case Note"])]
#[case::special_double_quote("\"", &[])]
fn search_handles_trigram_and_short_queries_across_scripts_and_wildcards(
    #[case] query: &str,
    #[case] expected_titles: &[&str],
) {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let workspace = alice.create_workspace("Search", 2).unwrap();
    server.sync(&mut alice).unwrap();

    let d1 = alice
        .create_document(workspace, "Zephyr Guide", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(workspace, d1, "Zephyr architecture overview", 4)
        .unwrap();

    let d2 = alice
        .create_document(workspace, "東京ノート", KIND_MARKDOWN, None, 5)
        .unwrap();
    alice
        .set_document_text(workspace, d2, "東京都渋谷区のメモ", 6)
        .unwrap();

    let d3 = alice
        .create_document(workspace, "Percent 100% Note", KIND_MARKDOWN, None, 7)
        .unwrap();
    alice
        .set_document_text(workspace, d3, "Discount is 100% off", 8)
        .unwrap();

    let d4 = alice
        .create_document(workspace, "Snake_Case Note", KIND_MARKDOWN, None, 9)
        .unwrap();
    alice
        .set_document_text(workspace, d4, "Uses snake_case identifiers", 10)
        .unwrap();

    let hits = alice.search(query).expect("search must never SQL-error");
    let got: Vec<&str> = hits.iter().map(|h| h.title.as_str()).collect();
    for expected in expected_titles {
        assert!(
            got.contains(expected),
            "query={query:?} expected {expected:?} in {got:?}"
        );
    }
    if expected_titles.is_empty() && query.is_empty() {
        assert!(got.is_empty());
    }
}

// ============================================================================
// 4. DayBounds Clamping BVA & Restricted Device Workspace Scope BVA
// ============================================================================

#[rstest]
#[case::below_min(6, false)]
#[case::exact_min(7, true)]
#[case::mid_range(30, true)]
#[case::exact_max(90, true)]
#[case::above_max(91, false)]
fn day_bounds_contains_enforces_inclusive_min_and_max(#[case] days: u32, #[case] expected: bool) {
    let bounds = DayBounds {
        min: 7,
        max: 90,
        default: 30,
    };
    assert_eq!(bounds.contains(days), expected);

    let mut server = LocalServer::default();
    let (alice, _) = person(&mut server);
    let retention = Retention {
        trash_days: bounds,
        history_days: DayBounds {
            min: 1,
            max: 365,
            default: 30,
        },
    };
    alice.set_retention(&retention).unwrap();
    assert_eq!(alice.retention(), retention);
}

#[rstest]
#[case::zero_workspaces(0)]
#[case::one_workspace(1)]
#[case::three_workspaces(3)]
fn restricted_device_sees_only_workspaces_in_enrolled_scope(#[case] allowed_count: usize) {
    let mut server = LocalServer::default();
    let (mut owner, _) = person(&mut server);

    let mut workspaces = Vec::new();
    for i in 0..(allowed_count + 1) {
        let ws = owner
            .create_workspace(&format!("WS {i}"), 10 + i as u64)
            .unwrap();
        server.sync(&mut owner).unwrap();
        workspaces.push(ws);
    }
    let allowed: Vec<Id> = workspaces[..allowed_count].to_vec();
    let denied = workspaces[allowed_count];

    let mut restricted = engine();
    let scope: Vec<refmd_protocol::account::ScopeEntry> = allowed
        .iter()
        .map(|&ws| refmd_protocol::account::ScopeEntry {
            workspace: ws,
            resource: None,
            permissions: refmd_protocol::authorization::Permissions::ALL,
        })
        .collect();
    let res = enroll_device(
        &mut server,
        &mut owner,
        &mut restricted,
        "Scoped CLI",
        DeviceAccess::Limited(scope),
        100,
    );
    if allowed_count == 0 {
        // 0-workspace restricted scope is refused at approval boundary.
        assert!(matches!(res, Err(Error::Refused(_))));
        return;
    }
    res.unwrap();
    for &ws in &allowed {
        assert!(
            restricted.works_in(ws),
            "must work in scoped workspace {ws:?}"
        );
    }
    assert!(
        !restricted.works_in(denied),
        "must reject non-scoped workspace {denied:?}"
    );
}

// ============================================================================
// 5. Cross-Language Fixture Integrity Tests (shared with Elixir)
// ============================================================================

fn decode_fixture_id(b64: &str) -> Id {
    let bytes = Base64::decode_vec(b64).expect("valid base64 id");
    Id(bytes.try_into().expect("16-byte id"))
}

#[test]
fn cross_language_sync_scenario_fixture_decodes_and_replays_through_protocol() {
    let raw = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../test/fixtures/sync_scenario.json"
    ))
    .expect("read sync_scenario.json");
    let json: serde_json::Value = serde_json::from_str(&raw).expect("parse json");
    let steps = json["steps"].as_array().expect("steps array");
    assert!(!steps.is_empty());

    let mut server = LocalServer::default();
    for (idx, step) in steps.iter().enumerate() {
        let scope_str = step["scope"].as_str().unwrap();
        let id = decode_fixture_id(step["id"].as_str().unwrap());
        let scope = match scope_str {
            "account" => Scope::Account(id),
            "workspace" => Scope::Workspace(id),
            other => panic!("unexpected scope {other:?} at step {idx}"),
        };
        let sub_bytes = Base64::decode_vec(step["submission"].as_str().unwrap()).unwrap();
        let submission: Submission = decode(&sub_bytes)
            .unwrap_or_else(|e| panic!("sync_scenario step {idx} wire decode failed: {e}"));
        assert!(!submission.objects.is_empty());
        for obj in &submission.objects {
            let parsed: AnyObject = obj
                .parse()
                .unwrap_or_else(|e| panic!("sync_scenario step {idx} object parse failed: {e}"));
            let _ = parsed;
        }
        let admitted = server.submit(scope, &submission);
        match step["expect"].as_str().unwrap() {
            "ok" => assert!(admitted, "step {idx} expected ok but was rejected"),
            "conflict" => assert!(!admitted, "step {idx} expected conflict but was admitted"),
            "existing" => {
                // Idempotent duplicate of already-stored object(s).
                let _ = admitted;
            }
            other => panic!("unexpected expect={other:?} at step {idx}"),
        }
    }
}

#[test]
fn cross_language_removal_scenario_fixture_decodes_and_replays_through_protocol() {
    let raw = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../test/fixtures/removal_scenario.json"
    ))
    .expect("read removal_scenario.json");
    let json: serde_json::Value = serde_json::from_str(&raw).expect("parse json");
    let steps = json["steps"].as_array().expect("steps array");
    assert!(!steps.is_empty());

    let mut server = LocalServer::default();
    for (idx, step) in steps.iter().enumerate() {
        let scope_str = step["scope"].as_str().unwrap();
        let id = decode_fixture_id(step["id"].as_str().unwrap());
        let scope = match scope_str {
            "account" => Scope::Account(id),
            "workspace" => Scope::Workspace(id),
            other => panic!("unexpected scope {other:?} at step {idx}"),
        };
        let sub_bytes = Base64::decode_vec(step["submission"].as_str().unwrap()).unwrap();
        let submission: Submission = decode(&sub_bytes)
            .unwrap_or_else(|e| panic!("removal_scenario step {idx} wire decode failed: {e}"));
        let expected_types: Vec<u16> = step["types"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u16)
            .collect();
        let actual_types: Vec<u16> = submission
            .objects
            .iter()
            .map(|o| {
                o.parse()
                    .unwrap_or_else(|e| panic!("removal_scenario step {idx} parse failed: {e}"));
                u16::from_be_bytes(
                    refmd_protocol::wire::encode(&o.object_type)
                        .try_into()
                        .unwrap(),
                )
            })
            .collect();
        assert_eq!(
            actual_types, expected_types,
            "object types drifted at removal_scenario step {idx}"
        );
        assert!(
            server.submit(scope, &submission),
            "removal_scenario step {idx} was rejected by protocol view"
        );
    }
}
