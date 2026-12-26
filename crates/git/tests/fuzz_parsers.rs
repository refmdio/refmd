//! Property-based, structural-mutation, and BVA tests for `refmd-git` codec,
//! merge, pkt-line, packfile, and smart-protocol parsers.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use proptest::prelude::*;
use refmd_git::config::{Config, parse_remote_target};
use refmd_git::fuzz::{
    fuzz_delta, fuzz_git_codec, fuzz_merge_three_way, fuzz_objects, fuzz_pack, fuzz_paths, fuzz_pkt,
};
use refmd_git::host::{
    DocumentInfo, FolderInfo, Host, HostFuture, HttpRequest, HttpResponse, SshExecRequest,
    SshExecResponse, parse_http_date,
};
use refmd_git::object::{Kind, Object, ObjectId, Signature, Store, encode_commit, encode_tree};
use refmd_git::pack::{apply_delta, read as read_pack, write as write_pack};
use refmd_git::protocol::{Auth, Depth, Remote};
use refmd_git::tree::files as tree_files;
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

fn mutate_bytes(seed: &[u8], op: u8, pos: usize, extra: &[u8]) -> Vec<u8> {
    let mut out = seed.to_vec();
    if out.is_empty() {
        out.extend_from_slice(extra);
        return out;
    }
    let idx = pos % out.len();
    match op % 5 {
        0 => out[idx] ^= 1u8 << ((op >> 3) & 7),
        1 => out.truncate(idx),
        2 => out.extend_from_slice(if extra.is_empty() { &[0x42] } else { extra }),
        3 => {
            let end = (idx + 1 + (extra.len() % 12)).min(out.len());
            out.drain(idx..end);
        }
        _ => {
            for (i, &b) in extra.iter().enumerate() {
                if idx + i < out.len() {
                    out[idx + i] = b;
                }
            }
        }
    }
    out
}

fn valid_sample_pack() -> Vec<u8> {
    let blob = Object::new(Kind::Blob, b"# Title\nLine 1\nLine 2\n".to_vec());
    let tree_data = encode_tree(&[refmd_git::object::TreeEntry {
        mode: refmd_git::object::MODE_FILE.to_owned(),
        name: "README.md".to_owned(),
        id: blob.id(),
    }]);
    let tree = Object::new(Kind::Tree, tree_data);
    let sig = Signature {
        name: "RefMD".into(),
        email: "fuzz@refmd.example".into(),
        time: 1_700_000_000,
    };
    let commit = Object::new(
        Kind::Commit,
        encode_commit(tree.id(), &[], &sig, "Initial\n"),
    );
    write_pack(&[blob, tree, commit])
}

#[test]
fn bva_pack_and_pkt_empty_1b_truncated_and_trailing() {
    let pack = valid_sample_pack();
    assert_eq!(read_pack(&pack).unwrap().len(), 3);
    assert!(read_pack(&[]).is_err());
    assert!(read_pack(b"P").is_err());
    assert!(read_pack(&pack[..pack.len() - 1]).is_err());
    let mut trailing = pack.clone();
    trailing.push(0x00);
    assert!(read_pack(&trailing).is_err());

    fuzz_pkt(&[]);
    fuzz_pkt(b"0");
    fuzz_pkt(b"0000");
    fuzz_pkt(b"0001");
    fuzz_pkt(b"0003");
    fuzz_pkt(b"ffff");
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    // EC1 + EC2: Valid PACK round-trip + header-preserving structural mutations.
    #[test]
    fn ec1_and_ec2_pack_round_trip_and_mutate(
        blob_data in prop::collection::vec(any::<u8>(), 0..256),
        op in any::<u8>(),
        pos in any::<usize>(),
        extra in prop::collection::vec(any::<u8>(), 0..16),
    ) {
        let blob = Object::new(Kind::Blob, blob_data.clone());
        let id = blob.id();
        let pack = write_pack(&[blob]);
        let store = read_pack(&pack).expect("valid pack must read back");
        prop_assert_eq!(store.get(&id).map(|o| o.data.as_slice()), Some(blob_data.as_slice()));

        fuzz_pack(&mutate_bytes(&pack, op, pos, &extra));
    }

    // EC3: Forged huge PACK object counts & delta target sizes never OOM.
    #[test]
    fn ec3_pack_forged_huge_sizes_never_oom(
        forged_count in 1_000_000u32..=u32::MAX,
        forged_target in (65usize << 20)..(usize::MAX / 2),
        base in prop::collection::vec(any::<u8>(), 0..32),
        tail in prop::collection::vec(any::<u8>(), 0..64),
    ) {
        let mut pack = Vec::with_capacity(32 + tail.len());
        pack.extend_from_slice(b"PACK");
        pack.extend_from_slice(&2u32.to_be_bytes());
        pack.extend_from_slice(&forged_count.to_be_bytes());
        pack.extend_from_slice(&tail);
        pack.extend_from_slice(&[0u8; 20]);
        prop_assert!(read_pack(&pack).is_err());

        let mut delta = Vec::new();
        encode_varint(base.len(), &mut delta);
        encode_varint(forged_target, &mut delta);
        delta.extend_from_slice(&tail);
        prop_assert!(apply_delta(&base, &delta).is_err());
    }

    // EC4: Multi-line 3-way merge (`(?s)` so real multi-line diffs & conflicts are tested!).
    #[test]
    fn ec4_multiline_three_way_merge_and_conflict_resolution(
        base in "(?s).{0,128}",
        local in "(?s).{0,128}",
        remote in "(?s).{0,128}",
    ) {
        fuzz_merge_three_way(&base, &local, &remote);
    }

    // EC4: Arbitrary bytes & multi-line strings across pack/delta/pkt/objects/config/paths.
    #[test]
    fn ec4_codec_objects_config_and_paths_never_panic(
        bytes in prop::collection::vec(any::<u8>(), 0..512),
        base in prop::collection::vec(any::<u8>(), 0..128),
        delta in prop::collection::vec(any::<u8>(), 0..256),
        url in "(?s).{0,128}",
        branch in "(?s).{0,64}",
        folder in "(?s).{0,64}",
        username in proptest::option::of("(?s).{0,32}"),
        fp in proptest::option::of("(?s).{0,64}"),
        reserve in 0usize..64,
    ) {
        fuzz_git_codec(&bytes);
        fuzz_pack(&bytes);
        fuzz_delta(&base, &delta);
        fuzz_pkt(&bytes);
        fuzz_objects(&bytes, &delta, &base);

        let obj = Object::new(Kind::Tree, bytes);
        let root = obj.id();
        let mut store = Store::new();
        store.insert(root, obj);
        let _ = tree_files(&store, root, &folder);

        let _ = parse_remote_target(&url, username.as_deref());
        let _ = parse_http_date(&url);
        let cfg = Config {
            url: url.clone(),
            branch,
            folder,
            username,
            host_key_fingerprint: fp,
            included_documents: None,
            included_folders: BTreeSet::new(),
        };
        let _ = cfg.validated();
        fuzz_paths(&url, reserve);
    }

    #[test]
    fn ec4_protocol_v0_and_v2_ref_and_pack_parsing_never_panic(
        adv_body in prop::collection::vec(any::<u8>(), 0..512),
        fetch_body in prop::collection::vec(any::<u8>(), 0..512),
        branch in "[a-zA-Z0-9/_-]{1,24}",
    ) {
        let mut remote = Remote::new("https://example.test/org/repo.git", Auth::None);
        let mut host = MockHost::new(vec![adv_body, fetch_body.clone()]);
        if let Ok((Some(tip), session)) = block_on_ready(remote.branch(&mut host, &branch)) {
            let _ = block_on_ready(remote.fetch(&mut host, &session, tip, Depth::One));
        }

        let mut v2_adv = Vec::new();
        refmd_git::pkt::line(&mut v2_adv, "version 2");
        refmd_git::pkt::line(&mut v2_adv, "fetch=shallow");
        refmd_git::pkt::flush(&mut v2_adv);
        let mut v2_ls = Vec::new();
        refmd_git::pkt::line(
            &mut v2_ls,
            &format!("0123456789abcdef0123456789abcdef01234567 refs/heads/{branch}"),
        );
        refmd_git::pkt::flush(&mut v2_ls);
        let mut host_v2 = MockHost::new(vec![v2_adv, v2_ls, fetch_body.clone()]);
        let mut remote_v2 = Remote::new("https://example.test/org/repo.git", Auth::None);
        if let Ok((Some(tip), session)) = block_on_ready(remote_v2.branch(&mut host_v2, &branch)) {
            let _ = block_on_ready(remote_v2.fetch(&mut host_v2, &session, tip, Depth::One));
        }

        let mut v0_adv = Vec::new();
        refmd_git::pkt::line(&mut v0_adv, "# service=git-upload-pack");
        refmd_git::pkt::flush(&mut v0_adv);
        refmd_git::pkt::line(
            &mut v0_adv,
            &format!("0123456789abcdef0123456789abcdef01234567 refs/heads/{branch}\0side-band-64k"),
        );
        refmd_git::pkt::flush(&mut v0_adv);
        let mut host_v0 = MockHost::new(vec![v0_adv, fetch_body]);
        let mut remote_v0 = Remote::new("https://example.test/org/repo.git", Auth::None);
        if let Ok((Some(tip), session)) = block_on_ready(remote_v0.branch(&mut host_v0, &branch)) {
            let _ = block_on_ready(remote_v0.fetch(&mut host_v0, &session, tip, Depth::One));
        }

        let _ = ObjectId::from_hex(b"0123456789abcdef0123456789abcdef01234567").unwrap();
    }
}
