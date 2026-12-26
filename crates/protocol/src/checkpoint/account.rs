//! Binary checkpoint codec for [`AccountView`] and [`AccountLog`].

use crate::account::{AccountLog, Certified, Device, DeviceCertificate, GenerationKey};
use crate::sync::AccountView;
use crate::wire::{
    Decode, Encode, Error, Hash, Id, KemPublicKey, Reader, SignaturePublicKey, Writer,
};

use super::ACCOUNT_CHECKPOINT_MAGIC;
use super::codec::{
    open_reader, read_btreemap, read_opt, read_server_name, read_vec, write_btreemap, write_header,
    write_opt, write_server_name, write_slice,
};

fn write_generation_key(writer: &mut Writer, gk: &GenerationKey) {
    writer.u32(gk.generation);
    gk.key.encode(writer);
}

fn read_generation_key(reader: &mut Reader<'_>) -> Result<GenerationKey, Error> {
    Ok(GenerationKey {
        generation: reader.u32()?,
        key: KemPublicKey::decode(reader)?,
    })
}

fn write_device(writer: &mut Writer, dev: &Device) {
    dev.certificate.encode(writer);
    dev.certificate_hash.encode(writer);
    writer.u64(dev.certified_at);
    writer.optional(dev.revoked_at.as_ref());
}

fn read_device(reader: &mut Reader<'_>) -> Result<Device, Error> {
    Ok(Device {
        certificate: DeviceCertificate::decode(reader)?,
        certificate_hash: Hash::decode(reader)?,
        certified_at: reader.u64()?,
        revoked_at: reader.optional()?,
    })
}

fn write_certified(writer: &mut Writer, cert: &Certified) {
    cert.certificate.encode(writer);
    writer.u64(cert.sequence);
}

fn read_certified(reader: &mut Reader<'_>) -> Result<Certified, Error> {
    Ok(Certified {
        certificate: DeviceCertificate::decode(reader)?,
        sequence: reader.u64()?,
    })
}

pub(super) fn write_account_log(writer: &mut Writer, log: &AccountLog) {
    log.account.encode(writer);
    log.identity_key.encode(writer);
    writer.u64(log.sequence);
    log.last.encode(writer);
    writer.u32(log.authority_generation);
    log.certification_key.encode(writer);
    write_btreemap(writer, &log.devices, |w, k| k.encode(w), write_device);
    write_btreemap(
        writer,
        &log.certificates,
        |w, k| k.encode(w),
        write_certified,
    );
    write_opt(writer, log.encryption_key.as_ref(), write_generation_key);
    writer.u64(log.encryption_key_at);
    write_opt(writer, log.recovery_key.as_ref(), write_generation_key);
    writer.u64(log.authority_at);
    write_slice(writer, &log.full_revocations, |w, seq| w.u64(*seq));
    write_opt(writer, log.home_server.as_deref(), write_server_name);
}

pub(super) fn read_account_log(reader: &mut Reader<'_>) -> Result<AccountLog, Error> {
    let account = Id::decode(reader)?;
    let identity_key = SignaturePublicKey::decode(reader)?;
    let sequence = reader.u64()?;
    let last = Hash::decode(reader)?;
    let authority_generation = reader.u32()?;
    let certification_key = SignaturePublicKey::decode(reader)?;
    let devices = read_btreemap(reader, 16 + 48 + 8 + 1, Id::decode, read_device)?;
    let certificates = read_btreemap(reader, 48 + 8, Hash::decode, read_certified)?;
    let encryption_key = read_opt(reader, read_generation_key)?;
    let encryption_key_at = reader.u64()?;
    let recovery_key = read_opt(reader, read_generation_key)?;
    let authority_at = reader.u64()?;
    let full_revocations = read_vec(reader, 8, |r| r.u64())?;
    let home_server = read_opt(reader, read_server_name)?;

    if authority_at > sequence || encryption_key_at > sequence {
        return Err(Error::InvalidValue);
    }
    if encryption_key.is_none() && encryption_key_at != 0 {
        return Err(Error::InvalidValue);
    }
    for (dev_id, dev) in &devices {
        if *dev_id != dev.certificate.device
            || dev.certified_at > sequence
            || dev.revoked_at.is_some_and(|rev| rev > sequence)
            || !certificates.contains_key(&dev.certificate_hash)
        {
            return Err(Error::InvalidValue);
        }
    }
    for cert in certificates.values() {
        if cert.sequence > sequence {
            return Err(Error::InvalidValue);
        }
    }
    for &rev_seq in &full_revocations {
        if rev_seq > sequence {
            return Err(Error::InvalidValue);
        }
    }

    Ok(AccountLog {
        account,
        identity_key,
        sequence,
        last,
        authority_generation,
        certification_key,
        devices,
        certificates,
        encryption_key,
        encryption_key_at,
        recovery_key,
        authority_at,
        full_revocations,
        home_server,
    })
}

impl AccountView {
    /// Serializes this verified account view into a self-describing binary
    /// checkpoint (`RFMDACP\0`, version [`CHECKPOINT_FORMAT_VERSION`]).
    pub fn to_checkpoint_bytes(&self) -> Vec<u8> {
        let mut writer = Writer::default();
        write_header(&mut writer, &ACCOUNT_CHECKPOINT_MAGIC);
        self.account.encode(&mut writer);
        write_opt(&mut writer, self.log.as_ref(), write_account_log);
        writer.optional(self.backup_sequence.as_ref());
        writer.into_bytes()
    }

    /// Restores an [`AccountView`] from binary checkpoint bytes, verifying
    /// header magic, format version, `account == expected_account`, internal
    /// sequence invariants, and absence of trailing bytes.
    pub fn from_checkpoint_bytes(expected_account: Id, bytes: &[u8]) -> Result<Self, Error> {
        let mut reader = open_reader(bytes, &ACCOUNT_CHECKPOINT_MAGIC)?;
        let account = Id::decode(&mut reader)?;
        if account != expected_account {
            return Err(Error::InvalidValue);
        }
        let log = read_opt(&mut reader, read_account_log)?;
        let backup_sequence = reader.optional::<u64>()?;
        reader.finish()?;

        match &log {
            Some(log) => {
                if log.account != expected_account {
                    return Err(Error::InvalidValue);
                }
                if backup_sequence.is_some() && log.recovery_key.is_none() {
                    return Err(Error::InvalidValue);
                }
            }
            None => {
                if backup_sequence.is_some() {
                    return Err(Error::InvalidValue);
                }
            }
        }

        Ok(Self {
            account,
            log,
            backup_sequence,
        })
    }
}

// ---- FederatedWorkspaceView & Nested Structures ----
