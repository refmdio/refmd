//! Tests of acceptance, including the scenarios in which the decision used to
//! depend on arrival order.

use std::collections::BTreeMap;

use super::*;
use crate::account::{DeviceKind, ScopeEntry};
use crate::authorization::*;
use crate::content::{
    ContentHeader, Coverage, Snapshot, UpdateBatch, seal_snapshot, seal_update_batch,
};
use crate::keys::*;
use crate::suite::{KemSuite, kem};
use crate::testing::*;
use crate::wire::{Hash, Id, KemPublicKey, SignaturePublicKey, Signer};

const WORKSPACE_KEY: [u8; 32] = [1; 32];

fn verified(workspace: &Workspace) -> Verified {
    Verified {
        accounts: workspace.accounts.clone(),
        guests: BTreeMap::new(),
    }
}

fn signer(account: &TestAccount, device: &TestDevice, log: &AuthorizationLog) -> Signer {
    Signer {
        certificate: device.certificate,
        account_sequence: account.sequence(),
        authorization: log.current_ref(),
    }
}

fn resource_key_bytes(version: u64) -> [u8; 32] {
    [10 + version as u8; 32]
}

fn resource_key(
    workspace: &Workspace,
    log: &AuthorizationLog,
    resource: Id,
    version: u64,
    author: (&TestAccount, &TestDevice),
) -> ResourceKeys {
    let key = resource_key_bytes(version);
    let previous = version.checked_sub(1).map(resource_key_bytes);
    NewResourceKeys {
        workspace: workspace.workspace,
        epoch: log.current().epoch(),
        workspace_key: &WORKSPACE_KEY,
        signer: signer(author.0, author.1, log),
        keys: vec![NewResourceKey {
            resource,
            version,
            key: &key,
            previous: previous.as_ref(),
        }],
        wrap_generation: 0,
        chain_generation: 0,
    }
    .sign(&author.1.key)
    .unwrap()
}

/// Verifies batches, then evaluates the items of `resource` in order.
fn versions(
    context: &Context<'_, Verified>,
    resource: Id,
    batches: &[ResourceKeys],
    link_keys: &[LinkKeys],
) -> Result<ResourceKeyVersions, (usize, AcceptError)> {
    let mut items = Vec::new();
    for (index, batch) in batches.iter().enumerate() {
        let verified = context
            .accept_resource_key_batch(batch)
            .map_err(|error| (index, error))?;
        items.extend(
            verified
                .into_iter()
                .filter(|item| item.item().resource == resource),
        );
    }
    context
        .accept_resource_keys(resource, &items, link_keys)
        .map_err(|(_, index, error)| (index, error))
}

fn header(
    workspace: &Workspace,
    resource: Id,
    version: u64,
    signer: Signer,
    sequence: u64,
) -> ContentHeader {
    ContentHeader {
        workspace: workspace.workspace,
        resource,
        key_version: version,
        signer,
        sequence,
    }
}

fn batch(header: ContentHeader, key: &TestDevice) -> UpdateBatch {
    seal_update_batch(
        header,
        &resource_key_bytes(header.key_version),
        b"ops",
        0,
        &key.key,
    )
    .unwrap()
}

fn snapshot(header: ContentHeader, covers: Vec<Coverage>, key: &TestDevice) -> Snapshot {
    seal_snapshot(
        header,
        covers,
        &resource_key_bytes(header.key_version),
        b"state",
        0,
        &key.key,
    )
    .unwrap()
}

/// A workspace with an owner and an editor, and a resource with key version 0.
struct Fixture {
    owner: (TestAccount, TestDevice),
    editor: (TestAccount, TestDevice),
    workspace: Workspace,
    log: AuthorizationLog,
    resource: Id,
    records: Vec<ResourceKeys>,
}

impl Fixture {
    fn new() -> Self {
        let owner = person();
        let editor = person();
        let (mut workspace, mut log) = Workspace::create(&owner.0, &owner.1);
        let role = workspace.editor;
        workspace
            .add(&mut log, &owner.0, &owner.1, &editor.0, role)
            .unwrap();
        let resource = Id::random().unwrap();
        let records = vec![resource_key(
            &workspace,
            &log,
            resource,
            0,
            (&owner.0, &owner.1),
        )];
        Self {
            owner,
            editor,
            workspace,
            log,
            resource,
            records,
        }
    }

    fn keys(&self, directory: &Verified) -> ResourceKeyVersions {
        versions(
            &Context::new(&self.log, directory),
            self.resource,
            &self.records,
            &[],
        )
        .unwrap()
    }

    fn remove_editor(&mut self) {
        let entry = self.workspace.entry(
            &self.owner.0,
            &self.owner.1,
            Operation::RemoveMember(RemoveMember {
                account: self.editor.0.account,
            }),
        );
        self.workspace.apply(&mut self.log, entry).unwrap();
    }
}

#[test]
fn members_with_edit_are_accepted_and_viewers_are_forbidden() {
    let mut fixture = Fixture::new();
    let viewer = person();
    let role = fixture.workspace.viewer;
    fixture
        .workspace
        .add(
            &mut fixture.log,
            &fixture.owner.0,
            &fixture.owner.1,
            &viewer.0,
            role,
        )
        .unwrap();
    let directory = verified(&fixture.workspace);
    let context = Context::new(&fixture.log, &directory);
    let keys = fixture.keys(&directory);

    let edit = batch(
        header(
            &fixture.workspace,
            fixture.resource,
            0,
            signer(&fixture.editor.0, &fixture.editor.1, &fixture.log),
            0,
        ),
        &fixture.editor.1,
    );
    let accepted = context.accept_update_batch(&edit, &keys, None).unwrap();
    assert_eq!(
        accepted.principal,
        Principal::Account(fixture.editor.0.account)
    );

    let view = batch(
        header(
            &fixture.workspace,
            fixture.resource,
            0,
            signer(&viewer.0, &viewer.1, &fixture.log),
            0,
        ),
        &viewer.1,
    );
    assert_eq!(
        context.accept_update_batch(&view, &keys, None).err(),
        Some(AcceptError::Forbidden)
    );

    let mut tampered = edit.clone();
    tampered.tbs.header.sequence = 9;
    assert_eq!(
        context.accept_update_batch(&tampered, &keys, None).err(),
        Some(AcceptError::InvalidSignature)
    );
    let wrong_version = batch(
        header(
            &fixture.workspace,
            fixture.resource,
            1,
            signer(&fixture.editor.0, &fixture.editor.1, &fixture.log),
            1,
        ),
        &fixture.editor.1,
    );
    assert_eq!(
        context
            .accept_update_batch(&wrong_version, &keys, None)
            .err(),
        Some(AcceptError::WrongKeyVersion)
    );
}

#[test]
fn edits_of_a_removed_member_are_discarded_unless_a_snapshot_covers_them() {
    let mut fixture = Fixture::new();
    let editor_signer = signer(&fixture.editor.0, &fixture.editor.1, &fixture.log);
    let first = batch(
        header(&fixture.workspace, fixture.resource, 0, editor_signer, 0),
        &fixture.editor.1,
    );
    let second = batch(
        header(&fixture.workspace, fixture.resource, 0, editor_signer, 1),
        &fixture.editor.1,
    );
    let covering = snapshot(
        header(
            &fixture.workspace,
            fixture.resource,
            0,
            signer(&fixture.owner.0, &fixture.owner.1, &fixture.log),
            0,
        ),
        vec![Coverage {
            sender_certificate: fixture.editor.1.certificate,
            last_sequence: 0,
        }],
        &fixture.owner.1,
    );
    fixture.remove_editor();
    // After the removal the editor still signs, referring to the earlier state.
    let late = batch(
        header(&fixture.workspace, fixture.resource, 0, editor_signer, 2),
        &fixture.editor.1,
    );

    let directory = verified(&fixture.workspace);
    let keys = fixture.keys(&directory);
    // Evaluate against the incrementally built log and against a log verified
    // from the start: the decisions are the same, whatever the arrival order.
    let fresh =
        AuthorizationLog::verify(&fixture.workspace.entries, &fixture.workspace.accounts).unwrap();
    for log in [&fixture.log, &fresh] {
        let context = Context::new(log, &directory);
        let snapshots = [covering.clone()];
        let base = context.base_snapshot(&snapshots, &keys);
        assert_eq!(base, Some(&covering));
        for order in [[&first, &second, &late], [&late, &second, &first]] {
            let results: Vec<_> = order
                .iter()
                .map(|change| context.accept_update_batch(change, &keys, base).err())
                .collect();
            let expected = |change: &UpdateBatch| {
                if change == &first {
                    None
                } else {
                    Some(AcceptError::Discarded)
                }
            };
            assert_eq!(
                results,
                order
                    .iter()
                    .map(|change| expected(change))
                    .collect::<Vec<_>>()
            );
        }
        assert!(keys.needs_new_version(log.current()));
    }
}

#[test]
fn edits_of_a_revoked_device_are_discarded_and_other_devices_continue() {
    let mut fixture = Fixture::new();
    let lost = fixture.editor.0.device(DeviceKind::Full);
    fixture.workspace.know(&fixture.editor.0);
    let from_lost = batch(
        header(
            &fixture.workspace,
            fixture.resource,
            0,
            signer(&fixture.editor.0, &lost, &fixture.log),
            0,
        ),
        &lost,
    );
    let directory_before = verified(&fixture.workspace);
    let keys = fixture.keys(&directory_before);
    assert!(
        Context::new(&fixture.log, &directory_before)
            .accept_update_batch(&from_lost, &keys, None)
            .is_ok()
    );

    fixture.editor.0.revoke(&lost);
    fixture.workspace.know(&fixture.editor.0);
    let directory = verified(&fixture.workspace);
    let context = Context::new(&fixture.log, &directory);
    assert_eq!(
        context.accept_update_batch(&from_lost, &keys, None).err(),
        Some(AcceptError::Discarded)
    );
    // The thief refers to the account log before the revocation.
    let forged = batch(
        header(
            &fixture.workspace,
            fixture.resource,
            0,
            from_lost.tbs.header.signer,
            1,
        ),
        &lost,
    );
    assert_eq!(
        context.accept_update_batch(&forged, &keys, None).err(),
        Some(AcceptError::Discarded)
    );
    // The thief refers to the revocation itself.
    let current = signer(&fixture.editor.0, &lost, &fixture.log);
    let forged = batch(
        header(&fixture.workspace, fixture.resource, 0, current, 2),
        &lost,
    );
    assert_eq!(
        context.accept_update_batch(&forged, &keys, None).err(),
        Some(AcceptError::InvalidSigner)
    );
    // The member's other device continues.
    let remaining = batch(
        header(
            &fixture.workspace,
            fixture.resource,
            0,
            signer(&fixture.editor.0, &fixture.editor.1, &fixture.log),
            0,
        ),
        &fixture.editor.1,
    );
    assert!(context.accept_update_batch(&remaining, &keys, None).is_ok());
}

#[test]
fn signers_cannot_refer_to_account_states_older_than_their_entries() {
    let mut fixture = Fixture::new();
    let old = signer(&fixture.owner.0, &fixture.owner.1, &fixture.log);
    fixture.owner.0.device(DeviceKind::Full);
    fixture.workspace.know(&fixture.owner.0);
    let entry = fixture.workspace.entry(
        &fixture.owner.0,
        &fixture.owner.1,
        replace(1, KeyReplacementReason::Manual),
    );
    fixture.workspace.apply(&mut fixture.log, entry).unwrap();
    let directory = verified(&fixture.workspace);
    let context = Context::new(&fixture.log, &directory);
    let stale = Signer {
        authorization: fixture.log.current_ref(),
        ..old
    };
    assert_eq!(
        context.signer(&stale).err(),
        Some(AcceptError::StaleAccountState)
    );
    assert!(
        context.signer(&old).is_ok(),
        "the earlier state is consistent with the earlier entries"
    );
    let ahead = Signer {
        account_sequence: fixture.owner.0.sequence() + 1,
        ..stale
    };
    assert_eq!(context.signer(&ahead).err(), Some(AcceptError::Pending));
    let unknown = Signer {
        authorization: AuthorizationRefExt::beyond(&fixture.log),
        ..old
    };
    assert_eq!(context.signer(&unknown).err(), Some(AcceptError::Pending));
}

struct AuthorizationRefExt;

impl AuthorizationRefExt {
    fn beyond(log: &AuthorizationLog) -> crate::wire::AuthorizationRef {
        crate::wire::AuthorizationRef {
            sequence: log.current().sequence() + 1,
            entry: Hash::ZERO,
        }
    }
}

#[test]
fn guests_edit_only_versions_wrapped_for_a_live_link() {
    let mut fixture = Fixture::new();
    let link = Id::random().unwrap();
    let secrets = LinkSecrets::derive(
        &[7; 32],
        &LinkId {
            workspace: fixture.workspace.workspace,
            link,
        },
    )
    .unwrap();
    let create = CreateShareLink {
        link,
        resource: fixture.resource,
        level: ShareLevel::Edit,
        expires: None,
        guest_limit: None,
        grant_key: SignaturePublicKey(secrets.grant_key.verifying_key()),
        access_token: secrets.access_token_hash(),
        invitee_name: None,
    };
    let entry = fixture.workspace.entry(
        &fixture.owner.0,
        &fixture.owner.1,
        Operation::CreateShareLink(create),
    );
    fixture.workspace.apply(&mut fixture.log, entry).unwrap();

    let guest_key = signing_key();
    let certificate = GuestCertificateContent {
        workspace: fixture.workspace.workspace,
        link,
        guest: Id::random().unwrap(),
        signing_key: SignaturePublicKey(guest_key.verifying_key()),
        encryption_key: kem_public(),
        level: ShareLevel::Edit,
        expires: None,
    }
    .sign(&secrets.grant_key)
    .unwrap();
    let mut directory = verified(&fixture.workspace);
    let guest_hash = directory.add_guest(certificate);
    let guest = TestDevice {
        key: guest_key,
        certificate: guest_hash,
        device: Id::random().unwrap(),
    };
    let guest_signer = Signer {
        certificate: guest_hash,
        account_sequence: 0,
        authorization: fixture.log.current_ref(),
    };
    let change = batch(
        header(&fixture.workspace, fixture.resource, 0, guest_signer, 0),
        &guest,
    );

    let context = Context::new(&fixture.log, &directory);
    let unwrapped = versions(&context, fixture.resource, &fixture.records, &[]).unwrap();
    assert_eq!(
        context.accept_update_batch(&change, &unwrapped, None).err(),
        Some(AcceptError::Forbidden)
    );
    let input = [LinkKeyInput {
        resource: fixture.resource,
        version: 0,
        key: &resource_key_bytes(0),
    }];
    let wrapping = wrap_link_keys(
        fixture.workspace.workspace,
        link,
        &input,
        &secrets.wrapping_key,
        signer(&fixture.owner.0, &fixture.owner.1, &fixture.log),
        0,
        &fixture.owner.1.key,
    )
    .unwrap();
    let keys = versions(
        &context,
        fixture.resource,
        &fixture.records,
        std::slice::from_ref(&wrapping),
    )
    .unwrap();
    assert!(keys.is_wrapped_for(link, 0));
    assert_eq!(
        context
            .accept_update_batch(&change, &keys, None)
            .unwrap()
            .principal,
        Principal::Guest {
            link,
            certificate: guest_hash
        }
    );

    let entry = fixture.workspace.entry(
        &fixture.owner.0,
        &fixture.owner.1,
        Operation::RevokeShareLink(RevokeShareLink { link }),
    );
    fixture.workspace.apply(&mut fixture.log, entry).unwrap();
    let context = Context::new(&fixture.log, &directory);
    let keys = versions(&context, fixture.resource, &fixture.records, &[wrapping]).unwrap();
    assert_eq!(
        context.accept_update_batch(&change, &keys, None).err(),
        Some(AcceptError::Discarded)
    );
    assert!(keys.needs_new_version(fixture.log.current()));
    let late = Signer {
        authorization: fixture.log.current_ref(),
        ..guest_signer
    };
    assert_eq!(
        context.signer(&late).err(),
        Some(AcceptError::InvalidSigner)
    );
}

#[test]
fn resource_key_versions_follow_permissions_epochs_and_order() {
    let mut fixture = Fixture::new();
    let viewer = person();
    let role = fixture.workspace.viewer;
    fixture
        .workspace
        .add(
            &mut fixture.log,
            &fixture.owner.0,
            &fixture.owner.1,
            &viewer.0,
            role,
        )
        .unwrap();
    let directory = verified(&fixture.workspace);
    let context = Context::new(&fixture.log, &directory);

    // A viewer cannot create a version while none is needed.
    let by_viewer = resource_key(
        &fixture.workspace,
        &fixture.log,
        fixture.resource,
        1,
        (&viewer.0, &viewer.1),
    );
    let records = [fixture.records[0].clone(), by_viewer];
    let (index, error) = versions(&context, fixture.resource, &records, &[]).unwrap_err();
    assert_eq!((index, error), (1, AcceptError::Forbidden));
    // A second record for version 0 is a conflict.
    let duplicate = resource_key(
        &fixture.workspace,
        &fixture.log,
        fixture.resource,
        0,
        (&fixture.owner.0, &fixture.owner.1),
    );
    let records = [fixture.records[0].clone(), duplicate];
    assert_eq!(
        versions(&context, fixture.resource, &records, &[])
            .unwrap_err()
            .1,
        AcceptError::Conflict
    );

    // After a removal and the workspace key replacement, any member creates
    // the next version, under the new epoch.
    fixture.remove_editor();
    let stale_epoch = resource_key(
        &fixture.workspace,
        &fixture.log,
        fixture.resource,
        1,
        (&viewer.0, &viewer.1),
    );
    let entry = fixture.workspace.entry(
        &viewer.0,
        &viewer.1,
        replace(1, KeyReplacementReason::MemberRemoved),
    );
    fixture.workspace.apply(&mut fixture.log, entry).unwrap();
    let directory = verified(&fixture.workspace);
    let context = Context::new(&fixture.log, &directory);
    let records = [fixture.records[0].clone(), stale_epoch];
    assert!(
        versions(&context, fixture.resource, &records, &[]).is_ok(),
        "epoch 0 was current in the state it refers to"
    );
    let renewed = resource_key(
        &fixture.workspace,
        &fixture.log,
        fixture.resource,
        1,
        (&viewer.0, &viewer.1),
    );
    assert_eq!(renewed.batch.tbs.epoch, 1);
    let records = [fixture.records[0].clone(), renewed];
    let keys = versions(&context, fixture.resource, &records, &[]).unwrap();
    assert_eq!(
        keys.current_at(fixture.log.current().sequence())
            .unwrap()
            .version,
        1
    );
    assert_eq!(keys.current_at(1).unwrap().version, 0);
    assert!(!keys.needs_new_version(fixture.log.current()));
}

#[test]
fn deliveries_require_members_and_recorded_keys() {
    let mut fixture = Fixture::new();
    let directory = verified(&fixture.workspace);
    let context = Context::new(&fixture.log, &directory);
    let recipient =
        kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).unwrap();
    let workspace = fixture.workspace.workspace;
    let deliver = |to: Id, signer: Signer, key: &TestDevice| {
        let context = WorkspaceKeyContext {
            workspace,
            epoch: 0,
            recipient_account: to,
            encryption_generation: 0,
        };
        deliver_workspace_key(
            context,
            &WORKSPACE_KEY,
            &KemPublicKey(recipient.encapsulation_key()),
            signer,
            &key.key,
        )
        .unwrap()
    };
    let owner_signer = signer(&fixture.owner.0, &fixture.owner.1, &fixture.log);
    let delivery = deliver(fixture.editor.0.account, owner_signer, &fixture.owner.1);
    assert_eq!(
        context.accept_workspace_key_delivery(&delivery),
        Ok(Hash([0xee; 48]))
    );
    let to_stranger = deliver(Id::random().unwrap(), owner_signer, &fixture.owner.1);
    assert_eq!(
        context.accept_workspace_key_delivery(&to_stranger).err(),
        Some(AcceptError::Forbidden)
    );

    fixture.remove_editor();
    let directory = verified(&fixture.workspace);
    let context = Context::new(&fixture.log, &directory);
    let late = deliver(
        fixture.owner.0.account,
        signer(&fixture.editor.0, &fixture.editor.1, &fixture.log),
        &fixture.editor.1,
    );
    assert_eq!(
        context.accept_workspace_key_delivery(&late).err(),
        Some(AcceptError::Forbidden)
    );
}

#[test]
fn audit_key_deliveries_return_the_recorded_key() {
    let mut fixture = Fixture::new();
    let audit = kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).unwrap();
    let recorded = KemPublicKey(audit.encapsulation_key());
    let entry = fixture.workspace.entry(
        &fixture.owner.0,
        &fixture.owner.1,
        Operation::SetAuditKey(SetAuditKey {
            generation: 0,
            key: recorded.clone(),
        }),
    );
    fixture.workspace.apply(&mut fixture.log, entry).unwrap();
    let auditor = person();
    let role = fixture.workspace.admin;
    fixture
        .workspace
        .add(
            &mut fixture.log,
            &fixture.owner.0,
            &fixture.owner.1,
            &auditor.0,
            role,
        )
        .unwrap();
    let directory = verified(&fixture.workspace);
    let context = Context::new(&fixture.log, &directory);
    let account = kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).unwrap();
    let deliver = |to: Id| {
        let audit_context = AuditKeyContext {
            workspace: fixture.workspace.workspace,
            audit_generation: 0,
            recipient_account: to,
            encryption_generation: 0,
        };
        deliver_audit_key(
            audit_context,
            audit.seed(),
            &KemPublicKey(account.encapsulation_key()),
            signer(&fixture.owner.0, &fixture.owner.1, &fixture.log),
            &fixture.owner.1.key,
        )
        .unwrap()
    };
    assert_eq!(
        context.accept_audit_key_delivery(&deliver(auditor.0.account)),
        Ok(&recorded)
    );
    assert_eq!(
        context
            .accept_audit_key_delivery(&deliver(fixture.editor.0.account))
            .err(),
        Some(AcceptError::Forbidden)
    );
}

#[test]
fn the_base_snapshot_is_the_latest_eligible_one() {
    let mut fixture = Fixture::new();
    let early = snapshot(
        header(
            &fixture.workspace,
            fixture.resource,
            0,
            signer(&fixture.owner.0, &fixture.owner.1, &fixture.log),
            0,
        ),
        Vec::new(),
        &fixture.owner.1,
    );
    let by_editor = snapshot(
        header(
            &fixture.workspace,
            fixture.resource,
            0,
            signer(&fixture.editor.0, &fixture.editor.1, &fixture.log),
            0,
        ),
        Vec::new(),
        &fixture.editor.1,
    );
    let entry = fixture.workspace.entry(
        &fixture.owner.0,
        &fixture.owner.1,
        replace(1, KeyReplacementReason::Manual),
    );
    fixture.workspace.apply(&mut fixture.log, entry).unwrap();
    let later = snapshot(
        header(
            &fixture.workspace,
            fixture.resource,
            0,
            signer(&fixture.owner.0, &fixture.owner.1, &fixture.log),
            1,
        ),
        Vec::new(),
        &fixture.owner.1,
    );
    let directory_now = verified(&fixture.workspace);
    let keys = fixture.keys(&directory_now);
    let snapshots = [early.clone(), later.clone(), by_editor.clone()];
    assert_eq!(
        Context::new(&fixture.log, &directory_now).base_snapshot(&snapshots, &keys),
        Some(&later)
    );

    // A snapshot of a removed member is never the base.
    fixture.remove_editor();
    let directory = verified(&fixture.workspace);
    let context = Context::new(&fixture.log, &directory);
    let keys = fixture.keys(&directory);
    assert_eq!(
        context.base_snapshot(&[by_editor.clone(), early.clone()], &keys),
        Some(&early)
    );
    assert_eq!(context.base_snapshot(&[by_editor], &keys), None);
}

#[test]
fn restricted_devices_receive_keys_only_from_full_devices_of_their_account() {
    let (mut account, full) = person();
    let restricted = account.device(DeviceKind::Restricted(vec![ScopeEntry {
        workspace: Id::random().unwrap(),
        resource: None,
        permissions: Permissions::of(&[Permission::Edit]),
    }]));
    let mut accounts = BTreeMap::new();
    accounts.insert(account.account, account.log());
    let device_key =
        kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).unwrap();
    let context = ScopedKeysContext {
        account: account.account,
        device: restricted.device,
        device_certificate: restricted.certificate,
    };
    let keys = ScopedKeys { items: Vec::new() };
    let from = |sender: &TestDevice| {
        deliver_scoped_keys(
            context,
            &keys,
            &KemPublicKey(device_key.encapsulation_key()),
            sender.certificate,
            account.sequence(),
            &sender.key,
        )
        .unwrap()
    };
    assert_eq!(accept_scoped_keys_delivery(&accounts, &from(&full)), Ok(()));
    assert_eq!(
        accept_scoped_keys_delivery(&accounts, &from(&restricted)),
        Err(AcceptError::Forbidden)
    );
}

#[test]
fn presence_is_accepted_only_under_the_current_key_version() {
    let fixture = Fixture::new();
    let directory = verified(&fixture.workspace);
    let keys = fixture.keys(&directory);
    let context = crate::content::PresenceContext {
        workspace: fixture.workspace.workspace,
        resource: fixture.resource,
        key_version: 0,
    };
    let message = crate::content::seal_presence(
        context,
        &resource_key_bytes(0),
        b"cursor",
        &Hash([1; 48]),
        0,
    )
    .unwrap();
    assert_eq!(
        accept_presence(&message, &keys, fixture.log.current()),
        Ok(())
    );
    let old = crate::content::PresenceMessage {
        context: crate::content::PresenceContext {
            key_version: 1,
            ..context
        },
        ..message
    };
    assert_eq!(
        accept_presence(&old, &keys, fixture.log.current()),
        Err(AcceptError::WrongKeyVersion)
    );
}
