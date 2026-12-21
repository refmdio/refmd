#![no_main]

use libfuzzer_sys::fuzz_target;
use refmd_git_sync::{config, host, merge, object, pack, paths, pkt, tree};

fuzz_target!(|data: &[u8]| {
    let Some((&mode, payload)) = data.split_first() else {
        return;
    };

    match mode % 12 {
        // Git packfile parser (zlib decompression + OFS/REF delta resolution).
        0 => {
            let _ = pack::read(payload);
        }
        // Git delta application on arbitrary base/delta split.
        1 => {
            let split = payload.len() / 2;
            let (base, delta) = payload.split_at(split);
            let _ = pack::apply_delta(base, delta);
        }
        // Git pkt-line framing reader.
        2 => {
            let mut reader = pkt::Reader::new(payload);
            for _ in 0..64 {
                match reader.next_packet() {
                    Ok(Some(_)) => {}
                    _ => break,
                }
            }
        }
        // Git sideband demultiplexer.
        3 => {
            let mut reader = pkt::Reader::new(payload);
            let _ = pkt::demultiplex(&mut reader);
        }
        // Git tree object parser.
        4 => {
            let _ = object::parse_tree(payload);
        }
        // Git commit object parser.
        5 => {
            let _ = object::parse_commit(payload);
        }
        // Remote URL / SSH target & HTTP date parsers.
        6 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                let _ = config::parse_remote_target(text, None);
                let _ = config::parse_remote_target(text, Some("ssh.example.com"));
                let _ = host::parse_http_date(text);
            }
        }
        // Workspace path percent-decoding.
        7 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                let _ = paths::decode(text);
            }
        }
        // ObjectId hex parser & recursive tree file traversal.
        8 => {
            let _ = object::ObjectId::from_hex(payload);
            if let Ok(store) = pack::read(payload) {
                let tree_ids: Vec<object::ObjectId> = store
                    .iter()
                    .filter(|(_, obj)| obj.kind == object::Kind::Tree)
                    .map(|(&id, _)| id)
                    .take(8)
                    .collect();
                for root in tree_ids {
                    let _ = tree::files(&store, root, "");
                    let _ = tree::files(&store, root, "notes/sub");
                }
            }
        }
        // Three-way merge, conflict marker detection, and conflict resolution.
        9 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                let _ = merge::has_conflict_markers(text);
                let _ = merge::resolve_conflicts(text, merge::ConflictSide::Ours);
                let _ = merge::resolve_conflicts(text, merge::ConflictSide::Theirs);

                let parts: Vec<&str> = text.splitn(3, '\0').collect();
                if parts.len() == 3 {
                    let merged = merge::merge(parts[0], parts[1], parts[2]);
                    let _ = merge::has_conflict_markers(&merged.text);
                    let resolved_ours =
                        merge::resolve_conflicts(&merged.text, merge::ConflictSide::Ours);
                    let resolved_theirs =
                        merge::resolve_conflicts(&merged.text, merge::ConflictSide::Theirs);
                    assert!(!merge::has_conflict_markers(&resolved_ours));
                    assert!(!merge::has_conflict_markers(&resolved_theirs));
                }
            }
        }
        // Git sync Config validation (both JSON-deserialized and raw field strings).
        10 => {
            if let Ok(cfg) = serde_json::from_slice::<config::Config>(payload) {
                let _ = cfg.validated();
            }
            if let Ok(text) = std::str::from_utf8(payload) {
                let parts: Vec<&str> = text.splitn(4, '\0').collect();
                let cfg = config::Config {
                    url: parts.first().copied().unwrap_or_default().to_owned(),
                    branch: parts.get(1).copied().unwrap_or("main").to_owned(),
                    folder: parts.get(2).copied().unwrap_or_default().to_owned(),
                    username: parts.get(3).map(|s| (*s).to_owned()),
                    ..config::Config::default()
                };
                let _ = cfg.validated();
            }
        }
        // Workspace path encoding & document path/title conversions.
        _ => {
            if let Ok(text) = std::str::from_utf8(payload) {
                let encoded = paths::encode(text, 0);
                let _ = paths::encode(text, 16);
                let _ = paths::decode(&encoded);
                let doc_path = paths::document_path(text);
                let _ = paths::document_title(&doc_path);
                let _ = paths::document_title(text);
            }
        }
    }
});
