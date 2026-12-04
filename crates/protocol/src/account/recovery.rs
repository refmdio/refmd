//! The recovery key and backup (key hierarchy, section 2.7; wire format,
//! section 5.3).

use zeroize::Zeroizing;

use super::log::AccountLog;
use super::secrets::AccountSecrets;
use crate::suite::{KemSuite, SignatureSuite, kem, signature};
use crate::wire::label::{derivation, hash as hash_label, hpke as hpke_label};
use crate::wire::ops::{derive, hash, open, seal};
use crate::wire::{
    Decode, Encode, Error, HpkeCiphertext, Id, Reader, SignaturePublicKey, Writer, decode, encode,
};

/// The length of a recovery key.
pub const RECOVERY_KEY_LEN: usize = 32;

/// The Crockford Base32 alphabet.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// A recovery key: 256 random bits that are shown once and never stored.
pub struct RecoveryKey(Zeroizing<[u8; RECOVERY_KEY_LEN]>);

struct AccountId(Id);

impl Encode for AccountId {
    fn encode(&self, writer: &mut Writer) {
        self.0.encode(writer);
    }
}

struct RecoveryKeyCheck<'a>(&'a [u8; RECOVERY_KEY_LEN]);

impl Encode for RecoveryKeyCheck<'_> {
    fn encode(&self, writer: &mut Writer) {
        writer.fixed(self.0);
    }
}

impl RecoveryKey {
    /// A fresh random recovery key.
    pub fn generate() -> Result<Self, Error> {
        let mut key = Zeroizing::new([0; RECOVERY_KEY_LEN]);
        getrandom::fill(key.as_mut()).map_err(|_| crate::suite::Error::Randomness)?;
        Ok(Self(key))
    }

    /// The recovery key pair of `account`: *Derive(recovery key,
    /// `refmd.v1.recovery-seed`, `AccountId`, 64)* as an ML-KEM-1024 seed.
    // The model of the key pair is the key derivation of its seed; a
    // decapsulation key is modelled by its seed.
    #[cfg_attr(
        hax,
        hax_lib::proverif::replace_body(
            "crypto__kdf(self, refmd__labeled(refmd__recovery_seed_label, account))"
        )
    )]
    pub fn key_pair(&self, account: Id) -> Result<kem::DecapsulationKey, Error> {
        let mut seed = Zeroizing::new([0; kem::SEED_LEN]);
        derive(
            self.0.as_slice(),
            derivation::RECOVERY_SEED,
            &AccountId(account),
            seed.as_mut(),
        )?;
        Ok(kem::DecapsulationKey::from_seed(
            KemSuite::MlKem1024HkdfSha384Aes256Gcm,
            seed.as_slice(),
        )?)
    }

    /// The text shown to the user: 56 Crockford Base32 characters in fourteen
    /// groups of four, the last four encoding a check value.
    pub fn to_text(&self) -> Zeroizing<String> {
        let mut bits = Zeroizing::new(Vec::with_capacity(36));
        bits.extend_from_slice(self.0.as_slice());
        bits.extend_from_slice(&check_value(&self.0));
        // 256 key bits, 4 zero bits, and 20 check bits: 280 bits, 56 characters.
        let mut characters = Zeroizing::new(Vec::with_capacity(56));
        for index in 0..56 {
            characters.push(ALPHABET[usize::from(five_bits(&bits, index))]);
        }
        let groups: Vec<&str> = characters
            .chunks(4)
            .map(|group| core::str::from_utf8(group).expect("ASCII"))
            .collect();
        Zeroizing::new(groups.join("-"))
    }

    /// Parses the text of a recovery key, ignoring hyphens and spaces and
    /// accepting lower case and the Crockford substitutions.
    pub fn from_text(text: &str) -> Result<Self, Error> {
        let mut values = Zeroizing::new(Vec::with_capacity(56));
        for character in text.chars() {
            let value = match character.to_ascii_uppercase() {
                '-' | ' ' => continue,
                'I' | 'L' => 1,
                'O' => 0,
                other => ALPHABET
                    .iter()
                    .position(|letter| char::from(*letter) == other)
                    .ok_or(Error::InvalidValue)? as u8,
            };
            values.push(value);
        }
        if values.len() != 56 {
            return Err(Error::InvalidLength);
        }
        // Reassemble 280 bits: 32 key bytes, then 3 bytes of 4 padding bits and
        // 20 check bits.
        let mut bits = Zeroizing::new([0u8; 35]);
        for (index, value) in values.iter().enumerate() {
            for bit in 0..5 {
                if value >> (4 - bit) & 1 == 1 {
                    let position = index * 5 + bit;
                    bits[position / 8] |= 0x80 >> (position % 8);
                }
            }
        }
        let mut key = Zeroizing::new([0; RECOVERY_KEY_LEN]);
        key.copy_from_slice(&bits[..RECOVERY_KEY_LEN]);
        if bits[32] >> 4 != 0 {
            return Err(Error::InvalidValue);
        }
        let check = check_value(&key);
        if bits[32..35] != check {
            return Err(Error::InvalidValue);
        }
        Ok(Self(key))
    }
}

/// Four zero bits followed by the first 20 bits of *Hash(`refmd.v1.recovery-key-check`,
/// `RecoveryKey`)*, as three bytes.
fn check_value(key: &[u8; RECOVERY_KEY_LEN]) -> [u8; 3] {
    let digest = hash(hash_label::RECOVERY_KEY_CHECK, &RecoveryKeyCheck(key)).0;
    // Shift the first 20 bits right by 4 so that they follow the padding.
    [
        digest[0] >> 4,
        (digest[0] << 4) | (digest[1] >> 4),
        (digest[1] << 4) | (digest[2] >> 4),
    ]
}

fn five_bits(bytes: &[u8], index: usize) -> u8 {
    let mut value = 0;
    for bit in 0..5 {
        let position = index * 5 + bit;
        let set = bytes[position / 8] >> (7 - position % 8) & 1;
        value = (value << 1) | set;
    }
    value
}

/// `RecoveryBackupContent`.
pub struct RecoveryBackupContent {
    pub identity_seed: Zeroizing<[u8; signature::SEED_LEN]>,
    pub secrets: AccountSecrets,
}

/// `RecoveryBackupContext`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecoveryBackupContext {
    pub account: Id,
    pub recovery_generation: u32,
    pub backup_sequence: u64,
}

/// `RecoveryBackup`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryBackup {
    pub context: RecoveryBackupContext,
    pub ciphertext: HpkeCiphertext,
}

impl RecoveryBackupContent {
    /// Seals the backup to the recovery encapsulation key.
    pub fn seal(
        &self,
        context: RecoveryBackupContext,
        recovery_key: &kem::EncapsulationKey,
    ) -> Result<RecoveryBackup, Error> {
        let plaintext = Zeroizing::new(encode(self));
        let ciphertext = seal(
            recovery_key,
            hpke_label::RECOVERY_BACKUP,
            &context,
            &plaintext,
        )?;
        Ok(RecoveryBackup {
            context,
            ciphertext,
        })
    }

    /// The account identity key.
    pub fn identity_key(&self) -> Result<signature::SigningKey, Error> {
        Ok(signature::SigningKey::from_seed(
            SignatureSuite::MlDsa87,
            self.identity_seed.as_slice(),
        )?)
    }
}

impl RecoveryBackup {
    /// Opens the backup with the recovery key pair and accepts it only if the
    /// public keys generated from its seeds are the current identity,
    /// certification, and account encryption keys of `log`, and the backup is
    /// for the current recovery key.
    pub fn open(
        &self,
        recovery_key: &kem::DecapsulationKey,
        log: &AccountLog,
    ) -> Result<RecoveryBackupContent, Error> {
        let current_recovery = log.recovery_key().ok_or(Error::InvalidValue)?;
        if self.context.account != log.account()
            || self.context.recovery_generation != current_recovery.generation
            || current_recovery.key.0 != recovery_key.encapsulation_key()
        {
            return Err(Error::InvalidValue);
        }
        let plaintext = open(
            recovery_key,
            hpke_label::RECOVERY_BACKUP,
            &self.context,
            &self.ciphertext,
        )?;
        let content: RecoveryBackupContent = decode(&plaintext)?;
        let encryption = log.encryption_key().ok_or(Error::InvalidValue)?;
        let matches = SignaturePublicKey(content.identity_key()?.verifying_key())
            == *log.identity_key()
            && SignaturePublicKey(content.secrets.certification_key()?.verifying_key())
                == *log.certification_key()
            && content.secrets.encryption_key()?.encapsulation_key() == encryption.key.0
            && content.secrets.authority_generation == log.authority_generation()
            && content.secrets.encryption_generation == encryption.generation;
        if matches {
            Ok(content)
        } else {
            Err(Error::InvalidValue)
        }
    }
}

impl Encode for RecoveryBackupContent {
    fn encode(&self, writer: &mut Writer) {
        writer.fixed(self.identity_seed.as_slice());
        self.secrets.encode(writer);
    }
}

impl Decode for RecoveryBackupContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            identity_seed: Zeroizing::new(reader.fixed()?),
            secrets: AccountSecrets::decode(reader)?,
        })
    }
}

impl Encode for RecoveryBackupContext {
    fn encode(&self, writer: &mut Writer) {
        self.account.encode(writer);
        writer.u32(self.recovery_generation);
        writer.u64(self.backup_sequence);
    }
}

impl Decode for RecoveryBackupContext {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            account: Id::decode(reader)?,
            recovery_generation: reader.u32()?,
            backup_sequence: reader.u64()?,
        })
    }
}

impl Encode for RecoveryBackup {
    fn encode(&self, writer: &mut Writer) {
        self.context.encode(writer);
        self.ciphertext.encode(writer);
    }
}

impl Decode for RecoveryBackup {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            context: RecoveryBackupContext::decode(reader)?,
            ciphertext: HpkeCiphertext::decode(reader)?,
        })
    }
}

#[cfg(test)]
pub(super) mod test_support {
    use super::ALPHABET;

    pub(crate) fn value(character: char) -> u8 {
        ALPHABET
            .iter()
            .position(|letter| char::from(*letter) == character)
            .expect("alphabet") as u8
    }

    pub(crate) fn character(value: u8) -> char {
        char::from(ALPHABET[usize::from(value)])
    }
}
