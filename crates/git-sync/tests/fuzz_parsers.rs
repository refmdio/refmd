use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use proptest::prelude::*;
use refmd_git_sync::config::{Config, parse_remote_target};
use refmd_git_sync::host::{
    DocumentInfo, FolderInfo, Host, HostFuture, HttpRequest, HttpResponse, SshExecRequest,
    SshExecResponse,
};
use refmd_git_sync::merge::{ConflictSide, has_conflict_markers, merge, resolve_conflicts};
use refmd_git_sync::object::{Kind, Object, ObjectId, Store, parse_commit, parse_tree};
use refmd_git_sync::pack::{apply_delta, read as read_pack};
use refmd_git_sync::paths::{decode, document_path, document_title, encode};
use refmd_git_sync::pkt::{Reader as PktReader, demultiplex};
use refmd_git_sync::protocol::{Auth, Depth, Remote};
use refmd_git_sync::tree::files as tree_files;
use refmd_git_sync::{GitError, host::parse_http_date};
use serde_json::Value;

fn block_on_ready<F: Future>(fut: F) -> F::Output {
    let mut cx = Context::from_waker(Waker::noop());
    let mut fut = std::pin::pin!(fut);
    match Pin::as_mut(&mut fut).poll(&mut cx) {
        Poll::Ready(out) => out,
        Poll::Pending => panic!("MockHost future unexpectedly returned Pending"),
    }
}

struct MockHost {
    responses: Vec<Vec<u8>>,
    next: usize,
}

impl MockHost {
    fn new(responses: Vec<Vec<u8>>) -> Self {
        Self { responses, next: 0 }
    }

    fn next_body(&mut self) -> Vec<u8> {
        let body = self.responses.get(self.next).cloned().unwrap_or_default();
        self.next = self.next.saturating_add(1);
        body
    }
}

impl Host for MockHost {
    fn documents<'a>(
        &'a mut self,
        _workspace: Option<&'a str>,
    ) -> HostFuture<'a, Vec<DocumentInfo>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn document_text<'a>(&'a mut self, _document: &'a str) -> HostFuture<'a, String> {
        Box::pin(async { Ok(String::new()) })
    }

    fn folders<'a>(&'a mut self, _workspace: &'a str) -> HostFuture<'a, Option<Vec<FolderInfo>>> {
        Box::pin(async { Ok(None) })
    }

    fn create_folder<'a>(
        &'a mut self,
        _workspace: &'a str,
        _parent: Option<&'a str>,
        _title: &'a str,
    ) -> HostFuture<'a, String> {
        Box::pin(async { Ok(String::new()) })
    }

    fn create_document<'a>(
        &'a mut self,
        _workspace: &'a str,
        _parent: Option<&'a str>,
        _title: &'a str,
        _text: &'a str,
    ) -> HostFuture<'a, String> {
        Box::pin(async { Ok(String::new()) })
    }

    fn edit_document<'a>(
        &'a mut self,
        _document: &'a str,
        _start: usize,
        _end: usize,
        _insert: &'a str,
    ) -> HostFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn data_get<'a>(&'a mut self, _workspace: &'a str) -> HostFuture<'a, Value> {
        Box::pin(async { Ok(Value::Null) })
    }

    fn data_set<'a>(&'a mut self, _workspace: &'a str, _value: &'a Value) -> HostFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn fetch<'a>(&'a mut self, _request: &'a HttpRequest) -> HostFuture<'a, HttpResponse> {
        let body = self.next_body();
        Box::pin(async move {
            Ok(HttpResponse {
                status: 200,
                headers: Vec::new(),
                body,
            })
        })
    }

    fn ssh_exec<'a>(&'a mut self, _request: &'a SshExecRequest) -> HostFuture<'a, SshExecResponse> {
        let stdout = self.next_body();
        Box::pin(async move {
            Ok(SshExecResponse {
                stdout,
                stderr: String::new(),
                exit_status: 0,
            })
        })
    }

    fn credential<'a>(&'a mut self, _name: &'a str) -> HostFuture<'a, Option<String>> {
        Box::pin(async { Ok(None) })
    }

    fn set_credential<'a>(
        &'a mut self,
        _name: &'a str,
        _value: Option<&'a str>,
    ) -> HostFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn notify<'a>(&'a mut self, _title: &'a str, _body: &'a str) -> HostFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn now(&mut self) -> Option<i64> {
        Some(1_700_000_000)
    }
}

fn encode_varint(mut value: usize, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn pack_read_and_apply_delta_never_panic(
        pack in proptest::collection::vec(any::<u8>(), 0..512),
        base in proptest::collection::vec(any::<u8>(), 0..128),
        delta in proptest::collection::vec(any::<u8>(), 0..256),
    ) {
        let _ = read_pack(&pack);
        let _ = apply_delta(&base, &delta);
    }

    #[test]
    fn pack_forged_huge_sizes_never_oom(
        forged_count in (1_000_000u32..=u32::MAX),
        forged_target in (65usize << 20)..(usize::MAX / 2),
        base in proptest::collection::vec(any::<u8>(), 0..32),
        tail in proptest::collection::vec(any::<u8>(), 0..64),
    ) {
        // Forged PACK header with huge object count.
        let mut pack = Vec::with_capacity(32 + tail.len());
        pack.extend_from_slice(b"PACK");
        pack.extend_from_slice(&2u32.to_be_bytes());
        pack.extend_from_slice(&forged_count.to_be_bytes());
        pack.extend_from_slice(&tail);
        pack.extend_from_slice(&[0u8; 20]);
        assert!(read_pack(&pack).is_err());

        // Forged delta with matching source_size and huge target_size.
        let mut delta = Vec::new();
        encode_varint(base.len(), &mut delta);
        encode_varint(forged_target, &mut delta);
        delta.extend_from_slice(&tail);
        assert!(apply_delta(&base, &delta).is_err());
    }

    #[test]
    fn pkt_reader_and_demultiplex_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
        let mut reader = PktReader::new(&bytes);
        for _ in 0..128 {
            match reader.next_packet() {
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
        }
        let mut demux_reader = PktReader::new(&bytes);
        let _ = demultiplex(&mut demux_reader);
    }

    #[test]
    fn object_parsers_never_panic(
        tree_bytes in proptest::collection::vec(any::<u8>(), 0..512),
        commit_bytes in proptest::collection::vec(any::<u8>(), 0..512),
        hex_bytes in proptest::collection::vec(any::<u8>(), 0..64),
    ) {
        let _ = parse_tree(&tree_bytes);
        let _ = parse_commit(&commit_bytes);
        if let Ok(id) = ObjectId::from_hex(&hex_bytes) {
            prop_assert_eq!(ObjectId::from_hex(id.to_hex().as_bytes()).ok(), Some(id));
        }
    }

    #[test]
    fn tree_files_never_panics(
        tree_bytes in proptest::collection::vec(any::<u8>(), 0..256),
        folder in ".{0,64}",
    ) {
        let obj = Object::new(Kind::Tree, tree_bytes);
        let root = obj.id();
        let mut store = Store::new();
        store.insert(root, obj);
        let _ = tree_files(&store, root, &folder);
    }

    #[test]
    fn config_parsing_and_validation_never_panic(
        url in ".{0,128}",
        branch in ".{0,64}",
        folder in ".{0,64}",
        username in proptest::option::of(".{0,32}"),
        fp in proptest::option::of(".{0,64}"),
    ) {
        let _ = parse_remote_target(&url, username.as_deref());
        let cfg = Config {
            url,
            branch,
            folder,
            username,
            host_key_fingerprint: fp,
            included_documents: None,
            included_folders: BTreeSet::new(),
        };
        let _ = cfg.validated();
    }

    #[test]
    fn host_parse_http_date_never_panics(date in ".{0,96}") {
        let _ = parse_http_date(&date);
    }

    #[test]
    fn paths_codecs_never_panic(
        title in ".{0,128}",
        reserve in 0usize..64,
        location in ".{0,128}",
    ) {
        let encoded = encode(&title, reserve);
        let _ = decode(&encoded);
        let _ = decode(&title);
        let doc_path = document_path(&location);
        let _ = document_title(&doc_path);
        let _ = document_title(&location);
    }

    #[test]
    fn merge_and_conflict_resolution_never_panic(
        base in ".{0,128}",
        local in ".{0,128}",
        remote in ".{0,128}",
    ) {
        let merged = merge(&base, &local, &remote);
        let _ = has_conflict_markers(&merged.text);
        let _ = has_conflict_markers(&local);
        let resolved_local = resolve_conflicts(&merged.text, ConflictSide::Ours);
        let resolved_remote = resolve_conflicts(&merged.text, ConflictSide::Theirs);
        prop_assert!(!has_conflict_markers(&resolved_local));
        prop_assert!(!has_conflict_markers(&resolved_remote));
    }

    #[test]
    fn protocol_v0_and_v2_ref_and_pack_parsing_never_panic(
        adv_body in proptest::collection::vec(any::<u8>(), 0..512),
        fetch_body in proptest::collection::vec(any::<u8>(), 0..512),
        branch in "[a-zA-Z0-9/_-]{1,24}",
    ) {
        // Exercises parse_v0_refs and v2 ls-refs + read_v0_packfile / read_v2_packfile via Remote.
        let mut remote = Remote::new("https://example.test/org/repo.git", Auth::None);
        let mut host = MockHost::new(vec![adv_body.clone(), fetch_body.clone()]);
        if let Ok((Some(tip), session)) = block_on_ready(remote.branch(&mut host, &branch)) {
            let _ = block_on_ready(remote.fetch(&mut host, &session, tip, Depth::One));
        }

        // Also exercise v2 path directly by prefixing a valid v2 advertisement.
        let mut v2_adv = Vec::new();
        refmd_git_sync::pkt::line(&mut v2_adv, "version 2");
        refmd_git_sync::pkt::line(&mut v2_adv, "fetch=shallow");
        refmd_git_sync::pkt::flush(&mut v2_adv);
        let mut v2_ls = Vec::new();
        refmd_git_sync::pkt::line(
            &mut v2_ls,
            &format!("0123456789abcdef0123456789abcdef01234567 refs/heads/{branch}"),
        );
        refmd_git_sync::pkt::flush(&mut v2_ls);
        let mut host_v2 = MockHost::new(vec![v2_adv, v2_ls, fetch_body.clone()]);
        let mut remote_v2 = Remote::new("https://example.test/org/repo.git", Auth::None);
        if let Ok((Some(tip), session)) = block_on_ready(remote_v2.branch(&mut host_v2, &branch)) {
            let _ = block_on_ready(remote_v2.fetch(&mut host_v2, &session, tip, Depth::One));
        }

        // Exercise v0 path directly with a valid v0 ref advertisement followed by fuzzed pack body.
        let mut v0_adv = Vec::new();
        refmd_git_sync::pkt::line(&mut v0_adv, "# service=git-upload-pack");
        refmd_git_sync::pkt::flush(&mut v0_adv);
        refmd_git_sync::pkt::line(
            &mut v0_adv,
            &format!("0123456789abcdef0123456789abcdef01234567 refs/heads/{branch}\0side-band-64k"),
        );
        refmd_git_sync::pkt::flush(&mut v0_adv);
        let mut host_v0 = MockHost::new(vec![v0_adv, fetch_body]);
        let mut remote_v0 = Remote::new("https://example.test/org/repo.git", Auth::None);
        if let Ok((Some(tip), session)) = block_on_ready(remote_v0.branch(&mut host_v0, &branch)) {
            let _ = block_on_ready(remote_v0.fetch(&mut host_v0, &session, tip, Depth::One));
        }

        // Ensure GitError type is exercised without unused import warnings.
        let _: Result<(), GitError> = Ok(());
    }
}
