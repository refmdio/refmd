//! Account secrets and their transfer between devices (key hierarchy,
//! section 2.5; wire format, section 5.2).

use zeroize::Zeroizing;

use super::log::AccountLog;
use crate::suite::{KemSuite, SignatureSuite, kem, signature};
use crate::wire::label::hpke as hpke_label;
use crate::wire::ops::{open, seal};
use crate::wire::{
    Decode, Encode, Error, HpkeCiphertext, Id, Reader, SignaturePublicKey, Writer, decode, encode,
};

/// `AccountSecrets`: the seeds of the device certification key and the account
/// encryption key, with their generations.
#[derive(Clone)]
pub struct AccountSecrets {
    pub authority_generation: u32,
    pub certification_seed: Zeroizing<[u8; signature::SEED_LEN]>,
    pub encryption_generation: u32,
    pub encryption_seed: Zeroizing<[u8; kem::SEED_LEN]>,
}

impl core::fmt::Debug for AccountSecrets {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("AccountSecrets")
            .field("authority_generation", &self.authority_generation)
            .field("encryption_generation", &self.encryption_generation)
            .finish_non_exhaustive()
    }
}

/// `AccountSecretsContext`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountSecretsContext {
    pub account: Id,
    pub device: Id,
    pub authority_generation: u32,
    pub encryption_generation: u32,
}

impl AccountSecrets {
    /// The device certification key.
    pub fn certification_key(&self) -> Result<signature::SigningKey, Error> {
        Ok(signature::SigningKey::from_seed(
            SignatureSuite::MlDsa87,
            self.certification_seed.as_slice(),
        )?)
    }

    /// The account encryption key.
    pub fn encryption_key(&self) -> Result<kem::DecapsulationKey, Error> {
        Ok(kem::DecapsulationKey::from_seed(
            KemSuite::MlKem1024HkdfSha384Aes256Gcm,
            self.encryption_seed.as_slice(),
        )?)
    }

    /// *Seal(device encryption key, `refmd.v1.account-secrets`,
    /// `AccountSecretsContext`, `AccountSecrets`)* to device `device` of
    /// `account`.
    pub fn seal(
        &self,
        account: Id,
        device: Id,
        recipient: &kem::EncapsulationKey,
    ) -> Result<HpkeCiphertext, Error> {
        let plaintext = Zeroizing::new(encode(self));
        seal(
            recipient,
            hpke_label::ACCOUNT_SECRETS,
            &self.context(account, device),
            &plaintext,
        )
    }

    /// Opens secrets sealed to device `device` of the account of `log`, and
    /// accepts them only if the keys generated from their seeds are the
    /// current device certification key and account encryption key of the
    /// verified log, with their generations. HPKE base mode does not
    /// authenticate the sender, so this check is what rejects secrets of
    /// anyone else's choosing.
    pub fn open(
        device: Id,
        key: &kem::DecapsulationKey,
        ciphertext: &HpkeCiphertext,
        log: &AccountLog,
    ) -> Result<Self, Error> {
        let encryption = log.encryption_key().ok_or(Error::InvalidValue)?;
        let context = AccountSecretsContext {
            account: log.account(),
            device,
            authority_generation: log.authority_generation(),
            encryption_generation: encryption.generation,
        };
        let plaintext = open(key, hpke_label::ACCOUNT_SECRETS, &context, ciphertext)?;
        let secrets: Self = decode(&plaintext)?;
        let matches = secrets.context(context.account, device) == context
            && SignaturePublicKey(secrets.certification_key()?.verifying_key())
                == *log.certification_key()
            && secrets.encryption_key()?.encapsulation_key() == encryption.key.0;
        if matches {
            Ok(secrets)
        } else {
            Err(Error::InvalidValue)
        }
    }

    fn context(&self, account: Id, device: Id) -> AccountSecretsContext {
        AccountSecretsContext {
            account,
            device,
            authority_generation: self.authority_generation,
            encryption_generation: self.encryption_generation,
        }
    }
}

impl Encode for AccountSecrets {
    fn encode(&self, writer: &mut Writer) {
        writer.u32(self.authority_generation);
        writer.fixed(self.certification_seed.as_slice());
        writer.u32(self.encryption_generation);
        writer.fixed(self.encryption_seed.as_slice());
    }
}

impl Decode for AccountSecrets {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            authority_generation: reader.u32()?,
            certification_seed: Zeroizing::new(reader.fixed()?),
            encryption_generation: reader.u32()?,
            encryption_seed: Zeroizing::new(reader.fixed()?),
        })
    }
}

impl Encode for AccountSecretsContext {
    fn encode(&self, writer: &mut Writer) {
        self.account.encode(writer);
        self.device.encode(writer);
        writer.u32(self.authority_generation);
        writer.u32(self.encryption_generation);
    }
}

impl Decode for AccountSecretsContext {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            account: Id::decode(reader)?,
            device: Id::decode(reader)?,
            authority_generation: reader.u32()?,
            encryption_generation: reader.u32()?,
        })
    }
}
