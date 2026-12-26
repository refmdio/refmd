//! Byte-level and structure-aware fuzzing of Loro CRDT collaborative update
//! and snapshot imports (`Document::import_from`, `Document::import_state`,
//! and `Document::load`).
//!
//! Enforces three security/robustness invariants on untrusted CRDT blobs:
//! 1. Importing arbitrary or mutated bytes never panics.
//! 2. `import_from(_, peer)` never admits operations belonging to any peer
//!    other than `peer` (including mixed-peer blobs and out-of-order updates).
//! 3. Failed or rejected imports never leave the document unreadable or
//!    un-exportable.

use proptest::prelude::*;

use super::*;

fn loro_prefixed_bytes() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        prop::collection::vec(any::<u8>(), 0..512),
        (
            prop::sample::select(vec![
                b"loro".to_vec(),
                b"loro\x00\x00\x00\x00".to_vec(),
                b"loro\xff\xff\xff\xff".to_vec(),
            ]),
            prop::collection::vec(any::<u8>(), 0..512),
        )
            .prop_map(|(mut prefix, rest)| {
                prefix.extend_from_slice(&rest);
                prefix
            }),
    ]
}

fn mutate_blob(seed: &[u8], op: u8, pos: usize, extra: &[u8]) -> Vec<u8> {
    let mut out = seed.to_vec();
    if out.is_empty() {
        out.extend_from_slice(extra);
        return out;
    }
    let idx = pos % out.len();
    match op % 5 {
        0 => {
            out[idx] ^= 1u8 << ((op >> 3) & 7);
        }
        1 => {
            out.truncate(idx);
        }
        2 => {
            if extra.is_empty() {
                out.push(0xa5);
            } else {
                out.extend_from_slice(extra);
            }
        }
        3 => {
            let end = (idx + 1 + (extra.len() % 16)).min(out.len());
            out.drain(idx..end);
        }
        _ => {
            for (offset, &b) in extra.iter().enumerate() {
                if idx + offset < out.len() {
                    out[idx + offset] = b;
                }
            }
        }
    }
    out
}

fn assert_document_readable(doc: &Document) {
    let _ = doc.title();
    let _ = doc.kind();
    let _ = doc.body().to_string();
    let _ = doc.tags();
    let _ = doc.all_plugin_data();
    let _ = doc.changes();
    assert!(doc.snapshot().is_ok());
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    /// Arbitrary and `loro`-header-prefixed bytes fed to `import_from` must
    /// never panic, never introduce foreign peers, and never corrupt the doc.
    #[test]
    fn fuzz_import_from_arbitrary_bytes(
        local_peer in 1u64..1000,
        remote_peer in 1001u64..2000,
        bytes in loro_prefixed_bytes(),
    ) {
        let mut doc = Document::new(local_peer).expect("new document");
        doc.set_title("Baseline").expect("set title");
        doc.replace_body("Initial text").expect("set body");
        let _ = doc.take_update().expect("take baseline update");

        let _ = doc.import_from(&bytes, remote_peer);

        // No peer other than `local_peer` or `remote_peer` may appear in oplog.
        for peer in doc.doc.oplog_vv().keys() {
            prop_assert!(*peer == local_peer || *peer == remote_peer);
        }
        assert_document_readable(&doc);
    }

    /// Arbitrary and `loro`-header-prefixed bytes fed to `import_state` must
    /// never panic and must keep the document readable.
    #[test]
    fn fuzz_import_state_arbitrary_bytes(
        local_peer in 1u64..1000,
        bytes in loro_prefixed_bytes(),
    ) {
        let mut doc = Document::new(local_peer).expect("new document");
        doc.set_title("Baseline").expect("set title");
        doc.replace_body("Initial text").expect("set body");

        let _ = doc.import_state(&bytes);
        assert_document_readable(&doc);
    }

    /// Arbitrary stored snapshot/update pairs fed to `Document::load` must
    /// return clean errors instead of panicking.
    #[test]
    fn fuzz_load_corrupted_storage_never_panics(
        peer in 1u64..1000,
        state in loro_prefixed_bytes(),
        update in loro_prefixed_bytes(),
    ) {
        let _ = Document::load(&state, &[update], peer);
    }

    /// Random edit sequences from two peers must enforce strict peer isolation:
    /// an update produced by `foreign_peer` (or containing mixed operations)
    /// must never be accepted under `allowed_peer`.
    #[test]
    fn fuzz_peer_isolation_on_updates_and_mixed_batches(
        text_a in ".{0,128}",
        text_b in ".{0,128}",
    ) {
        let local_peer = 10;
        let allowed_peer = 20;
        let foreign_peer = 30;

        let mut peer_a = Document::new(allowed_peer).expect("peer a");
        peer_a.set_title("A").expect("title a");
        peer_a.replace_body(&text_a).expect("body a");
        let update_a = peer_a.take_update().expect("take a").expect("non-empty a");

        let mut peer_b = Document::new(foreign_peer).expect("peer b");
        peer_b.set_title("B").expect("title b");
        peer_b.replace_body(&text_b).expect("body b");
        let update_b = peer_b.take_update().expect("take b").expect("non-empty b");

        // 1. Update strictly from `foreign_peer` must be rejected under `allowed_peer`.
        let mut receiver = Document::new(local_peer).expect("receiver");
        let res = receiver.import_from(&update_b, allowed_peer);
        prop_assert!(!matches!(res, Ok(true)));
        prop_assert!(!receiver.doc.oplog_vv().contains_key(&foreign_peer));

        // 2. Snapshot exported from `allowed_peer` must be rejected by `import_from`
        //    (which only accepts `EncodedBlobMode::Updates`).
        let snap_a = peer_a.snapshot().expect("snap a");
        prop_assert_eq!(receiver.import_from(&snap_a, allowed_peer).expect("mode check"), false);

        // 3. Updates blob passed to `import_state` must be rejected (mode mismatch).
        prop_assert_eq!(receiver.import_state(&update_a).expect("mode check"), false);

        // 4. Mixed-peer update blob containing both `allowed_peer` and `foreign_peer`
        //    operations must be rejected under `allowed_peer`.
        let merged_doc = LoroDoc::new();
        merged_doc.import(&update_a).expect("import a");
        merged_doc.import(&update_b).expect("import b");
        let mixed_update = merged_doc
            .export(ExportMode::all_updates())
            .expect("export mixed updates");
        let mixed_res = receiver.import_from(&mixed_update, allowed_peer);
        prop_assert!(!matches!(mixed_res, Ok(true)));
        prop_assert!(!receiver.doc.oplog_vv().contains_key(&foreign_peer));

        // 5. Legitimate update from `allowed_peer` succeeds.
        prop_assert_eq!(receiver.import_from(&update_a, allowed_peer).expect("valid import"), true);
        prop_assert!(receiver.doc.oplog_vv().contains_key(&allowed_peer));
        prop_assert!(!receiver.doc.oplog_vv().contains_key(&foreign_peer));
        assert_document_readable(&receiver);
    }
}

/// Dense deterministic mutation sweep over genuine Loro updates (including
/// body, title, tags, plugin data, and out-of-order causal updates) and
/// snapshots.
#[test]
fn fuzz_mutated_valid_loro_updates_and_snapshots() {
    let local_peer = 100;
    let remote_peer = 200;
    let foreign_peer = 300;

    // Build a realistic document with body, title, tags, and plugin data.
    let mut writer = Document::new(remote_peer).expect("writer");
    writer.set_title("Design Doc").expect("title");
    writer.set_meta("type", "markdown").expect("kind");
    writer
        .replace_body("# Heading\n\nParagraph with **bold**, `code`, and [[Link]].\n")
        .expect("body");
    writer
        .set_tags(&["security".to_owned(), "crdt".to_owned()])
        .expect("tags");
    writer
        .set_plugin_data("journal", Some(r#"{"date":"2026-12-18"}"#))
        .expect("plugin");
    let update1 = writer.take_update().expect("take 1").expect("non-empty 1");

    // Second causally dependent update (out-of-order if imported without update1).
    writer
        .replace_body("# Heading\n\nUpdated paragraph with second revision.\n")
        .expect("body 2");
    let update2 = writer.take_update().expect("take 2").expect("non-empty 2");
    let valid_snapshot = writer.snapshot().expect("snapshot");

    // Out-of-order update from a foreign peer whose dependency is missing
    // (exercises `status.pending` / `partial_end_vv` filtering).
    let mut foreign_writer = Document::new(foreign_peer).expect("foreign");
    foreign_writer.replace_body("first").expect("f1");
    let _foreign_u1 = foreign_writer.take_update().expect("ft1");
    foreign_writer.replace_body("second").expect("f2");
    let foreign_u2 = foreign_writer
        .take_update()
        .expect("ft2")
        .expect("non-empty f2");

    let mut target = Document::new(local_peer).expect("target");
    assert!(!matches!(
        target.import_from(&foreign_u2, remote_peer),
        Ok(true)
    ));
    assert!(!target.doc.oplog_vv().contains_key(&foreign_peer));

    let mut rng: u64 = 0xC0DE_D00D_1234_5678u64;
    let mut next_u64 = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };

    for _ in 0..512 {
        let op = next_u64() as u8;
        let pos = next_u64() as usize;
        let extra_len = (next_u64() as usize) % 24;
        let extra: Vec<u8> = (0..extra_len).map(|_| next_u64() as u8).collect();

        // Mutate update1 and update2 and import into fresh receiver.
        let mutated_u1 = mutate_blob(&update1, op, pos, &extra);
        let mutated_u2 = mutate_blob(&update2, op.wrapping_add(1), pos, &extra);
        let mutated_snap = mutate_blob(&valid_snapshot, op.wrapping_add(2), pos, &extra);

        let mut doc = Document::new(local_peer).expect("doc");
        doc.set_title("Local").expect("local title");
        let _ = doc.import_from(&mutated_u1, remote_peer);
        let _ = doc.import_from(&mutated_u2, remote_peer);
        for peer in doc.doc.oplog_vv().keys() {
            assert!(*peer == local_peer || *peer == remote_peer);
        }
        assert_document_readable(&doc);

        let mut snap_doc = Document::new(local_peer).expect("snap_doc");
        let _ = snap_doc.import_state(&mutated_snap);
        assert_document_readable(&snap_doc);

        let _ = Document::load(&mutated_snap, &[mutated_u1], local_peer);
    }
}

fn zip_prefixed_bytes() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        prop::collection::vec(any::<u8>(), 0..512),
        (
            prop::sample::select(vec![
                b"PK\x03\x04".to_vec(),
                b"PK\x01\x02".to_vec(),
                b"PK\x05\x06\x00\x00\x00\x00\x01\x00\x01\x00".to_vec(),
            ]),
            prop::collection::vec(any::<u8>(), 0..512),
        )
            .prop_map(|(mut prefix, rest)| {
                prefix.extend_from_slice(&rest);
                prefix
            }),
    ]
}

fn arbitrary_json_value() -> impl Strategy<Value = serde_json::Value> {
    let leaf = prop_oneof![
        Just(serde_json::Value::Null),
        any::<bool>().prop_map(serde_json::Value::Bool),
        any::<i64>().prop_map(|n| serde_json::Value::Number(n.into())),
        any::<u64>().prop_map(|n| serde_json::Value::Number(n.into())),
        any::<String>().prop_map(serde_json::Value::String),
    ];
    leaf.prop_recursive(3, 32, 8, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..6).prop_map(serde_json::Value::Array),
            prop::collection::btree_map(
                prop_oneof![
                    Just("workspaces".to_owned()),
                    Just("level".to_owned()),
                    Just("expires".to_owned()),
                    Just("trashed".to_owned()),
                    Just("resource".to_owned()),
                    Just("by".to_owned()),
                    Just("full".to_owned()),
                    Just("count".to_owned()),
                    Just("email".to_owned()),
                    Just("account".to_owned()),
                    Just("workspace".to_owned()),
                    Just("invitation".to_owned()),
                    Just("retention".to_owned()),
                    Just("limits".to_owned()),
                    Just("capabilities".to_owned()),
                    Just("federation_enabled".to_owned()),
                    Just("server_name".to_owned()),
                    Just("passkeys".to_owned()),
                    Just("error".to_owned()),
                    any::<String>(),
                ],
                inner,
                0..6,
            )
            .prop_map(|map| serde_json::Value::Object(map.into_iter().collect())),
        ]
    })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    /// Fuzzes `Document::cursor_offset` and `Document::cursor_range` with
    /// arbitrary and mutated cursor byte slices.
    #[test]
    fn fuzz_document_cursors_never_panic(
        body in ".{0,128}",
        cursor_a in prop::collection::vec(any::<u8>(), 0..128),
        cursor_b in prop::collection::vec(any::<u8>(), 0..128),
        op in any::<u8>(),
        pos in any::<usize>(),
        extra in prop::collection::vec(any::<u8>(), 0..16),
    ) {
        let doc = Document::new(42).expect("doc");
        doc.replace_body(&body).expect("replace body");

        let _ = doc.cursor_offset(&cursor_a);
        if let Some(range) = doc.cursor_range(&cursor_a, &cursor_b) {
            prop_assert!(range.start <= range.end);
        }

        // Also mutate genuine encoded cursors from this document.
        if let Some(valid_cursor) = doc.cursor_at(0) {
            let mutated = mutate_blob(&valid_cursor, op, pos, &extra);
            let _ = doc.cursor_offset(&mutated);
            if let Some(range) = doc.cursor_range(&mutated, &valid_cursor) {
                prop_assert!(range.start <= range.end);
            }
            if let Some(range) = doc.cursor_range(&valid_cursor, &mutated) {
                prop_assert!(range.start <= range.end);
            }
        }
    }

    /// Fuzzes `sanitize_attachment_name` across arbitrary Unicode strings and
    /// verifies path-safety, character-class, length, and idempotency invariants.
    #[test]
    fn fuzz_sanitize_attachment_name_invariants(
        name in any::<String>(),
    ) {
        let out = sanitize_attachment_name(&name);
        prop_assert!(!out.is_empty());
        prop_assert!(!out.contains('/'));
        prop_assert!(!out.contains('\\'));
        prop_assert_ne!(out.as_str(), ".");
        prop_assert_ne!(out.as_str(), "..");
        prop_assert!(!out.starts_with('.'));
        prop_assert!(!out.ends_with('.'));
        prop_assert!(!out.chars().any(|c| c.is_control() || c == '\0'));
        prop_assert!(out.len() <= name.len().max("attachment".len()));
        prop_assert_eq!(sanitize_attachment_name(&out), out);
    }

    /// Fuzzes `transfer::zip::ZipSource::from_bytes` and `TreeSource` reads on
    /// arbitrary bytes, ZIP-header-prefixed bytes, and mutated valid archives.
    #[test]
    fn fuzz_zip_source_never_panics_or_traverses(
        raw in zip_prefixed_bytes(),
        op in any::<u8>(),
        pos in any::<usize>(),
        extra in prop::collection::vec(any::<u8>(), 0..24),
        entry_name in "[a-zA-Z0-9._/\\\\-]{0,48}",
        entry_body in prop::collection::vec(any::<u8>(), 0..128),
        deflate in any::<bool>(),
    ) {
        use crate::transfer::TreeSource as _;
        use crate::transfer::zip::{ZipSource, build_test_zip};

        // 1. Arbitrary & ZIP-signature-prefixed bytes
        if let Ok(mut zip) = ZipSource::from_bytes(raw) {
            for path in zip.paths() {
                prop_assert!(!path.is_empty());
                for seg in &path {
                    prop_assert!(!seg.is_empty());
                    prop_assert_ne!(seg.as_str(), "..");
                    prop_assert!(!seg.contains('/'));
                    prop_assert!(!seg.contains('\\'));
                }
                let _ = zip.read(&path);
            }
        }

        // 2. Mutated genuine ZIP archive
        let valid_zip = build_test_zip(&[
            ("notes/hello.md", b"# Hello\n", false),
            (&entry_name, &entry_body, deflate),
        ]);
        let mutated = mutate_blob(&valid_zip, op, pos, &extra);
        if let Ok(mut zip) = ZipSource::from_bytes(mutated) {
            for path in zip.paths() {
                prop_assert!(!path.is_empty());
                for seg in &path {
                    prop_assert!(!seg.is_empty());
                    prop_assert_ne!(seg.as_str(), "..");
                    prop_assert!(!seg.contains('/'));
                    prop_assert!(!seg.contains('\\'));
                }
                let _ = zip.read(&path);
            }
        }
    }

    /// Fuzzes all `transfer::markdown::*` parsers against arbitrary Unicode.
    #[test]
    fn fuzz_transfer_markdown_parsers(
        text in any::<String>(),
        word in any::<String>(),
    ) {
        use crate::transfer::markdown::{
            Link, front_matter_aliases, inline_tags, normalize_tag, percent_decode,
            percent_encode_path, rewrite_links, split_front_matter, take_front_matter_tags,
        };

        let identity = rewrite_links(&text, |_| None);
        prop_assert_eq!(identity, text.as_str());

        let _ = rewrite_links(&text, |link| {
            let target = match link {
                Link::Wiki { target, .. } => target,
                Link::Markdown { url, .. } => url,
            };
            Some(format!("[x]({target})"))
        });

        let (front, body) = split_front_matter(&text);
        prop_assert!(text.ends_with(body));
        if let Some(front) = front {
            let _ = take_front_matter_tags(front);
            let _ = front_matter_aliases(front);
        }
        let _ = take_front_matter_tags(&text);
        let _ = front_matter_aliases(&text);

        if let Some(tag) = normalize_tag(&word) {
            prop_assert!(!tag.is_empty());
            prop_assert_eq!(normalize_tag(&tag), Some(tag));
        }

        for tag in inline_tags(&text) {
            prop_assert!(!tag.is_empty());
        }

        let _ = percent_decode(&text);
        let encoded = percent_encode_path(&text);
        prop_assert_eq!(percent_decode(&encoded), text);
    }

    /// Fuzzes all `channel_wire::*` JSON and Phoenix `Payload` parsers.
    #[test]
    fn fuzz_channel_wire_parsers(
        json in arbitrary_json_value(),
        raw_bytes in prop::collection::vec(any::<u8>(), 0..256),
        text in any::<String>(),
        status in any::<u16>(),
    ) {
        use crate::channel_wire::{
            binary, decode_id, format_link_error, json_payload, parse_auth_methods,
            parse_devices_online, parse_federated_invite_received, parse_invitation_accepted,
            parse_invitations_waiting, parse_link_info, parse_server_info, parse_trash_state,
            reply_binary, workspace_list,
        };
        use phoenix_channel_runtime::Payload;

        let _ = decode_id(&text);
        let _ = workspace_list(&json);
        let _ = parse_link_info(&json);
        let _ = parse_server_info(&json);
        let _ = parse_auth_methods(&json);
        let _ = format_link_error(status, Some(&json));
        let _ = format_link_error(status, None);

        let payloads = [
            Payload::Json(json.clone()),
            Payload::Binary(raw_bytes.clone()),
            Payload::Reply {
                status: "ok".to_owned(),
                response: Box::new(Payload::Json(json)),
            },
            Payload::Reply {
                status: "error".to_owned(),
                response: Box::new(Payload::Binary(raw_bytes)),
            },
        ];

        for payload in &payloads {
            let _ = binary(payload);
            let _ = reply_binary(payload);
            let _ = json_payload(payload);
            let _ = parse_trash_state(payload);
            let _ = parse_devices_online(payload);
            let _ = parse_invitations_waiting(payload);
            let _ = parse_invitation_accepted(payload);
            let _ = parse_federated_invite_received(payload);
        }
    }

    /// Fuzzes `references::linked_documents` against arbitrary Unicode and
    /// malformed `refmd://items/...` link strings.
    #[test]
    fn fuzz_references_linked_documents(
        workspace_bytes in prop::array::uniform16(any::<u8>()),
        text in any::<String>(),
        seg_a in "[A-Za-z0-9_=-]{0,40}",
        seg_b in "[A-Za-z0-9_=-]{0,40}",
    ) {
        let workspace = Id(workspace_bytes);
        let _ = crate::references::linked_documents(workspace, &text);

        let ws_enc = crate::encode_id(&workspace);
        let synthetic = format!(
            "[a](refmd://items/{ws_enc}/{seg_a}) [b](refmd://items/{seg_a}/{seg_b}) {text}"
        );
        let _ = crate::references::linked_documents(workspace, &synthetic);
    }
}
