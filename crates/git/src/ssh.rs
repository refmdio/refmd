//! Pure-Rust SSHv2 client specialized for Git (`git-upload-pack` and
//! `git-receive-pack`) over any async [`ByteStream`].
//!
//! - Post-quantum hybrid key exchange **`mlkem768x25519-sha256`** offered
//!   first (OpenSSH 9.9+/10+ & GitHub), falling back to `curve25519-sha256`.
//! - AEAD encryption via `aes256-gcm@openssh.com` / `aes128-gcm@openssh.com`
//!   (RFC 5647 + OpenSSH PROTOCOL §1.6).
//! - Public-key authentication with `ecdsa-sha2-nistp384` (OpenSSH Dec 2026
//!   default) and `ssh-ed25519` (compatibility).
//! - Mandatory server host-key signature verification and TOFU fingerprint
//!   pinning before sending user credentials.

use aes_gcm::aead::{AeadInOut, KeyInit};
use aes_gcm::{Aes128Gcm, Aes256Gcm, Nonce, Tag};
use ml_kem::{Decapsulate, DecapsulationKey768, EncapsulationKey768, Kem, KeyExport, MlKem768};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey as X25519Public, StaticSecret as X25519Secret};
use zeroize::Zeroizing;

use crate::ssh_keys::{
    SshKeyPair, WireReader, put_mpint, put_string, put_u32, verify_host_key_signature,
    well_known_host_for_fingerprint,
};
use crate::{ByteStream, MAX_TRANSFER_BYTES, TransportError};

const CLIENT_BANNER: &str = "SSH-2.0-refmd-git_0.1";

const KEX_ALGS: &str =
    "mlkem768x25519-sha256,curve25519-sha256,curve25519-sha256@libssh.org,ext-info-c";
const HOST_KEY_ALGS: &str =
    "ecdsa-sha2-nistp384,ssh-ed25519,ecdsa-sha2-nistp256,rsa-sha2-512,rsa-sha2-256";
const CIPHER_ALGS: &str = "aes256-gcm@openssh.com,aes128-gcm@openssh.com";
const MAC_ALGS: &str = "hmac-sha2-256"; // Ignored for AEAD ciphers, sent per RFC 4253.
const COMP_ALGS: &str = "none";

const SSH_MSG_DISCONNECT: u8 = 1;
const SSH_MSG_IGNORE: u8 = 2;
const SSH_MSG_UNIMPLEMENTED: u8 = 3;
const SSH_MSG_DEBUG: u8 = 4;
const SSH_MSG_SERVICE_REQUEST: u8 = 5;
const SSH_MSG_SERVICE_ACCEPT: u8 = 6;
const SSH_MSG_EXT_INFO: u8 = 7;
const SSH_MSG_KEXINIT: u8 = 20;
const SSH_MSG_NEWKEYS: u8 = 21;
const SSH_MSG_KEX_INIT: u8 = 30;
const SSH_MSG_KEX_REPLY: u8 = 31;
const SSH_MSG_USERAUTH_REQUEST: u8 = 50;
const SSH_MSG_USERAUTH_FAILURE: u8 = 51;
const SSH_MSG_USERAUTH_SUCCESS: u8 = 52;
const SSH_MSG_USERAUTH_BANNER: u8 = 53;
const SSH_MSG_GLOBAL_REQUEST: u8 = 80;
const SSH_MSG_REQUEST_FAILURE: u8 = 82;
const SSH_MSG_CHANNEL_OPEN: u8 = 90;
const SSH_MSG_CHANNEL_OPEN_CONFIRMATION: u8 = 91;
const SSH_MSG_CHANNEL_OPEN_FAILURE: u8 = 92;
const SSH_MSG_CHANNEL_WINDOW_ADJUST: u8 = 93;
const SSH_MSG_CHANNEL_DATA: u8 = 94;
const SSH_MSG_CHANNEL_EXTENDED_DATA: u8 = 95;
const SSH_MSG_CHANNEL_EOF: u8 = 96;
const SSH_MSG_CHANNEL_CLOSE: u8 = 97;
const SSH_MSG_CHANNEL_REQUEST: u8 = 98;
const SSH_MSG_CHANNEL_SUCCESS: u8 = 99;
const SSH_MSG_CHANNEL_FAILURE: u8 = 100;

const INITIAL_WINDOW: u32 = 2 * 1024 * 1024;
const MAX_CHANNEL_PACKET: u32 = 32 * 1024;

/// Allowed Git SSH services (arbitrary shell execution is forbidden).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitSshService {
    UploadPack,
    ReceivePack,
}

impl GitSshService {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "git-upload-pack" => Some(Self::UploadPack),
            "git-receive-pack" => Some(Self::ReceivePack),
            _ => None,
        }
    }

    pub fn command_name(self) -> &'static str {
        match self {
            Self::UploadPack => "git-upload-pack",
            Self::ReceivePack => "git-receive-pack",
        }
    }
}

/// Parameters for one Git-over-SSH command invocation.
pub struct SshGitExecRequest<'a> {
    pub username: &'a str,
    pub key: &'a SshKeyPair,
    /// Pinned server host key `SHA256:...` fingerprint. When `None`, the
    /// handshake stops before authentication and returns
    /// [`TransportError::UntrustedHostKey`] so the user can inspect and pin it.
    pub expected_host_fingerprint: Option<&'a str>,
    pub service: GitSshService,
    /// Repository path on the remote host (e.g. `org/repo.git`).
    pub repo_path: &'a str,
    /// Whether to request `GIT_PROTOCOL=version=2` via SSH `env`.
    pub protocol_v2: bool,
    /// Stdin payload to write to the remote Git process after opening.
    pub stdin: &'a [u8],
}

/// Result of a Git-over-SSH command execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshGitExecResponse {
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub exit_status: u32,
    pub host_key_algorithm: String,
    pub host_key_fingerprint: String,
    pub kex_algorithm: String,
}

/// Validates and safely single-quotes a repository path for `git-*-pack`.
pub fn format_git_exec_command(
    service: GitSshService,
    repo_path: &str,
) -> Result<String, TransportError> {
    let trimmed = repo_path.trim();
    if trimmed.is_empty() || trimmed.contains(['\0', '\r', '\n', '\'']) || trimmed.len() > 1024 {
        return Err(TransportError::InvalidInput(
            "invalid SSH repository path".into(),
        ));
    }
    Ok(format!("{} '{}'", service.command_name(), trimmed))
}

struct HandshakeOutcome {
    session_id: [u8; 32],
    host_alg: String,
    host_fp: String,
    kex_name: &'static str,
}

struct ChannelIo {
    remote_chan: u32,
    remote_window: u32,
    remote_max_pkt: u32,
    local_window: u32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Runs a single Git-over-SSH exec exchange (`git-upload-pack` or
/// `git-receive-pack`) over `stream`.
pub async fn ssh_git_exec<S: ByteStream>(
    stream: &mut S,
    req: &SshGitExecRequest<'_>,
) -> Result<SshGitExecResponse, TransportError> {
    let exec_cmd = format_git_exec_command(req.service, req.repo_path)?;
    let mut conn = SshTransport::new(stream);

    // 1-5. Banner, KEXINIT, KEX, host-key verification, NEWKEYS & AEAD activation.
    let handshake = perform_ssh_handshake(&mut conn, req.expected_host_fingerprint).await?;

    // 6. Request `ssh-userauth` service.
    let mut svc = vec![SSH_MSG_SERVICE_REQUEST];
    put_string(&mut svc, b"ssh-userauth");
    conn.send_packet(&svc).await?;
    let svc_rep = conn.read_packet_skip_ignore().await?;
    if svc_rep.first() != Some(&SSH_MSG_SERVICE_ACCEPT) {
        return Err(TransportError::Ssh("ssh-userauth service rejected".into()));
    }

    // 7. Public-key user authentication.
    authenticate_publickey(&mut conn, &handshake.session_id, req.username, req.key).await?;

    // 8. Open `session` channel.
    let mut io = open_session_channel(&mut conn).await?;

    // 9. Optional `GIT_PROTOCOL=version=2` env request (best-effort, want_reply=false).
    if req.protocol_v2 {
        let mut env_pkt = vec![SSH_MSG_CHANNEL_REQUEST];
        put_u32(&mut env_pkt, io.remote_chan);
        put_string(&mut env_pkt, b"env");
        env_pkt.push(0); // want_reply = false
        put_string(&mut env_pkt, b"GIT_PROTOCOL");
        put_string(&mut env_pkt, b"version=2");
        conn.send_packet(&env_pkt).await?;
    }

    // 10. Send `exec` request with validated Git command and wait for confirmation.
    send_exec_and_wait(&mut conn, &mut io, &exec_cmd).await?;

    // 11. Send stdin payload (respecting remote flow-control window) then EOF.
    send_channel_stdin(&mut conn, &mut io, req.stdin).await?;

    // 12. Read stdout, stderr, and exit-status until CHANNEL_CLOSE or EOF.
    let exit_status = read_channel_to_close(&mut conn, &mut io).await?;

    let _ = conn.send_disconnect(11, "done").await;
    let _ = conn.stream.close().await;

    Ok(SshGitExecResponse {
        stdout: io.stdout,
        stderr: String::from_utf8_lossy(&io.stderr).into_owned(),
        exit_status,
        host_key_algorithm: handshake.host_alg,
        host_key_fingerprint: handshake.host_fp,
        kex_algorithm: handshake.kex_name.to_owned(),
    })
}

async fn perform_ssh_handshake<S: ByteStream>(
    conn: &mut SshTransport<'_, S>,
    expected_host_fingerprint: Option<&str>,
) -> Result<HandshakeOutcome, TransportError> {
    // 1. Version banner exchange (RFC 4253 §4.2).
    conn.send_raw(format!("{CLIENT_BANNER}\r\n").as_bytes())
        .await?;
    let server_banner = conn.read_banner().await?;

    // 2. KEXINIT exchange.
    let client_kexinit = build_kexinit()?;
    conn.send_packet(&client_kexinit).await?;
    let server_kexinit = conn.read_packet_skip_ignore().await?;
    if server_kexinit.first() != Some(&SSH_MSG_KEXINIT) {
        return Err(TransportError::Ssh("expected SSH_MSG_KEXINIT".into()));
    }
    let negotiated = negotiate_kex(&server_kexinit)?;

    // 3. Key exchange (ML-KEM-768 + X25519 PQC hybrid preferred, X25519 fallback).
    let kex_out = match negotiated.kex {
        KexMethod::MlKem768X25519 => {
            run_mlkem768_x25519_kex(
                conn,
                CLIENT_BANNER.as_bytes(),
                server_banner.as_bytes(),
                &client_kexinit,
                &server_kexinit,
            )
            .await?
        }
        KexMethod::Curve25519 => {
            run_curve25519_kex(
                conn,
                CLIENT_BANNER.as_bytes(),
                server_banner.as_bytes(),
                &client_kexinit,
                &server_kexinit,
            )
            .await?
        }
    };

    // 4. Verify server host-key signature & pinned fingerprint BEFORE sending userauth.
    let (host_alg, host_fp) = verify_host_key_signature(
        &kex_out.host_key_blob,
        &kex_out.signature_blob,
        &kex_out.exchange_hash,
    )?;

    match expected_host_fingerprint {
        None => {
            let _ = conn
                .send_disconnect(11, "host key verification required")
                .await;
            return Err(TransportError::UntrustedHostKey {
                algorithm: host_alg,
                fingerprint: host_fp.clone(),
                well_known_host: well_known_host_for_fingerprint(&host_fp).map(str::to_owned),
            });
        }
        Some(expected) if expected.trim() != host_fp => {
            let _ = conn.send_disconnect(9, "host key mismatch").await;
            return Err(TransportError::HostKeyMismatch {
                expected: expected.trim().to_owned(),
                actual: host_fp,
                algorithm: host_alg,
            });
        }
        Some(_) => {}
    }

    // 5. NEWKEYS & activate AEAD ciphers.
    conn.send_packet(&[SSH_MSG_NEWKEYS]).await?;
    let nk = conn.read_packet_skip_ignore().await?;
    if nk.first() != Some(&SSH_MSG_NEWKEYS) {
        return Err(TransportError::Ssh("expected SSH_MSG_NEWKEYS".into()));
    }
    let session_id = kex_out.exchange_hash;
    conn.activate_aead(negotiated.cipher, &kex_out.k_wire, &session_id)?;

    Ok(HandshakeOutcome {
        session_id,
        host_alg,
        host_fp,
        kex_name: negotiated.kex.name(),
    })
}

async fn open_session_channel<S: ByteStream>(
    conn: &mut SshTransport<'_, S>,
) -> Result<ChannelIo, TransportError> {
    let local_chan: u32 = 0;
    let mut open = vec![SSH_MSG_CHANNEL_OPEN];
    put_string(&mut open, b"session");
    put_u32(&mut open, local_chan);
    put_u32(&mut open, INITIAL_WINDOW);
    put_u32(&mut open, MAX_CHANNEL_PACKET);
    conn.send_packet(&open).await?;

    let (remote_chan, remote_window, remote_max_pkt) = loop {
        let pkt = conn.read_packet_skip_ignore().await?;
        match pkt.first().copied() {
            Some(SSH_MSG_CHANNEL_OPEN_CONFIRMATION) => {
                let mut r = WireReader::new(&pkt[1..]);
                let _recip = r.read_u32()?;
                let sender = r.read_u32()?;
                let win = r.read_u32()?;
                let max_pkt = r.read_u32()?;
                break (sender, win, max_pkt.clamp(1024, MAX_CHANNEL_PACKET));
            }
            Some(SSH_MSG_CHANNEL_OPEN_FAILURE) => {
                return Err(TransportError::Ssh(
                    "SSH session channel open failed".into(),
                ));
            }
            Some(SSH_MSG_GLOBAL_REQUEST) => {
                reply_global_request_failure(conn, &pkt[1..]).await?;
            }
            _ => continue,
        }
    };

    Ok(ChannelIo {
        remote_chan,
        remote_window,
        remote_max_pkt,
        local_window: INITIAL_WINDOW,
        stdout: Vec::new(),
        stderr: Vec::new(),
    })
}

async fn send_exec_and_wait<S: ByteStream>(
    conn: &mut SshTransport<'_, S>,
    io: &mut ChannelIo,
    exec_cmd: &str,
) -> Result<(), TransportError> {
    let mut exec_pkt = vec![SSH_MSG_CHANNEL_REQUEST];
    put_u32(&mut exec_pkt, io.remote_chan);
    put_string(&mut exec_pkt, b"exec");
    exec_pkt.push(1); // want_reply = true
    put_string(&mut exec_pkt, exec_cmd.as_bytes());
    conn.send_packet(&exec_pkt).await?;

    // Wait for CHANNEL_SUCCESS (also buffering any early stdout/stderr!).
    loop {
        let pkt = conn.read_packet_skip_ignore().await?;
        match pkt.first().copied() {
            Some(SSH_MSG_CHANNEL_SUCCESS) => return Ok(()),
            Some(SSH_MSG_CHANNEL_FAILURE) => {
                return Err(TransportError::Ssh(format!(
                    "remote server rejected `{exec_cmd}`"
                )));
            }
            Some(SSH_MSG_CHANNEL_WINDOW_ADJUST) => {
                let mut r = WireReader::new(&pkt[1..]);
                let _ = r.read_u32()?;
                io.remote_window = io.remote_window.saturating_add(r.read_u32()?);
            }
            Some(SSH_MSG_CHANNEL_DATA) => {
                consume_channel_data(
                    conn,
                    &pkt[1..],
                    io.remote_chan,
                    &mut io.local_window,
                    &mut io.stdout,
                )
                .await?;
            }
            Some(SSH_MSG_CHANNEL_EXTENDED_DATA) => {
                consume_extended_data(
                    conn,
                    &pkt[1..],
                    io.remote_chan,
                    &mut io.local_window,
                    &mut io.stderr,
                )
                .await?;
            }
            Some(SSH_MSG_GLOBAL_REQUEST) => {
                reply_global_request_failure(conn, &pkt[1..]).await?;
            }
            _ => continue,
        }
    }
}

async fn send_channel_stdin<S: ByteStream>(
    conn: &mut SshTransport<'_, S>,
    io: &mut ChannelIo,
    stdin: &[u8],
) -> Result<(), TransportError> {
    let mut stdin_pos = 0usize;
    while stdin_pos < stdin.len() {
        while io.remote_window == 0 {
            let pkt = conn.read_packet_skip_ignore().await?;
            match pkt.first().copied() {
                Some(SSH_MSG_CHANNEL_WINDOW_ADJUST) => {
                    let mut r = WireReader::new(&pkt[1..]);
                    let _ = r.read_u32()?;
                    io.remote_window = io.remote_window.saturating_add(r.read_u32()?);
                }
                Some(SSH_MSG_CHANNEL_DATA) => {
                    consume_channel_data(
                        conn,
                        &pkt[1..],
                        io.remote_chan,
                        &mut io.local_window,
                        &mut io.stdout,
                    )
                    .await?;
                }
                Some(SSH_MSG_CHANNEL_EXTENDED_DATA) => {
                    consume_extended_data(
                        conn,
                        &pkt[1..],
                        io.remote_chan,
                        &mut io.local_window,
                        &mut io.stderr,
                    )
                    .await?;
                }
                Some(SSH_MSG_CHANNEL_EOF | SSH_MSG_CHANNEL_CLOSE) => {
                    stdin_pos = stdin.len();
                    break;
                }
                Some(SSH_MSG_GLOBAL_REQUEST) => {
                    reply_global_request_failure(conn, &pkt[1..]).await?;
                }
                _ => {}
            }
        }
        if stdin_pos >= stdin.len() {
            break;
        }
        let chunk_len = (stdin.len() - stdin_pos)
            .min(io.remote_window as usize)
            .min(io.remote_max_pkt as usize);
        let mut data_pkt = vec![SSH_MSG_CHANNEL_DATA];
        put_u32(&mut data_pkt, io.remote_chan);
        put_string(&mut data_pkt, &stdin[stdin_pos..stdin_pos + chunk_len]);
        conn.send_packet(&data_pkt).await?;
        stdin_pos += chunk_len;
        io.remote_window = io.remote_window.saturating_sub(chunk_len as u32);
    }

    let mut eof_pkt = vec![SSH_MSG_CHANNEL_EOF];
    put_u32(&mut eof_pkt, io.remote_chan);
    conn.send_packet(&eof_pkt).await
}

async fn read_channel_to_close<S: ByteStream>(
    conn: &mut SshTransport<'_, S>,
    io: &mut ChannelIo,
) -> Result<u32, TransportError> {
    let mut exit_status: u32 = 0;
    let mut got_close = false;
    while !got_close {
        let pkt = match conn.read_packet_skip_ignore().await {
            Ok(p) => p,
            Err(TransportError::Io(_)) => break,
            Err(e) => return Err(e),
        };
        match pkt.first().copied() {
            Some(SSH_MSG_CHANNEL_DATA) => {
                consume_channel_data(
                    conn,
                    &pkt[1..],
                    io.remote_chan,
                    &mut io.local_window,
                    &mut io.stdout,
                )
                .await?;
            }
            Some(SSH_MSG_CHANNEL_EXTENDED_DATA) => {
                consume_extended_data(
                    conn,
                    &pkt[1..],
                    io.remote_chan,
                    &mut io.local_window,
                    &mut io.stderr,
                )
                .await?;
            }
            Some(SSH_MSG_CHANNEL_REQUEST) => {
                let mut r = WireReader::new(&pkt[1..]);
                let _recip = r.read_u32()?;
                let rtype = r.read_str()?;
                let _want_reply = r.read_u8()?;
                if rtype == "exit-status" {
                    exit_status = r.read_u32()?;
                }
            }
            Some(SSH_MSG_CHANNEL_CLOSE) => {
                let mut close_pkt = vec![SSH_MSG_CHANNEL_CLOSE];
                put_u32(&mut close_pkt, io.remote_chan);
                let _ = conn.send_packet(&close_pkt).await;
                got_close = true;
            }
            Some(SSH_MSG_GLOBAL_REQUEST) => {
                reply_global_request_failure(conn, &pkt[1..]).await?;
            }
            _ => {}
        }
    }
    Ok(exit_status)
}

async fn consume_channel_data<S: ByteStream>(
    conn: &mut SshTransport<'_, S>,
    body: &[u8],
    remote_chan: u32,
    local_window: &mut u32,
    out: &mut Vec<u8>,
) -> Result<(), TransportError> {
    let mut r = WireReader::new(body);
    let _recip = r.read_u32()?;
    let data = r.read_bytes()?;
    if out.len().saturating_add(data.len()) > MAX_TRANSFER_BYTES {
        return Err(TransportError::Limit("SSH stdout exceeded 64 MiB".into()));
    }
    out.extend_from_slice(data);
    replenish_window(conn, remote_chan, local_window, data.len() as u32).await
}

async fn consume_extended_data<S: ByteStream>(
    conn: &mut SshTransport<'_, S>,
    body: &[u8],
    remote_chan: u32,
    local_window: &mut u32,
    out: &mut Vec<u8>,
) -> Result<(), TransportError> {
    let mut r = WireReader::new(body);
    let _recip = r.read_u32()?;
    let _dtype = r.read_u32()?;
    let data = r.read_bytes()?;
    if out.len() < 256 * 1024 {
        let keep = data.len().min(256 * 1024 - out.len());
        out.extend_from_slice(&data[..keep]);
    }
    replenish_window(conn, remote_chan, local_window, data.len() as u32).await
}

async fn replenish_window<S: ByteStream>(
    conn: &mut SshTransport<'_, S>,
    remote_chan: u32,
    local_window: &mut u32,
    consumed: u32,
) -> Result<(), TransportError> {
    *local_window = local_window.saturating_sub(consumed);
    if *local_window < INITIAL_WINDOW / 2 {
        let add = INITIAL_WINDOW - *local_window;
        *local_window = INITIAL_WINDOW;
        let mut adj = vec![SSH_MSG_CHANNEL_WINDOW_ADJUST];
        put_u32(&mut adj, remote_chan);
        put_u32(&mut adj, add);
        conn.send_packet(&adj).await?;
    }
    Ok(())
}

async fn reply_global_request_failure<S: ByteStream>(
    conn: &mut SshTransport<'_, S>,
    body: &[u8],
) -> Result<(), TransportError> {
    let mut r = WireReader::new(body);
    let _name = r.read_str()?;
    let want_reply = r.read_u8()? != 0;
    if want_reply {
        conn.send_packet(&[SSH_MSG_REQUEST_FAILURE]).await?;
    }
    Ok(())
}

async fn authenticate_publickey<S: ByteStream>(
    conn: &mut SshTransport<'_, S>,
    session_id: &[u8],
    username: &str,
    key: &SshKeyPair,
) -> Result<(), TransportError> {
    let alg = key.algorithm();
    let pub_blob = key.public_key_blob();

    let mut to_sign = Vec::new();
    put_string(&mut to_sign, session_id);
    to_sign.push(SSH_MSG_USERAUTH_REQUEST);
    put_string(&mut to_sign, username.as_bytes());
    put_string(&mut to_sign, b"ssh-connection");
    put_string(&mut to_sign, b"publickey");
    to_sign.push(1); // TRUE
    put_string(&mut to_sign, alg.as_bytes());
    put_string(&mut to_sign, &pub_blob);

    let sig_blob = key.sign_ssh(&to_sign);

    let mut pkt = vec![SSH_MSG_USERAUTH_REQUEST];
    put_string(&mut pkt, username.as_bytes());
    put_string(&mut pkt, b"ssh-connection");
    put_string(&mut pkt, b"publickey");
    pkt.push(1);
    put_string(&mut pkt, alg.as_bytes());
    put_string(&mut pkt, &pub_blob);
    put_string(&mut pkt, &sig_blob);
    conn.send_packet(&pkt).await?;

    loop {
        let rep = conn.read_packet_skip_ignore().await?;
        match rep.first().copied() {
            Some(SSH_MSG_USERAUTH_SUCCESS) => return Ok(()),
            Some(SSH_MSG_USERAUTH_BANNER) => continue,
            Some(SSH_MSG_USERAUTH_FAILURE) => {
                return Err(TransportError::AuthFailed(
                    "SSH public key was rejected by the server".into(),
                ));
            }
            Some(other) => {
                return Err(TransportError::Ssh(format!(
                    "unexpected message {other} during SSH userauth"
                )));
            }
            None => return Err(TransportError::Ssh("empty SSH userauth response".into())),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KexMethod {
    MlKem768X25519,
    Curve25519,
}

impl KexMethod {
    fn name(self) -> &'static str {
        match self {
            Self::MlKem768X25519 => "mlkem768x25519-sha256",
            Self::Curve25519 => "curve25519-sha256",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CipherKind {
    Aes256Gcm,
    Aes128Gcm,
}

impl CipherKind {
    fn key_len(self) -> usize {
        match self {
            Self::Aes256Gcm => 32,
            Self::Aes128Gcm => 16,
        }
    }
}

struct Negotiated {
    kex: KexMethod,
    cipher: CipherKind,
}

fn build_kexinit() -> Result<Vec<u8>, TransportError> {
    let mut cookie = [0u8; 16];
    getrandom::fill(&mut cookie)
        .map_err(|e| TransportError::Ssh(format!("random cookie failed: {e}")))?;
    let mut pkt = vec![SSH_MSG_KEXINIT];
    pkt.extend_from_slice(&cookie);
    put_string(&mut pkt, KEX_ALGS.as_bytes());
    put_string(&mut pkt, HOST_KEY_ALGS.as_bytes());
    put_string(&mut pkt, CIPHER_ALGS.as_bytes()); // c2s
    put_string(&mut pkt, CIPHER_ALGS.as_bytes()); // s2c
    put_string(&mut pkt, MAC_ALGS.as_bytes()); // c2s
    put_string(&mut pkt, MAC_ALGS.as_bytes()); // s2c
    put_string(&mut pkt, COMP_ALGS.as_bytes()); // c2s
    put_string(&mut pkt, COMP_ALGS.as_bytes()); // s2c
    put_string(&mut pkt, b""); // lang c2s
    put_string(&mut pkt, b""); // lang s2c
    pkt.push(0); // first_kex_packet_follows = FALSE
    put_u32(&mut pkt, 0); // reserved
    Ok(pkt)
}

fn negotiate_kex(server_kexinit: &[u8]) -> Result<Negotiated, TransportError> {
    let mut r = WireReader::new(&server_kexinit[1..]);
    let _cookie = r.read_exact(16)?;
    let s_kex = r.read_str()?;
    let s_host = r.read_str()?;
    let s_c2s = r.read_str()?;
    let s_s2c = r.read_str()?;
    let _mac_c2s = r.read_str()?;
    let _mac_s2c = r.read_str()?;
    let _comp_c2s = r.read_str()?;
    let _comp_s2c = r.read_str()?;

    let kex_name = pick_first(KEX_ALGS, s_kex).ok_or_else(|| {
        TransportError::Ssh(format!("no common SSH KEX algorithm (server: {s_kex})"))
    })?;
    let kex = match kex_name {
        "mlkem768x25519-sha256" => KexMethod::MlKem768X25519,
        "curve25519-sha256" | "curve25519-sha256@libssh.org" => KexMethod::Curve25519,
        _ => return Err(TransportError::Ssh(format!("unsupported KEX {kex_name}"))),
    };

    if pick_first(HOST_KEY_ALGS, s_host).is_none() {
        return Err(TransportError::Ssh(format!(
            "no common SSH host key algorithm (server: {s_host})"
        )));
    }

    let c2s = pick_first(CIPHER_ALGS, s_c2s).ok_or_else(|| {
        TransportError::Ssh(format!("no common SSH cipher c2s (server: {s_c2s})"))
    })?;
    let s2c = pick_first(CIPHER_ALGS, s_s2c).ok_or_else(|| {
        TransportError::Ssh(format!("no common SSH cipher s2c (server: {s_s2c})"))
    })?;
    if c2s != s2c {
        return Err(TransportError::Ssh(
            "asymmetric SSH AEAD ciphers not supported".into(),
        ));
    }
    let cipher = match c2s {
        "aes256-gcm@openssh.com" => CipherKind::Aes256Gcm,
        "aes128-gcm@openssh.com" => CipherKind::Aes128Gcm,
        _ => return Err(TransportError::Ssh(format!("unsupported cipher {c2s}"))),
    };

    Ok(Negotiated { kex, cipher })
}

fn pick_first<'a>(client_list: &'a str, server_list: &str) -> Option<&'a str> {
    let server: Vec<&str> = server_list.split(',').collect();
    client_list
        .split(',')
        .find(|alg| *alg != "ext-info-c" && server.contains(alg))
}

struct KexOutput {
    host_key_blob: Vec<u8>,
    signature_blob: Vec<u8>,
    exchange_hash: [u8; 32],
    /// Wire-encoded shared secret `K` (`string` for ML-KEM hybrid, `mpint` for X25519).
    k_wire: Zeroizing<Vec<u8>>,
}

async fn run_mlkem768_x25519_kex<S: ByteStream>(
    conn: &mut SshTransport<'_, S>,
    v_c: &[u8],
    v_s: &[u8],
    i_c: &[u8],
    i_s: &[u8],
) -> Result<KexOutput, TransportError> {
    let (dk, ek): (DecapsulationKey768, EncapsulationKey768) = MlKem768::generate_keypair();
    let ek_bytes = ek.to_bytes();

    let mut x_seed = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *x_seed)
        .map_err(|e| TransportError::Ssh(format!("X25519 keygen failed: {e}")))?;
    let x_sk = X25519Secret::from(*x_seed);
    let x_pk = X25519Public::from(&x_sk);

    let mut c_init = Vec::with_capacity(ek_bytes.len() + 32);
    c_init.extend_from_slice(ek_bytes.as_slice());
    c_init.extend_from_slice(x_pk.as_bytes());

    let mut init_pkt = vec![SSH_MSG_KEX_INIT];
    put_string(&mut init_pkt, &c_init);
    conn.send_packet(&init_pkt).await?;

    let reply = conn.read_packet_skip_ignore().await?;
    if reply.first() != Some(&SSH_MSG_KEX_REPLY) {
        return Err(TransportError::Ssh(
            "expected SSH_MSG_KEX_HYBRID_REPLY".into(),
        ));
    }
    let mut r = WireReader::new(&reply[1..]);
    let host_key_blob = r.read_bytes()?.to_vec();
    let s_reply = r.read_bytes()?;
    let signature_blob = r.read_bytes()?.to_vec();

    if s_reply.len() != 1088 + 32 {
        return Err(TransportError::Ssh(format!(
            "unexpected ML-KEM-768+X25519 server reply size: {}",
            s_reply.len()
        )));
    }
    let ct = &s_reply[..1088];
    let server_x_arr: [u8; 32] = s_reply[1088..1120]
        .try_into()
        .map_err(|_| TransportError::Ssh("invalid server X25519 key".into()))?;
    let k_pq = dk
        .decapsulate_slice(ct)
        .map_err(|_| TransportError::Ssh("ML-KEM-768 decapsulation failed".into()))?;
    let k_cl = x_sk.diffie_hellman(&X25519Public::from(server_x_arr));
    if k_cl.as_bytes().iter().all(|&b| b == 0) {
        return Err(TransportError::Ssh(
            "rejected all-zero X25519 shared secret".into(),
        ));
    }

    let mut combined = Sha256::new();
    combined.update(k_pq.as_slice());
    combined.update(k_cl.as_bytes());
    let k_hash = combined.finalize();

    // Per draft-ietf-sshm-mlkem-hybrid-kex / OpenSSH: K is encoded as SSH `string`.
    let mut k_wire = Zeroizing::new(Vec::with_capacity(36));
    put_string(&mut k_wire, &k_hash);

    let exchange_hash = compute_exchange_hash(
        v_c,
        v_s,
        i_c,
        i_s,
        &host_key_blob,
        &c_init,
        s_reply,
        &k_wire,
    );
    Ok(KexOutput {
        host_key_blob,
        signature_blob,
        exchange_hash,
        k_wire,
    })
}

async fn run_curve25519_kex<S: ByteStream>(
    conn: &mut SshTransport<'_, S>,
    v_c: &[u8],
    v_s: &[u8],
    i_c: &[u8],
    i_s: &[u8],
) -> Result<KexOutput, TransportError> {
    let mut x_seed = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *x_seed)
        .map_err(|e| TransportError::Ssh(format!("X25519 keygen failed: {e}")))?;
    let x_sk = X25519Secret::from(*x_seed);
    let x_pk = X25519Public::from(&x_sk);

    let mut init_pkt = vec![SSH_MSG_KEX_INIT];
    put_string(&mut init_pkt, x_pk.as_bytes());
    conn.send_packet(&init_pkt).await?;

    let reply = conn.read_packet_skip_ignore().await?;
    if reply.first() != Some(&SSH_MSG_KEX_REPLY) {
        return Err(TransportError::Ssh(
            "expected SSH_MSG_KEX_ECDH_REPLY".into(),
        ));
    }
    let mut r = WireReader::new(&reply[1..]);
    let host_key_blob = r.read_bytes()?.to_vec();
    let server_pk_bytes = r.read_bytes()?;
    let signature_blob = r.read_bytes()?.to_vec();

    let server_x_arr: [u8; 32] = server_pk_bytes
        .try_into()
        .map_err(|_| TransportError::Ssh("invalid server X25519 public key length".into()))?;
    let shared = x_sk.diffie_hellman(&X25519Public::from(server_x_arr));
    if shared.as_bytes().iter().all(|&b| b == 0) {
        return Err(TransportError::Ssh(
            "rejected all-zero X25519 shared secret".into(),
        ));
    }

    let mut k_wire = Zeroizing::new(Vec::with_capacity(37));
    put_mpint(&mut k_wire, shared.as_bytes());

    let exchange_hash = compute_exchange_hash(
        v_c,
        v_s,
        i_c,
        i_s,
        &host_key_blob,
        x_pk.as_bytes(),
        server_pk_bytes,
        &k_wire,
    );
    Ok(KexOutput {
        host_key_blob,
        signature_blob,
        exchange_hash,
        k_wire,
    })
}

#[allow(clippy::too_many_arguments)]
fn compute_exchange_hash(
    v_c: &[u8],
    v_s: &[u8],
    i_c: &[u8],
    i_s: &[u8],
    k_s: &[u8],
    q_c: &[u8],
    q_s: &[u8],
    k_wire: &[u8],
) -> [u8; 32] {
    let mut h_buf = Vec::new();
    put_string(&mut h_buf, v_c);
    put_string(&mut h_buf, v_s);
    put_string(&mut h_buf, i_c);
    put_string(&mut h_buf, i_s);
    put_string(&mut h_buf, k_s);
    put_string(&mut h_buf, q_c);
    put_string(&mut h_buf, q_s);
    h_buf.extend_from_slice(k_wire);
    let digest = Sha256::digest(&h_buf);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn derive_ssh_key(
    k_wire: &[u8],
    h: &[u8; 32],
    letter: u8,
    session_id: &[u8; 32],
    len: usize,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut first = Sha256::new();
    first.update(k_wire);
    first.update(h);
    first.update([letter]);
    first.update(session_id);
    out.extend_from_slice(&first.finalize());
    while out.len() < len {
        let mut next = Sha256::new();
        next.update(k_wire);
        next.update(h);
        next.update(&out);
        out.extend_from_slice(&next.finalize());
    }
    out.truncate(len);
    out
}

enum GcmCipher {
    Aes256(Box<Aes256Gcm>),
    Aes128(Box<Aes128Gcm>),
}

struct AeadDirection {
    cipher: GcmCipher,
    iv: [u8; 12],
}

impl AeadDirection {
    fn new(kind: CipherKind, key: &[u8], iv: &[u8]) -> Result<Self, TransportError> {
        let cipher = match kind {
            CipherKind::Aes256Gcm => GcmCipher::Aes256(Box::new(
                Aes256Gcm::new_from_slice(key)
                    .map_err(|_| TransportError::Ssh("invalid AES-256-GCM key".into()))?,
            )),
            CipherKind::Aes128Gcm => GcmCipher::Aes128(Box::new(
                Aes128Gcm::new_from_slice(key)
                    .map_err(|_| TransportError::Ssh("invalid AES-128-GCM key".into()))?,
            )),
        };
        let iv_arr: [u8; 12] = iv
            .try_into()
            .map_err(|_| TransportError::Ssh("invalid AES-GCM IV".into()))?;
        Ok(Self { cipher, iv: iv_arr })
    }

    fn bump_iv(&mut self) {
        let mut ctr = u64::from_be_bytes(self.iv[4..12].try_into().unwrap());
        ctr = ctr.wrapping_add(1);
        self.iv[4..12].copy_from_slice(&ctr.to_be_bytes());
    }

    fn encrypt(&mut self, aad: &[u8], buf: &mut [u8]) -> Result<[u8; 16], TransportError> {
        let nonce = Nonce::from(self.iv);
        let tag = match &self.cipher {
            GcmCipher::Aes256(c) => c.encrypt_inout_detached(&nonce, aad, buf.into()),
            GcmCipher::Aes128(c) => c.encrypt_inout_detached(&nonce, aad, buf.into()),
        }
        .map_err(|_| TransportError::Ssh("AES-GCM encrypt failed".into()))?;
        self.bump_iv();
        let mut out = [0u8; 16];
        out.copy_from_slice(tag.as_slice());
        Ok(out)
    }

    fn decrypt(
        &mut self,
        aad: &[u8],
        buf: &mut [u8],
        tag: &[u8; 16],
    ) -> Result<(), TransportError> {
        let nonce = Nonce::from(self.iv);
        let tag = Tag::from(*tag);
        match &self.cipher {
            GcmCipher::Aes256(c) => c.decrypt_inout_detached(&nonce, aad, buf.into(), &tag),
            GcmCipher::Aes128(c) => c.decrypt_inout_detached(&nonce, aad, buf.into(), &tag),
        }
        .map_err(|_| TransportError::Ssh("AES-GCM packet authentication failed".into()))?;
        self.bump_iv();
        Ok(())
    }
}

struct SshTransport<'a, S: ByteStream> {
    stream: &'a mut S,
    rx_buf: Vec<u8>,
    tx_aead: Option<AeadDirection>,
    rx_aead: Option<AeadDirection>,
}

impl<'a, S: ByteStream> SshTransport<'a, S> {
    fn new(stream: &'a mut S) -> Self {
        Self {
            stream,
            rx_buf: Vec::new(),
            tx_aead: None,
            rx_aead: None,
        }
    }

    fn activate_aead(
        &mut self,
        kind: CipherKind,
        k_wire: &[u8],
        session_id: &[u8; 32],
    ) -> Result<(), TransportError> {
        let c2s_iv = derive_ssh_key(k_wire, session_id, b'A', session_id, 12);
        let s2c_iv = derive_ssh_key(k_wire, session_id, b'B', session_id, 12);
        let c2s_key = Zeroizing::new(derive_ssh_key(
            k_wire,
            session_id,
            b'C',
            session_id,
            kind.key_len(),
        ));
        let s2c_key = Zeroizing::new(derive_ssh_key(
            k_wire,
            session_id,
            b'D',
            session_id,
            kind.key_len(),
        ));
        self.tx_aead = Some(AeadDirection::new(kind, &c2s_key, &c2s_iv)?);
        self.rx_aead = Some(AeadDirection::new(kind, &s2c_key, &s2c_iv)?);
        Ok(())
    }

    async fn send_raw(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        self.stream.write_all(bytes).await
    }

    async fn read_exact(&mut self, n: usize) -> Result<Vec<u8>, TransportError> {
        while self.rx_buf.len() < n {
            match self.stream.read_chunk().await? {
                Some(chunk) => self.rx_buf.extend_from_slice(&chunk),
                None => return Err(TransportError::Io("unexpected EOF from SSH server".into())),
            }
        }
        let rest = self.rx_buf.split_off(n);
        let out = std::mem::replace(&mut self.rx_buf, rest);
        Ok(out)
    }

    async fn read_banner(&mut self) -> Result<String, TransportError> {
        for _ in 0..32 {
            let line = self.read_line(255).await?;
            if line.starts_with("SSH-2.0-") {
                return Ok(line);
            }
        }
        Err(TransportError::Ssh(
            "server did not send SSH-2.0 banner".into(),
        ))
    }

    async fn read_line(&mut self, max_len: usize) -> Result<String, TransportError> {
        loop {
            if let Some(pos) = self.rx_buf.iter().position(|&b| b == b'\n') {
                let mut line = self.rx_buf.drain(..=pos).collect::<Vec<u8>>();
                if line.last() == Some(&b'\n') {
                    line.pop();
                }
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return String::from_utf8(line)
                    .map_err(|_| TransportError::Ssh("non-UTF8 SSH banner".into()));
            }
            if self.rx_buf.len() > max_len {
                return Err(TransportError::Ssh("SSH banner line too long".into()));
            }
            match self.stream.read_chunk().await? {
                Some(chunk) => self.rx_buf.extend_from_slice(&chunk),
                None => return Err(TransportError::Io("EOF while reading SSH banner".into())),
            }
        }
    }

    async fn send_packet(&mut self, payload: &[u8]) -> Result<(), TransportError> {
        if let Some(aead) = self.tx_aead.as_mut() {
            // RFC 5647 / OpenSSH aes*-gcm@openssh.com:
            // packet_length (4B plaintext AAD) is NOT part of block alignment;
            // (1 + payload.len() + pad_len) MUST be a multiple of 16, pad_len >= 4.
            let unpadded = 1 + payload.len();
            let mut pad_len = (16 - (unpadded % 16)) % 16;
            if pad_len < 4 {
                pad_len += 16;
            }
            let pkt_len = (unpadded + pad_len) as u32;
            let aad = pkt_len.to_be_bytes();
            let mut body = Vec::with_capacity(pkt_len as usize);
            body.push(pad_len as u8);
            body.extend_from_slice(payload);
            let mut pad = vec![0u8; pad_len];
            let _ = getrandom::fill(&mut pad);
            body.extend_from_slice(&pad);

            let tag = aead.encrypt(&aad, &mut body)?;
            let mut frame = Vec::with_capacity(4 + body.len() + 16);
            frame.extend_from_slice(&aad);
            frame.extend_from_slice(&body);
            frame.extend_from_slice(&tag);
            self.stream.write_all(&frame).await
        } else {
            // Unencrypted RFC 4253 framing: (4 + 1 + payload.len() + pad_len) % 8 == 0, pad_len >= 4.
            let unpadded = 4 + 1 + payload.len();
            let mut pad_len = (8 - (unpadded % 8)) % 8;
            if pad_len < 4 {
                pad_len += 8;
            }
            let pkt_len = (1 + payload.len() + pad_len) as u32;
            let mut frame = Vec::with_capacity(4 + pkt_len as usize);
            frame.extend_from_slice(&pkt_len.to_be_bytes());
            frame.push(pad_len as u8);
            frame.extend_from_slice(payload);
            frame.resize(4 + pkt_len as usize, 0);
            self.stream.write_all(&frame).await
        }
    }

    async fn read_packet(&mut self) -> Result<Vec<u8>, TransportError> {
        let len_bytes = self.read_exact(4).await?;
        let aad: [u8; 4] = len_bytes
            .try_into()
            .map_err(|_| TransportError::Ssh("bad packet length".into()))?;
        let pkt_len = u32::from_be_bytes(aad) as usize;
        if !(2..=512 * 1024).contains(&pkt_len) {
            return Err(TransportError::Ssh(format!(
                "invalid SSH packet length: {pkt_len}"
            )));
        }
        if self.rx_aead.is_some() {
            let mut body = self.read_exact(pkt_len).await?;
            let tag_vec = self.read_exact(16).await?;
            let tag: [u8; 16] = tag_vec
                .try_into()
                .map_err(|_| TransportError::Ssh("truncated GCM tag".into()))?;
            self.rx_aead
                .as_mut()
                .unwrap()
                .decrypt(&aad, &mut body, &tag)?;
            let pad_len = body[0] as usize;
            if pad_len + 1 > body.len() {
                return Err(TransportError::Ssh("invalid SSH padding length".into()));
            }
            Ok(body[1..body.len() - pad_len].to_vec())
        } else {
            let body = self.read_exact(pkt_len).await?;
            let pad_len = body[0] as usize;
            if pad_len + 1 > body.len() {
                return Err(TransportError::Ssh("invalid SSH padding length".into()));
            }
            Ok(body[1..body.len() - pad_len].to_vec())
        }
    }

    async fn read_packet_skip_ignore(&mut self) -> Result<Vec<u8>, TransportError> {
        loop {
            let pkt = self.read_packet().await?;
            match pkt.first().copied() {
                Some(SSH_MSG_IGNORE | SSH_MSG_DEBUG | SSH_MSG_EXT_INFO | SSH_MSG_UNIMPLEMENTED) => {
                    continue;
                }
                Some(SSH_MSG_DISCONNECT) => {
                    let msg = WireReader::new(&pkt[1..])
                        .read_u32()
                        .ok()
                        .and_then(|_| {
                            let mut r = WireReader::new(&pkt[5..]);
                            r.read_str().ok().map(str::to_owned)
                        })
                        .unwrap_or_else(|| "disconnected".into());
                    return Err(TransportError::Ssh(format!("server disconnected: {msg}")));
                }
                _ => return Ok(pkt),
            }
        }
    }

    async fn send_disconnect(&mut self, code: u32, desc: &str) -> Result<(), TransportError> {
        let mut pkt = vec![SSH_MSG_DISCONNECT];
        put_u32(&mut pkt, code);
        put_string(&mut pkt, desc.as_bytes());
        put_string(&mut pkt, b"");
        self.send_packet(&pkt).await
    }
}
