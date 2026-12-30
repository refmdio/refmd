//! Removing a device from the account (key hierarchy, section 2.6).
//!
//! A device with limited access holds no account secrets, so a revocation
//! record removes it, and the keys it held are replaced: the keys of each
//! workspace its scope names whole, and new versions of the resource keys of
//! the resources its scope names and what lies beneath them. A full device holds the device certification key
//! and the account encryption key, so removing one needs the account
//! identity key from the recovery backup, and replaces both keys: a new
//! authority record names a new certification key, which revokes the device,
//! certifies the remaining devices again, and records a new account
//! encryption key. The remaining full devices receive the new keys sealed to
//! their device encryption keys, the recovery backup is replaced, and the
//! keys of every workspace of the account are replaced.

use refmd_protocol::account::{
    AccountRecordBody, AccountSecrets, AccountSecretsContext, AuthorityRecord, DeviceKind,
    DeviceRevocation, KeyRecord, RecoveryBackup, RecoveryBackupContent, RecoveryBackupContext,
    RecoveryKey, account_record_hash,
};
use refmd_protocol::authorization::KeyReplacementReason;
use refmd_protocol::suite::{KemSuite, SignatureSuite, kem, signature};
use refmd_protocol::sync::{AccountSecretsTransfer, AnyObject, Submission};
use refmd_protocol::wire::label::signature as label;
use refmd_protocol::wire::ops::signed;
use refmd_protocol::wire::{Id, KemPublicKey, SignaturePublicKey, Timestamp};
use zeroize::Zeroizing;

use crate::secrets::{self, name};
use crate::{Engine, Error, Intent, Scope, outbox};

const KEM: KemSuite = KemSuite::MlKem1024HkdfSha384Aes256Gcm;
const SIGNATURE: SignatureSuite = SignatureSuite::MlDsa87;

impl Engine {
    /// Removes a device from the account. A full device needs the recovery
    /// key; a device with limited access does not.
    pub fn revoke_device(
        &mut self,
        device: Id,
        recovery_key: Option<&str>,
        created: Timestamp,
    ) -> Result<(), Error> {
        let account = self.account()?.ok_or(Error::NoAccount)?;
        self.refuse_if_forked(None, None)?;
        let this = self.device_keys_only()?.device;
        if device == this {
            return Err(Error::Refused("this device"));
        }
        let log = self.account_log(&account).ok_or(Error::NoAccount)?.clone();
        let target = log
            .device(&device)
            .filter(|entry| entry.revoked_at.is_none())
            .ok_or(Error::Refused("no such device"))?
            .clone();
        if target.certificate.kind != DeviceKind::Full {
            let secrets = self.account_secrets()?;
            let certification = secrets.certification_key()?;
            let record = signed(
                &certification,
                label::DEVICE_REVOCATION,
                log.next_content(
                    created,
                    AccountRecordBody::DeviceRevocation(DeviceRevocation {
                        device,
                        certificate: target.certificate_hash,
                    }),
                ),
            )?;
            self.add_account_record(account, &record)?;
            outbox::queue(
                self.store().connection(),
                Scope::Account(account),
                &Submission {
                    objects: vec![AnyObject::AccountRecord(record).to_object()],
                },
                created,
            )?;
            if let DeviceKind::Restricted(scope) = &target.certificate.kind {
                self.replace_keys_of_scope(scope, created)?;
            }
            return Ok(());
        }

        // A full device: open the backup for the identity key.
        let text = recovery_key.ok_or(Error::Refused("recovery key"))?;
        let objects = self.account_objects(account)?;
        let backup = objects
            .iter()
            .filter_map(|stored| match &stored.object {
                AnyObject::RecoveryBackup(backup) => Some(backup.clone()),
                _ => None,
            })
            .max_by_key(|backup: &RecoveryBackup| backup.context.backup_sequence)
            .ok_or(Error::Refused("no recovery backup"))?;
        let pair = RecoveryKey::from_text(text)
            .map_err(|_| Error::Refused("recovery key"))?
            .key_pair(account)?;
        let content = backup
            .open(&pair, &log)
            .map_err(|_| Error::Refused("recovery key"))?;
        let identity = content.identity_key()?;

        let certification = signature::SigningKey::generate(SIGNATURE)?;
        let encryption = kem::DecapsulationKey::generate(KEM)?;
        let mut next = log.clone();
        let mut records = Vec::new();
        let mut append = |key: &signature::SigningKey,
                          record_label,
                          body: AccountRecordBody|
         -> Result<refmd_protocol::account::AccountRecord, Error> {
            let record = signed(key, record_label, next.next_content(created, body))?;
            next.apply(&record)
                .map_err(|_| Error::Internal("account record"))?;
            records.push(record.clone());
            Ok(record)
        };
        append(
            &identity,
            label::AUTHORITY_RECORD,
            AccountRecordBody::Authority(AuthorityRecord {
                generation: log.authority_generation() + 1,
                identity_key: log.identity_key().clone(),
                certification_key: SignaturePublicKey(certification.verifying_key()),
            }),
        )?;
        append(
            &certification,
            label::DEVICE_REVOCATION,
            AccountRecordBody::DeviceRevocation(DeviceRevocation {
                device,
                certificate: target.certificate_hash,
            }),
        )?;
        // The remaining devices, certified again by the new key.
        let remaining: Vec<_> = log
            .devices()
            .filter(|entry| entry.revoked_at.is_none() && entry.certificate.device != device)
            .map(|entry| entry.certificate.clone())
            .collect();
        let mut own_certificate = None;
        for certificate in &remaining {
            let record = append(
                &certification,
                label::DEVICE_CERTIFICATE,
                AccountRecordBody::DeviceCertificate(certificate.clone()),
            )?;
            if certificate.device == this {
                own_certificate = Some(account_record_hash(&record));
            }
        }
        let encryption_generation = log.encryption_key().map_or(0, |key| key.generation + 1);
        append(
            &certification,
            label::ACCOUNT_ENCRYPTION_KEY,
            AccountRecordBody::AccountEncryptionKey(KeyRecord {
                generation: encryption_generation,
                key: KemPublicKey(encryption.encapsulation_key()),
            }),
        )?;
        let own_certificate = own_certificate.ok_or(Error::Internal("own certificate"))?;

        let secrets = AccountSecrets {
            authority_generation: next.authority_generation(),
            certification_seed: Zeroizing::new(
                certification
                    .seed()
                    .as_slice()
                    .try_into()
                    .map_err(|_| Error::Internal("seed"))?,
            ),
            encryption_generation,
            encryption_seed: Zeroizing::new(*encryption.seed()),
        };
        let mut objects: Vec<_> = records
            .iter()
            .cloned()
            .map(|record| AnyObject::AccountRecord(record).to_object())
            .collect();
        for certificate in &remaining {
            if certificate.device == this || certificate.kind != DeviceKind::Full {
                continue;
            }
            objects.push(
                AnyObject::AccountSecrets(AccountSecretsTransfer {
                    context: AccountSecretsContext {
                        account,
                        device: certificate.device,
                        authority_generation: secrets.authority_generation,
                        encryption_generation,
                    },
                    sealed: secrets.seal(
                        account,
                        certificate.device,
                        &certificate.encryption_key.0,
                    )?,
                })
                .to_object(),
            );
        }
        let recovery = next.recovery_key().ok_or(Error::Internal("recovery key"))?;
        let backup = RecoveryBackupContent {
            identity_seed: content.identity_seed.clone(),
            secrets: secrets.clone(),
        }
        .seal(
            RecoveryBackupContext {
                account,
                recovery_generation: recovery.generation,
                backup_sequence: backup.context.backup_sequence + 1,
            },
            &recovery.key.0,
        )?;
        drop(identity);
        objects.push(AnyObject::RecoveryBackup(backup).to_object());

        for record in &records {
            self.add_account_record(account, record)?;
        }
        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                outbox::queue(
                    transaction,
                    Scope::Account(account),
                    &Submission { objects },
                    created,
                )?;
                store_secrets(transaction, &secrets, own_certificate)?;
                Ok(())
            })?;

        // Every workspace's keys, which the removed device held. Rotate all
        // healthy workspaces instead of aborting the loop on a single failure
        // (e.g., a forked or frozen legacy workspace).
        let mut first_error = None;
        for workspace in self.workspace_ids() {
            if self.permissions(workspace).is_some()
                && let Err(err) = self.change_members(
                    workspace,
                    Intent::ReplaceKeys {
                        reason: KeyReplacementReason::DeviceRevoked,
                    },
                    created,
                )
                && first_error.is_none()
            {
                first_error = Some(err);
            }
        }
        if let Some(err) = first_error {
            return Err(err);
        }
        Ok(())
    }

    /// Replaces the keys a removed restricted device held, so that it cannot
    /// read what is written afterwards (key hierarchy, section 2.6).
    fn replace_keys_of_scope(
        &mut self,
        scope: &[refmd_protocol::account::ScopeEntry],
        created: Timestamp,
    ) -> Result<(), Error> {
        use std::collections::{BTreeMap, BTreeSet};
        let whole: BTreeSet<Id> = scope
            .iter()
            .filter(|entry| entry.resource.is_none())
            .map(|entry| entry.workspace)
            .collect();
        let mut resources: BTreeMap<Id, BTreeSet<Id>> = BTreeMap::new();
        for entry in scope {
            if let Some(resource) = entry.resource
                && !whole.contains(&entry.workspace)
            {
                resources
                    .entry(entry.workspace)
                    .or_default()
                    .extend(self.subtree(entry.workspace, resource)?);
            }
        }
        for workspace in whole {
            if self.permissions(workspace).is_some() {
                self.change_members(
                    workspace,
                    Intent::ReplaceKeys {
                        reason: KeyReplacementReason::DeviceRevoked,
                    },
                    created,
                )?;
            }
        }
        for (workspace, resources) in resources {
            if self.permissions(workspace).is_some() {
                let resources: Vec<Id> = resources.into_iter().collect();
                self.replace_resource_keys(workspace, &resources, created)?;
            }
        }
        Ok(())
    }

    /// Takes the new account secrets that another device sent after removing
    /// a device. Returns whether this device took new secrets.
    pub(crate) fn receive_rotated_secrets(&mut self) -> Result<bool, Error> {
        if !self.is_full_device()? {
            return Ok(false);
        }
        let account = self.account()?.ok_or(Error::NoAccount)?;
        let log = self.account_log(&account).ok_or(Error::NoAccount)?.clone();
        let current = self.account_secrets()?;
        let Some(encryption) = log.encryption_key() else {
            return Ok(false);
        };
        if current.authority_generation == log.authority_generation()
            && current.encryption_generation == encryption.generation
        {
            return Ok(false);
        }
        let keys = self.device_keys_only()?;
        let Some(certificate) = log
            .device(&keys.device)
            .filter(|entry| entry.revoked_at.is_none())
            .map(|entry| entry.certificate_hash)
        else {
            return Ok(false);
        };
        let objects = self.account_objects(account)?;
        for stored in objects.iter().rev() {
            if let AnyObject::AccountSecrets(transfer) = &stored.object
                && transfer.context.device == keys.device
                && let Ok(secrets) =
                    AccountSecrets::open(keys.device, &keys.encryption, &transfer.sealed, &log)
            {
                self.store_mut()
                    .transaction(|transaction| store_secrets(transaction, &secrets, certificate))?;
                let mut changes = crate::Changes::default();
                for workspace in self.workspace_ids() {
                    self.reread_deliveries(workspace, &mut changes)?;
                }
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn store_secrets(
    connection: &rusqlite::Connection,
    secrets: &AccountSecrets,
    certificate: refmd_protocol::wire::Hash,
) -> Result<(), Error> {
    secrets::put(connection, name::DEVICE_CERTIFICATE, &certificate.0)?;
    secrets::put(
        connection,
        name::AUTHORITY_GENERATION,
        &secrets.authority_generation.to_be_bytes(),
    )?;
    secrets::put(
        connection,
        name::CERTIFICATION_SEED,
        secrets.certification_seed.as_slice(),
    )?;
    secrets::put(
        connection,
        name::ENCRYPTION_GENERATION,
        &secrets.encryption_generation.to_be_bytes(),
    )?;
    secrets::put(
        connection,
        name::ENCRYPTION_SEED,
        secrets.encryption_seed.as_slice(),
    )?;
    Ok(())
}

#[cfg(test)]
#[path = "tests/revocation.rs"]
mod tests;
