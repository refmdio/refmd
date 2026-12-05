//! Fixtures shared by the tests of the crate: accounts with verified logs,
//! devices, and workspaces built entry by entry.

use std::collections::BTreeMap;

use crate::account::*;
use crate::authorization::*;
use crate::suite::{ContentSuite, KemSuite, SignatureSuite, kem, signature};
use crate::wire::label::{SignatureLabel, signature as label};
use crate::wire::ops::signed;
use crate::wire::{AeadCiphertext, Hash, Id, KemPublicKey, SignaturePublicKey};

pub(crate) fn signing_key() -> signature::SigningKey {
    signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap()
}

pub(crate) fn public(key: &signature::SigningKey) -> SignaturePublicKey {
    SignaturePublicKey(key.verifying_key())
}

pub(crate) fn kem_public() -> KemPublicKey {
    KemPublicKey(
        kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm)
            .unwrap()
            .encapsulation_key(),
    )
}

/// An account with a verified log and the keys of its devices.
pub(crate) struct TestAccount {
    pub(crate) account: Id,
    pub(crate) identity: signature::SigningKey,
    pub(crate) certification: signature::SigningKey,
    pub(crate) records: Vec<AccountRecord>,
}

/// A device of a test account.
pub(crate) struct TestDevice {
    pub(crate) key: signature::SigningKey,
    pub(crate) certificate: Hash,
    pub(crate) device: Id,
}

impl TestAccount {
    pub(crate) fn new() -> Self {
        let mut account = Self {
            account: Id::random().unwrap(),
            identity: signing_key(),
            certification: signing_key(),
            records: Vec::new(),
        };
        let body = AccountRecordBody::Authority(AuthorityRecord {
            generation: 0,
            identity_key: public(&account.identity),
            certification_key: public(&account.certification),
        });
        account.push(&account.identity.clone_key(), label::AUTHORITY_RECORD, body);
        account
    }

    pub(crate) fn push(
        &mut self,
        key: &signature::SigningKey,
        label: SignatureLabel,
        body: AccountRecordBody,
    ) -> Hash {
        let (sequence, previous) = match self.records.last() {
            None => (0, Hash::ZERO),
            Some(last) => (last.tbs.sequence + 1, account_record_hash(last)),
        };
        let content = AccountRecordContent {
            account: self.account,
            sequence,
            previous,
            created: 0,
            body,
        };
        let record = signed(key, label, content).unwrap();
        let hash = account_record_hash(&record);
        self.records.push(record);
        hash
    }

    pub(crate) fn device(&mut self, kind: DeviceKind) -> TestDevice {
        let key = signing_key();
        let device = Id::random().unwrap();
        let certificate = DeviceCertificate {
            device,
            signing_key: public(&key),
            encryption_key: kem_public(),
            kind,
            name: Vec::new(),
        };
        let certification = self.certification.clone_key();
        let certificate = self.push(
            &certification,
            label::DEVICE_CERTIFICATE,
            AccountRecordBody::DeviceCertificate(certificate),
        );
        TestDevice {
            key,
            certificate,
            device,
        }
    }

    pub(crate) fn revoke(&mut self, device: &TestDevice) {
        // A full device is revoked after a new authority record.
        self.certification = signing_key();
        let generation = self
            .records
            .iter()
            .filter_map(|record| match &record.tbs.body {
                AccountRecordBody::Authority(authority) => Some(authority.generation),
                _ => None,
            })
            .max()
            .unwrap()
            + 1;
        let body = AccountRecordBody::Authority(AuthorityRecord {
            generation,
            identity_key: public(&self.identity),
            certification_key: public(&self.certification),
        });
        let identity = self.identity.clone_key();
        self.push(&identity, label::AUTHORITY_RECORD, body);
        let certification = self.certification.clone_key();
        self.push(
            &certification,
            label::DEVICE_REVOCATION,
            AccountRecordBody::DeviceRevocation(DeviceRevocation {
                device: device.device,
                certificate: device.certificate,
            }),
        );
    }

    pub(crate) fn log(&self) -> AccountLog {
        AccountLog::verify(&self.records).unwrap()
    }

    pub(crate) fn fingerprint(&self) -> Hash {
        account_fingerprint(&public(&self.identity))
    }

    pub(crate) fn sequence(&self) -> u64 {
        self.records.len() as u64 - 1
    }
}

pub(crate) trait CloneKey {
    fn clone_key(&self) -> signature::SigningKey;
}

impl CloneKey for signature::SigningKey {
    fn clone_key(&self) -> signature::SigningKey {
        signature::SigningKey::from_seed(self.suite(), self.seed().as_slice()).unwrap()
    }
}

pub(crate) fn metadata() -> EncryptedMetadata {
    EncryptedMetadata {
        epoch: 0,
        ciphertext: AeadCiphertext {
            suite: ContentSuite::Aes256Gcm,
            sender_certificate: Hash::ZERO,
            generation: 0,
            nonce: vec![0; 12],
            ciphertext: vec![0; 16],
        },
    }
}

pub(crate) fn role(permissions: Permissions) -> RoleDefinition {
    RoleDefinition {
        role: Id::random().unwrap(),
        permissions,
        name: metadata(),
    }
}

/// A workspace under test: its entries, the accounts involved, and the roles
/// of its creation entry.
pub(crate) struct Workspace {
    pub(crate) workspace: Id,
    pub(crate) entries: Vec<AuthorizationEntry>,
    pub(crate) accounts: BTreeMap<Id, AccountLog>,
    pub(crate) admin: Id,
    pub(crate) editor: Id,
    pub(crate) viewer: Id,
}

impl Workspace {
    pub(crate) fn create(owner: &TestAccount, device: &TestDevice) -> (Self, AuthorizationLog) {
        let (admin, editor, viewer) = (
            role(Permissions::ALL),
            role(Permissions::of(&[
                Permission::Edit,
                Permission::Delete,
                Permission::Comment,
                Permission::Share,
            ])),
            role(Permissions::NONE),
        );
        let mut workspace = Self {
            workspace: Id::random().unwrap(),
            entries: Vec::new(),
            accounts: BTreeMap::new(),
            admin: admin.role,
            editor: editor.role,
            viewer: viewer.role,
        };
        workspace.accounts.insert(owner.account, owner.log());
        let operation = Operation::CreateWorkspace(CreateWorkspace {
            owner_fingerprint: owner.fingerprint(),
            roles: vec![admin, editor, viewer],
            settings: WorkspaceSettings {
                trash_retention_days: 30,
                history_retention_days: 365,
                private_settings: metadata(),
            },
            key_check: Hash([0xee; 48]),
        });
        let entry = workspace.entry(owner, device, operation);
        let log = AuthorizationLog::create(&entry, &workspace.accounts).unwrap();
        workspace.entries.push(entry);
        (workspace, log)
    }

    pub(crate) fn entry(
        &self,
        author: &TestAccount,
        device: &TestDevice,
        operation: Operation,
    ) -> AuthorizationEntry {
        self.entry_at(author, device, author.sequence(), operation)
    }

    pub(crate) fn entry_at(
        &self,
        author: &TestAccount,
        device: &TestDevice,
        account_sequence: u64,
        operation: Operation,
    ) -> AuthorizationEntry {
        let (sequence, previous) = match self.entries.last() {
            None => (0, Hash::ZERO),
            Some(last) => (last.tbs.sequence + 1, authorization_entry_hash(last)),
        };
        let operation = with_sender(operation, device.certificate);
        let content = AuthorizationEntryContent {
            workspace: self.workspace,
            sequence,
            previous,
            created: 0,
            author_account: author.account,
            author_certificate: device.certificate,
            author_account_sequence: account_sequence,
            operation,
        };
        signed(&device.key, label::AUTHORIZATION_ENTRY, content).unwrap()
    }

    /// Applies an entry to `log` and records it if accepted.
    pub(crate) fn apply(
        &mut self,
        log: &mut AuthorizationLog,
        entry: AuthorizationEntry,
    ) -> Result<(), EntryError> {
        log.apply(&entry, &self.accounts)?;
        self.entries.push(entry);
        Ok(())
    }

    pub(crate) fn know(&mut self, account: &TestAccount) {
        self.accounts.insert(account.account, account.log());
    }

    pub(crate) fn add(
        &mut self,
        log: &mut AuthorizationLog,
        author: &TestAccount,
        device: &TestDevice,
        member: &TestAccount,
        role: Id,
    ) -> Result<(), EntryError> {
        self.know(member);
        let entry = self.entry(
            author,
            device,
            Operation::AddMember(AddMember {
                account: member.account,
                identity_fingerprint: member.fingerprint(),
                role,
                address: None,
            }),
        );
        self.apply(log, entry)
    }
}

/// An account with one full device.
pub(crate) fn person() -> (TestAccount, TestDevice) {
    let mut account = TestAccount::new();
    let device = account.device(DeviceKind::Full);
    (account, device)
}

pub(crate) fn link(level: ShareLevel) -> CreateShareLink {
    CreateShareLink {
        link: Id::random().unwrap(),
        resource: Id::random().unwrap(),
        level,
        expires: Some(1_000),
        guest_limit: None,
        grant_key: public(&signing_key()),
        access_token: Hash([5; 48]),
        invitee_name: None,
    }
}

pub(crate) fn replace(epoch: u64, reason: KeyReplacementReason) -> Operation {
    Operation::ReplaceWorkspaceKey(ReplaceWorkspaceKey {
        epoch,
        reason,
        key_check: Hash([epoch as u8; 48]),
        previous_key: metadata().ciphertext,
    })
}

/// Sets the sender of every ciphertext in an operation to the author's
/// certificate, as the author's client does when it encrypts them.
pub(crate) fn with_sender(mut operation: Operation, author: Hash) -> Operation {
    let set = |metadata: &mut EncryptedMetadata| metadata.ciphertext.sender_certificate = author;
    match &mut operation {
        Operation::CreateWorkspace(creation) => {
            creation
                .roles
                .iter_mut()
                .for_each(|role| set(&mut role.name));
            set(&mut creation.settings.private_settings);
        }
        Operation::DefineRole(role) | Operation::ChangeRole(role) => set(&mut role.name),
        Operation::CreateShareLink(link) => {
            if let Some(name) = link.invitee_name.as_mut() {
                set(name);
            }
        }
        Operation::ReplaceWorkspaceKey(replace) => replace.previous_key.sender_certificate = author,
        Operation::ChangeSettings(settings) => set(&mut settings.private_settings),
        _ => {}
    }
    operation
}
