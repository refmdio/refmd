//! Content-addressed audit key deliveries and audit entries (v2).

use super::*;

// ---- Audit Key Delivery & Audit Entry (v2, content-addressed `audit_key_id`) ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuditKeyContextV2 {
    pub workspace: Id,
    pub audit_key_id: Hash,
    pub recipient_account: Id,
    pub encryption_generation: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditKeyDeliveryContentV2 {
    pub context: AuditKeyContextV2,
    pub signer: SignerV2,
    pub sealed: HpkeCiphertext,
}

pub type AuditKeyDeliveryV2 = Signed<AuditKeyDeliveryContentV2>;

/// Seals an audit key seed to a member's account encryption key (v2).
pub fn deliver_audit_key_v2(
    context: AuditKeyContextV2,
    audit_seed: &[u8; kem::SEED_LEN],
    account_encryption_key: &KemPublicKey,
    signer: SignerV2,
    sender_key: &signature::SigningKey,
) -> Result<AuditKeyDeliveryV2, Error> {
    let sealed = seal(
        &account_encryption_key.0,
        hpke_label::AUDIT_KEY_V2,
        &context,
        audit_seed,
    )?;
    signed(
        sender_key,
        label::AUDIT_KEY_V2,
        AuditKeyDeliveryContentV2 {
            context,
            signer,
            sealed,
        },
    )
}

/// Verifies and opens a v2 audit key delivery, confirming the derived public
/// key matches `recorded`.
pub fn open_audit_key_v2(
    delivery: &AuditKeyDeliveryV2,
    expected: &AuditKeyContextV2,
    recorded: &KemPublicKey,
    sender_signing_key: &SignaturePublicKey,
    account_encryption_key: &kem::DecapsulationKey,
) -> Result<kem::DecapsulationKey, Error> {
    if delivery.tbs.context != *expected {
        return Err(Error::InvalidValue);
    }
    verify_signed(sender_signing_key, label::AUDIT_KEY_V2, delivery)?;
    let seed = open(
        account_encryption_key,
        hpke_label::AUDIT_KEY_V2,
        expected,
        &delivery.tbs.sealed,
    )?;
    let key = kem::DecapsulationKey::from_seed(KemSuite::MlKem1024HkdfSha384Aes256Gcm, &seed)?;
    if key.encapsulation_key() == recorded.0 {
        Ok(key)
    } else {
        Err(Error::InvalidValue)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditContextV2 {
    pub workspace: Id,
    pub audit_key_id: Hash,
    pub signer: SignerV2,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditEntryContentV2 {
    pub context: AuditContextV2,
    pub sealed: HpkeCiphertext,
}

pub type AuditEntryV2 = Signed<AuditEntryContentV2>;

/// Seals an audit record under the v2 workspace audit public key.
pub fn seal_audit_entry_v2(
    context: AuditContextV2,
    record: &AuditRecord,
    audit_key: &KemPublicKey,
    sender_key: &signature::SigningKey,
) -> Result<AuditEntryV2, Error> {
    let sealed = seal(
        &audit_key.0,
        hpke_label::AUDIT_ENTRY_V2,
        &context,
        &encode(record),
    )?;
    signed(
        sender_key,
        label::AUDIT_ENTRY_V2,
        AuditEntryContentV2 { context, sealed },
    )
}

/// Verifies a v2 audit entry under its signer's key and decrypts its record.
pub fn open_audit_entry_v2(
    entry: &AuditEntryV2,
    signing_key: &SignaturePublicKey,
    audit_key: &kem::DecapsulationKey,
) -> Result<AuditRecord, Error> {
    verify_signed(signing_key, label::AUDIT_ENTRY_V2, entry)?;
    decode(&open(
        audit_key,
        hpke_label::AUDIT_ENTRY_V2,
        &entry.tbs.context,
        &entry.tbs.sealed,
    )?)
}
