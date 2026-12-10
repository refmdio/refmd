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
    resource_key_by(
        workspace,
        log,
        resource,
        version,
        signer(author.0, author.1, log),
        author.1,
    )
}

fn resource_key_by(
    workspace: &Workspace,
    log: &AuthorizationLog,
    resource: Id,
    version: u64,
    signer: Signer,
    device: &TestDevice,
) -> ResourceKeys {
    let key = resource_key_bytes(version);
    let previous = version.checked_sub(1).map(resource_key_bytes);
    NewResourceKeys {
        workspace: workspace.workspace,
        epoch: log.current().epoch(),
        workspace_key: &WORKSPACE_KEY,
        signer,
        keys: vec![NewResourceKey {
            resource,
            version,
            key: &key,
            previous: previous.as_ref(),
        }],
        wrap_generation: 0,
        chain_generation: 0,
    }
    .sign(&device.key)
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

/// Which principals may sign each structure (authorization, section 7): full
/// devices of members, restricted devices within their scope, and guests of a
/// link that covers the resource.
mod principals {
    use super::*;
    use crate::content::{
        AuditContext, AuditOperation, AuditRecord, CommentBody, CommentEventType, NotificationBody,
        NotificationContext, NotificationType, seal_attachment, seal_audit_entry,
        seal_comment_event, seal_notification,
    };

    type Accept<'a> = &'a dyn Fn(Signer, &TestDevice) -> Option<AcceptError>;

    struct Principals {
        fixture: Fixture,
        directory: Verified,
        link: Id,
        secrets: LinkSecrets,
        certificate: GuestCertificate,
        guest: TestDevice,
        /// A restricted device of the editor scoped to another workspace.
        outside: TestDevice,
        /// A restricted device of the editor scoped to the resource, with
        /// `edit` and `comment`.
        scoped: TestDevice,
        /// A restricted device of the editor with `edit` in the workspace.
        workspace_wide: TestDevice,
        /// A restricted device of the owner with every permission.
        owner_restricted: TestDevice,
        audit: kem::DecapsulationKey,
    }

    impl Principals {
        fn new() -> Self {
            let mut fixture = Fixture::new();
            let workspace = fixture.workspace.workspace;
            let audit =
                kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).unwrap();
            let entry = fixture.workspace.entry(
                &fixture.owner.0,
                &fixture.owner.1,
                Operation::SetAuditKey(SetAuditKey {
                    generation: 0,
                    key: KemPublicKey(audit.encapsulation_key()),
                }),
            );
            fixture.workspace.apply(&mut fixture.log, entry).unwrap();

            let link = Id::random().unwrap();
            let secrets = LinkSecrets::derive(&[8; 32], &LinkId { workspace, link }).unwrap();
            let entry = fixture.workspace.entry(
                &fixture.owner.0,
                &fixture.owner.1,
                Operation::CreateShareLink(CreateShareLink {
                    link,
                    resource: fixture.resource,
                    level: ShareLevel::Edit,
                    expires: None,
                    guest_limit: None,
                    grant_key: SignaturePublicKey(secrets.grant_key.verifying_key()),
                    access_token: secrets.access_token_hash(),
                    invitee_name: None,
                }),
            );
            fixture.workspace.apply(&mut fixture.log, entry).unwrap();

            let guest_key = signing_key();
            let certificate = GuestCertificateContent {
                workspace,
                link,
                guest: Id::random().unwrap(),
                signing_key: SignaturePublicKey(guest_key.verifying_key()),
                encryption_key: kem_public(),
                level: ShareLevel::Edit,
                expires: None,
            }
            .sign(&secrets.grant_key)
            .unwrap();

            let scope = |workspace: Id, resource: Option<Id>, permissions: Permissions| {
                DeviceKind::Restricted(vec![ScopeEntry {
                    workspace,
                    resource,
                    permissions,
                }])
            };
            let outside =
                fixture
                    .editor
                    .0
                    .device(scope(Id::random().unwrap(), None, Permissions::ALL));
            let scoped = fixture.editor.0.device(scope(
                workspace,
                Some(fixture.resource),
                Permissions::of(&[Permission::Edit, Permission::Comment]),
            ));
            let workspace_wide = fixture.editor.0.device(scope(
                workspace,
                None,
                Permissions::of(&[Permission::Edit]),
            ));
            let owner_restricted = fixture
                .owner
                .0
                .device(scope(workspace, None, Permissions::ALL));
            fixture.workspace.know(&fixture.editor.0);
            fixture.workspace.know(&fixture.owner.0);
            let mut directory = verified(&fixture.workspace);
            let hash = directory.add_guest(certificate.clone());
            let guest = TestDevice {
                key: guest_key,
                certificate: hash,
                device: Id::random().unwrap(),
            };
            Self {
                fixture,
                directory,
                link,
                secrets,
                certificate,
                guest,
                outside,
                scoped,
                workspace_wide,
                owner_restricted,
                audit,
            }
        }

        fn context(&self) -> Context<'_, Verified> {
            Context::new(&self.fixture.log, &self.directory)
        }

        fn guest_signer(&self) -> Signer {
            Signer {
                certificate: self.guest.certificate,
                account_sequence: 0,
                authorization: self.fixture.log.current_ref(),
            }
        }

        fn editor_signer(&self, device: &TestDevice) -> Signer {
            signer(&self.fixture.editor.0, device, &self.fixture.log)
        }

        fn owner_signer(&self, device: &TestDevice) -> Signer {
            signer(&self.fixture.owner.0, device, &self.fixture.log)
        }

        /// Link keys of the link for `resource`, signed by `signer`.
        fn link_keys(&self, resource: Id, signer: Signer, device: &TestDevice) -> LinkKeys {
            let input = [LinkKeyInput {
                resource,
                version: 0,
                key: &resource_key_bytes(0),
            }];
            wrap_link_keys(
                self.fixture.workspace.workspace,
                self.link,
                &input,
                &self.secrets.wrapping_key,
                signer,
                0,
                &device.key,
            )
            .unwrap()
        }

        /// The resource's versions with the owner's link keys.
        fn keys(&self) -> ResourceKeyVersions {
            let owner = &self.fixture.owner.1;
            let wrapping = self.link_keys(self.fixture.resource, self.owner_signer(owner), owner);
            versions(
                &self.context(),
                self.fixture.resource,
                &self.fixture.records,
                &[wrapping],
            )
            .unwrap()
        }

        fn resource_key(
            &self,
            resource: Id,
            version: u64,
            signer: Signer,
            device: &TestDevice,
        ) -> ResourceKeys {
            resource_key_by(
                &self.fixture.workspace,
                &self.fixture.log,
                resource,
                version,
                signer,
                device,
            )
        }

        /// Evaluates one more version of the fixture's resource.
        fn next_version(
            &self,
            signer: Signer,
            device: &TestDevice,
        ) -> Result<ResourceKeyVersions, (usize, AcceptError)> {
            let records = [
                self.fixture.records[0].clone(),
                self.resource_key(self.fixture.resource, 1, signer, device),
            ];
            versions(&self.context(), self.fixture.resource, &records, &[])
        }

        /// Evaluates the first version of a new resource.
        fn first_version(
            &self,
            signer: Signer,
            device: &TestDevice,
        ) -> Result<ResourceKeyVersions, (usize, AcceptError)> {
            let resource = Id::random().unwrap();
            let records = [self.resource_key(resource, 0, signer, device)];
            versions(&self.context(), resource, &records, &[])
        }
    }

    const FORBIDDEN: AcceptError = AcceptError::Forbidden;

    fn workspace_of(p: &Principals) -> &Workspace {
        &p.fixture.workspace
    }

    #[test]
    fn only_members_create_resource_key_versions_and_restricted_devices_only_first_ones() {
        let p = Principals::new();
        let editor = &p.fixture.editor.1;
        // A guest with an edit link creates no versions, for its resource or
        // for any other.
        let guest = p.guest_signer();
        assert_eq!(p.next_version(guest, &p.guest).unwrap_err(), (1, FORBIDDEN));
        assert_eq!(
            p.first_version(guest, &p.guest).unwrap_err(),
            (0, FORBIDDEN)
        );
        // A restricted device outside its scope creates none.
        let outside = p.editor_signer(&p.outside);
        assert_eq!(
            p.first_version(outside, &p.outside).unwrap_err(),
            (0, FORBIDDEN)
        );
        // Within its scope it creates first versions only.
        let wide = p.editor_signer(&p.workspace_wide);
        assert!(p.first_version(wide, &p.workspace_wide).is_ok());
        assert_eq!(
            p.next_version(wide, &p.workspace_wide).unwrap_err(),
            (1, FORBIDDEN)
        );
        let scoped = p.editor_signer(&p.scoped);
        assert_eq!(
            p.next_version(scoped, &p.scoped).unwrap_err(),
            (1, FORBIDDEN)
        );
        assert_eq!(
            p.first_version(scoped, &p.scoped).unwrap_err(),
            (0, FORBIDDEN),
            "a new resource is outside a scope that names another resource"
        );
        // A full device of an editor creates both.
        let full = p.editor_signer(editor);
        assert!(p.first_version(full, editor).is_ok());
        assert!(p.next_version(full, editor).is_ok());
    }

    #[test]
    fn link_keys_come_from_members_within_their_scope() {
        let p = Principals::new();
        let context = p.context();
        let resource = p.fixture.resource;
        let other = Id::random().unwrap();
        let accept = |record: LinkKeys| context.accept_link_keys(&record).map(|_| ()).err();
        let editor = &p.fixture.editor.1;
        assert_eq!(
            accept(p.link_keys(resource, p.guest_signer(), &p.guest)),
            Some(FORBIDDEN)
        );
        let outside = p.editor_signer(&p.outside);
        assert_eq!(
            accept(p.link_keys(resource, outside, &p.outside)),
            Some(FORBIDDEN)
        );
        let scoped = p.editor_signer(&p.scoped);
        assert_eq!(accept(p.link_keys(resource, scoped, &p.scoped)), None);
        assert_eq!(
            accept(p.link_keys(other, scoped, &p.scoped)),
            Some(FORBIDDEN)
        );
        assert_eq!(
            accept(p.link_keys(other, p.editor_signer(editor), editor)),
            None
        );
    }

    #[test]
    fn key_deliveries_come_from_full_devices_of_members() {
        let p = Principals::new();
        let context = p.context();
        let workspace = p.fixture.workspace.workspace;
        let recipient =
            kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).unwrap();
        let recipient_key = KemPublicKey(recipient.encapsulation_key());
        let editor = &p.fixture.editor.1;
        let owner = &p.fixture.owner.1;

        let workspace_key = |signer: Signer, device: &TestDevice| {
            let delivery = deliver_workspace_key(
                WorkspaceKeyContext {
                    workspace,
                    epoch: 0,
                    recipient_account: p.fixture.owner.0.account,
                    encryption_generation: 0,
                },
                &WORKSPACE_KEY,
                &recipient_key,
                signer,
                &device.key,
            )
            .unwrap();
            context.accept_workspace_key_delivery(&delivery).err()
        };
        assert_eq!(workspace_key(p.guest_signer(), &p.guest), Some(FORBIDDEN));
        let wide = p.editor_signer(&p.workspace_wide);
        assert_eq!(workspace_key(wide, &p.workspace_wide), Some(FORBIDDEN));
        assert_eq!(workspace_key(p.editor_signer(editor), editor), None);

        let guest_keys = |signer: Signer, device: &TestDevice| {
            let keys = GuestKeys {
                items: vec![GuestKeyItem {
                    resource: p.fixture.resource,
                    version: 0,
                    key: zeroize::Zeroizing::new(resource_key_bytes(0)),
                }],
            };
            let delivery = deliver_guest_keys(
                GuestKeyContext {
                    workspace,
                    link: p.link,
                    guest_certificate: p.guest.certificate,
                },
                &keys,
                &p.certificate,
                signer,
                &device.key,
            )
            .unwrap();
            context
                .accept_guest_key_delivery(&delivery)
                .map(|_| ())
                .err()
        };
        assert_eq!(guest_keys(p.guest_signer(), &p.guest), Some(FORBIDDEN));
        assert_eq!(
            guest_keys(p.editor_signer(&p.scoped), &p.scoped),
            Some(FORBIDDEN)
        );
        assert_eq!(guest_keys(p.editor_signer(editor), editor), None);

        let audit_key = |signer: Signer, device: &TestDevice| {
            let delivery = deliver_audit_key(
                AuditKeyContext {
                    workspace,
                    audit_generation: 0,
                    recipient_account: p.fixture.owner.0.account,
                    encryption_generation: 0,
                },
                p.audit.seed(),
                &recipient_key,
                signer,
                &device.key,
            )
            .unwrap();
            context
                .accept_audit_key_delivery(&delivery)
                .map(|_| ())
                .err()
        };
        assert_eq!(audit_key(p.guest_signer(), &p.guest), Some(FORBIDDEN));
        let restricted = p.owner_signer(&p.owner_restricted);
        assert_eq!(audit_key(restricted, &p.owner_restricted), Some(FORBIDDEN));
        assert_eq!(audit_key(p.owner_signer(owner), owner), None);
    }

    #[test]
    fn audit_entries_and_notifications_need_a_scope_in_the_workspace() {
        let p = Principals::new();
        let context = p.context();
        let workspace = p.fixture.workspace.workspace;
        let audit_key = KemPublicKey(p.audit.encapsulation_key());
        let recipient = kem_public();
        let editor = &p.fixture.editor.1;

        let audit_entry = |signer: Signer, device: &TestDevice| {
            let entry = seal_audit_entry(
                AuditContext {
                    workspace,
                    audit_generation: 0,
                    signer,
                },
                &AuditRecord {
                    operation: AuditOperation::Create,
                    resource: p.fixture.resource,
                    time: 0,
                },
                &audit_key,
                &device.key,
            )
            .unwrap();
            context.accept_audit_entry(&entry).map(|_| ()).err()
        };
        let notification = |signer: Signer, device: &TestDevice| {
            let notification = seal_notification(
                NotificationContext {
                    workspace,
                    recipient_account: p.fixture.owner.0.account,
                    encryption_generation: 0,
                    signer,
                },
                &NotificationBody {
                    kind: NotificationType::Mention,
                    workspace,
                    resource: p.fixture.resource,
                    comment: None,
                    excerpt: Vec::new(),
                    created: 0,
                },
                &recipient,
                &device.key,
            )
            .unwrap();
            context.accept_notification(&notification).map(|_| ()).err()
        };
        for accept in [&audit_entry as Accept<'_>, &notification] {
            assert_eq!(
                accept(p.editor_signer(&p.outside), &p.outside),
                Some(FORBIDDEN)
            );
            assert_eq!(accept(p.editor_signer(&p.scoped), &p.scoped), None);
            assert_eq!(accept(p.guest_signer(), &p.guest), None);
            assert_eq!(accept(p.editor_signer(editor), editor), None);
        }
    }

    #[test]
    fn guest_profiles_need_their_guest_and_a_live_link() {
        let mut p = Principals::new();
        let version = ResourceVersion {
            workspace: p.fixture.workspace.workspace,
            resource: p.fixture.resource,
            version: 0,
        };
        let profile =
            guest_profile(&p.certificate, &version, &[3; 32], "Guest", 0, &p.guest.key).unwrap();
        assert!(p.context().accept_guest_profile(&profile).is_ok());
        let forged = guest_profile(
            &p.certificate,
            &version,
            &[3; 32],
            "Guest",
            0,
            &p.outside.key,
        )
        .unwrap();
        assert_eq!(
            p.context().accept_guest_profile(&forged).err(),
            Some(AcceptError::InvalidSignature)
        );
        let entry = p.fixture.workspace.entry(
            &p.fixture.owner.0,
            &p.fixture.owner.1,
            Operation::RevokeShareLink(RevokeShareLink { link: p.link }),
        );
        p.fixture
            .workspace
            .apply(&mut p.fixture.log, entry)
            .unwrap();
        assert_eq!(
            p.context().accept_guest_profile(&profile).err(),
            Some(FORBIDDEN)
        );
    }

    #[test]
    fn content_changes_need_the_permission_within_scope_or_link() {
        let p = Principals::new();
        let context = p.context();
        let keys = p.keys();
        let resource = p.fixture.resource;
        let workspace = &p.fixture.workspace;
        let editor = &p.fixture.editor.1;
        let owner = &p.fixture.owner.1;
        let change_header = |signer: Signer| header(workspace, resource, 0, signer, 0);

        let update = |signer: Signer, device: &TestDevice| {
            let change = batch(change_header(signer), device);
            context
                .accept_update_batch(&change, &keys, None)
                .map(|_| ())
                .err()
        };
        let snapshot_by = |signer: Signer, device: &TestDevice| {
            let change = snapshot(change_header(signer), Vec::new(), device);
            context
                .accept_snapshot(&change, &keys, None)
                .map(|_| ())
                .err()
        };
        let attachment = |signer: Signer, device: &TestDevice| {
            let sealed = seal_attachment(
                change_header(signer),
                Id::random().unwrap(),
                b"image",
                &resource_key_bytes(0),
                0,
                &device.key,
            )
            .unwrap();
            context
                .accept_attachment(&sealed.manifest, &keys, None)
                .map(|_| ())
                .err()
        };
        let comment = |signer: Signer, device: &TestDevice| {
            let event = seal_comment_event(
                change_header(signer),
                CommentEventType::Post,
                Id::random().unwrap(),
                Some(&CommentBody {
                    thread: Id::random().unwrap(),
                    start: Vec::new(),
                    end: Vec::new(),
                    created: 0,
                    text: b"note".to_vec(),
                }),
                &resource_key_bytes(0),
                0,
                &device.key,
            )
            .unwrap();
            context
                .accept_comment_event(&event, None, &keys, None)
                .map(|_| ())
                .err()
        };
        for accept in [&update as Accept<'_>, &snapshot_by, &attachment, &comment] {
            assert_eq!(
                accept(p.editor_signer(&p.outside), &p.outside),
                Some(FORBIDDEN)
            );
            assert_eq!(accept(p.editor_signer(&p.scoped), &p.scoped), None);
            assert_eq!(accept(p.guest_signer(), &p.guest), None);
            assert_eq!(accept(p.editor_signer(editor), editor), None);
        }

        // Another resource is outside both the resource-scoped device and the
        // guest's link.
        let other = Id::random().unwrap();
        let record = p.resource_key(other, 0, p.owner_signer(owner), owner);
        let other_keys = versions(&context, other, &[record], &[]).unwrap();
        let other_update = |signer: Signer, device: &TestDevice| {
            let change = batch(header(workspace, other, 0, signer, 0), device);
            context
                .accept_update_batch(&change, &other_keys, None)
                .map(|_| ())
                .err()
        };
        assert_eq!(
            other_update(p.editor_signer(&p.scoped), &p.scoped),
            Some(FORBIDDEN)
        );
        assert_eq!(other_update(p.guest_signer(), &p.guest), Some(FORBIDDEN));
        let wide = p.editor_signer(&p.workspace_wide);
        assert_eq!(other_update(wide, &p.workspace_wide), None);
    }

    #[test]
    fn invitations_need_a_member_who_may_add_members_and_give_the_role() {
        use crate::sync::{InvitationContent, invitation_email};

        let p = Principals::new();
        let now = 1_000_000_000_000;
        let workspace = p.fixture.workspace.workspace;
        let (viewer, admin) = (p.fixture.workspace.viewer, p.fixture.workspace.admin);
        let invite = |signer: Signer, device: &TestDevice, email: &str, role: Id, created: u64| {
            InvitationContent {
                workspace,
                email: invitation_email(email),
                role,
                created,
                signer,
            }
            .sign(&device.key)
            .unwrap()
        };
        let accept = |invitation: &crate::sync::Invitation, email: &str| {
            p.context().accept_invitation(invitation, email, now)
        };
        let owner = p.fixture.owner.0.account;
        let owner_device = &p.fixture.owner.1;

        // The owner invites with any role; the address is compared as
        // invitations carry it, trimmed and in lowercase.
        let invitation = invite(
            p.owner_signer(owner_device),
            owner_device,
            " Carol@Example.com ",
            admin,
            now,
        );
        assert_eq!(
            accept(&invitation, "carol@example.com"),
            Ok(AcceptedInvitationGrant {
                inviter: owner,
                role: admin
            })
        );
        // It names one address and one workspace's roles.
        assert_eq!(
            accept(&invitation, "dave@example.com"),
            Err(AcceptError::Invalid)
        );
        let unknown_role = invite(
            p.owner_signer(owner_device),
            owner_device,
            "carol@example.com",
            Id([7; 16]),
            now,
        );
        assert_eq!(accept(&unknown_role, "carol@example.com"), Err(FORBIDDEN));
        // An editor may not add members, and guests invite nobody.
        let editor = &p.fixture.editor.1;
        let by_editor = invite(
            p.editor_signer(editor),
            editor,
            "carol@example.com",
            viewer,
            now,
        );
        assert_eq!(accept(&by_editor, "carol@example.com"), Err(FORBIDDEN));
        let by_guest = invite(p.guest_signer(), &p.guest, "carol@example.com", viewer, now);
        assert_eq!(accept(&by_guest, "carol@example.com"), Err(FORBIDDEN));
        // Invitations last thirty days and cannot be dated ahead.
        let old = invite(
            p.owner_signer(owner_device),
            owner_device,
            "carol@example.com",
            viewer,
            now - INVITATION_LIFETIME - 1,
        );
        assert_eq!(accept(&old, "carol@example.com"), Err(AcceptError::Expired));
        let ahead = invite(
            p.owner_signer(owner_device),
            owner_device,
            "carol@example.com",
            viewer,
            now + INVITATION_CLOCK_SKEW + 1,
        );
        assert_eq!(
            accept(&ahead, "carol@example.com"),
            Err(AcceptError::Expired)
        );
        // The role cannot be changed after signing.
        let mut tampered = invite(
            p.owner_signer(owner_device),
            owner_device,
            "carol@example.com",
            viewer,
            now,
        );
        tampered.tbs.role = admin;
        assert_eq!(
            accept(&tampered, "carol@example.com"),
            Err(AcceptError::InvalidSignature)
        );
    }

    #[test]
    fn server_requests_need_a_current_device_with_the_permission() {
        use crate::sync::{ServerOperation, ServerRequestContent, publication_hash};

        let mut p = Principals::new();
        let now = 1_000_000_000;
        let request = |p: &Principals,
                       operation: ServerOperation,
                       signer: Signer,
                       device: &TestDevice,
                       created: u64| {
            let content = match operation {
                ServerOperation::Publish => publication_hash(b"# Notes"),
                _ => Hash::ZERO,
            };
            ServerRequestContent {
                workspace: p.fixture.workspace.workspace,
                resource: p.fixture.resource,
                operation,
                created,
                content,
                signer,
            }
            .sign(&device.key)
            .unwrap()
        };
        let accept = |p: &Principals, request: &crate::sync::ServerRequest| {
            p.context().accept_server_request(request, now)
        };
        let owner = p.fixture.owner.0.account;
        let editor_account = p.fixture.editor.0.account;
        let copy = |device: &TestDevice| TestDevice {
            key: device.key.clone_key(),
            certificate: device.certificate,
            device: device.device,
        };
        let (owner_device, editor) = (copy(&p.fixture.owner.1), copy(&p.fixture.editor.1));

        for operation in [
            ServerOperation::Trash,
            ServerOperation::Restore,
            ServerOperation::Purge,
            ServerOperation::Publish,
            ServerOperation::Withdraw,
        ] {
            let by_owner = request(
                &p,
                operation,
                p.owner_signer(&owner_device),
                &owner_device,
                now,
            );
            assert_eq!(accept(&p, &by_owner), Ok(owner));
            // A restricted device with every permission in the workspace.
            let restricted = &p.owner_restricted;
            let by_restricted = request(&p, operation, p.owner_signer(restricted), restricted, now);
            assert_eq!(accept(&p, &by_restricted), Ok(owner));
            // Guests and devices outside their scope request nothing.
            let by_guest = request(&p, operation, p.guest_signer(), &p.guest, now);
            assert_eq!(accept(&p, &by_guest), Err(FORBIDDEN));
            let by_outside = request(&p, operation, p.editor_signer(&p.outside), &p.outside, now);
            assert_eq!(accept(&p, &by_outside), Err(FORBIDDEN));
            // A scope with edit and comment does not include these.
            let by_scoped = request(&p, operation, p.editor_signer(&p.scoped), &p.scoped, now);
            assert_eq!(accept(&p, &by_scoped), Err(FORBIDDEN));
        }

        // The editor role holds delete only.
        let editor_request = |p: &Principals, operation| {
            request(p, operation, p.editor_signer(&editor), &editor, now)
        };
        assert_eq!(
            accept(&p, &editor_request(&p, ServerOperation::Trash)),
            Ok(editor_account)
        );
        assert_eq!(
            accept(&p, &editor_request(&p, ServerOperation::Purge)),
            Err(FORBIDDEN)
        );
        assert_eq!(
            accept(&p, &editor_request(&p, ServerOperation::Publish)),
            Err(FORBIDDEN)
        );

        // Requests far from the server's clock, or with a content hash that
        // does not fit the operation, are refused.
        let late = request(
            &p,
            ServerOperation::Trash,
            p.editor_signer(&editor),
            &editor,
            now - 6 * 60 * 1000,
        );
        assert_eq!(accept(&p, &late), Err(AcceptError::Expired));
        let early = request(
            &p,
            ServerOperation::Trash,
            p.editor_signer(&editor),
            &editor,
            now + 4 * 60 * 1000,
        );
        assert_eq!(accept(&p, &early), Ok(editor_account));
        let mut hashed = editor_request(&p, ServerOperation::Trash).tbs;
        hashed.content = Hash([1; 48]);
        assert_eq!(
            accept(&p, &hashed.sign(&editor.key).unwrap()),
            Err(AcceptError::Invalid)
        );
        let mut unhashed = request(
            &p,
            ServerOperation::Publish,
            p.owner_signer(&owner_device),
            &owner_device,
            now,
        )
        .tbs;
        unhashed.content = Hash::ZERO;
        assert_eq!(
            accept(&p, &unhashed.sign(&owner_device.key).unwrap()),
            Err(AcceptError::Invalid)
        );
        let mut tampered = editor_request(&p, ServerOperation::Trash);
        tampered.tbs.created += 1;
        assert_eq!(accept(&p, &tampered), Err(AcceptError::InvalidSignature));

        // A revoked device and a removed member request nothing, whatever
        // state their signer refers to.
        let trash = editor_request(&p, ServerOperation::Trash);
        let deleter = p
            .fixture
            .editor
            .0
            .device(DeviceKind::Restricted(vec![ScopeEntry {
                workspace: p.fixture.workspace.workspace,
                resource: None,
                permissions: Permissions::of(&[Permission::Delete]),
            }]));
        p.directory
            .accounts
            .insert(editor_account, p.fixture.editor.0.log());
        let by_deleter = request(
            &p,
            ServerOperation::Trash,
            p.editor_signer(&deleter),
            &deleter,
            now,
        );
        assert_eq!(accept(&p, &by_deleter), Ok(editor_account));
        p.fixture.editor.0.revoke(&deleter);
        p.directory
            .accounts
            .insert(editor_account, p.fixture.editor.0.log());
        assert_eq!(accept(&p, &by_deleter), Err(AcceptError::InvalidSigner));
        assert_eq!(accept(&p, &trash), Ok(editor_account));
        p.fixture.remove_editor();
        assert_eq!(accept(&p, &trash), Err(FORBIDDEN));
    }

    #[test]
    fn notification_bodies_match_their_sender() {
        use crate::content::{CommentEvent, notification_excerpt};

        let p = Principals::new();
        let context = p.context();
        let workspace = p.fixture.workspace.workspace;
        let resource = p.fixture.resource;
        let keys = p.keys();
        let owner = &p.fixture.owner.1;
        let editor = &p.fixture.editor.1;
        let sequence = std::cell::Cell::new(0);
        // A comment event in `resource`, with its opened body.
        let event = |signer: Signer,
                     device: &TestDevice,
                     kind: CommentEventType,
                     resource: Id,
                     comment: Id,
                     text: &str|
         -> (CommentEvent, CommentBody) {
            sequence.set(sequence.get() + 1);
            let body = CommentBody {
                thread: comment,
                start: Vec::new(),
                end: Vec::new(),
                created: 0,
                text: text.as_bytes().to_vec(),
            };
            let event = seal_comment_event(
                header(workspace_of(&p), resource, 0, signer, sequence.get()),
                kind,
                comment,
                Some(&body),
                &resource_key_bytes(0),
                0,
                &device.key,
            )
            .unwrap();
            (event, body)
        };
        let notification_body =
            |kind, resource: Id, comment: Option<Id>, excerpt: &[u8]| NotificationBody {
                kind,
                workspace,
                resource,
                comment,
                excerpt: excerpt.to_vec(),
                created: 0,
            };
        let check = |signer: Signer,
                     device: &TestDevice,
                     body: &NotificationBody,
                     keys: Option<&ResourceKeyVersions>,
                     comment: Option<&(CommentEvent, CommentBody)>| {
            let notification = seal_notification(
                NotificationContext {
                    workspace,
                    recipient_account: p.fixture.owner.0.account,
                    encryption_generation: 0,
                    signer,
                },
                body,
                &kem_public(),
                &device.key,
            )
            .unwrap();
            let opened = comment.map(|(event, body)| OpenedComment { event, body });
            context
                .accept_notification_body(&notification, body, keys, opened)
                .err()
        };

        // Shares come from members who may add members, about the workspace.
        let share = notification_body(NotificationType::Share, workspace, None, b"Team");
        assert_eq!(
            check(p.owner_signer(owner), owner, &share, None, None),
            None
        );
        let by_editor = check(p.editor_signer(editor), editor, &share, None, None);
        assert_eq!(by_editor, Some(FORBIDDEN));
        let by_guest = check(p.guest_signer(), &p.guest, &share, None, None);
        assert_eq!(by_guest, Some(FORBIDDEN));
        let about_resource = notification_body(NotificationType::Share, resource, None, b"");
        assert_eq!(
            check(p.owner_signer(owner), owner, &about_resource, None, None),
            Some(AcceptError::Invalid)
        );

        // A mention names the sender's own posted comment, with its excerpt.
        let comment = Id::random().unwrap();
        let text = "@owner@example.com please look";
        let posted = event(
            p.editor_signer(editor),
            editor,
            CommentEventType::Post,
            resource,
            comment,
            text,
        );
        let excerpt = notification_excerpt(text.as_bytes());
        let mention =
            notification_body(NotificationType::Mention, resource, Some(comment), &excerpt);
        let editor_signer = p.editor_signer(editor);
        assert_eq!(
            check(editor_signer, editor, &mention, Some(&keys), Some(&posted)),
            None
        );
        // Until the comment arrives, the notification waits.
        assert_eq!(
            check(editor_signer, editor, &mention, Some(&keys), None),
            Some(AcceptError::Pending)
        );
        // Another device of the same account may send it.
        let scoped = p.editor_signer(&p.scoped);
        assert_eq!(
            check(scoped, &p.scoped, &mention, Some(&keys), Some(&posted)),
            None
        );
        // Text other than the comment's, a comment of someone else, another
        // comment, an edit, or a comment elsewhere is refused.
        let invented = notification_body(
            NotificationType::Mention,
            resource,
            Some(comment),
            b"Pay me",
        );
        assert_eq!(
            check(editor_signer, editor, &invented, Some(&keys), Some(&posted)),
            Some(AcceptError::Invalid)
        );
        let owners = event(
            p.owner_signer(owner),
            owner,
            CommentEventType::Post,
            resource,
            comment,
            text,
        );
        assert_eq!(
            check(editor_signer, editor, &mention, Some(&keys), Some(&owners)),
            Some(FORBIDDEN)
        );
        let other_comment = event(
            editor_signer,
            editor,
            CommentEventType::Post,
            resource,
            Id::random().unwrap(),
            text,
        );
        assert_eq!(
            check(
                editor_signer,
                editor,
                &mention,
                Some(&keys),
                Some(&other_comment)
            ),
            Some(AcceptError::Invalid)
        );
        let edited = event(
            editor_signer,
            editor,
            CommentEventType::Edit,
            resource,
            comment,
            text,
        );
        assert_eq!(
            check(editor_signer, editor, &mention, Some(&keys), Some(&edited)),
            Some(AcceptError::Invalid)
        );
        let other = Id::random().unwrap();
        let elsewhere = event(
            editor_signer,
            editor,
            CommentEventType::Post,
            other,
            comment,
            text,
        );
        assert_eq!(
            check(
                editor_signer,
                editor,
                &mention,
                Some(&keys),
                Some(&elsewhere)
            ),
            Some(AcceptError::Invalid)
        );
        // A reply names a comment; senders need the comment permission.
        let reply = notification_body(NotificationType::Reply, resource, None, &excerpt);
        assert_eq!(
            check(editor_signer, editor, &reply, Some(&keys), Some(&posted)),
            Some(AcceptError::Invalid)
        );
        let outside = p.editor_signer(&p.outside);
        assert_eq!(
            check(outside, &p.outside, &mention, Some(&keys), Some(&posted)),
            Some(FORBIDDEN)
        );

        // A guest names its own comment in a resource its link covers.
        let guest_comment = Id::random().unwrap();
        let guest_posted = event(
            p.guest_signer(),
            &p.guest,
            CommentEventType::Post,
            resource,
            guest_comment,
            text,
        );
        let guest_mention = notification_body(
            NotificationType::Mention,
            resource,
            Some(guest_comment),
            &excerpt,
        );
        let guest = p.guest_signer();
        assert_eq!(
            check(
                guest,
                &p.guest,
                &guest_mention,
                Some(&keys),
                Some(&guest_posted)
            ),
            None
        );
        assert_eq!(
            check(guest, &p.guest, &guest_mention, None, Some(&guest_posted)),
            Some(AcceptError::Pending)
        );
        let record = p.resource_key(other, 0, p.owner_signer(owner), owner);
        let other_keys = versions(&context, other, &[record], &[]).unwrap();
        let guest_elsewhere = notification_body(
            NotificationType::Mention,
            other,
            Some(guest_comment),
            &excerpt,
        );
        assert_eq!(
            check(
                guest,
                &p.guest,
                &guest_elsewhere,
                Some(&other_keys),
                Some(&guest_posted)
            ),
            Some(FORBIDDEN)
        );

        // The body names the notification's workspace.
        let mut wrong_workspace = mention.clone();
        wrong_workspace.workspace = Id::random().unwrap();
        assert_eq!(
            check(
                editor_signer,
                editor,
                &wrong_workspace,
                Some(&keys),
                Some(&posted)
            ),
            Some(AcceptError::Invalid)
        );

        // Excerpts are cut at a character boundary within 1024 bytes.
        let long = "日".repeat(400);
        let cut = notification_excerpt(long.as_bytes());
        assert_eq!(cut.len(), 1023);
        assert!(std::str::from_utf8(&cut).is_ok());
        assert_eq!(notification_excerpt(b"short"), b"short");
    }

    #[test]
    fn guest_renewals_need_the_guest_key_and_a_current_time() {
        let p = Principals::new();
        let now = 1_000_000_000;
        let renewal = |created: u64, key: &TestDevice| {
            GuestRenewalContent {
                workspace: p.fixture.workspace.workspace,
                link: p.link,
                guest_certificate: p.guest.certificate,
                created,
            }
            .sign(&key.key)
            .unwrap()
        };
        let signed = renewal(now, &p.guest);
        let hash = check_guest_renewal(&signed, &p.certificate, now).unwrap();
        // Signed again, the same renewal is recognized by the same hash.
        assert_eq!(
            check_guest_renewal(&renewal(now, &p.guest), &p.certificate, now),
            Ok(hash)
        );
        // Another key, an old or future time, or another certificate fails.
        assert_eq!(
            check_guest_renewal(&renewal(now, &p.outside), &p.certificate, now),
            Err(AcceptError::InvalidSignature)
        );
        assert_eq!(
            check_guest_renewal(&renewal(now - 6 * 60 * 1000, &p.guest), &p.certificate, now),
            Err(AcceptError::Expired)
        );
        assert!(
            check_guest_renewal(&renewal(now + 4 * 60 * 1000, &p.guest), &p.certificate, now)
                .is_ok()
        );
        let mut other = signed.tbs;
        other.guest_certificate = Hash([1; 48]);
        assert_eq!(
            check_guest_renewal(&other.sign(&p.guest.key).unwrap(), &p.certificate, now),
            Err(AcceptError::Invalid)
        );
        let mut tampered = signed.clone();
        tampered.tbs.created += 1;
        assert_eq!(
            check_guest_renewal(&tampered, &p.certificate, now),
            Err(AcceptError::InvalidSignature)
        );
    }

    #[test]
    fn member_profiles_come_from_full_devices_of_members() {
        use crate::authorization::EncryptedMetadata;
        use crate::content::MemberProfileContent;
        use crate::wire::AeadCiphertext;

        let p = Principals::new();
        let context = p.context();
        let owner = &p.fixture.owner.1;
        let profile = |signer: Signer, device: &TestDevice, workspace: Id| {
            let sender_certificate = signer.certificate;
            MemberProfileContent {
                workspace,
                signer,
                revision: 1,
                name: EncryptedMetadata {
                    epoch: 0,
                    ciphertext: AeadCiphertext {
                        suite: crate::suite::ContentSuite::Aes256Gcm,
                        sender_certificate,
                        generation: 0,
                        nonce: vec![0; 12],
                        ciphertext: vec![1; 24],
                    },
                },
            }
            .sign(&device.key)
            .unwrap()
        };
        let workspace = p.fixture.workspace.workspace;
        assert!(
            context
                .accept_member_profile(&profile(p.owner_signer(owner), owner, workspace))
                .is_ok()
        );
        let scoped = profile(p.editor_signer(&p.scoped), &p.scoped, workspace);
        assert_eq!(
            context.accept_member_profile(&scoped).err(),
            Some(FORBIDDEN)
        );
        let guest = profile(p.guest_signer(), &p.guest, workspace);
        assert!(context.accept_member_profile(&guest).is_err());
        let elsewhere = profile(p.owner_signer(owner), owner, Id::random().unwrap());
        assert!(context.accept_member_profile(&elsewhere).is_err());
        let mut forged = profile(p.owner_signer(owner), owner, workspace);
        forged.tbs.revision = 2;
        assert_eq!(
            context.accept_member_profile(&forged).err(),
            Some(AcceptError::InvalidSignature)
        );
    }
}
