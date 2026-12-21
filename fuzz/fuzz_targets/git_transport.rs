#![no_main]

use libfuzzer_sys::fuzz_target;
use refmd_git_transport::rpc::{parse_ssh_exec_request, ssh_keygen_json};
use refmd_git_transport::ssh::{GitSshService, format_git_exec_command};
use refmd_git_transport::ssh_keys::{
    SshKeyKind, SshKeyPair, fingerprint_sha256, verify_host_key_signature,
    well_known_host_for_fingerprint,
};

fuzz_target!(|data: &[u8]| {
    let Some((&mode, payload)) = data.split_first() else {
        return;
    };

    match mode % 5 {
        // OpenSSH private key PEM parser (Ed25519 & ECDSA P-384).
        0 => {
            if let Ok(pem) = std::str::from_utf8(payload)
                && let Ok(pair) = SshKeyPair::parse_openssh_private_key(pem)
            {
                let pub_blob = pair.public_key_blob();
                let _ = fingerprint_sha256(&pub_blob);
                let _ = pair.to_openssh_public_key();
                let _ = pair.sign_ssh(b"fuzz-exchange-hash");
            }
        }
        // SSH server host-key signature verification & SHA-256 fingerprint helpers.
        1 => {
            let fp = fingerprint_sha256(payload);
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
        // Git SSH exec command formatting & service name parsing.
        2 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                let _ = GitSshService::from_name(text);
                let _ = SshKeyKind::from_name(text);
                if let Ok(cmd) = format_git_exec_command(GitSshService::UploadPack, text) {
                    assert!(cmd.starts_with("git-upload-pack '"));
                    assert!(cmd.ends_with('\''));
                    assert!(!cmd.contains('\n'));
                    assert!(!cmd.contains('\r'));
                    assert!(!cmd.contains('\0'));
                }
                if let Ok(cmd) = format_git_exec_command(GitSshService::ReceivePack, text) {
                    assert!(cmd.starts_with("git-receive-pack '"));
                    assert!(cmd.ends_with('\''));
                }
            }
        }
        // JSON RPC `ssh_exec` request parsing.
        3 => {
            if let Ok(value) = serde_json::from_slice::<serde_json::Value>(payload) {
                let _ = parse_ssh_exec_request(&value, Some(64 * 1024));
            }
        }
        // JSON RPC `ssh_keygen` request parsing & key generation.
        _ => {
            if let Ok(value) = serde_json::from_slice::<serde_json::Value>(payload)
                && value["comment"].as_str().is_none_or(|c| c.len() <= 256)
            {
                let _ = ssh_keygen_json(&value);
            }
        }
    }
});
