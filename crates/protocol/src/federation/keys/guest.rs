//! Share-link guest key deliveries and guest profiles (v2).

use zeroize::Zeroizing;

use super::*;

#[derive(Clone, PartialEq, Eq)]
pub struct GuestKeyItemV2 {
    pub resource: Id,
    pub resource_key_id: Hash,
    pub key: Zeroizing<[u8; 32]>,
}

impl core::fmt::Debug for GuestKeyItemV2 {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("GuestKeyItemV2")
            .field("resource", &self.resource)
            .field("resource_key_id", &self.resource_key_id)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestKeysV2 {
    pub items: Vec<GuestKeyItemV2>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestKeyContextV2 {
    pub workspace: Id,
    pub link: Id,
    pub guest_certificate: Hash,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestKeyDeliveryContentV2 {
    pub context: GuestKeyContextV2,
    pub signer: SignerV2,
    pub sealed: HpkeCiphertext,
}

pub type GuestKeyDeliveryV2 = Signed<GuestKeyDeliveryContentV2>;

#[cfg(any(test, feature = "fuzzing", hax))]
pub fn deliver_guest_keys_v2(
    context: GuestKeyContextV2,
    keys: &GuestKeysV2,
    guest_encryption_key: &KemPublicKey,
    signer: SignerV2,
    sender_key: &signature::SigningKey,
) -> Result<GuestKeyDeliveryV2, Error> {
    #[cfg(not(hax))]
    if keys.items.is_empty() {
        return Err(Error::InvalidLength);
    }
    let plaintext = Zeroizing::new(encode(keys));
    let sealed = seal(
        &guest_encryption_key.0,
        hpke_label::GUEST_KEY_V2,
        &context,
        &plaintext,
    )?;
    signed(
        sender_key,
        label::GUEST_KEY_V2,
        GuestKeyDeliveryContentV2 {
            context,
            signer,
            sealed,
        },
    )
}

pub fn open_guest_delivery_v2(
    delivery: &GuestKeyDeliveryV2,
    expected: &GuestKeyContextV2,
    sender_signing_key: &SignaturePublicKey,
    guest_decapsulation_key: &kem::DecapsulationKey,
) -> Result<GuestKeysV2, Error> {
    if delivery.tbs.context != *expected {
        return Err(Error::InvalidValue);
    }
    verify_signed(sender_signing_key, label::GUEST_KEY_V2, delivery)?;
    let plaintext = open(
        guest_decapsulation_key,
        hpke_label::GUEST_KEY_V2,
        expected,
        &delivery.tbs.sealed,
    )?;
    decode(&plaintext)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestProfileContentV2 {
    pub workspace: Id,
    pub resource: Id,
    pub resource_key_id: Hash,
    pub signer: SignerV2,
    pub display_name: AeadCiphertext,
}

pub type GuestProfileV2 = Signed<GuestProfileContentV2>;

/// Seals a guest's display name for a v2 resource key and signs the profile.
#[allow(clippy::too_many_arguments)]
pub fn seal_guest_profile_v2(
    workspace: Id,
    resource: Id,
    resource_key_id: Hash,
    signer: SignerV2,
    display_name: &str,
    resource_key: &[u8; 32],
    generation: u32,
    guest_signing_key: &signature::SigningKey,
) -> Result<GuestProfileV2, Error> {
    let key_ctx = ResourceKeyContextV2 {
        workspace,
        resource,
        resource_key_id,
    };
    let metadata_key = derived_key_v2(resource_key, DerivedKey::Metadata, &key_ctx)?;
    let display_name = encrypt_v2(
        metadata_key.as_slice(),
        aead::GUEST_DISPLAY_NAME_V2,
        &key_ctx,
        display_name.as_bytes(),
        &signer.certificate,
        generation,
    )?;
    signed(
        guest_signing_key,
        label::GUEST_PROFILE_V2,
        GuestProfileContentV2 {
            workspace,
            resource,
            resource_key_id,
            signer,
            display_name,
        },
    )
}

/// Verifies a v2 guest profile under the guest's certificate signing key and
/// decrypts its display name.
pub fn open_guest_profile_v2(
    profile: &GuestProfileV2,
    guest_signing_key: &SignaturePublicKey,
    resource_key: &[u8; 32],
) -> Result<String, Error> {
    let content = &profile.tbs;
    if content.display_name.sender_certificate != content.signer.certificate {
        return Err(Error::InvalidValue);
    }
    verify_signed(guest_signing_key, label::GUEST_PROFILE_V2, profile)?;
    let key_ctx = ResourceKeyContextV2 {
        workspace: content.workspace,
        resource: content.resource,
        resource_key_id: content.resource_key_id,
    };
    let metadata_key = derived_key_v2(resource_key, DerivedKey::Metadata, &key_ctx)?;
    let plaintext = decrypt_v2(
        metadata_key.as_slice(),
        aead::GUEST_DISPLAY_NAME_V2,
        &key_ctx,
        &content.display_name,
    )?;
    String::from_utf8(plaintext.to_vec()).map_err(|_| Error::InvalidValue)
}
