use proptest::prelude::*;
use refmd_git_transport::rpc::{parse_ssh_exec_request, ssh_keygen_json};
use refmd_git_transport::ssh::{GitSshService, format_git_exec_command};
use refmd_git_transport::ssh_keys::{
    SshKeyKind, SshKeyPair, fingerprint_sha256, verify_host_key_signature,
    well_known_host_for_fingerprint,
};
use serde_json::{Value, json};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn openssh_private_key_parser_never_panics(
        raw in ".{0,512}",
        inner in "[A-Za-z0-9+/=\n]{0,256}",
    ) {
        let _ = SshKeyPair::parse_openssh_private_key(&raw);
        let wrapped = format!(
            "-----BEGIN OPENSSH PRIVATE KEY-----\n{inner}\n-----END OPENSSH PRIVATE KEY-----\n"
        );
        let _ = SshKeyPair::parse_openssh_private_key(&wrapped);
    }

    #[test]
    fn host_key_signature_and_fingerprint_never_panic(
        host_key_blob in proptest::collection::vec(any::<u8>(), 0..256),
        sig_blob in proptest::collection::vec(any::<u8>(), 0..256),
        exchange_hash in proptest::collection::vec(any::<u8>(), 0..64),
    ) {
        let fp = fingerprint_sha256(&host_key_blob);
        prop_assert!(fp.starts_with("SHA256:"));
        let _ = well_known_host_for_fingerprint(&fp);
        let _ = verify_host_key_signature(&host_key_blob, &sig_blob, &exchange_hash);
    }

    #[test]
    fn host_key_signature_with_known_alg_prefix_never_panics(
        use_p384 in any::<bool>(),
        key_tail in proptest::collection::vec(any::<u8>(), 0..160),
        sig_tail in proptest::collection::vec(any::<u8>(), 0..160),
        exchange_hash in proptest::collection::vec(any::<u8>(), 0..64),
    ) {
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
    }

    #[test]
    fn format_git_exec_command_rejects_shell_injection_chars(
        service_name in ".{0,32}",
        repo_path in ".{0,128}",
    ) {
        let _ = GitSshService::from_name(&service_name);
        let _ = SshKeyKind::from_name(&service_name);
        for service in [GitSshService::UploadPack, GitSshService::ReceivePack] {
            if let Ok(cmd) = format_git_exec_command(service, &repo_path) {
                prop_assert!(!cmd.contains('\0'));
                prop_assert!(!cmd.contains('\r'));
                prop_assert!(!cmd.contains('\n'));
                prop_assert!(cmd.starts_with(service.command_name()));
            }
        }
    }

    #[test]
    fn rpc_parsers_never_panic_on_arbitrary_json(
        raw_json in ".{0,256}",
        username in ".{0,32}",
        private_key in ".{0,128}",
        service in ".{0,32}",
        repo_path in ".{0,64}",
        stdin_b64 in ".{0,128}",
        alg in ".{0,32}",
        comment in ".{0,32}",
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

        // Avoid generating real keys on every iteration when algorithm happens to match;
        // still exercise invalid/unknown algorithm parsing paths.
        if SshKeyKind::from_name(&alg).is_none() {
            let keygen_req = json!({
                "algorithm": alg,
                "comment": comment,
            });
            let _ = ssh_keygen_json(&keygen_req);
        }
    }
}
