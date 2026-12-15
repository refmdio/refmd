//! The verified state of an account, against which account scope objects are
//! evaluated (sync, sections 6, 7, and 11).

use std::collections::BTreeMap;

use super::object::{AnyObject, Object, Submission};
use super::view::{Admitted, Rejection, Summary};
use crate::acceptance::accept_scoped_keys_delivery;
use crate::account::{AccountLog, AccountRecord, LogError};
use crate::wire::Id;

/// The verified account log of one account and its recovery backup sequence.
#[derive(Clone, Debug)]
pub struct AccountView {
    account: Id,
    log: Option<AccountLog>,
    backup_sequence: Option<u64>,
}

impl AccountView {
    /// The view of an account without records.
    pub fn new(account: Id) -> Self {
        Self {
            account,
            log: None,
            backup_sequence: None,
        }
    }

    /// The verified account log, once it has a record.
    pub fn log(&self) -> Option<&AccountLog> {
        self.log.as_ref()
    }

    /// Evaluates a submission and, if every object is admitted, applies it.
    pub fn apply(&mut self, submission: &Submission) -> Result<Vec<Admitted>, (usize, Rejection)> {
        let saved = self.clone();
        let result: Result<Vec<Admitted>, (usize, Rejection)> = submission
            .objects
            .iter()
            .enumerate()
            .map(|(index, object)| self.admit(object).map_err(|rejection| (index, rejection)))
            .collect();
        if result.is_err() {
            *self = saved;
        }
        result
    }

    fn admit(&mut self, object: &Object) -> Result<Admitted, Rejection> {
        let parsed = object.parse().map_err(|_| Rejection::Invalid)?;
        let mut summary = Summary {
            recipient_account: Some(self.account),
            ..Summary::default()
        };
        match &parsed {
            AnyObject::AccountRecord(record) => self.admit_record(record)?,
            AnyObject::RecoveryBackup(backup) => {
                let log = self.log.as_ref().ok_or(Rejection::Pending)?;
                let recovery = log.recovery_key().ok_or(Rejection::Pending)?;
                let context = &backup.context;
                if context.account != self.account
                    || context.recovery_generation != recovery.generation
                {
                    return Err(Rejection::Invalid);
                }
                if self
                    .backup_sequence
                    .is_some_and(|previous| context.backup_sequence <= previous)
                {
                    return Err(Rejection::Conflict {
                        sequence: self.backup_sequence.unwrap_or(0),
                    });
                }
                self.backup_sequence = Some(context.backup_sequence);
            }
            AnyObject::EnrollmentRequest(request) => {
                let log = self.log.as_ref().ok_or(Rejection::Pending)?;
                if request.account != self.account || log.device(&request.device).is_some() {
                    return Err(Rejection::Invalid);
                }
            }
            AnyObject::EnrollmentResponse(response) => {
                self.check_account(response.tbs.account)?;
                let log = self.log.as_ref().ok_or(Rejection::Pending)?;
                crate::account::verify_existing_device(
                    log,
                    &response.tbs.existing_certificate,
                    crate::wire::label::signature::ENROLLMENT_RESPONSE,
                    response,
                )
                .map_err(|_| Rejection::Invalid)?;
                summary.signer_certificate = Some(response.tbs.existing_certificate);
            }
            AnyObject::EnrollmentReveal(reveal) => self.check_account(reveal.tbs.account)?,
            AnyObject::EnrollmentDecline(decline) => {
                self.check_account(decline.tbs.account)?;
                let log = self.log.as_ref().ok_or(Rejection::Pending)?;
                crate::account::verify_enrollment_decline(log, decline)
                    .map_err(|_| Rejection::Invalid)?;
                summary.signer_certificate = Some(decline.tbs.existing_certificate);
            }
            AnyObject::AccountPreferences(prefs) => {
                self.check_account(prefs.tbs.account)?;
                let log = self.log.as_ref().ok_or(Rejection::Pending)?;
                crate::account::verify_account_preferences(log, prefs)
                    .map_err(|_| Rejection::Invalid)?;
                summary.signer_certificate = Some(prefs.tbs.signer_certificate);
            }
            AnyObject::AccountSecrets(transfer) => {
                let log = self.log.as_ref().ok_or(Rejection::Pending)?;
                let context = &transfer.context;
                let encryption = log.encryption_key().ok_or(Rejection::Pending)?;
                let certified = log
                    .device(&context.device)
                    .is_some_and(|device| !device.revoked());
                if context.account != self.account
                    || !certified
                    || context.authority_generation != log.authority_generation()
                    || context.encryption_generation != encryption.generation
                {
                    return Err(Rejection::Invalid);
                }
            }
            AnyObject::ScopedKeysDelivery(delivery) => {
                let log = self.log.as_ref().ok_or(Rejection::Pending)?;
                if delivery.tbs.context.account != self.account {
                    return Err(Rejection::Invalid);
                }
                let accounts = BTreeMap::from([(self.account, log.clone())]);
                accept_scoped_keys_delivery(&accounts, delivery)?;
                summary.signer_certificate = Some(delivery.tbs.sender_certificate);
            }
            AnyObject::ScopedKeysDeliveryV2(delivery) => {
                let log = self.log.as_ref().ok_or(Rejection::Pending)?;
                let content = &delivery.tbs;
                if content.context.account != self.account {
                    return Err(Rejection::Invalid);
                }
                if content.account_sequence > log.sequence() {
                    return Err(Rejection::Pending);
                }
                let sender = log
                    .valid_certificate(&content.sender_certificate)
                    .ok_or(Rejection::Forbidden)?;
                if log
                    .certificate_at(&content.sender_certificate, content.account_sequence)
                    .is_none()
                {
                    return Err(Rejection::Forbidden);
                }
                if !matches!(sender.kind, crate::account::DeviceKind::Full) {
                    return Err(Rejection::Forbidden);
                }
                let recipient = log
                    .valid_certificate(&content.context.device_certificate)
                    .ok_or(Rejection::Forbidden)?;
                if recipient.device != content.context.device {
                    return Err(Rejection::Invalid);
                }
                crate::wire::ops::verify_signed(
                    &sender.signing_key,
                    crate::wire::label::signature::SCOPED_KEYS_V2,
                    delivery,
                )
                .map_err(|_| Rejection::Invalid)?;
                summary.signer_certificate = Some(content.sender_certificate);
            }
            _ => return Err(Rejection::Invalid),
        }
        Ok(Admitted {
            object_type: object.object_type,
            summary,
            existing: false,
        })
    }

    fn admit_record(&mut self, record: &AccountRecord) -> Result<(), Rejection> {
        if record.tbs.account != self.account {
            return Err(Rejection::Invalid);
        }
        match &mut self.log {
            None => {
                self.log = Some(AccountLog::first(record).map_err(log_rejection)?);
            }
            Some(log) => {
                let sequence = log.sequence();
                log.apply(record).map_err(|error| match error {
                    LogError::WrongSequence { .. } | LogError::BrokenChain => {
                        Rejection::Conflict { sequence }
                    }
                    other => log_rejection(other),
                })?;
            }
        }
        Ok(())
    }

    fn check_account(&self, account: Id) -> Result<(), Rejection> {
        if account != self.account {
            return Err(Rejection::Invalid);
        }
        self.log.as_ref().map(|_| ()).ok_or(Rejection::Pending)
    }
}

fn log_rejection(error: LogError) -> Rejection {
    match error {
        LogError::InvalidSignature => Rejection::Forbidden,
        _ => Rejection::Invalid,
    }
}
