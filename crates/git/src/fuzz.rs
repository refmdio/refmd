//! Single-source fuzz harnesses and invariant oracles for `refmd-git`.

use crate::{config, host, merge, object, pack, paths, pkt, tree};

/// Fuzzes Git packfile parsing and recursive tree traversal on parsed stores.
pub fn fuzz_pack(payload: &[u8]) {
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

/// Fuzzes Git delta application on `(base, delta)`.
pub fn fuzz_delta(base: &[u8], delta: &[u8]) {
    let _ = pack::apply_delta(base, delta);
}

/// Fuzzes Git pkt-line framing and sideband demultiplexing.
pub fn fuzz_pkt(payload: &[u8]) {
    let mut reader = pkt::Reader::new(payload);
    for _ in 0..128 {
        match reader.next_packet() {
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    let mut demux = pkt::Reader::new(payload);
    let _ = pkt::demultiplex(&mut demux);
}

/// Fuzzes Git tree, commit, and hex `ObjectId` parsers.
pub fn fuzz_objects(tree_bytes: &[u8], commit_bytes: &[u8], hex_bytes: &[u8]) {
    let _ = object::parse_tree(tree_bytes);
    let _ = object::parse_commit(commit_bytes);
    if let Ok(id) = object::ObjectId::from_hex(hex_bytes) {
        assert_eq!(
            object::ObjectId::from_hex(id.to_hex().as_bytes()).ok(),
            Some(id)
        );
    }
}

/// Fuzzes 3-way merge and conflict-resolution invariants:
/// resolving conflicts on either side must never leave conflict markers behind.
pub fn fuzz_merge_three_way(base: &str, local: &str, remote: &str) {
    let merged = merge::merge(base, local, remote);
    let _ = merge::has_conflict_markers(&merged.text);
    let resolved_ours = merge::resolve_conflicts(&merged.text, merge::ConflictSide::Ours);
    let resolved_theirs = merge::resolve_conflicts(&merged.text, merge::ConflictSide::Theirs);
    assert!(
        !merge::has_conflict_markers(&resolved_ours),
        "conflict markers remained after Ours resolution"
    );
    assert!(
        !merge::has_conflict_markers(&resolved_theirs),
        "conflict markers remained after Theirs resolution"
    );
}

/// Fuzzes workspace path encoding/decoding and document title/path conversions.
pub fn fuzz_paths(text: &str, reserve: usize) {
    let encoded = paths::encode(text, reserve);
    let _ = paths::decode(&encoded);
    let _ = paths::decode(text);
    let doc_path = paths::document_path(text);
    let _ = paths::document_title(&doc_path);
    let _ = paths::document_title(text);
}

/// Unified libFuzzer entrypoint for `git_codec` (all 12 modes).
pub fn fuzz_git_codec(data: &[u8]) {
    let Some((&mode, payload)) = data.split_first() else {
        return;
    };

    match mode % 12 {
        0 => fuzz_pack(payload),
        1 => {
            let (base, delta) = payload.split_at(payload.len() / 2);
            fuzz_delta(base, delta);
        }
        2 | 3 => fuzz_pkt(payload),
        4 => {
            let _ = object::parse_tree(payload);
        }
        5 => {
            let _ = object::parse_commit(payload);
        }
        6 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                let _ = config::parse_remote_target(text, None);
                let _ = config::parse_remote_target(text, Some("ssh.example.com"));
                let _ = host::parse_http_date(text);
            }
        }
        7 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                let _ = paths::decode(text);
            }
        }
        8 => {
            let _ = object::ObjectId::from_hex(payload);
            fuzz_pack(payload);
        }
        9 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                let _ = merge::has_conflict_markers(text);
                let _ = merge::resolve_conflicts(text, merge::ConflictSide::Ours);
                let _ = merge::resolve_conflicts(text, merge::ConflictSide::Theirs);
                let parts: Vec<&str> = text.splitn(3, '\0').collect();
                if parts.len() == 3 {
                    fuzz_merge_three_way(parts[0], parts[1], parts[2]);
                }
            }
        }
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
        _ => {
            if let Ok(text) = std::str::from_utf8(payload) {
                fuzz_paths(text, 0);
                fuzz_paths(text, 16);
            }
        }
    }
}

/// Fuzzes `format_git_exec_command` and asserts shell-injection invariants.
#[cfg(feature = "ssh")]
pub fn fuzz_git_exec_command(service_name: &str, repo_path: &str) {
    use crate::ssh::{GitSshService, format_git_exec_command};
    use crate::ssh_keys::SshKeyKind;

    let _ = GitSshService::from_name(service_name);
    let _ = SshKeyKind::from_name(service_name);
    for service in [GitSshService::UploadPack, GitSshService::ReceivePack] {
        if let Ok(cmd) = format_git_exec_command(service, repo_path) {
            assert!(cmd.starts_with(service.command_name()));
            assert!(cmd.ends_with('\''));
            assert!(!cmd.contains('\0'));
            assert!(!cmd.contains('\r'));
            assert!(!cmd.contains('\n'));
        }
    }
}

/// Fuzzes OpenSSH PEM parsing, host-key verification, exec command formatting,
/// and SSH JSON RPC parsing (unified `git_transport` entrypoint).
#[cfg(feature = "ssh")]
pub fn fuzz_git_transport(data: &[u8]) {
    use crate::rpc::{parse_ssh_exec_request, ssh_keygen_json};
    use crate::ssh_keys::{
        SshKeyPair, fingerprint_sha256, verify_host_key_signature, well_known_host_for_fingerprint,
    };

    let Some((&mode, payload)) = data.split_first() else {
        return;
    };

    match mode % 6 {
        0 => {
            if let Ok(pem) = std::str::from_utf8(payload)
                && let Ok(pair) = SshKeyPair::parse_openssh_private_key(pem)
            {
                let pub_blob = pair.public_key_blob();
                let fp = fingerprint_sha256(&pub_blob);
                assert!(fp.starts_with("SHA256:"));
                let _ = pair.to_openssh_public_key();
                let _ = pair.sign_ssh(b"fuzz-exchange-hash");
            }
        }
        1 => {
            let fp = fingerprint_sha256(payload);
            assert!(fp.starts_with("SHA256:"));
            let _ = well_known_host_for_fingerprint(&fp);

            if payload.len() >= 4 {
                let host_len = u16::from_le_bytes([payload[0], payload[1]]) as usize;
                let sig_len = u16::from_le_bytes([payload[2], payload[3]]) as usize;
                let rest = &payload[4..];
                let host_end = host_len.min(rest.len());
                let host_key_blob = &rest[..host_end];
                let after_host = &rest[host_end..];
                let sig_end = sig_len.min(after_host.len());
                let sig_blob = &after_host[..sig_end];
                let exchange_hash = &after_host[sig_end..];
                let _ = verify_host_key_signature(host_key_blob, sig_blob, exchange_hash);
            }
        }
        2 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                fuzz_git_exec_command(text, text);
            }
        }
        3 => {
            if let Ok(value) = serde_json::from_slice::<serde_json::Value>(payload) {
                let _ = parse_ssh_exec_request(&value, Some(64 * 1024));
            }
        }
        4 => {
            if let Ok(value) = serde_json::from_slice::<serde_json::Value>(payload)
                && value["comment"].as_str().is_none_or(|c| c.len() <= 256)
            {
                let _ = ssh_keygen_json(&value);
            }
        }
        _ => {
            #[cfg(feature = "tls-http")]
            fuzz_tls_http_records(payload);
        }
    }
}

/// Fuzzes the unbuffered TLS 1.3 + HTTP/1.1 client state machine by feeding
/// arbitrary server TLS record bytes over a synchronous in-memory `ByteStream`.
#[cfg(feature = "tls-http")]
pub fn fuzz_tls_http_records(server_bytes: &[u8]) {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, OnceLock};
    use std::task::{Context, Poll, Waker};

    use rustls::{ClientConfig, RootCertStore};

    use crate::tls_http::{TlsHttpRequest, https_request, tls_config_with_roots};
    use crate::{ByteStream, LocalFuture, TransportError};

    struct SliceStream {
        remaining: Vec<u8>,
        offset: usize,
    }

    impl ByteStream for SliceStream {
        fn read_chunk(&mut self) -> LocalFuture<'_, Result<Option<Vec<u8>>, TransportError>> {
            let chunk = if self.offset >= self.remaining.len() {
                None
            } else {
                let end = (self.offset + 1024).min(self.remaining.len());
                let out = self.remaining[self.offset..end].to_vec();
                self.offset = end;
                Some(out)
            };
            Box::pin(async move { Ok(chunk) })
        }

        fn write_all<'a>(
            &'a mut self,
            _data: &'a [u8],
        ) -> LocalFuture<'a, Result<(), TransportError>> {
            Box::pin(async { Ok(()) })
        }

        fn close(&mut self) -> LocalFuture<'_, Result<(), TransportError>> {
            Box::pin(async { Ok(()) })
        }
    }

    static TLS_CFG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    let cfg = TLS_CFG
        .get_or_init(|| tls_config_with_roots(RootCertStore::empty()).expect("empty root config"))
        .clone();

    let req = TlsHttpRequest {
        method: "GET".into(),
        host: "example.test".into(),
        port: 443,
        path_and_query: "/info/refs?service=git-upload-pack".into(),
        headers: vec![],
        body: vec![],
    };

    let mut stream = SliceStream {
        remaining: server_bytes.to_vec(),
        offset: 0,
    };
    let mut cx = Context::from_waker(Waker::noop());
    let mut fut = std::pin::pin!(https_request(&mut stream, &req, cfg));
    if let Poll::Ready(res) = Pin::as_mut(&mut fut).poll(&mut cx) {
        let _ = res;
    }
}
