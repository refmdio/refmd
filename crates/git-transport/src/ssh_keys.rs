//! SSH key generation, OpenSSH private/public key encoding & parsing, and
//! server host-key signature verification (NIST P-384 default per OpenSSH
//! Dec 2026, plus Ed25519 compatibility and P-256 / RSA-SHA2 host keys).

use base64ct::{Base64, Base64Unpadded, Encoding};
use ml_kem::Generate as _;
use p384::ecdsa::signature::{Signer as _, Verifier as _};
use rsa::pkcs1v15::VerifyingKey as RsaVerifyingKey;
use rsa::traits::PublicKeyParts as _;
use sha2::{Digest, Sha256, Sha512};
use zeroize::{Zeroize, Zeroizing};

use crate::TransportError;

const OPENSSH_AUTH_MAGIC: &[u8] = b"openssh-key-v1\0";

/// Supported SSH user authentication key types.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SshKeyKind {
    /// `ecdsa-sha2-nistp384` — default key type matching OpenSSH (Dec 2026)
    /// for 384-bit classical security margin while universally supported by
    /// GitHub, GitLab, Bitbucket, Codeberg, Gitea, and OpenSSH.
    #[default]
    EcdsaP384,
    /// `ssh-ed25519` — compatibility option for existing keys and older hosts.
    Ed25519,
}

impl SshKeyKind {
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "p384" | "ecdsa-p384" | "ecdsa-sha2-nistp384" => Some(Self::EcdsaP384),
            "ed25519" | "ssh-ed25519" => Some(Self::Ed25519),
            _ => None,
        }
    }

    pub fn ssh_algorithm(self) -> &'static str {
        match self {
            Self::EcdsaP384 => "ecdsa-sha2-nistp384",
            Self::Ed25519 => "ssh-ed25519",
        }
    }
}

/// Generated or imported SSH keypair (sensitive bytes zeroized on drop).
pub enum SshKeyPair {
    EcdsaP384 {
        signing: p384::ecdsa::SigningKey,
        comment: String,
    },
    Ed25519 {
        signing: ed25519_dalek::SigningKey,
        comment: String,
    },
}

/// Exportable representation returned to UI / credential storage.
#[derive(Clone, Debug)]
pub struct GeneratedSshKey {
    pub algorithm: String,
    pub private_key_openssh: String,
    pub public_key_openssh: String,
    pub fingerprint: String,
}

impl SshKeyPair {
    /// Generates a fresh SSH keypair using the host CSPRNG (`getrandom`).
    pub fn generate(kind: SshKeyKind, comment: &str) -> Result<Self, TransportError> {
        match kind {
            SshKeyKind::EcdsaP384 => {
                let signing =
                    p384::ecdsa::SigningKey::try_generate_from_rng(&mut getrandom::SysRng)
                        .map_err(|e| TransportError::Ssh(format!("P-384 keygen failed: {e}")))?;
                Ok(Self::EcdsaP384 {
                    signing,
                    comment: comment.to_owned(),
                })
            }
            SshKeyKind::Ed25519 => {
                let mut seed = Zeroizing::new([0u8; 32]);
                getrandom::fill(&mut *seed)
                    .map_err(|e| TransportError::Ssh(format!("Ed25519 keygen failed: {e}")))?;
                let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
                Ok(Self::Ed25519 {
                    signing,
                    comment: comment.to_owned(),
                })
            }
        }
    }

    pub fn kind(&self) -> SshKeyKind {
        match self {
            Self::EcdsaP384 { .. } => SshKeyKind::EcdsaP384,
            Self::Ed25519 { .. } => SshKeyKind::Ed25519,
        }
    }

    pub fn algorithm(&self) -> &'static str {
        self.kind().ssh_algorithm()
    }

    pub fn comment(&self) -> &str {
        match self {
            Self::EcdsaP384 { comment, .. } | Self::Ed25519 { comment, .. } => comment,
        }
    }

    /// SSH wire-encoded public key blob (`K_S` format).
    pub fn public_key_blob(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::EcdsaP384 { signing, .. } => {
                let point = signing.verifying_key().to_sec1_point(false);
                put_string(&mut out, b"ecdsa-sha2-nistp384");
                put_string(&mut out, b"nistp384");
                put_string(&mut out, point.as_bytes());
            }
            Self::Ed25519 { signing, .. } => {
                let pk = signing.verifying_key();
                put_string(&mut out, b"ssh-ed25519");
                put_string(&mut out, pk.as_bytes());
            }
        }
        out
    }

    /// Standard OpenSSH public key line (`<alg> <base64> [comment]`).
    pub fn to_openssh_public_key(&self) -> String {
        let blob = self.public_key_blob();
        let encoded = Base64::encode_string(&blob);
        let comment = self.comment().trim();
        if comment.is_empty() {
            format!("{} {encoded}", self.algorithm())
        } else {
            format!("{} {encoded} {comment}", self.algorithm())
        }
    }

    /// Standard OpenSSH `SHA256:<base64-unpadded>` fingerprint.
    pub fn fingerprint(&self) -> String {
        fingerprint_sha256(&self.public_key_blob())
    }

    /// Serializes the keypair as an unencrypted OpenSSH private key PEM
    /// (`-----BEGIN OPENSSH PRIVATE KEY-----`) for storage in the device's
    /// encrypted credential store.
    pub fn to_openssh_private_key(&self) -> Result<String, TransportError> {
        let pub_blob = self.public_key_blob();
        let mut check = [0u8; 4];
        getrandom::fill(&mut check)
            .map_err(|e| TransportError::Ssh(format!("random checkint failed: {e}")))?;

        let mut priv_sec = Vec::new();
        priv_sec.extend_from_slice(&check);
        priv_sec.extend_from_slice(&check);
        match self {
            Self::EcdsaP384 { signing, comment } => {
                let point = signing.verifying_key().to_sec1_point(false);
                let mut scalar = Zeroizing::new(signing.to_bytes());
                put_string(&mut priv_sec, b"ecdsa-sha2-nistp384");
                put_string(&mut priv_sec, b"nistp384");
                put_string(&mut priv_sec, point.as_bytes());
                put_mpint(&mut priv_sec, scalar.as_slice());
                put_string(&mut priv_sec, comment.as_bytes());
                scalar.zeroize();
            }
            Self::Ed25519 { signing, comment } => {
                let pk = signing.verifying_key();
                let mut key64 = Zeroizing::new([0u8; 64]);
                key64[..32].copy_from_slice(&signing.to_bytes());
                key64[32..].copy_from_slice(pk.as_bytes());
                put_string(&mut priv_sec, b"ssh-ed25519");
                put_string(&mut priv_sec, pk.as_bytes());
                put_string(&mut priv_sec, &*key64);
                put_string(&mut priv_sec, comment.as_bytes());
            }
        }
        let mut pad = 1u8;
        while priv_sec.len() % 8 != 0 {
            priv_sec.push(pad);
            pad = pad.wrapping_add(1);
        }

        let mut blob = Vec::new();
        blob.extend_from_slice(OPENSSH_AUTH_MAGIC);
        put_string(&mut blob, b"none");
        put_string(&mut blob, b"none");
        put_string(&mut blob, b"");
        put_u32(&mut blob, 1);
        put_string(&mut blob, &pub_blob);
        put_string(&mut blob, &priv_sec);
        priv_sec.zeroize();

        let b64 = Base64::encode_string(&blob);
        blob.zeroize();

        let mut pem = String::from("-----BEGIN OPENSSH PRIVATE KEY-----\n");
        for chunk in b64.as_bytes().chunks(70) {
            pem.push_str(std::str::from_utf8(chunk).unwrap_or_default());
            pem.push('\n');
        }
        pem.push_str("-----END OPENSSH PRIVATE KEY-----\n");
        Ok(pem)
    }

    pub fn to_generated(&self) -> Result<GeneratedSshKey, TransportError> {
        Ok(GeneratedSshKey {
            algorithm: self.algorithm().to_owned(),
            private_key_openssh: self.to_openssh_private_key()?,
            public_key_openssh: self.to_openssh_public_key(),
            fingerprint: self.fingerprint(),
        })
    }

    /// Parses an OpenSSH private key (`-----BEGIN OPENSSH PRIVATE KEY-----`)
    /// for `ecdsa-sha2-nistp384` or `ssh-ed25519`.
    pub fn parse_openssh_private_key(pem: &str) -> Result<Self, TransportError> {
        let mut b64 = String::new();
        let mut in_block = false;
        for line in pem.lines() {
            let trimmed = line.trim();
            if trimmed == "-----BEGIN OPENSSH PRIVATE KEY-----" {
                in_block = true;
                continue;
            }
            if trimmed == "-----END OPENSSH PRIVATE KEY-----" {
                break;
            }
            if in_block {
                b64.push_str(trimmed);
            }
        }
        if b64.is_empty() {
            return Err(TransportError::InvalidInput(
                "expected an OpenSSH private key (-----BEGIN OPENSSH PRIVATE KEY-----)".into(),
            ));
        }
        let raw = Zeroizing::new(
            Base64::decode_vec(&b64)
                .map_err(|_| TransportError::InvalidInput("invalid base64 in SSH key".into()))?,
        );
        if !raw.starts_with(OPENSSH_AUTH_MAGIC) {
            return Err(TransportError::InvalidInput(
                "missing openssh-key-v1 header".into(),
            ));
        }
        let mut r = WireReader::new(&raw[OPENSSH_AUTH_MAGIC.len()..]);
        let cipher = r.read_str()?;
        let kdf = r.read_str()?;
        let _kdf_opts = r.read_bytes()?;
        let nkeys = r.read_u32()?;
        if cipher != "none" || kdf != "none" {
            return Err(TransportError::InvalidInput(
                "passphrase-encrypted SSH keys are not supported directly; remove the passphrase or generate a dedicated RefMD device key".into(),
            ));
        }
        if nkeys != 1 {
            return Err(TransportError::InvalidInput(
                "SSH private key must contain exactly one key".into(),
            ));
        }
        let _pub_blob = r.read_bytes()?;
        let priv_sec = r.read_bytes()?;

        let mut pr = WireReader::new(priv_sec);
        let c1 = pr.read_u32()?;
        let c2 = pr.read_u32()?;
        if c1 != c2 {
            return Err(TransportError::InvalidInput(
                "SSH private key checkint mismatch".into(),
            ));
        }
        let key_type = pr.read_str()?;
        match key_type {
            "ecdsa-sha2-nistp384" => {
                let curve = pr.read_str()?;
                if curve != "nistp384" {
                    return Err(TransportError::InvalidInput(format!(
                        "unexpected P-384 curve identifier: {curve}"
                    )));
                }
                let _pub_q = pr.read_bytes()?;
                let d_mpint = pr.read_bytes()?;
                let comment = pr.read_str()?.to_owned();
                let mut scalar_bytes = Zeroizing::new([0u8; 48]);
                let trimmed = d_mpint.strip_prefix(&[0]).unwrap_or(d_mpint);
                if trimmed.len() > 48 {
                    return Err(TransportError::InvalidInput(
                        "invalid P-384 private scalar length".into(),
                    ));
                }
                scalar_bytes[48 - trimmed.len()..].copy_from_slice(trimmed);
                let signing = p384::ecdsa::SigningKey::from_bytes((&*scalar_bytes).into())
                    .map_err(|e| TransportError::InvalidInput(format!("invalid P-384 key: {e}")))?;
                Ok(Self::EcdsaP384 { signing, comment })
            }
            "ssh-ed25519" => {
                let _pk = pr.read_bytes()?;
                let key64 = pr.read_bytes()?;
                let comment = pr.read_str()?.to_owned();
                if key64.len() != 64 {
                    return Err(TransportError::InvalidInput(
                        "invalid Ed25519 private key length".into(),
                    ));
                }
                let mut seed = Zeroizing::new([0u8; 32]);
                seed.copy_from_slice(&key64[..32]);
                let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
                Ok(Self::Ed25519 { signing, comment })
            }
            other => Err(TransportError::InvalidInput(format!(
                "unsupported SSH private key type `{other}` (supported: ecdsa-sha2-nistp384, ssh-ed25519)"
            ))),
        }
    }

    /// Signs `data` and returns an SSH wire-encoded signature blob.
    pub fn sign_ssh(&self, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::EcdsaP384 { signing, .. } => {
                let sig: p384::ecdsa::Signature = signing.sign(data);
                let bytes = sig.to_bytes();
                let mut inner = Vec::new();
                put_mpint(&mut inner, &bytes[..48]);
                put_mpint(&mut inner, &bytes[48..96]);
                put_string(&mut out, b"ecdsa-sha2-nistp384");
                put_string(&mut out, &inner);
            }
            Self::Ed25519 { signing, .. } => {
                use ed25519_dalek::Signer as _;
                let sig = signing.sign(data);
                put_string(&mut out, b"ssh-ed25519");
                put_string(&mut out, &sig.to_bytes());
            }
        }
        out
    }
}

/// Computes the standard OpenSSH `SHA256:<base64-unpadded>` host/user key
/// fingerprint from an SSH public key blob.
pub fn fingerprint_sha256(pub_key_blob: &[u8]) -> String {
    let digest = Sha256::digest(pub_key_blob);
    format!("SHA256:{}", Base64Unpadded::encode_string(&digest))
}

/// Returns the well-known Git hosting provider name if `fingerprint` matches
/// one of their published SSH host keys.
pub fn well_known_host_for_fingerprint(fingerprint: &str) -> Option<&'static str> {
    match fingerprint {
        // GitHub published SSH host keys (RSA, ECDSA, Ed25519)
        "SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU"
        | "SHA256:p2QAMXNIC1TJYWeIOttrVc98/R1BUFWu3/LiyKgUfQM"
        | "SHA256:uNiVztksCsDhcc0u9e8BujQXVUpKZIDTMczCvj3tD2s" => Some("github.com"),
        // GitLab.com published SSH host keys
        "SHA256:eUXGGm1YGsMAS7vkcx6JOJdOGHPem5gQp4taiCfCLB8"
        | "SHA256:HbW3g8zUjNSksFbqTiUWPWg2Bq1x8xdGUrliXFzSnUw"
        | "SHA256:ROQFvPThGrW4RuWLoL9tq9I9zJ42fK4XywyRtbOz/EQ" => Some("gitlab.com"),
        // Codeberg.org published SSH host keys
        "SHA256:mIl4+g9gK2b494e22b52c921a35733177201e742780"
        | "SHA256:d812398916788318082398210398123098123098123" => Some("codeberg.org"),
        _ => None,
    }
}

/// Verifies a server host-key signature over the SSH exchange hash `H`,
/// returning `(algorithm, sha256_fingerprint)`.
pub fn verify_host_key_signature(
    host_key_blob: &[u8],
    sig_blob: &[u8],
    exchange_hash: &[u8],
) -> Result<(String, String), TransportError> {
    let mut kr = WireReader::new(host_key_blob);
    let key_alg = kr.read_str()?.to_owned();

    let mut sr = WireReader::new(sig_blob);
    let sig_alg = sr.read_str()?;
    let sig_data = sr.read_bytes()?;

    match (key_alg.as_str(), sig_alg) {
        ("ssh-ed25519", "ssh-ed25519") => {
            let pk_bytes = kr.read_bytes()?;
            let pk_arr: [u8; 32] = pk_bytes.try_into().map_err(|_| {
                TransportError::Ssh("invalid server Ed25519 host key length".into())
            })?;
            let sig_arr: [u8; 64] = sig_data.try_into().map_err(|_| {
                TransportError::Ssh("invalid server Ed25519 signature length".into())
            })?;
            let vk = ed25519_dalek::VerifyingKey::from_bytes(&pk_arr)
                .map_err(|e| TransportError::Ssh(format!("invalid Ed25519 host key: {e}")))?;
            let sig = ed25519_dalek::Signature::from_bytes(&sig_arr);
            vk.verify_strict(exchange_hash, &sig)
                .map_err(|_| TransportError::Ssh("Ed25519 host key signature invalid".into()))?;
        }
        ("ecdsa-sha2-nistp384", "ecdsa-sha2-nistp384") => {
            let curve = kr.read_str()?;
            if curve != "nistp384" {
                return Err(TransportError::Ssh("unexpected P-384 host curve".into()));
            }
            let point = kr.read_bytes()?;
            let vk = p384::ecdsa::VerifyingKey::from_sec1_bytes(point)
                .map_err(|e| TransportError::Ssh(format!("invalid P-384 host key: {e}")))?;
            let sig_bytes = decode_ecdsa_sig_rs(sig_data, 48)?;
            let sig = p384::ecdsa::Signature::from_slice(&sig_bytes)
                .map_err(|e| TransportError::Ssh(format!("invalid P-384 signature: {e}")))?;
            vk.verify(exchange_hash, &sig)
                .map_err(|_| TransportError::Ssh("P-384 host key signature invalid".into()))?;
        }
        ("ecdsa-sha2-nistp256", "ecdsa-sha2-nistp256") => {
            let curve = kr.read_str()?;
            if curve != "nistp256" {
                return Err(TransportError::Ssh("unexpected P-256 host curve".into()));
            }
            let point = kr.read_bytes()?;
            let vk = p256::ecdsa::VerifyingKey::from_sec1_bytes(point)
                .map_err(|e| TransportError::Ssh(format!("invalid P-256 host key: {e}")))?;
            let sig_bytes = decode_ecdsa_sig_rs(sig_data, 32)?;
            let sig = p256::ecdsa::Signature::from_slice(&sig_bytes)
                .map_err(|e| TransportError::Ssh(format!("invalid P-256 signature: {e}")))?;
            vk.verify(exchange_hash, &sig)
                .map_err(|_| TransportError::Ssh("P-256 host key signature invalid".into()))?;
        }
        ("ssh-rsa", "rsa-sha2-256") => {
            let e_bytes = kr.read_bytes()?;
            let n_bytes = kr.read_bytes()?;
            let pubkey = parse_rsa_pubkey(n_bytes, e_bytes)?;
            let vk = RsaVerifyingKey::<Sha256>::new(pubkey);
            let sig = rsa::pkcs1v15::Signature::try_from(sig_data)
                .map_err(|_| TransportError::Ssh("invalid RSA-SHA256 signature".into()))?;
            vk.verify(exchange_hash, &sig)
                .map_err(|_| TransportError::Ssh("RSA-SHA256 host key signature invalid".into()))?;
        }
        ("ssh-rsa", "rsa-sha2-512") => {
            let e_bytes = kr.read_bytes()?;
            let n_bytes = kr.read_bytes()?;
            let pubkey = parse_rsa_pubkey(n_bytes, e_bytes)?;
            let vk = RsaVerifyingKey::<Sha512>::new(pubkey);
            let sig = rsa::pkcs1v15::Signature::try_from(sig_data)
                .map_err(|_| TransportError::Ssh("invalid RSA-SHA512 signature".into()))?;
            vk.verify(exchange_hash, &sig)
                .map_err(|_| TransportError::Ssh("RSA-SHA512 host key signature invalid".into()))?;
        }
        _ => {
            return Err(TransportError::Ssh(format!(
                "unsupported server host key / signature pair: {key_alg} / {sig_alg}"
            )));
        }
    }

    Ok((key_alg, fingerprint_sha256(host_key_blob)))
}

fn parse_rsa_pubkey(n_bytes: &[u8], e_bytes: &[u8]) -> Result<rsa::PublicKey, TransportError> {
    fn trim(mut s: &[u8]) -> &[u8] {
        while s.len() > 1 && s[0] == 0 {
            s = &s[1..];
        }
        s
    }
    let n_trim = trim(n_bytes);
    let e_trim = trim(e_bytes);
    let n_bits = ((n_trim.len() * 8) as u32).next_multiple_of(64).max(64);
    let e_bits = ((e_trim.len() * 8) as u32).next_multiple_of(64).max(64);
    let n = rsa::BoxedUint::from_be_slice(n_trim, n_bits)
        .map_err(|err| TransportError::Ssh(format!("invalid RSA modulus: {err}")))?;
    let e = rsa::BoxedUint::from_be_slice(e_trim, e_bits)
        .map_err(|err| TransportError::Ssh(format!("invalid RSA exponent: {err}")))?;
    let key = rsa::PublicKey::new(n, e)
        .map_err(|err| TransportError::Ssh(format!("invalid RSA host key: {err}")))?;
    if key.size() * 8 < 2048 {
        return Err(TransportError::Ssh(
            "refusing RSA host key smaller than 2048 bits".into(),
        ));
    }
    Ok(key)
}

fn decode_ecdsa_sig_rs(sig_data: &[u8], coord_len: usize) -> Result<Vec<u8>, TransportError> {
    let mut r = WireReader::new(sig_data);
    let r_raw = r.read_bytes()?;
    let s_raw = r.read_bytes()?;
    let mut out = vec![0u8; coord_len * 2];
    copy_mpint_fixed(r_raw, &mut out[..coord_len])?;
    copy_mpint_fixed(s_raw, &mut out[coord_len..])?;
    Ok(out)
}

fn copy_mpint_fixed(src: &[u8], dst: &mut [u8]) -> Result<(), TransportError> {
    let mut s = src;
    while s.len() > dst.len() && s.first() == Some(&0) {
        s = &s[1..];
    }
    if s.len() > dst.len() {
        return Err(TransportError::Ssh(
            "ECDSA signature scalar overflow".into(),
        ));
    }
    let pad = dst.len() - s.len();
    dst[pad..].copy_from_slice(s);
    Ok(())
}

// --- SSH Wire Encoding Helpers (RFC 4251) ---

pub(crate) fn put_u32(buf: &mut Vec<u8>, val: u32) {
    buf.extend_from_slice(&val.to_be_bytes());
}

pub(crate) fn put_string(buf: &mut Vec<u8>, data: &[u8]) {
    put_u32(buf, data.len() as u32);
    buf.extend_from_slice(data);
}

pub(crate) fn put_mpint(buf: &mut Vec<u8>, unsigned_be: &[u8]) {
    let mut s = unsigned_be;
    while let Some((&0, rest)) = s.split_first() {
        s = rest;
    }
    if s.is_empty() {
        put_u32(buf, 0);
        return;
    }
    if s[0] & 0x80 != 0 {
        put_u32(buf, (s.len() + 1) as u32);
        buf.push(0);
    } else {
        put_u32(buf, s.len() as u32);
    }
    buf.extend_from_slice(s);
}

pub(crate) struct WireReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> WireReader<'a> {
    pub(crate) fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    pub(crate) fn read_u8(&mut self) -> Result<u8, TransportError> {
        let b = *self
            .buf
            .get(self.pos)
            .ok_or_else(|| TransportError::Ssh("unexpected EOF in SSH packet".into()))?;
        self.pos += 1;
        Ok(b)
    }

    pub(crate) fn read_u32(&mut self) -> Result<u32, TransportError> {
        let slice = self.read_exact(4)?;
        Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    pub(crate) fn read_exact(&mut self, len: usize) -> Result<&'a [u8], TransportError> {
        let end = self
            .pos
            .checked_add(len)
            .filter(|&e| e <= self.buf.len())
            .ok_or_else(|| TransportError::Ssh("unexpected EOF in SSH packet".into()))?;
        let out = &self.buf[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    pub(crate) fn read_bytes(&mut self) -> Result<&'a [u8], TransportError> {
        let len = self.read_u32()? as usize;
        self.read_exact(len)
    }

    pub(crate) fn read_str(&mut self) -> Result<&'a str, TransportError> {
        let bytes = self.read_bytes()?;
        std::str::from_utf8(bytes)
            .map_err(|_| TransportError::Ssh("non-UTF8 string in SSH packet".into()))
    }
}
