//! Server-to-Server (S2S) HTTP request authentication and self-signed server
//! key documents (ML-DSA-87, FIPS 204 context separation, TOFU key-chaining).

use crate::suite::{SignatureSuite, signature};
use crate::wire::label::{hash as hash_label, signature as sig_label};
use crate::wire::ops::{hash, sign, signed, verify, verify_signed};
use crate::wire::{
    Decode, Encode, Error, Hash, Reader, Signature, SignaturePublicKey, Signed, Timestamp, Writer,
};

use super::is_valid_server_name;

/// Maximum validity horizon for a server key document: 7 days.
pub const SERVER_KEY_MAX_VALIDITY_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// Hash of a raw HTTP request body: `Hash("refmd.v1.s2s-body-hash", body)`.
pub fn s2s_body_hash(body: &[u8]) -> Hash {
    struct RawBody<'a>(&'a [u8]);
    impl Encode for RawBody<'_> {
        fn encode(&self, writer: &mut Writer) {
            writer.opaque(0xffff_ffff, self.0);
        }
    }
    hash(hash_label::S2S_BODY_HASH, &RawBody(body))
}

/// Canonical payload signed by an originating homeserver on every S2S HTTP
/// request (bound to `suite`, `key_id`, `origin`, `destination`, `method`,
/// raw `path_and_query`, `ts`, `nonce`, and `body_sha384`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct S2sRequestToSign {
    pub suite: SignatureSuite,
    pub key_id: Vec<u8>,
    pub origin: Vec<u8>,
    pub destination: Vec<u8>,
    pub method: Vec<u8>,
    pub path_and_query: Vec<u8>,
    pub timestamp: Timestamp,
    pub nonce: [u8; 16],
    pub body_sha384: Hash,
}

impl S2sRequestToSign {
    /// Validates wire bounds and canonical server names so encoding never panics
    /// on untrusted network input.
    pub fn validate(&self) -> Result<(), Error> {
        if self.key_id.is_empty()
            || self.key_id.len() > 255
            || !is_valid_server_name(&self.origin)
            || !is_valid_server_name(&self.destination)
            || self.method.is_empty()
            || self.method.len() > 32
            || self.path_and_query.is_empty()
            || self.path_and_query.len() > 65535
        {
            return Err(Error::InvalidValue);
        }
        Ok(())
    }
}

/// Signs an S2S HTTP request using FIPS 204 ML-DSA-87 with context
/// `refmd.v1.s2s-request`.
pub fn sign_s2s_request(
    request: &S2sRequestToSign,
    signing_key: &signature::SigningKey,
) -> Result<Signature, Error> {
    #[cfg(not(hax))]
    request.validate()?;
    if request.suite != signing_key.suite() {
        return Err(Error::InvalidValue);
    }
    sign(signing_key, sig_label::S2S_REQUEST, request)
}

/// Verifies an S2S HTTP request signature under `verify_key`.
pub fn verify_s2s_request(
    request: &S2sRequestToSign,
    signature: &Signature,
    verify_key: &SignaturePublicKey,
) -> Result<(), Error> {
    #[cfg(not(hax))]
    request.validate()?;
    if request.suite != verify_key.0.suite() {
        return Err(crate::suite::Error::InvalidSignature.into());
    }
    verify(verify_key, sig_label::S2S_REQUEST, request, signature)
}

/// An active verification key published by a homeserver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerVerifyKey {
    pub key_id: Vec<u8>,
    pub key: SignaturePublicKey,
}

/// A retired verification key kept with its expiration timestamp for
/// overlapping rotations and historical verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OldServerVerifyKey {
    pub key_id: Vec<u8>,
    pub key: SignaturePublicKey,
    pub expired_ts: Timestamp,
}

/// Optional cross-signature from a previously pinned server key to enable
/// TOFU key-chain verification across rotations without relying solely on
/// WebPKI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyRotationAttestation {
    pub previous_key_id: Vec<u8>,
    pub signature: Signature,
}

/// Content of `GET /_refmd/key/v1/server`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerKeyDocumentContent {
    pub server_name: Vec<u8>,
    pub valid_until_ts: Timestamp,
    pub verify_keys: Vec<ServerVerifyKey>,
    pub old_verify_keys: Vec<OldServerVerifyKey>,
}

/// Self-signed server key document (signed by the primary active key in
/// `verify_keys`, plus optional rotation attestations signed by previous keys).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerKeyDocument {
    pub signed: Signed<ServerKeyDocumentContent>,
    pub signing_key_id: Vec<u8>,
    pub rotation_attestations: Vec<KeyRotationAttestation>,
}

fn check_unique_server_keys(
    verify_keys: &[ServerVerifyKey],
    old_verify_keys: &[OldServerVerifyKey],
) -> Result<(), Error> {
    if verify_keys.is_empty() {
        return Err(Error::InvalidValue);
    }
    let mut seen = std::collections::BTreeSet::new();
    for vk in verify_keys {
        if vk.key_id.is_empty() || vk.key_id.len() > 255 || !seen.insert(vk.key_id.as_slice()) {
            return Err(Error::InvalidValue);
        }
    }
    for old in old_verify_keys {
        if old.key_id.is_empty() || old.key_id.len() > 255 || !seen.insert(old.key_id.as_slice()) {
            return Err(Error::InvalidValue);
        }
    }
    Ok(())
}

/// Cryptographically verifies a TOFU server key rotation: `content` MUST be
/// signed by `new_pk` (`doc_sig`) AND attested by `pinned_pk` (`rotation_sig`)
/// under `refmd.v1.server-keys`.
pub fn verify_server_key_rotation(
    content: &ServerKeyDocumentContent,
    new_pk: &SignaturePublicKey,
    doc_sig: &Signature,
    pinned_pk: &SignaturePublicKey,
    rotation_sig: &Signature,
) -> Result<(), Error> {
    verify(new_pk, sig_label::SERVER_KEYS, content, doc_sig)?;
    verify(pinned_pk, sig_label::SERVER_KEYS, content, rotation_sig)
}

impl ServerKeyDocument {
    /// Creates and self-signs a server key document, optionally attaching
    /// rotation attestations signed by previous server keys.
    pub fn sign(
        content: ServerKeyDocumentContent,
        signing_key_id: Vec<u8>,
        signing_key: &signature::SigningKey,
        previous_keys: &[(&[u8], &signature::SigningKey)],
    ) -> Result<Self, Error> {
        if !is_valid_server_name(&content.server_name)
            || signing_key_id.is_empty()
            || signing_key_id.len() > 255
        {
            return Err(Error::InvalidValue);
        }
        check_unique_server_keys(&content.verify_keys, &content.old_verify_keys)?;
        let expected_pk = SignaturePublicKey(signing_key.verifying_key());
        let active = content
            .verify_keys
            .iter()
            .find(|entry| entry.key_id == signing_key_id)
            .ok_or(Error::InvalidValue)?;
        if active.key != expected_pk {
            return Err(Error::InvalidValue);
        }
        let mut seen_prev = std::collections::BTreeSet::new();
        for (prev_id, _) in previous_keys {
            if prev_id.is_empty() || prev_id.len() > 255 || !seen_prev.insert(*prev_id) {
                return Err(Error::InvalidValue);
            }
        }
        let signed = signed(signing_key, sig_label::SERVER_KEYS, content)?;
        let mut rotation_attestations = Vec::with_capacity(previous_keys.len());
        for (prev_id, prev_sk) in previous_keys {
            let sig = sign(prev_sk, sig_label::SERVER_KEYS, &signed.tbs)?;
            rotation_attestations.push(KeyRotationAttestation {
                previous_key_id: (*prev_id).to_vec(),
                signature: sig,
            });
        }
        Ok(Self {
            signed,
            signing_key_id,
            rotation_attestations,
        })
    }

    /// Verifies that the document matches `expected_server_name`, has unique
    /// key IDs, a valid self-signature from `signing_key_id` present in
    /// `verify_keys`, and (if `pinned_key` is provided) cryptographic
    /// authorization from `pinned_key` — either `signing_key_id` IS
    /// `pinned_key` or `rotation_attestations` carries a valid signature from
    /// `pinned_key`.
    pub fn verify(
        &self,
        expected_server_name: &[u8],
        now_ms: Timestamp,
        pinned_key: Option<(&[u8], &SignaturePublicKey)>,
    ) -> Result<(), Error> {
        let content = &self.signed.tbs;
        if !is_valid_server_name(&content.server_name)
            || content.server_name.as_slice() != expected_server_name
        {
            return Err(Error::InvalidValue);
        }
        check_unique_server_keys(&content.verify_keys, &content.old_verify_keys)?;
        if content.verify_keys.len() > 8 || content.old_verify_keys.len() > 16 {
            return Err(Error::InvalidValue);
        }
        let mut seen_att = std::collections::BTreeSet::new();
        for att in &self.rotation_attestations {
            if !seen_att.insert(att.previous_key_id.as_slice()) {
                return Err(Error::InvalidValue);
            }
        }
        if content.valid_until_ts <= now_ms
            || content.valid_until_ts.saturating_sub(now_ms) > SERVER_KEY_MAX_VALIDITY_MS
        {
            return Err(Error::InvalidValue);
        }
        for old in &content.old_verify_keys {
            if old.expired_ts > content.valid_until_ts {
                return Err(Error::InvalidValue);
            }
        }
        let active = content
            .verify_keys
            .iter()
            .find(|entry| entry.key_id == self.signing_key_id)
            .ok_or(Error::InvalidValue)?;
        verify_signed(&active.key, sig_label::SERVER_KEYS, &self.signed)?;

        if let Some((pinned_id, pinned_pk)) = pinned_key {
            let signed_by_pinned =
                self.signing_key_id.as_slice() == pinned_id && &active.key == pinned_pk;
            if !signed_by_pinned {
                let attested = self.rotation_attestations.iter().any(|att| {
                    att.previous_key_id.as_slice() == pinned_id
                        && verify_server_key_rotation(
                            content,
                            &active.key,
                            &self.signed.signature,
                            pinned_pk,
                            &att.signature,
                        )
                        .is_ok()
                });
                if !attested {
                    return Err(crate::suite::Error::InvalidSignature.into());
                }
            }
        }
        Ok(())
    }
}

impl Encode for S2sRequestToSign {
    fn encode(&self, writer: &mut Writer) {
        writer.u16(self.suite.id());
        writer.opaque(255, &self.key_id);
        writer.opaque(255, &self.origin);
        writer.opaque(255, &self.destination);
        writer.opaque(32, &self.method);
        writer.opaque(65535, &self.path_and_query);
        writer.u64(self.timestamp);
        writer.fixed(&self.nonce);
        self.body_sha384.encode(writer);
    }
}

impl Decode for S2sRequestToSign {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let suite = SignatureSuite::from_id(reader.u16()?)?;
        let key_id = reader.opaque(1, 255)?.to_vec();
        let origin = reader.opaque(1, 255)?.to_vec();
        let destination = reader.opaque(1, 255)?.to_vec();
        if !is_valid_server_name(&origin) || !is_valid_server_name(&destination) {
            return Err(Error::InvalidValue);
        }
        let method = reader.opaque(1, 32)?.to_vec();
        let path_and_query = reader.opaque(1, 65535)?.to_vec();
        let timestamp = reader.u64()?;
        let nonce = reader.fixed()?;
        let body_sha384 = Hash::decode(reader)?;
        Ok(Self {
            suite,
            key_id,
            origin,
            destination,
            method,
            path_and_query,
            timestamp,
            nonce,
            body_sha384,
        })
    }
}

impl Encode for ServerVerifyKey {
    fn encode(&self, writer: &mut Writer) {
        writer.opaque(255, &self.key_id);
        self.key.encode(writer);
    }
}

impl Decode for ServerVerifyKey {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            key_id: reader.opaque(1, 255)?.to_vec(),
            key: SignaturePublicKey::decode(reader)?,
        })
    }
}

impl Encode for OldServerVerifyKey {
    fn encode(&self, writer: &mut Writer) {
        writer.opaque(255, &self.key_id);
        self.key.encode(writer);
        writer.u64(self.expired_ts);
    }
}

impl Decode for OldServerVerifyKey {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            key_id: reader.opaque(1, 255)?.to_vec(),
            key: SignaturePublicKey::decode(reader)?,
            expired_ts: reader.u64()?,
        })
    }
}

impl Encode for KeyRotationAttestation {
    fn encode(&self, writer: &mut Writer) {
        writer.opaque(255, &self.previous_key_id);
        self.signature.encode(writer);
    }
}

impl Decode for KeyRotationAttestation {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            previous_key_id: reader.opaque(1, 255)?.to_vec(),
            signature: Signature::decode(reader)?,
        })
    }
}

impl Encode for ServerKeyDocumentContent {
    fn encode(&self, writer: &mut Writer) {
        writer.opaque(255, &self.server_name);
        writer.u64(self.valid_until_ts);
        writer.vector(65535, &self.verify_keys);
        writer.vector(65535, &self.old_verify_keys);
    }
}

impl Decode for ServerKeyDocumentContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let server_name = reader.opaque(1, 255)?.to_vec();
        if !is_valid_server_name(&server_name) {
            return Err(Error::InvalidValue);
        }
        let valid_until_ts = reader.u64()?;
        let verify_keys: Vec<ServerVerifyKey> = reader.vector(1, 65535)?;
        let old_verify_keys: Vec<OldServerVerifyKey> = reader.vector(0, 65535)?;
        check_unique_server_keys(&verify_keys, &old_verify_keys)?;
        Ok(Self {
            server_name,
            valid_until_ts,
            verify_keys,
            old_verify_keys,
        })
    }
}

impl Encode for ServerKeyDocument {
    fn encode(&self, writer: &mut Writer) {
        self.signed.encode(writer);
        writer.opaque(255, &self.signing_key_id);
        writer.vector(65535, &self.rotation_attestations);
    }
}

impl Decode for ServerKeyDocument {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let signed = Signed::decode(reader)?;
        let signing_key_id = reader.opaque(1, 255)?.to_vec();
        let rotation_attestations: Vec<KeyRotationAttestation> = reader.vector(0, 65535)?;
        let mut seen = std::collections::BTreeSet::new();
        for att in &rotation_attestations {
            if !seen.insert(att.previous_key_id.as_slice()) {
                return Err(Error::InvalidValue);
            }
        }
        Ok(Self {
            signed,
            signing_key_id,
            rotation_attestations,
        })
    }
}
