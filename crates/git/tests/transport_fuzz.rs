//! Property-based, structural-mutation, and BVA tests for `refmd-git` SSH and
//! TLS/HTTP transport parsers.

use proptest::prelude::*;
#[cfg(feature = "tls-http")]
use refmd_git::fuzz::fuzz_tls_http_records;
use refmd_git::fuzz::{fuzz_git_exec_command, fuzz_git_transport};
use refmd_git::rpc::{parse_ssh_exec_request, ssh_keygen_json};
use refmd_git::ssh_keys::{
    SshKeyKind, SshKeyPair, fingerprint_sha256, verify_host_key_signature,
    well_known_host_for_fingerprint,
};
use serde_json::{Value, json};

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

#[test]
fn bva_openssh_key_and_tls_record_boundaries() {
    let pair = SshKeyPair::generate(SshKeyKind::Ed25519, "bva@refmd").expect("ed25519 key");
    let pem = pair.to_openssh_private_key().expect("serialize key");
    assert!(SshKeyPair::parse_openssh_private_key(&pem).is_ok());
    assert!(SshKeyPair::parse_openssh_private_key("").is_err());
    assert!(SshKeyPair::parse_openssh_private_key("-").is_err());
    let trimmed = pem.trim_end();
    assert!(SshKeyPair::parse_openssh_private_key(&trimmed[..trimmed.len() - 1]).is_err());

    #[cfg(feature = "tls-http")]
    {
        fuzz_tls_http_records(&[]);
        fuzz_tls_http_records(&[0x16]);
        fuzz_tls_http_records(&[0x16, 0x03, 0x03, 0x00, 0x01, 0x00]);
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    // EC2: Mutated valid OpenSSH PEM key & host-key signatures.
    #[test]
    fn ec2_mutated_openssh_key_never_panics(
        op in any::<u8>(),
        pos in any::<usize>(),
        extra in prop::collection::vec(any::<u8>(), 0..16),
    ) {
        use std::sync::OnceLock;
        static VALID_PEM: OnceLock<String> = OnceLock::new();
        let pem = VALID_PEM.get_or_init(|| {
            SshKeyPair::generate(SshKeyKind::Ed25519, "fuzz@refmd")
                .expect("ed25519 key")
                .to_openssh_private_key()
                .expect("serialize key")
        });
        let mutated = mutate_bytes(pem.as_bytes(), op, pos, &extra);
        if let Ok(s) = std::str::from_utf8(&mutated) {
            let _ = SshKeyPair::parse_openssh_private_key(s);
        }
    }

    // EC4: Multi-line OpenSSH PEM & arbitrary bytes.
    #[test]
    fn ec4_openssh_private_key_parser_multiline_never_panics(
        raw in "(?s).{0,512}",
        inner in "[A-Za-z0-9+/=\r\n]{0,256}",
    ) {
        let _ = SshKeyPair::parse_openssh_private_key(&raw);
        let wrapped = format!(
            "-----BEGIN OPENSSH PRIVATE KEY-----\n{inner}\n-----END OPENSSH PRIVATE KEY-----\n"
        );
        let _ = SshKeyPair::parse_openssh_private_key(&wrapped);
    }

    #[test]
    fn ec4_host_key_signature_and_transport_never_panic(
        data in prop::collection::vec(any::<u8>(), 0..256),
        use_p384 in any::<bool>(),
        key_tail in prop::collection::vec(any::<u8>(), 0..160),
        sig_tail in prop::collection::vec(any::<u8>(), 0..160),
        exchange_hash in prop::collection::vec(any::<u8>(), 0..64),
    ) {
        fuzz_git_transport(&data);
        let fp = fingerprint_sha256(&data);
        prop_assert!(fp.starts_with("SHA256:"));
        let _ = well_known_host_for_fingerprint(&fp);

        let alg = if use_p384 {
            b"ecdsa-sha2-nistp384".as_slice()
        } else {
            b"ssh-ed25519".as_slice()
        };
        let mut host_blob = Vec::with_capacity(4 + alg.len() + key_tail.len());
        host_blob.extend_from_slice(&(alg.len() as u32).to_be_bytes());
        host_blob.extend_from_slice(alg);
        host_blob.extend_from_slice(&key_tail);

        let mut sig_blob = Vec::with_capacity(4 + alg.len() + sig_tail.len());
        sig_blob.extend_from_slice(&(alg.len() as u32).to_be_bytes());
        sig_blob.extend_from_slice(alg);
        sig_blob.extend_from_slice(&sig_tail);

        let _ = verify_host_key_signature(&host_blob, &sig_blob, &exchange_hash);

        #[cfg(feature = "tls-http")]
        fuzz_tls_http_records(&data);
    }

    #[test]
    fn ec4_format_git_exec_command_rejects_shell_injection_multiline(
        service_name in "(?s).{0,32}",
        repo_path in "(?s).{0,128}",
    ) {
        fuzz_git_exec_command(&service_name, &repo_path);
    }

    #[test]
    fn ec4_rpc_parsers_never_panic_on_multiline_json(
        raw_json in "(?s).{0,256}",
        username in "(?s).{0,32}",
        private_key in "(?s).{0,128}",
        service in "(?s).{0,32}",
        repo_path in "(?s).{0,64}",
        stdin_b64 in "(?s).{0,128}",
        alg in "(?s).{0,32}",
        comment in "(?s).{0,32}",
    ) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw_json) {
            let _ = parse_ssh_exec_request(&val, Some(1024));
            let _ = ssh_keygen_json(&val);
        }

        let exec_req = json!({
            "username": username,
            "private_key": private_key,
            "service": service,
            "repo_path": repo_path,
            "stdin": stdin_b64,
        });
        let _ = parse_ssh_exec_request(&exec_req, Some(1024));

        if SshKeyKind::from_name(&alg).is_none() {
            let keygen_req = json!({
                "algorithm": alg,
                "comment": comment,
            });
            let _ = ssh_keygen_json(&keygen_req);
        }
    }
}
