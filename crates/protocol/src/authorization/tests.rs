//! Tests of authorization log evaluation.

use std::collections::BTreeMap;

use super::*;
use crate::account::*;
use crate::suite::{ContentSuite, KemSuite, SignatureSuite, kem, signature};
use crate::wire::label::{SignatureLabel, signature as label};
use crate::wire::ops::signed;
use crate::wire::{
    AeadCiphertext, AuthorizationRef, Hash, Id, KemPublicKey, SignaturePublicKey, decode, encode,
};

fn signing_key() -> signature::SigningKey {
    signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap()
}

fn public(key: &signature::SigningKey) -> SignaturePublicKey {
    SignaturePublicKey(key.verifying_key())
}

fn kem_public() -> KemPublicKey {
    KemPublicKey(
        kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm)
            .unwrap()
            .encapsulation_key(),
    )
}

/// An account with a verified log and the keys of its devices.
struct TestAccount {
    account: Id,
    identity: signature::SigningKey,
    certification: signature::SigningKey,
    records: Vec<AccountRecord>,
}

/// A device of a test account.
struct TestDevice {
    key: signature::SigningKey,
    certificate: Hash,
    device: Id,
}

impl TestAccount {
    fn new() -> Self {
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

    fn push(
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

    fn device(&mut self, kind: DeviceKind) -> TestDevice {
        let key = signing_key();
        let device = Id::random().unwrap();
        let certificate = DeviceCertificate {
            device,
            signing_key: public(&key),
            encryption_key: kem_public(),
            kind,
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

    fn revoke(&mut self, device: &TestDevice) {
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

    fn log(&self) -> AccountLog {
        AccountLog::verify(&self.records).unwrap()
    }

    fn fingerprint(&self) -> Hash {
        account_fingerprint(&public(&self.identity))
    }

    fn sequence(&self) -> u64 {
        self.records.len() as u64 - 1
    }
}

trait CloneKey {
    fn clone_key(&self) -> signature::SigningKey;
}

impl CloneKey for signature::SigningKey {
    fn clone_key(&self) -> signature::SigningKey {
        signature::SigningKey::from_seed(self.suite(), self.seed().as_slice()).unwrap()
    }
}

fn metadata() -> EncryptedMetadata {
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

fn role(permissions: Permissions) -> RoleDefinition {
    RoleDefinition {
        role: Id::random().unwrap(),
        permissions,
        name: metadata(),
    }
}

/// A workspace under test: its entries, the accounts involved, and the roles
/// of its creation entry.
struct Workspace {
    workspace: Id,
    entries: Vec<AuthorizationEntry>,
    accounts: BTreeMap<Id, AccountLog>,
    admin: Id,
    editor: Id,
    viewer: Id,
}

impl Workspace {
    fn create(owner: &TestAccount, device: &TestDevice) -> (Self, AuthorizationLog) {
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

    fn entry(
        &self,
        author: &TestAccount,
        device: &TestDevice,
        operation: Operation,
    ) -> AuthorizationEntry {
        self.entry_at(author, device, author.sequence(), operation)
    }

    fn entry_at(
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
    fn apply(
        &mut self,
        log: &mut AuthorizationLog,
        entry: AuthorizationEntry,
    ) -> Result<(), EntryError> {
        log.apply(&entry, &self.accounts)?;
        self.entries.push(entry);
        Ok(())
    }

    fn know(&mut self, account: &TestAccount) {
        self.accounts.insert(account.account, account.log());
    }

    fn add(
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
            }),
        );
        self.apply(log, entry)
    }
}

/// An account with one full device.
fn person() -> (TestAccount, TestDevice) {
    let mut account = TestAccount::new();
    let device = account.device(DeviceKind::Full);
    (account, device)
}

#[test]
fn the_creator_is_the_owner_and_entries_round_trip() {
    let (owner, device) = person();
    let (workspace, log) = Workspace::create(&owner, &device);
    let state = log.current();
    assert_eq!(
        state.member_permissions(&owner.account),
        Some(Permissions::ALL)
    );
    assert_eq!(state.roles().len(), 3);
    assert_eq!(state.epoch(), 0);
    let entry = &workspace.entries[0];
    assert_eq!(
        &decode::<AuthorizationEntry>(&encode(entry)).unwrap(),
        entry
    );
}

#[test]
fn members_grant_only_permissions_they_hold() {
    let (owner, owner_device) = person();
    let (mut workspace, mut log) = Workspace::create(&owner, &owner_device);
    let (admin, admin_device) = person();
    let (editor, editor_device) = person();
    let (other, _) = person();
    workspace
        .add(&mut log, &owner, &owner_device, &admin, workspace.admin)
        .unwrap();
    workspace
        .add(&mut log, &owner, &owner_device, &editor, workspace.editor)
        .unwrap();

    // An editor lacks manage_members.
    let viewer = workspace.viewer;
    assert_eq!(
        workspace.add(&mut log, &editor, &editor_device, &other, viewer),
        Err(EntryError::Forbidden)
    );
    // An admin holds every permission but cannot assign the owner role.
    assert_eq!(
        workspace.add(&mut log, &admin, &admin_device, &other, Id::OWNER_ROLE),
        Err(EntryError::Forbidden)
    );
    workspace
        .add(&mut log, &admin, &admin_device, &other, viewer)
        .unwrap();
    assert_eq!(
        workspace.add(&mut log, &admin, &admin_device, &other, viewer),
        Err(EntryError::InvalidTarget)
    );

    // Only owners act on owners.
    let entry = workspace.entry(
        &admin,
        &admin_device,
        Operation::RemoveMember(RemoveMember {
            account: owner.account,
        }),
    );
    assert_eq!(workspace.apply(&mut log, entry), Err(EntryError::Forbidden));
    let entry = workspace.entry(
        &admin,
        &admin_device,
        Operation::ChangeMemberRole(ChangeMemberRole {
            account: owner.account,
            role: viewer,
        }),
    );
    assert_eq!(workspace.apply(&mut log, entry), Err(EntryError::Forbidden));
}

#[test]
fn members_cannot_act_against_more_privileged_members() {
    let (owner, owner_device) = person();
    let (mut workspace, mut log) = Workspace::create(&owner, &owner_device);
    let limited = role(Permissions::of(&[Permission::ManageMembers]));
    let limited_id = limited.role;
    let entry = workspace.entry(&owner, &owner_device, Operation::DefineRole(limited));
    workspace.apply(&mut log, entry).unwrap();
    let (manager, manager_device) = person();
    let (editor, _) = person();
    workspace
        .add(&mut log, &owner, &owner_device, &manager, limited_id)
        .unwrap();
    workspace
        .add(&mut log, &owner, &owner_device, &editor, workspace.editor)
        .unwrap();

    let entry = workspace.entry(
        &manager,
        &manager_device,
        Operation::RemoveMember(RemoveMember {
            account: editor.account,
        }),
    );
    assert_eq!(workspace.apply(&mut log, entry), Err(EntryError::Forbidden));
    let viewer = workspace.viewer;
    let entry = workspace.entry(
        &manager,
        &manager_device,
        Operation::ChangeMemberRole(ChangeMemberRole {
            account: editor.account,
            role: viewer,
        }),
    );
    assert_eq!(workspace.apply(&mut log, entry), Err(EntryError::Forbidden));
}

#[test]
fn members_may_leave_but_the_last_owner_may_not() {
    let (owner, owner_device) = person();
    let (mut workspace, mut log) = Workspace::create(&owner, &owner_device);
    let (viewer, viewer_device) = person();
    workspace
        .add(&mut log, &owner, &owner_device, &viewer, workspace.viewer)
        .unwrap();

    let entry = workspace.entry(
        &viewer,
        &viewer_device,
        Operation::RemoveMember(RemoveMember {
            account: viewer.account,
        }),
    );
    workspace.apply(&mut log, entry).unwrap();
    assert!(log.current().needs_key_replacement());

    let entry = workspace.entry(
        &owner,
        &owner_device,
        Operation::RemoveMember(RemoveMember {
            account: owner.account,
        }),
    );
    assert_eq!(workspace.apply(&mut log, entry), Err(EntryError::NoOwner));
}

#[test]
fn roles_change_within_the_authors_permissions_and_are_deleted_only_when_unused() {
    let (owner, owner_device) = person();
    let (mut workspace, mut log) = Workspace::create(&owner, &owner_device);
    let curator = role(Permissions::of(&[
        Permission::ManageRoles,
        Permission::Edit,
    ]));
    let curator_id = curator.role;
    let entry = workspace.entry(&owner, &owner_device, Operation::DefineRole(curator));
    workspace.apply(&mut log, entry).unwrap();
    let (member, member_device) = person();
    workspace
        .add(&mut log, &owner, &owner_device, &member, curator_id)
        .unwrap();

    let entry = workspace.entry(
        &member,
        &member_device,
        Operation::DefineRole(role(Permissions::of(&[Permission::Publish]))),
    );
    assert_eq!(workspace.apply(&mut log, entry), Err(EntryError::Forbidden));
    let mut editor = role(Permissions::of(&[Permission::Edit]));
    editor.role = workspace.editor;
    let entry = workspace.entry(
        &member,
        &member_device,
        Operation::ChangeRole(editor.clone()),
    );
    assert_eq!(
        workspace.apply(&mut log, entry),
        Err(EntryError::Forbidden),
        "the old permissions exceed the author's"
    );

    let own = role(Permissions::of(&[Permission::Edit]));
    let own_id = own.role;
    let entry = workspace.entry(&member, &member_device, Operation::DefineRole(own));
    workspace.apply(&mut log, entry).unwrap();
    let entry = workspace.entry(
        &member,
        &member_device,
        Operation::DeleteRole(DeleteRole { role: curator_id }),
    );
    assert_eq!(
        workspace.apply(&mut log, entry),
        Err(EntryError::InvalidTarget),
        "a held role cannot be deleted"
    );
    let entry = workspace.entry(
        &member,
        &member_device,
        Operation::DeleteRole(DeleteRole { role: own_id }),
    );
    workspace.apply(&mut log, entry).unwrap();
}

fn link(level: ShareLevel) -> CreateShareLink {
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

#[test]
fn share_links_require_the_level_and_are_managed_by_creators_or_managers() {
    let (owner, owner_device) = person();
    let (mut workspace, mut log) = Workspace::create(&owner, &owner_device);
    let sharer = role(Permissions::of(&[Permission::Share]));
    let sharer_id = sharer.role;
    let entry = workspace.entry(&owner, &owner_device, Operation::DefineRole(sharer));
    workspace.apply(&mut log, entry).unwrap();
    let (member, member_device) = person();
    let (editor, editor_device) = person();
    workspace
        .add(&mut log, &owner, &owner_device, &member, sharer_id)
        .unwrap();
    workspace
        .add(&mut log, &owner, &owner_device, &editor, workspace.editor)
        .unwrap();

    let entry = workspace.entry(
        &member,
        &member_device,
        Operation::CreateShareLink(link(ShareLevel::Comment)),
    );
    assert_eq!(workspace.apply(&mut log, entry), Err(EntryError::Forbidden));
    let view = link(ShareLevel::View);
    let view_id = view.link;
    let entry = workspace.entry(&member, &member_device, Operation::CreateShareLink(view));
    workspace.apply(&mut log, entry).unwrap();

    // Another member with share but not manage_sharing cannot change it.
    let change = ChangeShareLink {
        link: view_id,
        expires: None,
        guest_limit: Some(2),
    };
    let entry = workspace.entry(&editor, &editor_device, Operation::ChangeShareLink(change));
    assert_eq!(workspace.apply(&mut log, entry), Err(EntryError::Forbidden));
    let entry = workspace.entry(&member, &member_device, Operation::ChangeShareLink(change));
    workspace.apply(&mut log, entry).unwrap();
    let entry = workspace.entry(
        &owner,
        &owner_device,
        Operation::RevokeShareLink(RevokeShareLink { link: view_id }),
    );
    workspace.apply(&mut log, entry).unwrap();
    assert!(log.current().links()[&view_id].revoked());
    let entry = workspace.entry(
        &owner,
        &owner_device,
        Operation::RevokeShareLink(RevokeShareLink { link: view_id }),
    );
    assert_eq!(
        workspace.apply(&mut log, entry),
        Err(EntryError::InvalidTarget)
    );
}

#[test]
fn any_member_revokes_an_expired_link() {
    let (owner, owner_device) = person();
    let (mut workspace, mut log) = Workspace::create(&owner, &owner_device);
    let (viewer, viewer_device) = person();
    workspace
        .add(&mut log, &owner, &owner_device, &viewer, workspace.viewer)
        .unwrap();
    let created = link(ShareLevel::View);
    let id = created.link;
    let entry = workspace.entry(&owner, &owner_device, Operation::CreateShareLink(created));
    workspace.apply(&mut log, entry).unwrap();

    // The link expires at 1,000; an entry created earlier needs share rights.
    let entry = workspace.entry(
        &viewer,
        &viewer_device,
        Operation::RevokeShareLink(RevokeShareLink { link: id }),
    );
    assert_eq!(workspace.apply(&mut log, entry), Err(EntryError::Forbidden));
    let mut entry = workspace.entry(
        &viewer,
        &viewer_device,
        Operation::RevokeShareLink(RevokeShareLink { link: id }),
    );
    entry.tbs.created = 1_000;
    let entry = crate::wire::ops::signed(&viewer_device.key, label::AUTHORIZATION_ENTRY, entry.tbs)
        .unwrap();
    workspace.apply(&mut log, entry).unwrap();
    assert!(log.current().links()[&id].revoked());
}

#[test]
fn removing_an_audit_holder_makes_the_audit_key_pending() {
    let (owner, owner_device) = person();
    let (mut workspace, mut log) = Workspace::create(&owner, &owner_device);
    let (auditor, _) = person();
    workspace
        .add(&mut log, &owner, &owner_device, &auditor, workspace.admin)
        .unwrap();
    let entry = workspace.entry(
        &owner,
        &owner_device,
        Operation::SetAuditKey(SetAuditKey {
            generation: 0,
            key: kem_public(),
        }),
    );
    workspace.apply(&mut log, entry).unwrap();
    assert!(!log.current().audit_key_pending());
    let entry = workspace.entry(
        &owner,
        &owner_device,
        Operation::RemoveMember(RemoveMember {
            account: auditor.account,
        }),
    );
    workspace.apply(&mut log, entry).unwrap();
    assert!(log.current().audit_key_pending());
    assert_eq!(log.current().last_removal(), Some(log.current().sequence()));
    let entry = workspace.entry(
        &owner,
        &owner_device,
        Operation::SetAuditKey(SetAuditKey {
            generation: 1,
            key: kem_public(),
        }),
    );
    workspace.apply(&mut log, entry).unwrap();
    assert!(!log.current().audit_key_pending());
}

fn replace(epoch: u64, reason: KeyReplacementReason) -> Operation {
    Operation::ReplaceWorkspaceKey(ReplaceWorkspaceKey {
        epoch,
        reason,
        key_check: Hash([epoch as u8; 48]),
        previous_key: metadata().ciphertext,
    })
}

#[test]
fn key_replacement_follows_its_reason() {
    let (owner, owner_device) = person();
    let (mut workspace, mut log) = Workspace::create(&owner, &owner_device);
    let (mut editor, editor_device) = person();
    let (leaver, leaver_device) = person();
    workspace
        .add(&mut log, &owner, &owner_device, &editor, workspace.editor)
        .unwrap();
    workspace
        .add(&mut log, &owner, &owner_device, &leaver, workspace.viewer)
        .unwrap();

    let entry = workspace.entry(
        &editor,
        &editor_device,
        replace(1, KeyReplacementReason::Manual),
    );
    assert_eq!(workspace.apply(&mut log, entry), Err(EntryError::Forbidden));
    let entry = workspace.entry(
        &editor,
        &editor_device,
        replace(1, KeyReplacementReason::MemberRemoved),
    );
    assert_eq!(
        workspace.apply(&mut log, entry),
        Err(EntryError::Forbidden),
        "no member was removed"
    );

    // After a member leaves, a remaining member replaces the key.
    let entry = workspace.entry(
        &leaver,
        &leaver_device,
        Operation::RemoveMember(RemoveMember {
            account: leaver.account,
        }),
    );
    workspace.apply(&mut log, entry).unwrap();
    let entry = workspace.entry(
        &editor,
        &editor_device,
        replace(2, KeyReplacementReason::MemberRemoved),
    );
    assert_eq!(
        workspace.apply(&mut log, entry),
        Err(EntryError::WrongGeneration)
    );
    let entry = workspace.entry(
        &editor,
        &editor_device,
        replace(1, KeyReplacementReason::MemberRemoved),
    );
    workspace.apply(&mut log, entry).unwrap();
    assert!(!log.current().needs_key_replacement());

    // A member who revoked one of its devices replaces the key.
    let entry = workspace.entry(
        &editor,
        &editor_device,
        replace(2, KeyReplacementReason::DeviceRevoked),
    );
    assert_eq!(workspace.apply(&mut log, entry), Err(EntryError::Forbidden));
    let lost = editor.device(DeviceKind::Full);
    editor.revoke(&lost);
    workspace.know(&editor);
    let entry = workspace.entry(
        &editor,
        &editor_device,
        replace(2, KeyReplacementReason::DeviceRevoked),
    );
    workspace.apply(&mut log, entry).unwrap();
    assert_eq!(log.current().epoch(), 2);

    let entry = workspace.entry(
        &owner,
        &owner_device,
        replace(3, KeyReplacementReason::Manual),
    );
    workspace.apply(&mut log, entry).unwrap();
}

#[test]
fn entries_of_a_later_revoked_device_remain_valid_and_new_ones_are_rejected() {
    let (owner, owner_device) = person();
    let (mut workspace, mut log) = Workspace::create(&owner, &owner_device);
    let (mut admin, admin_laptop) = person();
    let admin_phone = admin.device(DeviceKind::Full);
    workspace
        .add(&mut log, &owner, &owner_device, &admin, workspace.admin)
        .unwrap();
    let (first, _) = person();
    workspace.know(&first);
    let viewer = workspace.viewer;
    let entry = workspace.entry(
        &admin,
        &admin_laptop,
        Operation::AddMember(AddMember {
            account: first.account,
            identity_fingerprint: first.fingerprint(),
            role: viewer,
        }),
    );
    workspace.apply(&mut log, entry).unwrap();
    let before_revocation = admin.sequence();

    // The laptop is stolen and revoked; the admin replaces the key from the phone.
    admin.revoke(&admin_laptop);
    workspace.know(&admin);
    let entry = workspace.entry(
        &admin,
        &admin_phone,
        replace(1, KeyReplacementReason::DeviceRevoked),
    );
    workspace.apply(&mut log, entry).unwrap();

    // The thief signs with the laptop, referring to the state before revocation.
    let (second, _) = person();
    workspace.know(&second);
    let forged = workspace.entry_at(
        &admin,
        &admin_laptop,
        before_revocation,
        Operation::AddMember(AddMember {
            account: second.account,
            identity_fingerprint: second.fingerprint(),
            role: Id::OWNER_ROLE,
        }),
    );
    assert_eq!(
        log.apply(&forged, &workspace.accounts),
        Err(EntryError::AccountStateDecreased)
    );
    let forged = workspace.entry_at(
        &admin,
        &admin_laptop,
        admin.sequence(),
        Operation::AddMember(AddMember {
            account: second.account,
            identity_fingerprint: second.fingerprint(),
            role: viewer,
        }),
    );
    assert_eq!(
        log.apply(&forged, &workspace.accounts),
        Err(EntryError::InvalidCertificate)
    );

    // A member who verifies from the start reaches the same state.
    let fresh = AuthorizationLog::verify(&workspace.entries, &workspace.accounts).unwrap();
    assert_eq!(fresh.current(), log.current());
}

#[test]
fn authors_must_be_members_with_valid_signatures_and_known_account_states() {
    let (owner, owner_device) = person();
    let (mut workspace, mut log) = Workspace::create(&owner, &owner_device);
    let (stranger, stranger_device) = person();
    workspace.know(&stranger);
    let entry = workspace.entry(
        &stranger,
        &stranger_device,
        replace(1, KeyReplacementReason::Manual),
    );
    assert_eq!(workspace.apply(&mut log, entry), Err(EntryError::NotMember));

    let entry = workspace.entry_at(
        &owner,
        &owner_device,
        owner.sequence() + 1,
        replace(1, KeyReplacementReason::Manual),
    );
    assert_eq!(
        workspace.apply(&mut log, entry),
        Err(EntryError::UnknownAccountState)
    );

    let mut entry = workspace.entry(
        &owner,
        &owner_device,
        replace(1, KeyReplacementReason::Manual),
    );
    entry.tbs.created = 1;
    assert_eq!(
        workspace.apply(&mut log, entry),
        Err(EntryError::InvalidSignature)
    );

    let impostor_device = TestDevice {
        key: signing_key(),
        certificate: owner_device.certificate,
        device: owner_device.device,
    };
    let entry = workspace.entry(
        &owner,
        &impostor_device,
        replace(1, KeyReplacementReason::Manual),
    );
    assert_eq!(
        workspace.apply(&mut log, entry),
        Err(EntryError::InvalidSignature)
    );

    // A member whose account identity differs from the recorded fingerprint.
    let (impostor, impostor_device) = person();
    let mut renamed = TestAccount::new();
    renamed.account = impostor.account;
    workspace.know(&impostor);
    let entry = workspace.entry(
        &owner,
        &owner_device,
        Operation::AddMember(AddMember {
            account: impostor.account,
            identity_fingerprint: renamed.fingerprint(),
            role: workspace.viewer,
        }),
    );
    workspace.apply(&mut log, entry).unwrap();
    let entry = workspace.entry(
        &impostor,
        &impostor_device,
        Operation::RemoveMember(RemoveMember {
            account: impostor.account,
        }),
    );
    assert_eq!(
        workspace.apply(&mut log, entry),
        Err(EntryError::FingerprintMismatch)
    );
}

#[test]
fn restricted_devices_act_within_their_workspace_scope() {
    let (owner, owner_device) = person();
    let (mut workspace, mut log) = Workspace::create(&owner, &owner_device);
    let mut automation = TestAccount::new();
    let scoped = automation.device(DeviceKind::Restricted(vec![ScopeEntry {
        workspace: workspace.workspace,
        resource: None,
        permissions: Permissions::of(&[Permission::Share]),
    }]));
    workspace
        .add(
            &mut log,
            &owner,
            &owner_device,
            &automation,
            workspace.admin,
        )
        .unwrap();
    let entry = workspace.entry(
        &automation,
        &scoped,
        Operation::ChangeSettings(log.current().settings().clone()),
    );
    assert_eq!(workspace.apply(&mut log, entry), Err(EntryError::Forbidden));
    let entry = workspace.entry(
        &automation,
        &scoped,
        Operation::CreateShareLink(link(ShareLevel::View)),
    );
    workspace.apply(&mut log, entry).unwrap();
}

#[test]
fn deletion_is_for_owners_and_ends_the_log() {
    let (owner, owner_device) = person();
    let (mut workspace, mut log) = Workspace::create(&owner, &owner_device);
    let (admin, admin_device) = person();
    workspace
        .add(&mut log, &owner, &owner_device, &admin, workspace.admin)
        .unwrap();
    let entry = workspace.entry(&admin, &admin_device, Operation::DeleteWorkspace);
    assert_eq!(workspace.apply(&mut log, entry), Err(EntryError::Forbidden));
    let entry = workspace.entry(&owner, &owner_device, Operation::DeleteWorkspace);
    workspace.apply(&mut log, entry).unwrap();
    let entry = workspace.entry(
        &owner,
        &owner_device,
        replace(1, KeyReplacementReason::Manual),
    );
    assert_eq!(workspace.apply(&mut log, entry), Err(EntryError::Deleted));
}

#[test]
fn audit_keys_advance_by_generation() {
    let (owner, owner_device) = person();
    let (mut workspace, mut log) = Workspace::create(&owner, &owner_device);
    let entry = workspace.entry(
        &owner,
        &owner_device,
        Operation::SetAuditKey(SetAuditKey {
            generation: 1,
            key: kem_public(),
        }),
    );
    assert_eq!(
        workspace.apply(&mut log, entry),
        Err(EntryError::WrongGeneration)
    );
    let entry = workspace.entry(
        &owner,
        &owner_device,
        Operation::SetAuditKey(SetAuditKey {
            generation: 0,
            key: kem_public(),
        }),
    );
    workspace.apply(&mut log, entry).unwrap();
}

#[test]
fn content_references_resolve_to_verified_states() {
    let (owner, owner_device) = person();
    let (mut workspace, mut log) = Workspace::create(&owner, &owner_device);
    let first = log.current_ref();
    let entry = workspace.entry(
        &owner,
        &owner_device,
        replace(1, KeyReplacementReason::Manual),
    );
    workspace.apply(&mut log, entry).unwrap();
    assert_eq!(log.state(&first).unwrap().epoch(), 0);
    assert_eq!(log.state(&log.current_ref()).unwrap().epoch(), 1);
    assert_eq!(
        log.state(&AuthorizationRef {
            sequence: 5,
            entry: Hash::ZERO
        })
        .err(),
        Some(StateError::Unknown)
    );
    let conflicting = AuthorizationRef {
        sequence: 1,
        entry: Hash([1; 48]),
    };
    assert!(matches!(
        log.state(&conflicting),
        Err(StateError::Conflict(..))
    ));
}
