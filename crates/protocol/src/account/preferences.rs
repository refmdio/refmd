//! Encrypted account-level personal preferences synchronized across an
//! account's full devices (sync, section 11).

use crate::account::{AccountLog, verify_existing_device};
use crate::suite::signature::SigningKey;
use crate::wire::label::{aead, derivation, signature};
use crate::wire::ops::{decrypt, derive_key, encrypt, signed};
use crate::wire::{
    AeadCiphertext, Decode, Encode, Error, Hash, Id, Reader, Signed, Timestamp, Writer, decode,
    encode,
};

/// Key-derivation and AEAD associated-data context for account preferences.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreferencesContext {
    pub account: Id,
    pub authority_generation: u64,
}

impl Encode for PreferencesContext {
    fn encode(&self, writer: &mut Writer) {
        self.account.encode(writer);
        writer.u64(self.authority_generation);
    }
}

impl Decode for PreferencesContext {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            account: Id::decode(reader)?,
            authority_generation: reader.u64()?,
        })
    }
}

/// One preference key update with its last-write-wins timestamp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreferenceEntry {
    pub key: String,
    pub updated: Timestamp,
    pub value: Option<String>,
}

/// Plaintext payload encrypted inside [`AccountPreferencesBody`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreferencesPayload {
    pub entries: Vec<PreferenceEntry>,
}

impl Encode for PreferenceEntry {
    fn encode(&self, writer: &mut Writer) {
        writer.opaque(255, self.key.as_bytes());
        writer.u64(self.updated);
        match &self.value {
            Some(value) => {
                writer.u8(1);
                writer.opaque(3_145_728, value.as_bytes());
            }
            None => writer.u8(0),
        }
    }
}

impl Decode for PreferenceEntry {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let key_bytes = reader.opaque(1, 255)?;
        let key = String::from_utf8(key_bytes.to_vec()).map_err(|_| Error::InvalidValue)?;
        let updated = reader.u64()?;
        let value = match reader.u8()? {
            0 => None,
            1 => {
                let bytes = reader.opaque(0, 3_145_728)?;
                Some(String::from_utf8(bytes.to_vec()).map_err(|_| Error::InvalidValue)?)
            }
            _ => return Err(Error::InvalidValue),
        };
        Ok(Self {
            key,
            updated,
            value,
        })
    }
}

impl Encode for PreferencesPayload {
    fn encode(&self, writer: &mut Writer) {
        writer.vector(4_194_304, &self.entries);
    }
}

impl Decode for PreferencesPayload {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let entries = reader.vector(0, 4_194_304)?;
        Ok(Self { entries })
    }
}

/// Signed body of an [`AccountPreferences`] object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountPreferencesBody {
    pub account: Id,
    pub signer_certificate: Hash,
    pub authority_generation: u64,
    pub ciphertext: AeadCiphertext,
}

impl Encode for AccountPreferencesBody {
    fn encode(&self, writer: &mut Writer) {
        self.account.encode(writer);
        self.signer_certificate.encode(writer);
        writer.u64(self.authority_generation);
        self.ciphertext.encode(writer);
    }
}

impl Decode for AccountPreferencesBody {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            account: Id::decode(reader)?,
            signer_certificate: Hash::decode(reader)?,
            authority_generation: reader.u64()?,
            ciphertext: AeadCiphertext::decode(reader)?,
        })
    }
}

/// Encrypted and device-signed personal preferences for an account.
pub type AccountPreferences = Signed<AccountPreferencesBody>;

/// Encrypts and signs `payload` under the key derived from `certification_seed`.
pub fn seal_account_preferences(
    certification_seed: &[u8; 32],
    account: Id,
    signer_certificate: Hash,
    authority_generation: u64,
    counter: u32,
    payload: &PreferencesPayload,
    signing_key: &SigningKey,
) -> Result<AccountPreferences, Error> {
    let context = PreferencesContext {
        account,
        authority_generation,
    };
    let key = derive_key(
        certification_seed,
        derivation::ACCOUNT_PREFERENCES_KEY,
        &context,
    )?;
    let plaintext = encode(payload);
    let ciphertext = encrypt(
        key.as_slice(),
        aead::ACCOUNT_PREFERENCES,
        &context,
        &plaintext,
        &signer_certificate,
        counter,
    )?;
    let body = AccountPreferencesBody {
        account,
        signer_certificate,
        authority_generation,
        ciphertext,
    };
    signed(signing_key, signature::ACCOUNT_PREFERENCES, body)
}

/// Verifies the device signature of `preferences` against `log`.
pub fn verify_account_preferences(
    log: &AccountLog,
    preferences: &AccountPreferences,
) -> Result<(), Error> {
    if preferences.tbs.ciphertext.sender_certificate != preferences.tbs.signer_certificate {
        return Err(Error::InvalidValue);
    }
    verify_existing_device(
        log,
        &preferences.tbs.signer_certificate,
        signature::ACCOUNT_PREFERENCES,
        preferences,
    )
    .map(|_| ())
}

/// Decrypts `preferences` using `certification_seed`.
pub fn open_account_preferences(
    certification_seed: &[u8; 32],
    preferences: &AccountPreferences,
) -> Result<PreferencesPayload, Error> {
    let context = PreferencesContext {
        account: preferences.tbs.account,
        authority_generation: preferences.tbs.authority_generation,
    };
    let key = derive_key(
        certification_seed,
        derivation::ACCOUNT_PREFERENCES_KEY,
        &context,
    )?;
    let plaintext = decrypt(
        key.as_slice(),
        aead::ACCOUNT_PREFERENCES,
        &context,
        &preferences.tbs.ciphertext,
    )?;
    decode(&plaintext)
}
