//! Shared JSON RPC serialization and error mapping for `ssh_keygen` and
//! `ssh_exec`, used across the Desktop host, Web transport worker, and plugin
//! integration tests.

use base64ct::{Base64, Encoding};
use serde_json::{Value, json};

use crate::TransportError;
use crate::ssh::{GitSshService, SshGitExecRequest, SshGitExecResponse};
use crate::ssh_keys::{SshKeyKind, SshKeyPair};

/// Parsed JSON parameters of an `ssh_exec` RPC call.
pub struct ParsedSshExec {
    pub username: String,
    pub key: SshKeyPair,
    pub expected_host_fingerprint: Option<String>,
    pub service: GitSshService,
    pub repo_path: String,
    pub protocol_v2: bool,
    pub stdin: Vec<u8>,
}

impl ParsedSshExec {
    /// Borrows this request as an [`SshGitExecRequest`].
    pub fn as_request(&self) -> SshGitExecRequest<'_> {
        SshGitExecRequest {
            username: &self.username,
            key: &self.key,
            expected_host_fingerprint: self.expected_host_fingerprint.as_deref(),
            service: self.service,
            repo_path: &self.repo_path,
            protocol_v2: self.protocol_v2,
            stdin: &self.stdin,
        }
    }
}

/// Generates an SSH key pair from a JSON `ssh_keygen` request and serializes
/// the response object.
pub fn ssh_keygen_json(request: &Value) -> Result<Value, TransportError> {
    let kind = request["algorithm"]
        .as_str()
        .and_then(SshKeyKind::from_name)
        .unwrap_or(SshKeyKind::EcdsaP384);
    let comment = request["comment"].as_str().unwrap_or("refmd");
    let pair = SshKeyPair::generate(kind, comment)?;
    let generated = pair.to_generated()?;
    Ok(json!({
        "algorithm": generated.algorithm,
        "private_key": generated.private_key_openssh,
        "public_key": generated.public_key_openssh,
        "fingerprint": generated.fingerprint,
    }))
}

/// Parses the transport-independent fields of a JSON `ssh_exec` request.
pub fn parse_ssh_exec_request(
    request: &Value,
    max_stdin_bytes: Option<usize>,
) -> Result<ParsedSshExec, TransportError> {
    let username = request["username"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("git")
        .to_owned();
    let private_key_pem = request["private_key"]
        .as_str()
        .ok_or_else(|| TransportError::InvalidInput("missing private_key".into()))?;
    let key = SshKeyPair::parse_openssh_private_key(private_key_pem)?;
    let expected_host_fingerprint = request["expected_host_fingerprint"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    let service = request["service"]
        .as_str()
        .and_then(GitSshService::from_name)
        .ok_or_else(|| TransportError::InvalidInput("invalid Git SSH service".into()))?;
    let repo_path = request["repo_path"]
        .as_str()
        .ok_or_else(|| TransportError::InvalidInput("missing repo_path".into()))?
        .to_owned();
    let protocol_v2 = request["protocol_v2"].as_bool().unwrap_or(true);
    let stdin = match request["stdin"].as_str() {
        Some(b64) if !b64.is_empty() => {
            if let Some(limit) = max_stdin_bytes
                && b64.len() > limit / 3 * 4 + 4
            {
                return Err(TransportError::Limit(format!(
                    "SSH stdin is larger than {} MiB",
                    limit >> 20
                )));
            }
            Base64::decode_vec(b64)
                .map_err(|_| TransportError::InvalidInput("invalid base64 stdin".into()))?
        }
        _ => Vec::new(),
    };
    Ok(ParsedSshExec {
        username,
        key,
        expected_host_fingerprint,
        service,
        repo_path,
        protocol_v2,
        stdin,
    })
}

/// Serializes an [`SshGitExecResponse`] to the JSON shape expected by plugins.
pub fn ssh_exec_response_json(resp: &SshGitExecResponse) -> Value {
    json!({
        "stdout": Base64::encode_string(&resp.stdout),
        "stderr": resp.stderr,
        "exit_status": resp.exit_status,
        "host_key_algorithm": resp.host_key_algorithm,
        "host_key_fingerprint": resp.host_key_fingerprint,
        "kex_algorithm": resp.kex_algorithm,
    })
}

/// Maps a [`TransportError`] to the `(code, message)` pair expected by the
/// plugin ABI (`PluginError::new(code, message)`).
pub fn transport_error_code_and_message(err: &TransportError) -> (&'static str, String) {
    match err {
        TransportError::UntrustedHostKey {
            algorithm,
            fingerprint,
            well_known_host,
        } => (
            "untrusted_host_key",
            json!({
                "algorithm": algorithm,
                "fingerprint": fingerprint,
                "well_known_host": well_known_host,
            })
            .to_string(),
        ),
        TransportError::HostKeyMismatch {
            expected,
            actual,
            algorithm,
        } => (
            "host_key_mismatch",
            json!({
                "expected": expected,
                "actual": actual,
                "algorithm": algorithm,
            })
            .to_string(),
        ),
        TransportError::AuthFailed(msg) => ("auth_failed", msg.clone()),
        TransportError::InvalidInput(msg) => ("invalid", msg.clone()),
        TransportError::Limit(msg) => ("limit", msg.clone()),
        other => ("failed", other.to_string()),
    }
}

/// Serializes a [`TransportError`] as a Web Worker JSON error reply.
pub fn transport_error_reply_json(id: u64, err: &TransportError) -> Value {
    match err {
        TransportError::UntrustedHostKey {
            algorithm,
            fingerprint,
            well_known_host,
        } => json!({
            "id": id,
            "ok": false,
            "code": "untrusted_host_key",
            "message": format!("untrusted SSH host key ({algorithm}): {fingerprint}"),
            "algorithm": algorithm,
            "fingerprint": fingerprint,
            "well_known_host": well_known_host,
        }),
        TransportError::HostKeyMismatch {
            expected,
            actual,
            algorithm,
        } => json!({
            "id": id,
            "ok": false,
            "code": "host_key_mismatch",
            "message": format!("SSH host key mismatch: expected {expected}, got {actual}"),
            "expected": expected,
            "actual": actual,
            "algorithm": algorithm,
        }),
        _ => {
            let (code, message) = transport_error_code_and_message(err);
            json!({
                "id": id,
                "ok": false,
                "code": code,
                "message": message,
            })
        }
    }
}
