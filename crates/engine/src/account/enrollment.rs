//! Adding a device to an account: the new device asks to be added and a
//! full device of the account approves it after the user compares seven
//! emoji (key hierarchy, section 2.5; sync, section 11.2), or the new device
//! uses the recovery key (key hierarchy, section 2.7).
//!
//! The new device sends a request that commits to its nonce. Every full
//! device derives the account's nonce for the request from the account
//! encryption seed, and answers with it. The new device reveals its nonce
//! for the first answer; then it and every full device show the same seven
//! emoji. The first full device whose user approves certifies the new device
//! and sends it the account secrets, or the keys of a limited scope; a full
//! device certifies a device only if the account log has no certificate for
//! it, so a request is certified once.

use refmd_protocol::account::{
    AccountLog, AccountRecordBody, AccountSecrets, AccountSecretsContext, DeviceCertificate,
    DeviceKind, ENROLLMENT_DESCRIPTION, ENROLLMENT_EMOJI_COUNT, ENROLLMENT_REQUEST_LIFETIME,
    EnrollmentDeclineContent, EnrollmentNonce, EnrollmentRequest, EnrollmentResponseContent,
    EnrollmentRevealContent, EnrollmentTranscript, RecoveryBackup, RecoveryKey, ScopeEntry,
    existing_enrollment_nonce, verify_enrollment_decline, verify_enrollment_response,
    verify_enrollment_reveal,
};
use refmd_protocol::suite::{KemSuite, SignatureSuite, kem, signature};
use refmd_protocol::sync::{AccountSecretsTransfer, AnyObject, Object, Submission};
use refmd_protocol::wire::label::signature as label;
use refmd_protocol::wire::ops::signed;
use refmd_protocol::wire::{Hash, Id, KemPublicKey, SignaturePublicKey, Timestamp, decode, encode};
use rusqlite::params;
use zeroize::Zeroizing;

use crate::secrets::{self, name};
use crate::{Engine, Error, Scope, outbox};

/// The names of enrollment secrets.
pub(crate) mod secret {
    /// On the new device: its nonce and its encoded request.
    pub const REQUEST: &str = "enrollment.request";
    /// On the new device: the account's nonce it revealed its own for.
    pub const REVEAL: &str = "enrollment.reveal";
}

const KEM: KemSuite = KemSuite::MlKem1024HkdfSha384Aes256Gcm;
const SIGNATURE: SignatureSuite = SignatureSuite::MlDsa87;

/// Seven indices into the emoji list, which the devices show to compare.
pub type EnrollmentEmoji = [u8; ENROLLMENT_EMOJI_COUNT];

/// The progress of this device's enrollment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Enrolling {
    /// This device has not asked to be added.
    NotRequested,
    /// The request is sent; no full device of the account has answered.
    Waiting,
    /// This device and the full devices show these emoji; waiting for the
    /// user to approve on one of them.
    Compare { emoji: EnrollmentEmoji },
    /// A full device of the account denied the request.
    Declined,
    /// The request was not approved within ten minutes.
    Expired,
    /// This device is a device of the account.
    Enrolled,
}

/// What a device being added may do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceAccess {
    /// A full device, which receives the account secrets.
    Full,
    /// A restricted device with this scope.
    Limited(Vec<ScopeEntry>),
}

/// A request to join the account, shown on a full device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrollmentPrompt {
    /// The hash of the request, by which it is approved or denied.
    pub request: Hash,
    pub device: Id,
    /// How the new device describes itself, which nothing verifies.
    pub description: String,
    /// When the server stored the request.
    pub stored: Timestamp,
    pub emoji: EnrollmentEmoji,
}

/// How a desktop or command-line device describes itself in its request:
/// `program` and the operating system.
pub fn native_description(program: &str) -> String {
    let system = match std::env::consts::OS {
        "linux" => "Linux",
        "macos" => "macOS",
        "windows" => "Windows",
        other => other,
    };
    format!("{program} on {system}")
}

/// How a browser describes itself in its request, from its user agent: the
/// browser and the operating system, such as "Firefox on Linux".
pub fn browser_description(user_agent: &str) -> String {
    let browser = [
        ("Firefox/", "Firefox"),
        ("Edg/", "Edge"),
        ("OPR/", "Opera"),
        ("Chrome/", "Chrome"),
        ("Safari/", "Safari"),
    ]
    .iter()
    .find(|(token, _)| user_agent.contains(token))
    .map_or("A browser", |(_, name)| name);
    let system = [
        ("Android", "Android"),
        ("iPhone", "iOS"),
        ("iPad", "iPadOS"),
        ("Windows", "Windows"),
        ("Mac OS X", "macOS"),
        ("CrOS", "ChromeOS"),
        ("Linux", "Linux"),
    ]
    .iter()
    .find(|(token, _)| user_agent.contains(token))
    .map(|(_, name)| *name);
    match system {
        Some(system) => format!("{browser} on {system}"),
        None => browser.to_owned(),
    }
}

/// A description cut to at most 255 bytes at a character boundary.
pub(crate) fn description_bytes(description: &str) -> Vec<u8> {
    let mut end = description.len().min(ENROLLMENT_DESCRIPTION);
    while !description.is_char_boundary(end) {
        end -= 1;
    }
    description.as_bytes()[..end].to_vec()
}

/// A device of the account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceSummary {
    pub device: Id,
    pub full: bool,
    pub revoked: bool,
    pub this_device: bool,
    /// For a restricted device, the workspaces of its scope, and whether it
    /// may edit in them.
    pub scope: Vec<Id>,
    pub edit: bool,
    /// How the device described itself when it asked to join, as its
    /// certificate records it; nothing verifies it.
    pub name: Option<String>,
}

/// An account-scope object stored on this device.
pub(crate) struct StoredAccountObject {
    pub(crate) stored: Timestamp,
    pub(crate) object: AnyObject,
}

impl Engine {
    /// Marks this device's account as replacing the user's previous one
    /// (sync, section 11.1; key hierarchy, section 2.7): until the server
    /// binds the user to it, the device joins its channel with
    /// `{"reset": true}`.
    pub(crate) fn set_account_reset(&self, reset: bool) -> Result<(), Error> {
        let connection = self.store().connection();
        if reset {
            connection.execute(
                "INSERT INTO settings (name, value) VALUES ('account.reset', x'01')
                 ON CONFLICT (name) DO UPDATE SET value = excluded.value",
                [],
            )?;
        } else {
            connection.execute("DELETE FROM settings WHERE name = 'account.reset'", [])?;
        }
        Ok(())
    }

    /// Whether this device's account replaces the user's previous one and is
    /// not bound to the user yet.
    pub fn account_reset(&self) -> bool {
        self.store()
            .connection()
            .query_row(
                "SELECT 1 FROM settings WHERE name = 'account.reset'",
                [],
                |_| Ok(()),
            )
            .is_ok()
    }

    /// Whether this device holds the account secrets of a full device.
    pub fn is_full_device(&self) -> Result<bool, Error> {
        let connection = self.store().connection();
        Ok(
            secrets::get(connection, name::CERTIFICATION_SEED)?.is_some()
                && secrets::get(connection, name::DEVICE_CERTIFICATE)?.is_some(),
        )
    }

    /// Whether this device has been revoked in the account log
    /// (docs/storage.md, section 7).
    pub(crate) fn is_this_device_revoked(&self) -> Result<bool, Error> {
        let Some(account) = self.account()? else {
            return Ok(false);
        };
        let Some(log) = self.account_log(&account) else {
            return Ok(false);
        };
        let Some(this) =
            secrets::get_fixed::<16>(self.store().connection(), name::DEVICE_ID)?.map(|id| Id(*id))
        else {
            return Ok(false);
        };
        Ok(log
            .devices()
            .any(|entry| entry.certificate.device == this && entry.revoked_at.is_some()))
    }

    /// Prepares this device to join `account`: creates its device keys,
    /// which another device certifies or the recovery key does.
    pub fn prepare_device(&mut self, account: Id) -> Result<(), Error> {
        if let Some(existing) = self.account()? {
            return if existing == account {
                Ok(())
            } else {
                Err(Error::AccountExists)
            };
        }
        let device = Id::random()?;
        let signing = signature::SigningKey::generate(SIGNATURE)?;
        let encryption = kem::DecapsulationKey::generate(KEM)?;
        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                secrets::put(transaction, name::DEVICE_ID, &device.0)?;
                secrets::put(
                    transaction,
                    name::DEVICE_SIGNING_SEED,
                    signing.seed().as_slice(),
                )?;
                secrets::put(transaction, name::DEVICE_ENCRYPTION_SEED, encryption.seed())?;
                secrets::put(transaction, name::ACCOUNT_ID, &account.0)?;
                Ok(())
            })
    }

    /// The devices of the account, as its log records them.
    pub fn devices(&self) -> Result<Vec<DeviceSummary>, Error> {
        let Some(account) = self.account()? else {
            return Ok(Vec::new());
        };
        let Some(log) = self.account_log(&account) else {
            return Ok(Vec::new());
        };
        let this =
            secrets::get_fixed::<16>(self.store().connection(), name::DEVICE_ID)?.map(|id| Id(*id));
        let name_of = |certificate: &DeviceCertificate| {
            Some(String::from_utf8_lossy(&certificate.name).into_owned())
                .filter(|name| !name.trim().is_empty())
        };
        let mut devices: Vec<DeviceSummary> = log
            .devices()
            .map(|device| {
                let (scope, edit) = match &device.certificate.kind {
                    DeviceKind::Full => (Vec::new(), false),
                    DeviceKind::Restricted(entries) => {
                        let mut workspaces: Vec<Id> =
                            entries.iter().map(|entry| entry.workspace).collect();
                        workspaces.sort();
                        workspaces.dedup();
                        let edit = entries.iter().any(|entry| {
                            entry
                                .permissions
                                .contains(refmd_protocol::authorization::Permission::Edit)
                        });
                        (workspaces, edit)
                    }
                };
                DeviceSummary {
                    device: device.certificate.device,
                    full: device.certificate.kind == DeviceKind::Full,
                    revoked: device.revoked_at.is_some(),
                    this_device: Some(device.certificate.device) == this,
                    scope,
                    edit,
                    name: name_of(&device.certificate),
                }
            })
            .collect();
        devices.sort_by(|a, b| {
            b.this_device
                .cmp(&a.this_device)
                .then(a.revoked.cmp(&b.revoked))
                .then(a.device.cmp(&b.device))
        });
        Ok(devices)
    }

    /// On a new device: asks to be added to the account, describing itself
    /// as `description`. A request sent before is replaced.
    pub fn request_enrollment(&mut self, description: &str, now: Timestamp) -> Result<(), Error> {
        if self.is_full_device()? {
            return Ok(());
        }
        let account = self.account()?.ok_or(Error::NoAccount)?;
        let keys = self.device_keys_only()?;
        let nonce = EnrollmentNonce::new(account, keys.device)?;
        let request = EnrollmentRequest {
            account,
            device: keys.device,
            signing_key: SignaturePublicKey(keys.signing.verifying_key()),
            encryption_key: KemPublicKey(keys.encryption.encapsulation_key()),
            nonce_commitment: nonce.commitment(),
            created: now,
            description: description_bytes(description),
        };
        let mut stored = Zeroizing::new(nonce.nonce.to_vec());
        stored.extend_from_slice(&encode(&request));
        let submission = Submission {
            objects: vec![AnyObject::EnrollmentRequest(request).to_object()],
        };
        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                secrets::put(transaction, secret::REQUEST, &stored)?;
                transaction.execute("DELETE FROM secrets WHERE name = ?1", [secret::REVEAL])?;
                outbox::queue(transaction, Scope::Account(account), &submission, now)?;
                Ok(())
            })
    }

    /// Advances this device's enrollment with what the account channel
    /// delivered: reveals its nonce for the first answer of a full device,
    /// shows the emoji, and becomes a device of the account once a full
    /// device certified it. `now` is the current time.
    pub fn enrollment_progress(&mut self, now: Timestamp) -> Result<Enrolling, Error> {
        if self.is_full_device()? || self.complete_restricted_enrollment()? {
            return Ok(Enrolling::Enrolled);
        }
        let account = self.account()?.ok_or(Error::NoAccount)?;
        let Some((nonce, request)) = self.sent_request()? else {
            return Ok(Enrolling::NotRequested);
        };
        let Some(log) = self.account_log(&account).cloned() else {
            return Ok(Enrolling::Waiting);
        };
        let keys = self.device_keys_only()?;
        let hash = request.hash();
        let objects = self.account_objects(account)?;
        let revealed = self.revealed_nonce()?;

        // The secrets, once a full device certified this device after the
        // reveal.
        if revealed.is_some() {
            for stored in &objects {
                if let AnyObject::AccountSecrets(transfer) = &stored.object
                    && transfer.context.device == keys.device
                    && let Ok(secrets) =
                        AccountSecrets::open(keys.device, &keys.encryption, &transfer.sealed, &log)
                {
                    self.complete_enrollment(&log, keys.device, &secrets)?;
                    return Ok(Enrolling::Enrolled);
                }
            }
        }
        if declined(&objects, &log, &hash) {
            return Ok(Enrolling::Declined);
        }
        let emoji = |existing: [u8; 32]| {
            EnrollmentTranscript {
                request: request.clone(),
                existing_nonce: existing,
                nonce,
            }
            .emoji()
        };
        let stored_at = objects.iter().find_map(|stored| match &stored.object {
            AnyObject::EnrollmentRequest(candidate) if *candidate == request => Some(stored.stored),
            _ => None,
        });
        if stored_at.unwrap_or(request.created) + ENROLLMENT_REQUEST_LIFETIME < now {
            return Ok(Enrolling::Expired);
        }
        if let Some(existing) = revealed {
            return Ok(Enrolling::Compare {
                emoji: emoji(existing),
            });
        }
        // Reveal this device's nonce for the first answer of a full device.
        let Some(existing) = objects.iter().find_map(|stored| match &stored.object {
            AnyObject::EnrollmentResponse(response)
                if verify_enrollment_response(&log, &request, response).is_ok() =>
            {
                Some(response.tbs.nonce)
            }
            _ => None,
        }) else {
            return Ok(Enrolling::Waiting);
        };
        let reveal = EnrollmentRevealContent {
            account,
            request: hash,
            existing_nonce: existing,
            nonce,
        }
        .sign(&keys.signing)?;
        let submission = Submission {
            objects: vec![AnyObject::EnrollmentReveal(reveal).to_object()],
        };
        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                secrets::put(transaction, secret::REVEAL, &existing)?;
                outbox::queue(transaction, Scope::Account(account), &submission, now)?;
                Ok(())
            })?;
        Ok(Enrolling::Compare {
            emoji: emoji(existing),
        })
    }

    /// On a full device: answers the requests to join the account that no
    /// full device has answered, with the account's nonce for each. Returns
    /// whether it answered any.
    pub fn answer_enrollment_requests(&mut self, now: Timestamp) -> Result<bool, Error> {
        let Some((account, log, secrets, certificate)) = self.answering_device()? else {
            return Ok(false);
        };
        let keys = self.device_keys_only()?;
        let objects = self.account_objects(account)?;
        let queued: Vec<AnyObject> =
            outbox::pending(self.store().connection(), Scope::Account(account))?
                .into_iter()
                .flat_map(|queued| queued.submission.objects)
                .filter_map(|object| object.parse().ok())
                .collect();
        let mut answers = Vec::new();
        for (request, _) in open_requests(&objects, &log, account, now) {
            let hash = request.hash();
            let answered = objects.iter().any(|stored| {
                matches!(&stored.object, AnyObject::EnrollmentResponse(response)
                    if verify_enrollment_response(&log, request, response).is_ok())
            }) || queued.iter().any(|object| {
                matches!(object, AnyObject::EnrollmentResponse(response)
                    if response.tbs.request == hash)
            });
            if answered {
                continue;
            }
            let response = EnrollmentResponseContent {
                account,
                request: hash,
                encryption_generation: secrets.encryption_generation,
                nonce: existing_enrollment_nonce(
                    secrets.encryption_seed.as_slice(),
                    account,
                    secrets.encryption_generation,
                    hash,
                )?,
                existing_certificate: certificate,
            }
            .sign(&keys.signing)?;
            answers.push(AnyObject::EnrollmentResponse(response).to_object());
        }
        if answers.is_empty() {
            return Ok(false);
        }
        outbox::queue(
            self.store().connection(),
            Scope::Account(account),
            &Submission { objects: answers },
            now,
        )?;
        Ok(true)
    }

    /// On a full device: the requests to join the account that the user may
    /// approve now, in the order they were stored: each is still open and
    /// its new device has revealed its nonce for the account's.
    pub fn enrollment_prompts(&self, now: Timestamp) -> Result<Vec<EnrollmentPrompt>, Error> {
        Ok(self
            .revealed_requests(now)?
            .into_iter()
            .map(|(request, stored, emoji)| EnrollmentPrompt {
                request: request.hash(),
                device: request.device,
                description: String::from_utf8_lossy(&request.description).into_owned(),
                stored,
                emoji,
            })
            .collect())
    }

    /// On a full device: approves the request with hash `request`, whose
    /// prompt showed `emoji`, after the user saw the same emoji on the new
    /// device. Certifies the new device with `access`, and sends it the
    /// account secrets or the keys of its scope.
    pub fn approve_enrollment(
        &mut self,
        request: Hash,
        emoji: &EnrollmentEmoji,
        access: DeviceAccess,
        now: Timestamp,
    ) -> Result<(), Error> {
        let Some((request, _, shown)) = self
            .revealed_requests(now)?
            .into_iter()
            .find(|(candidate, _, _)| candidate.hash() == request)
        else {
            return Err(Error::Refused("the request is no longer open"));
        };
        if shown != *emoji {
            return Err(Error::Refused("the emoji changed"));
        }
        let account = self.account()?.ok_or(Error::NoAccount)?;
        let mut log = self.account_log(&account).ok_or(Error::NoAccount)?.clone();
        // A request is certified once: by the first full device whose user
        // approves (key hierarchy, section 2.5).
        if log.device(&request.device).is_some() {
            return Err(Error::Refused("the device was already added"));
        }
        if let DeviceAccess::Limited(scope) = &access {
            if scope.is_empty() {
                return Err(Error::Refused("empty scope"));
            }
            for entry in scope {
                let allowed = self.permissions(entry.workspace).is_some_and(|perms| {
                    perms.contains(refmd_protocol::authorization::Permission::Automation)
                });
                if !allowed {
                    return Err(Error::Refused(
                        "automation is not permitted in this workspace",
                    ));
                }
            }
        }
        let secrets = self.account_secrets()?;
        let certification = secrets.certification_key()?;
        let kind = match &access {
            DeviceAccess::Full => DeviceKind::Full,
            DeviceAccess::Limited(scope) => DeviceKind::Restricted(scope.clone()),
        };
        let record = signed(
            &certification,
            label::DEVICE_CERTIFICATE,
            log.next_content(
                now,
                AccountRecordBody::DeviceCertificate(DeviceCertificate {
                    device: request.device,
                    signing_key: request.signing_key.clone(),
                    encryption_key: request.encryption_key.clone(),
                    kind,
                    // The name stays with the device after its request is
                    // deleted.
                    name: request.description.clone(),
                }),
            ),
        )?;
        log.apply(&record)
            .map_err(|_| Error::Internal("device certificate"))?;
        let mut objects = vec![AnyObject::AccountRecord(record.clone()).to_object()];
        if access == DeviceAccess::Full {
            let encryption = log.encryption_key().ok_or(Error::NoAccount)?;
            objects.push(
                AnyObject::AccountSecrets(AccountSecretsTransfer {
                    context: AccountSecretsContext {
                        account,
                        device: request.device,
                        authority_generation: log.authority_generation(),
                        encryption_generation: encryption.generation,
                    },
                    sealed: secrets.seal(account, request.device, &request.encryption_key.0)?,
                })
                .to_object(),
            );
        }
        self.add_account_record(account, &record)?;
        outbox::queue(
            self.store().connection(),
            Scope::Account(account),
            &Submission { objects },
            now,
        )?;
        if matches!(access, DeviceAccess::Limited(_)) {
            self.deliver_scoped_keys(now)?;
        }
        Ok(())
    }

    /// On a full device: denies the request with hash `request`, which
    /// closes its prompt on every device and tells the new device.
    pub fn deny_enrollment(&mut self, request: Hash, now: Timestamp) -> Result<(), Error> {
        let Some((account, _, _, certificate)) = self.answering_device()? else {
            return Err(Error::Refused("not a full device"));
        };
        let keys = self.device_keys_only()?;
        let decline = EnrollmentDeclineContent {
            account,
            request,
            existing_certificate: certificate,
        }
        .sign(&keys.signing)?;
        outbox::queue(
            self.store().connection(),
            Scope::Account(account),
            &Submission {
                objects: vec![AnyObject::EnrollmentDecline(decline).to_object()],
            },
            now,
        )?;
        Ok(())
    }

    /// The open requests whose new device revealed its nonce for the
    /// account's, with when each was stored and its emoji.
    fn revealed_requests(
        &self,
        now: Timestamp,
    ) -> Result<Vec<(EnrollmentRequest, Timestamp, EnrollmentEmoji)>, Error> {
        let Some((account, log, secrets, _)) = self.answering_device()? else {
            return Ok(Vec::new());
        };
        let objects = self.account_objects(account)?;
        let mut revealed = Vec::new();
        for (request, stored) in open_requests(&objects, &log, account, now) {
            let existing = existing_enrollment_nonce(
                secrets.encryption_seed.as_slice(),
                account,
                secrets.encryption_generation,
                request.hash(),
            )?;
            let reveal = objects
                .iter()
                .find_map(|candidate| match &candidate.object {
                    AnyObject::EnrollmentReveal(reveal)
                        if verify_enrollment_reveal(request, &existing, reveal).is_ok() =>
                    {
                        Some(reveal.tbs.nonce)
                    }
                    _ => None,
                });
            if let Some(nonce) = reveal {
                let emoji = EnrollmentTranscript {
                    request: request.clone(),
                    existing_nonce: existing,
                    nonce,
                }
                .emoji();
                revealed.push((request.clone(), stored, emoji));
            }
        }
        Ok(revealed)
    }

    /// This device, if it is a full device holding the current account
    /// secrets: the account, its log, the secrets, and its certificate.
    fn answering_device(&self) -> Result<Option<(Id, AccountLog, AccountSecrets, Hash)>, Error> {
        if !self.is_full_device()? {
            return Ok(None);
        }
        let Some(account) = self.account()? else {
            return Ok(None);
        };
        let Some(log) = self.account_log(&account).cloned() else {
            return Ok(None);
        };
        let secrets = self.account_secrets()?;
        if log.encryption_key().map(|key| key.generation) != Some(secrets.encryption_generation) {
            return Ok(None);
        }
        let Some(certificate) =
            secrets::get_fixed::<48>(self.store().connection(), name::DEVICE_CERTIFICATE)?
        else {
            return Ok(None);
        };
        Ok(Some((account, log, secrets, Hash(*certificate))))
    }

    /// Makes this device a full device with the recovery key: opens the
    /// latest recovery backup, checks it against the account log, and
    /// certifies this device with the device certification key. The account
    /// identity key is erased afterwards.
    pub fn restore_with_recovery_key(
        &mut self,
        recovery_key: &str,
        created: Timestamp,
    ) -> Result<(), Error> {
        self.restore_with_recovery_key_named(recovery_key, "", created)
    }

    /// Restores like [`Engine::restore_with_recovery_key`], naming this
    /// device `description` in its certificate.
    pub fn restore_with_recovery_key_named(
        &mut self,
        recovery_key: &str,
        description: &str,
        created: Timestamp,
    ) -> Result<(), Error> {
        if self.is_full_device()? {
            return Ok(());
        }
        let account = self.account()?.ok_or(Error::NoAccount)?;
        let mut log = self.account_log(&account).ok_or(Error::NoAccount)?.clone();
        let backup = self
            .account_objects(account)?
            .into_iter()
            .filter_map(|stored| match stored.object {
                AnyObject::RecoveryBackup(backup) => Some(backup),
                _ => None,
            })
            .max_by_key(|backup: &RecoveryBackup| backup.context.backup_sequence)
            .ok_or(Error::Refused("no recovery backup"))?;
        let key =
            RecoveryKey::from_text(recovery_key).map_err(|_| Error::Refused("recovery key"))?;
        let pair = key.key_pair(account)?;
        let content = backup
            .open(&pair, &log)
            .map_err(|_| Error::Refused("recovery key"))?;
        drop(content.identity_key());
        let keys = self.device_keys_only()?;
        let certification = content.secrets.certification_key()?;
        let record = signed(
            &certification,
            label::DEVICE_CERTIFICATE,
            log.next_content(
                created,
                AccountRecordBody::DeviceCertificate(DeviceCertificate {
                    device: keys.device,
                    signing_key: SignaturePublicKey(keys.signing.verifying_key()),
                    encryption_key: KemPublicKey(keys.encryption.encapsulation_key()),
                    kind: DeviceKind::Full,
                    name: description_bytes(description),
                }),
            ),
        )?;
        log.apply(&record)
            .map_err(|_| Error::Internal("device certificate"))?;
        let submission = Submission {
            objects: vec![AnyObject::AccountRecord(record.clone()).to_object()],
        };
        self.add_account_record(account, &record)?;
        outbox::queue(
            self.store().connection(),
            Scope::Account(account),
            &submission,
            created,
        )?;
        self.complete_enrollment(&log, keys.device, &content.secrets)
    }

    fn complete_enrollment(
        &mut self,
        log: &AccountLog,
        device: Id,
        secrets: &AccountSecrets,
    ) -> Result<(), Error> {
        let entry = log
            .device(&device)
            .filter(|entry| entry.revoked_at.is_none())
            .ok_or(Error::Internal("device not certified"))?;
        self.check_own_certificate(&entry.certificate, DeviceKind::Full)?;
        let certificate = entry.certificate_hash;
        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                secrets::put(transaction, name::DEVICE_CERTIFICATE, &certificate.0)?;
                secrets::put(
                    transaction,
                    name::AUTHORITY_GENERATION,
                    &secrets.authority_generation.to_be_bytes(),
                )?;
                secrets::put(
                    transaction,
                    name::CERTIFICATION_SEED,
                    secrets.certification_seed.as_slice(),
                )?;
                secrets::put(
                    transaction,
                    name::ENCRYPTION_GENERATION,
                    &secrets.encryption_generation.to_be_bytes(),
                )?;
                secrets::put(
                    transaction,
                    name::ENCRYPTION_SEED,
                    secrets.encryption_seed.as_slice(),
                )?;
                transaction.execute(
                    "DELETE FROM secrets WHERE name IN (?1, ?2)",
                    [secret::REQUEST, secret::REVEAL],
                )?;
                Ok(())
            })?;
        // Keys delivered to the account before this device could open them.
        let mut changes = crate::Changes::default();
        for workspace in self.workspace_ids() {
            self.reread_deliveries(workspace, &mut changes)?;
        }
        self.replay_stored_preferences()?;
        Ok(())
    }

    /// The account secrets of this full device.
    pub(crate) fn account_secrets(&self) -> Result<AccountSecrets, Error> {
        let connection = self.store().connection();
        let (Some(authority), Some(certification), Some(generation), Some(encryption)) = (
            secrets::get_u32(connection, name::AUTHORITY_GENERATION)?,
            secrets::get_fixed::<32>(connection, name::CERTIFICATION_SEED)?,
            secrets::get_u32(connection, name::ENCRYPTION_GENERATION)?,
            secrets::get_fixed::<64>(connection, name::ENCRYPTION_SEED)?,
        ) else {
            return Err(Error::Refused("not a full device"));
        };
        Ok(AccountSecrets {
            authority_generation: authority,
            certification_seed: Zeroizing::new(*certification),
            encryption_generation: generation,
            encryption_seed: Zeroizing::new(*encryption),
        })
    }

    /// The keys of this device, whether or not it is certified yet.
    pub(crate) fn device_keys_only(&self) -> Result<crate::account::DeviceKeys, Error> {
        crate::account::device_keys(self.store())?.ok_or(Error::NoAccount)
    }

    /// Refuses a certificate for this device's identifier that does not
    /// carry this device's own keys, or is not of the kind expected.
    pub(crate) fn check_own_certificate(
        &self,
        certificate: &DeviceCertificate,
        kind: DeviceKind,
    ) -> Result<(), Error> {
        let keys = self.device_keys_only()?;
        let own = certificate.device == keys.device
            && certificate.signing_key.0 == keys.signing.verifying_key()
            && certificate.encryption_key.0 == keys.encryption.encapsulation_key()
            && std::mem::discriminant(&certificate.kind) == std::mem::discriminant(&kind);
        if own {
            Ok(())
        } else {
            Err(Error::Refused("certificate of other keys"))
        }
    }

    /// On a new device: its nonce and the request it sent.
    fn sent_request(&self) -> Result<Option<([u8; 32], EnrollmentRequest)>, Error> {
        let Some(sent) = secrets::get(self.store().connection(), secret::REQUEST)? else {
            return Ok(None);
        };
        let nonce: [u8; 32] = sent
            .get(..32)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or(Error::Internal("request"))?;
        Ok(Some((nonce, decode(&sent[32..])?)))
    }

    /// On a new device: the account's nonce it revealed its own for. A
    /// device accepts a certificate, or the account secrets, only after it
    /// revealed its nonce for the answer of a full device of the account.
    pub(crate) fn revealed_nonce(&self) -> Result<Option<[u8; 32]>, Error> {
        Ok(
            secrets::get_fixed::<32>(self.store().connection(), secret::REVEAL)?
                .map(|nonce| *nonce),
        )
    }

    /// The account-scope objects stored on this device, in order.
    pub(crate) fn account_objects(&self, account: Id) -> Result<Vec<StoredAccountObject>, Error> {
        let mut statement = self.store().connection().prepare_cached(
            "SELECT position, stored_at, object FROM objects
             WHERE scope_kind = 0 AND scope_id = ?1
               AND object_type IN (2, 3, 4, 5, 6, 7, 8, ?2)",
        )?;
        let rows = statement.query_map(
            params![
                account.0.as_slice(),
                refmd_protocol::sync::ObjectType::ScopedKeysDeliveryV2.value() as i64,
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            },
        )?;
        let mut keyed = Vec::new();
        for row in rows {
            let (position, stored, bytes) = row?;
            if let Ok(object) = decode::<Object>(&bytes).and_then(|object| object.parse()) {
                keyed.push((
                    position,
                    StoredAccountObject {
                        stored: stored as u64,
                        object,
                    },
                ));
            }
        }
        keyed.sort_by_key(|(pos, _)| *pos);
        Ok(keyed.into_iter().map(|(_, item)| item).collect())
    }
}

/// Whether a full device of the account declined the request with `hash`.
fn declined(objects: &[StoredAccountObject], log: &AccountLog, hash: &Hash) -> bool {
    objects.iter().any(|stored| {
        matches!(&stored.object, AnyObject::EnrollmentDecline(decline)
            if decline.tbs.request == *hash && verify_enrollment_decline(log, decline).is_ok())
    })
}

/// The requests to join `account` that are open at `now`, with when each was
/// stored: the latest request of each device and keys, stored within the last ten
/// minutes, for a device the log has no certificate for, and not declined.
fn open_requests<'a>(
    objects: &'a [StoredAccountObject],
    log: &AccountLog,
    account: Id,
    now: Timestamp,
) -> Vec<(&'a EnrollmentRequest, Timestamp)> {
    let mut latest: Vec<(&'a EnrollmentRequest, Timestamp)> = Vec::new();
    for stored in objects {
        if let AnyObject::EnrollmentRequest(request) = &stored.object
            && request.account == account
        {
            latest.retain(|(earlier, _)| {
                earlier.device != request.device || earlier.signing_key != request.signing_key
            });
            latest.push((request, stored.stored));
        }
    }
    latest.retain(|(request, stored)| {
        stored + ENROLLMENT_REQUEST_LIFETIME >= now
            && log.device(&request.device).is_none()
            && !declined(objects, log, &request.hash())
    });
    latest
}

#[cfg(test)]
#[path = "tests/enrollment.rs"]
mod tests;
