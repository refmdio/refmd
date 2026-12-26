//! Zero-dependency binary checkpoint serialization and deserialization for
//! [`AccountView`] and [`FederatedWorkspaceView`].
//!
//! Server scope processes persist their verified in-memory views as binary
//! checkpoints in `scope_checkpoints` so cold wakes restore in `O(1)` without
//! re-verifying historical ML-DSA-87 signatures, while overlaying fresh
//! [`AccountLog`]s to enforce any device revocations, key rotations, or
//! `home_server` updates that occurred while a workspace scope was idle.

mod account;
mod codec;
mod v1;
mod v2;

use crate::account::AccountLog;
use crate::federation::FederatedWorkspaceView;
use crate::wire::{Decode, Encode, Error, Hash, Id, Writer};

use codec::{
    open_reader, read_bool, read_btreemap, read_btreeset, read_opt, write_bool, write_btreemap,
    write_btreeset, write_header, write_opt,
};
use v1::{
    read_legacy_v1_view, read_sequences_map, read_verified_directory, write_legacy_v1_view,
    write_sequences_map, write_verified_directory,
};
use v2::{
    read_authorization_dag, read_resolved_state, read_resource_key_dag, write_authorization_dag,
    write_resolved_state, write_resource_key_dag,
};

/// 8-byte magic header identifying an [`AccountView`](crate::sync::AccountView) checkpoint.
pub const ACCOUNT_CHECKPOINT_MAGIC: [u8; 8] = *b"RFMDACP\0";

/// 8-byte magic header identifying a [`FederatedWorkspaceView`] checkpoint.
pub const WORKSPACE_CHECKPOINT_MAGIC: [u8; 8] = *b"RFMDWCP\0";

/// Binary format version for view checkpoints. Bump whenever any field layout
/// in this module changes so servers transparently fall back to full replay.
pub const CHECKPOINT_FORMAT_VERSION: u32 = 1;

/// Maximum serialized checkpoint size accepted on decode (256 MiB).
pub const MAX_CHECKPOINT_BYTES: usize = 256 * 1024 * 1024;
impl FederatedWorkspaceView {
    /// Serializes this verified workspace view into a self-describing binary
    /// checkpoint (`RFMDWCP\0`, version [`CHECKPOINT_FORMAT_VERSION`]).
    pub fn to_checkpoint_bytes(&self) -> Vec<u8> {
        let mut writer = Writer::default();
        write_header(&mut writer, &WORKSPACE_CHECKPOINT_MAGIC);
        let ws = self.dag.workspace;
        write_authorization_dag(&mut writer, &self.dag);
        write_resolved_state(&mut writer, &self.current_state);
        write_verified_directory(&mut writer, &self.directory, ws);
        write_opt(&mut writer, self.legacy_v1.as_ref(), |w, legacy| {
            write_legacy_v1_view(w, legacy, ws);
        });
        write_btreemap(
            &mut writer,
            &self.resource_dags,
            |w, k| k.encode(w),
            write_resource_key_dag,
        );
        write_btreemap(
            &mut writer,
            &self.legacy_resource_key_checks,
            |w, (res, ver)| {
                res.encode(w);
                w.u64(*ver);
            },
            |w, check| check.encode(w),
        );
        write_sequences_map(&mut writer, &self.sequences);
        write_bool(&mut writer, self.track_sequences);
        write_bool(&mut writer, self.excerpts);
        write_btreeset(&mut writer, &self.purged_resources, |w, id| id.encode(w));
        write_btreemap(
            &mut writer,
            &self.trash_events,
            |w, res| res.encode(w),
            |w, set| write_btreeset(w, set, |w2, h| h.encode(w2)),
        );
        write_btreemap(
            &mut writer,
            &self.trash_event_heads,
            |w, res| res.encode(w),
            |w, set| write_btreeset(w, set, |w2, h| h.encode(w2)),
        );
        writer.into_bytes()
    }

    /// Restores a [`FederatedWorkspaceView`] from binary checkpoint bytes in
    /// `O(1)` steady-state time without re-verifying historical ML-DSA-87
    /// signatures, and overlays any newer [`AccountLog`]s in `fresh_accounts`
    /// so device revocations, encryption key rotations, and `home_server`
    /// changes on idle-stopped workspaces take immediate cryptographic effect.
    pub fn from_checkpoint_bytes(
        expected_workspace: Id,
        bytes: &[u8],
        fresh_accounts: &[AccountLog],
    ) -> Result<Self, Error> {
        let mut reader = open_reader(bytes, &WORKSPACE_CHECKPOINT_MAGIC)?;
        let mut dag = read_authorization_dag(&mut reader, expected_workspace)?;
        let current_state = read_resolved_state(&mut reader, expected_workspace, &dag)?;
        dag.cache.insert(
            current_state.frontier.frontier_hash(),
            current_state.clone(),
        );
        let directory = read_verified_directory(&mut reader, expected_workspace)?;
        let legacy_v1 = read_opt(&mut reader, |r| read_legacy_v1_view(r, expected_workspace))?;
        let resource_dags = read_btreemap(
            &mut reader,
            16 + 4 + 4 + 4,
            Id::decode,
            read_resource_key_dag,
        )?;
        let legacy_resource_key_checks = read_btreemap(
            &mut reader,
            16 + 8 + 48,
            |r| Ok((Id::decode(r)?, r.u64()?)),
            Hash::decode,
        )?;
        let sequences = read_sequences_map(&mut reader)?;
        let track_sequences = read_bool(&mut reader)?;
        let excerpts = read_bool(&mut reader)?;
        let purged_resources = read_btreeset(&mut reader, 16, Id::decode)?;
        let trash_events = read_btreemap(&mut reader, 16 + 4, Id::decode, |r| {
            read_btreeset(r, 48, Hash::decode)
        })?;
        let trash_event_heads = read_btreemap(&mut reader, 16 + 4, Id::decode, |r| {
            read_btreeset(r, 48, Hash::decode)
        })?;
        reader.finish()?;

        let mut view = Self {
            dag,
            current_state,
            directory,
            legacy_v1,
            resource_dags,
            legacy_resource_key_checks,
            sequences,
            track_sequences,
            excerpts,
            purged_resources,
            trash_events,
            trash_event_heads,
        };

        for fresh_log in fresh_accounts {
            let needs_update = view
                .directory
                .accounts
                .get(&fresh_log.account())
                .is_none_or(|old_log| old_log.sequence() < fresh_log.sequence());
            if needs_update {
                view.update_account(fresh_log.clone());
            }
        }

        Ok(view)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;
    use crate::account::{
        AccountRecordBody, DeviceKind, HomeServerRecord, KeyRecord, RecoveryBackup,
        RecoveryBackupContext, ScopeEntry,
    };
    use crate::authorization::{
        ChangeMemberRole, CreateShareLink, KeyReplacementReason, Operation, Permission,
        Permissions, ReplaceWorkspaceKey, SetAuditKey, ShareLevel, authorization_entry_hash,
    };
    use crate::federation::{
        AcceptInvite, AddMemberV2, AuditKeyIdContext, AuthorizationEntryContentV2,
        AuthorizationRefV2, ChainedKey, ContentHeaderV2, CoveredAccountSequence, CreateShareLinkV2,
        CreateWorkspaceV2, EncryptedMetadataV2, FederatedInviteContent, InviteAcceptanceContent,
        KeyReplacementReasonV2, LinkKeyItemV2, LinkKeysContentV2, OperationV2,
        ReplaceWorkspaceKeyV2, ResourceKeysV2, ResourcePurgeTombstoneContent,
        ResourceTrashEventContent, RoleDefinitionV2, SetAuditKeyV2, SignerV2, TrashAction,
        WorkspaceKeyContextId, WorkspaceKeyIdContext, WorkspaceSettingsV2, audit_key_id,
        authorization_entry_hash_v2, build_resource_key_item_v2, derive_role_id,
        federated_invite_hash, seal_update_batch_v2, sign_federated_invite, sign_invite_acceptance,
        workspace_key_id, workspace_metadata_key_v2,
    };
    use crate::keys::{
        GuestCertificateContent, LinkKeyInput, NewResourceKey, NewResourceKeys,
        guest_certificate_hash, wrap_link_keys,
    };
    use crate::sync::AccountView;
    use crate::sync::{AnyObject, Rejection, Submission};
    use crate::testing::{CloneKey, TestAccount, Workspace, kem_public, metadata, signing_key};
    use crate::wire::SignaturePublicKey;
    use crate::wire::label::{aead, hpke as hpke_label, signature as sig_label};
    use crate::wire::ops::{encrypt_v2, seal, signed};
    use crate::wire::{AuthorizationRef, Signer};

    fn meta_v2(
        ws: Id,
        wk_id: Hash,
        wk: &[u8; 32],
        cert: Hash,
        generation: u32,
    ) -> EncryptedMetadataV2 {
        let ctx = WorkspaceKeyContextId {
            workspace: ws,
            workspace_key_id: wk_id,
        };
        let key = workspace_metadata_key_v2(wk, &ctx).unwrap();
        EncryptedMetadataV2 {
            workspace_key_id: wk_id,
            ciphertext: encrypt_v2(
                key.as_slice(),
                aead::WORKSPACE_METADATA_V2,
                &ctx,
                b"meta",
                &cert,
                generation,
            )
            .unwrap(),
        }
    }

    #[test]
    fn account_view_checkpoint_round_trips_empty_and_populated_states() {
        let acct_id = Id([0x11; 16]);
        let empty = AccountView::new(acct_id);
        let empty_bytes = empty.to_checkpoint_bytes();
        assert_eq!(
            &empty_bytes[..8],
            &ACCOUNT_CHECKPOINT_MAGIC,
            "account checkpoint carries RFMDACP\\0 magic"
        );
        let restored_empty = AccountView::from_checkpoint_bytes(acct_id, &empty_bytes).unwrap();
        assert_eq!(restored_empty, empty);

        // Wrong expected account ID is rejected.
        assert_eq!(
            AccountView::from_checkpoint_bytes(Id([0x22; 16]), &empty_bytes),
            Err(Error::InvalidValue)
        );

        // Build a rich AccountView with full + restricted devices, revocation,
        // authority rotation, encryption key, recovery key, home_server, and
        // recovery backup sequence.
        let mut acct = TestAccount::new();
        let full_dev1 = acct.device(DeviceKind::Full);
        let _full_dev2 = acct.device(DeviceKind::Full);
        let _restricted = acct.device(DeviceKind::Restricted(vec![ScopeEntry {
            workspace: Id([0xaa; 16]),
            resource: Some(Id([0xbb; 16])),
            permissions: Permissions::of(&[Permission::Edit, Permission::Comment]),
        }]));
        acct.revoke(&full_dev1);

        let enc_kem = kem_public();
        let rec_kem = kem_public();
        let cert_sk = acct.certification.clone_key();
        acct.push(
            &cert_sk,
            sig_label::ACCOUNT_ENCRYPTION_KEY,
            AccountRecordBody::AccountEncryptionKey(KeyRecord {
                generation: 0,
                key: enc_kem,
            }),
        );
        acct.push(
            &cert_sk,
            sig_label::RECOVERY_KEY,
            AccountRecordBody::RecoveryKey(KeyRecord {
                generation: 0,
                key: rec_kem.clone(),
            }),
        );
        acct.push(
            &cert_sk,
            sig_label::HOME_SERVER,
            AccountRecordBody::HomeServer(HomeServerRecord {
                server_name: b"alpha.example.com".to_vec(),
            }),
        );

        let mut view = AccountView::new(acct.account);
        let objects: Vec<_> = acct
            .records
            .iter()
            .map(|r| AnyObject::AccountRecord(r.clone()).to_object())
            .collect();
        view.apply(&Submission { objects }).unwrap();

        let backup_ctx = RecoveryBackupContext {
            account: acct.account,
            recovery_generation: 0,
            backup_sequence: 7,
        };
        let backup = RecoveryBackup {
            context: backup_ctx,
            ciphertext: seal(
                &rec_kem.0,
                hpke_label::RECOVERY_BACKUP,
                &backup_ctx,
                b"secret",
            )
            .unwrap(),
        };
        view.apply(&Submission {
            objects: vec![AnyObject::RecoveryBackup(backup).to_object()],
        })
        .unwrap();

        let cp = view.to_checkpoint_bytes();
        let restored = AccountView::from_checkpoint_bytes(acct.account, &cp).unwrap();
        assert_eq!(restored, view);
        assert_eq!(
            restored.log().unwrap().home_server(),
            Some("alpha.example.com")
        );
    }

    #[test]
    fn native_v2_workspace_checkpoint_round_trips_multi_thousand_resource_keys_guests_and_trash() {
        let mut owner = TestAccount::new();
        let owner_dev = owner.device(DeviceKind::Full);
        let mut member = TestAccount::new();
        let member_dev = member.device(DeviceKind::Full);
        let mut invitee = TestAccount::new();
        let invitee_dev = invitee.device(DeviceKind::Full);

        let ws = Id([0x31; 16]);
        let wk0 = [0x41; 32];
        let wk0_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace: ws,
                auth_parents: vec![],
                key_parents: vec![],
                author_certificate: owner_dev.certificate,
            },
            &wk0,
        );
        let salt = [0x77; 16];
        let editor_role = derive_role_id(ws, owner.account, owner_dev.certificate, salt);
        let editor_perms = Permissions::of(&[
            Permission::Edit,
            Permission::Delete,
            Permission::Purge,
            Permission::Comment,
            Permission::Share,
            Permission::ManageSharing,
        ]);

        let create = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![],
                auth_parents: vec![],
                created: 1_000,
                author_account: owner.account,
                author_certificate: owner_dev.certificate,
                author_account_sequence: owner.sequence(),
                operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                    owner_fingerprint: owner.fingerprint(),
                    roles: vec![RoleDefinitionV2 {
                        role: editor_role,
                        salt,
                        permissions: editor_perms,
                        name: meta_v2(ws, wk0_id, &wk0, owner_dev.certificate, 0),
                    }],
                    settings: WorkspaceSettingsV2 {
                        trash_retention_days: 30,
                        history_retention_days: 90,
                        private_settings: meta_v2(ws, wk0_id, &wk0, owner_dev.certificate, 1),
                    },
                    key_id: wk0_id,
                }),
            },
        )
        .unwrap();
        let h0 = authorization_entry_hash_v2(&create);

        let accounts = BTreeMap::from([
            (owner.account, owner.log()),
            (member.account, member.log()),
            (invitee.account, invitee.log()),
        ]);
        let mut view = FederatedWorkspaceView::create_v2(&create, accounts).unwrap();

        // AddMember + AcceptInvite + SetAuditKey + CreateShareLink.
        let add_member = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![h0],
                auth_parents: vec![h0],
                created: 2_000,
                author_account: owner.account,
                author_certificate: owner_dev.certificate,
                author_account_sequence: owner.sequence(),
                operation: OperationV2::AddMember(AddMemberV2 {
                    account: member.account,
                    identity_fingerprint: member.fingerprint(),
                    role: editor_role,
                    home_server: Some(b"beta.example.com".to_vec()),
                    address: None,
                }),
            },
        )
        .unwrap();
        let h1 = authorization_entry_hash_v2(&add_member);

        let invite = sign_federated_invite(
            FederatedInviteContent {
                workspace: ws,
                invite_id: Id([0x55; 16]),
                inviter_account: owner.account,
                invitee_account: invitee.account,
                invitee_fingerprint: invitee.fingerprint(),
                invitee_home_server: Some(b"gamma.example.com".to_vec()),
                role: editor_role,
                created: 2_500,
                expires: 10_000,
                signer: SignerV2 {
                    certificate: owner_dev.certificate,
                    account_sequence: owner.sequence(),
                    authorization: AuthorizationRefV2::single(h1),
                },
                preview: None,
            },
            &owner_dev.key,
        )
        .unwrap();
        let inv_hash = federated_invite_hash(&invite);
        let acceptance = sign_invite_acceptance(
            InviteAcceptanceContent {
                invite_hash: inv_hash,
                workspace: ws,
                invitee_account: invitee.account,
                invitee_certificate: invitee_dev.certificate,
                invitee_account_sequence: invitee.sequence(),
                created: 3_000,
            },
            &invitee_dev.key,
        )
        .unwrap();
        let accept_entry = signed(
            &invitee_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![h1],
                auth_parents: vec![h1],
                created: 3_000,
                author_account: invitee.account,
                author_certificate: invitee_dev.certificate,
                author_account_sequence: invitee.sequence(),
                operation: OperationV2::AcceptInvite(Box::new(AcceptInvite { invite, acceptance })),
            },
        )
        .unwrap();
        let h2 = authorization_entry_hash_v2(&accept_entry);

        let audit_kem = kem_public();
        let ak_id = audit_key_id(
            &AuditKeyIdContext {
                workspace: ws,
                auth_parents: vec![h2],
                key_parents: vec![],
                author_certificate: owner_dev.certificate,
            },
            &audit_kem,
        );
        let set_audit = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![h2],
                auth_parents: vec![h2],
                created: 3_500,
                author_account: owner.account,
                author_certificate: owner_dev.certificate,
                author_account_sequence: owner.sequence(),
                operation: OperationV2::SetAuditKey(SetAuditKeyV2 {
                    key_id: ak_id,
                    key_parents: vec![],
                    key: audit_kem,
                }),
            },
        )
        .unwrap();
        let h3 = authorization_entry_hash_v2(&set_audit);

        let shared_res = Id([0x80; 16]);
        let link_id = Id([0x81; 16]);
        let grant_sk = signing_key();
        let create_link = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![h3],
                auth_parents: vec![h3],
                created: 4_000,
                author_account: owner.account,
                author_certificate: owner_dev.certificate,
                author_account_sequence: owner.sequence(),
                operation: OperationV2::CreateShareLink(CreateShareLinkV2 {
                    link: link_id,
                    resource: shared_res,
                    level: ShareLevel::Edit,
                    expires: Some(99_000),
                    guest_limit: Some(5),
                    grant_key: SignaturePublicKey(grant_sk.verifying_key()),
                    access_token: Hash([0x99; 48]),
                    invitee_name: None,
                }),
            },
        )
        .unwrap();
        let h4 = authorization_entry_hash_v2(&create_link);

        let guest_sk = signing_key();
        let guest_cert = GuestCertificateContent {
            workspace: ws,
            link: link_id,
            guest: Id([0x82; 16]),
            signing_key: SignaturePublicKey(guest_sk.verifying_key()),
            encryption_key: kem_public(),
            level: ShareLevel::Edit,
            expires: Some(50_000),
        }
        .sign(&grant_sk)
        .unwrap();
        let guest_hash = guest_certificate_hash(&guest_cert);

        // Admit 2,500 resource keys across multiple batches + chained key + poisoned key.
        let signer = SignerV2 {
            certificate: member_dev.certificate,
            account_sequence: member.sequence(),
            authorization: AuthorizationRefV2::single(h4),
        };
        let mut stored_objects = vec![
            AnyObject::AuthorizationEntryV2(add_member).to_object(),
            AnyObject::AuthorizationEntryV2(accept_entry).to_object(),
            AnyObject::AuthorizationEntryV2(set_audit).to_object(),
            AnyObject::AuthorizationEntryV2(create_link).to_object(),
            AnyObject::GuestCertificate(guest_cert).to_object(),
        ];

        let mut shared_rk0_id = Hash::ZERO;
        let rk_secret = [0x61; 32];
        for chunk_idx in 0..25u32 {
            let mut items = Vec::with_capacity(100);
            for offset in 0..100u32 {
                let idx = chunk_idx * 100 + offset;
                let res = if idx == 0 {
                    shared_res
                } else {
                    let mut bytes = [0u8; 16];
                    bytes[..4].copy_from_slice(&idx.to_be_bytes());
                    bytes[15] = 0xee;
                    Id(bytes)
                };
                let item = build_resource_key_item_v2(
                    ws,
                    res,
                    wk0_id,
                    &wk0,
                    &rk_secret,
                    &[],
                    &member_dev.certificate,
                    idx,
                    0,
                )
                .unwrap();
                if idx == 0 {
                    shared_rk0_id = item.key_id;
                }
                items.push(item);
            }
            let rk_batch =
                ResourceKeysV2::sign(ws, wk0_id, signer.clone(), items, &member_dev.key).unwrap();
            stored_objects.push(AnyObject::ResourceKeysV2(rk_batch).to_object());
        }

        // Chain a second resource key on `shared_res`, wrap for `link_id`, plus
        // trash + restore events, purge tombstone on another resource, and content update.
        let rk2_secret = [0x62; 32];
        let chained_item = build_resource_key_item_v2(
            ws,
            shared_res,
            wk0_id,
            &wk0,
            &rk2_secret,
            &[(shared_rk0_id, &rk_secret)],
            &owner_dev.certificate,
            5_000,
            0,
        )
        .unwrap();
        let shared_rk1_id = chained_item.key_id;
        let owner_signer = SignerV2 {
            certificate: owner_dev.certificate,
            account_sequence: owner.sequence(),
            authorization: AuthorizationRefV2::single(h4),
        };
        let chained_batch = ResourceKeysV2::sign(
            ws,
            wk0_id,
            owner_signer.clone(),
            vec![chained_item],
            &owner_dev.key,
        )
        .unwrap();
        stored_objects.push(AnyObject::ResourceKeysV2(chained_batch).to_object());

        let link_keys = signed(
            &owner_dev.key,
            sig_label::LINK_KEY_V2,
            LinkKeysContentV2 {
                workspace: ws,
                link: link_id,
                signer: owner_signer.clone(),
                items: vec![LinkKeyItemV2 {
                    resource: shared_res,
                    resource_key_id: shared_rk1_id,
                    wrapped: meta_v2(ws, wk0_id, &wk0, owner_dev.certificate, 9).ciphertext,
                }],
            },
        )
        .unwrap();
        stored_objects.push(AnyObject::LinkKeysV2(link_keys).to_object());

        let trash_ev1 = signed(
            &member_dev.key,
            sig_label::RESOURCE_TRASH,
            ResourceTrashEventContent {
                workspace: ws,
                resource: shared_res,
                action: TrashAction::Trash,
                parents: vec![],
                created: 6_000,
                signer: signer.clone(),
            },
        )
        .unwrap();
        let trash_obj1 = AnyObject::ResourceTrashEvent(trash_ev1).to_object();
        let trash_h1 = Hash(crate::suite::hash::sha384(&[&crate::wire::encode(
            &trash_obj1,
        )]));
        let trash_ev2 = signed(
            &member_dev.key,
            sig_label::RESOURCE_TRASH,
            ResourceTrashEventContent {
                workspace: ws,
                resource: shared_res,
                action: TrashAction::Restore,
                parents: vec![trash_h1],
                created: 6_100,
                signer: signer.clone(),
            },
        )
        .unwrap();
        stored_objects.push(trash_obj1);
        stored_objects.push(AnyObject::ResourceTrashEvent(trash_ev2).to_object());

        let purged_res = Id([0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xee]);
        let purge = signed(
            &owner_dev.key,
            sig_label::RESOURCE_PURGE,
            ResourcePurgeTombstoneContent {
                workspace: ws,
                resource: purged_res,
                created: 7_000,
                signer: owner_signer.clone(),
            },
        )
        .unwrap();
        stored_objects.push(AnyObject::ResourcePurgeTombstone(purge).to_object());

        let update = seal_update_batch_v2(
            ContentHeaderV2 {
                workspace: ws,
                resource: shared_res,
                resource_key_id: shared_rk1_id,
                signer,
                sequence: 1,
            },
            b"hello checkpoint",
            &rk2_secret,
            &member_dev.key,
            0,
        )
        .unwrap();
        stored_objects.push(AnyObject::UpdateBatchV2(update).to_object());

        view.replay_stored_objects(&stored_objects).unwrap();

        // Poison one resource key to verify poisoned-set round-trip.
        let poisoned_res = Id([0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xee]);
        let poisoned_kid = *view
            .active_resource_key_ids(&poisoned_res)
            .iter()
            .next()
            .unwrap();
        view.mark_resource_key_poisoned(&poisoned_res, poisoned_kid);
        assert!(view.active_resource_key_ids(&poisoned_res).is_empty());

        let cp = view.to_checkpoint_bytes();
        assert_eq!(&cp[..8], &WORKSPACE_CHECKPOINT_MAGIC);

        let restored = FederatedWorkspaceView::from_checkpoint_bytes(ws, &cp, &[]).unwrap();
        assert_eq!(restored.dag.workspace, view.dag.workspace);
        assert_eq!(restored.dag.root, view.dag.root);
        assert_eq!(restored.dag.nodes, view.dag.nodes);
        assert_eq!(restored.dag.children, view.dag.children);
        assert_eq!(restored.dag.legacy_sequences, view.dag.legacy_sequences);
        assert_eq!(restored.dag.v2_upgrade_cutoff, view.dag.v2_upgrade_cutoff);
        assert!(
            restored
                .dag
                .cache
                .contains_key(&restored.current_state.frontier.frontier_hash()),
            "frontier cache is pre-seeded on decode"
        );
        assert_eq!(restored.current_state, view.current_state);
        assert_eq!(restored.directory, view.directory);
        assert!(restored.directory.guests.contains_key(&guest_hash));
        assert_eq!(restored.legacy_v1, None);
        assert_eq!(restored.resource_dags.len(), 2_500);
        assert_eq!(restored.resource_dags, view.resource_dags);
        assert_eq!(restored.sequences, view.sequences);
        assert_eq!(restored.purged_resources, BTreeSet::from([purged_res]));
        assert_eq!(restored.trash_events, view.trash_events);
        assert_eq!(restored.trash_event_heads, view.trash_event_heads);
    }

    #[test]
    fn legacy_v1_and_upgraded_v1_to_v2_workspace_checkpoints_preserve_shared_batches_and_state() {
        let mut owner = TestAccount::new();
        let owner_dev = owner.device(DeviceKind::Full);
        let mut member = TestAccount::new();
        let member_dev = member.device(DeviceKind::Full);

        let (mut ws_fixture, mut auth_log) = Workspace::create(&owner, &owner_dev);
        ws_fixture
            .add(
                &mut auth_log,
                &owner,
                &owner_dev,
                &member,
                ws_fixture.editor,
            )
            .unwrap();
        let ws = ws_fixture.workspace;

        let link_id = Id([0x51; 16]);
        let res1 = Id([0x61; 16]);
        let res2 = Id([0x62; 16]);
        let grant_sk = signing_key();
        let link_entry = ws_fixture.entry(
            &owner,
            &owner_dev,
            Operation::CreateShareLink(CreateShareLink {
                link: link_id,
                resource: res1,
                level: ShareLevel::Comment,
                expires: None,
                guest_limit: Some(10),
                grant_key: SignaturePublicKey(grant_sk.verifying_key()),
                access_token: Hash([0x33; 48]),
                invitee_name: None,
            }),
        );
        ws_fixture.apply(&mut auth_log, link_entry).unwrap();

        let rot_entry = ws_fixture.entry(
            &owner,
            &owner_dev,
            Operation::ReplaceWorkspaceKey(ReplaceWorkspaceKey {
                epoch: 1,
                reason: KeyReplacementReason::Manual,
                key_check: Hash([0x44; 48]),
                previous_key: metadata().ciphertext,
            }),
        );
        ws_fixture.apply(&mut auth_log, rot_entry).unwrap();

        let audit_entry = ws_fixture.entry(
            &owner,
            &owner_dev,
            Operation::SetAuditKey(SetAuditKey {
                generation: 0,
                key: kem_public(),
            }),
        );
        ws_fixture.apply(&mut auth_log, audit_entry).unwrap();

        let accounts =
            BTreeMap::from([(owner.account, owner.log()), (member.account, member.log())]);
        let mut view =
            FederatedWorkspaceView::create_legacy_v1(&ws_fixture.entries[0], accounts).unwrap();
        for e in &ws_fixture.entries[1..] {
            view.replay_object(&AnyObject::AuthorizationEntry(e.clone()).to_object())
                .unwrap();
        }

        let last_entry = ws_fixture.entries.last().unwrap();
        let v1_signer = Signer {
            certificate: member_dev.certificate,
            account_sequence: member.sequence(),
            authorization: AuthorizationRef {
                sequence: last_entry.tbs.sequence,
                entry: authorization_entry_hash(last_entry),
            },
        };
        let wk1 = [0x91; 32];
        let rk1 = [0xa1; 32];
        let rk2 = [0xa2; 32];
        let multi_batch = NewResourceKeys {
            workspace: ws,
            epoch: 1,
            workspace_key: &wk1,
            signer: v1_signer,
            keys: vec![
                NewResourceKey {
                    resource: res1,
                    version: 0,
                    key: &rk1,
                    previous: None,
                },
                NewResourceKey {
                    resource: res2,
                    version: 0,
                    key: &rk2,
                    previous: None,
                },
            ],
            wrap_generation: 0,
            chain_generation: 0,
        }
        .sign(&member_dev.key)
        .unwrap();
        view.replay_object(&AnyObject::ResourceKeys(multi_batch).to_object())
            .unwrap();

        let link_wrap = wrap_link_keys(
            ws,
            link_id,
            &[LinkKeyInput {
                resource: res1,
                version: 0,
                key: &rk1,
            }],
            &[0xb1; 32],
            v1_signer,
            0,
            &member_dev.key,
        )
        .unwrap();
        view.replay_object(&AnyObject::LinkKeys(link_wrap).to_object())
            .unwrap();

        let guest_cert = GuestCertificateContent {
            workspace: ws,
            link: link_id,
            guest: Id([0x71; 16]),
            signing_key: SignaturePublicKey(signing_key().verifying_key()),
            encryption_key: kem_public(),
            level: ShareLevel::Comment,
            expires: None,
        }
        .sign(&grant_sk)
        .unwrap();
        view.replay_object(&AnyObject::GuestCertificate(guest_cert).to_object())
            .unwrap();

        assert_eq!(
            view.frozen_legacy_v1().unwrap().batch_header_count(),
            1,
            "two resources from one batch share a single Arc<ResourceKeyBatch>"
        );

        // Pure legacy v1 round-trip.
        let v1_cp = view.to_checkpoint_bytes();
        let v1_restored = FederatedWorkspaceView::from_checkpoint_bytes(ws, &v1_cp, &[])
            .expect("v1 checkpoint decodes");
        assert!(!v1_restored.is_v2());
        assert_eq!(
            v1_restored.frozen_legacy_v1().unwrap().batch_header_count(),
            1,
            "batch table deduplication preserves Arc<ResourceKeyBatch> sharing"
        );
        assert_eq!(v1_restored.frozen_legacy_v1(), view.frozen_legacy_v1());
        assert_eq!(v1_restored.current_state, view.current_state);
        assert_eq!(
            v1_restored.legacy_resource_key_checks,
            view.legacy_resource_key_checks
        );

        // Now cross the one-way v1 -> v2 `ProtocolUpgrade` ratchet and round-trip again.
        let v1_tip = authorization_entry_hash(last_entry);
        let wk_v2 = [0xc2; 32];
        let wk_v2_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace: ws,
                auth_parents: vec![v1_tip],
                key_parents: vec![Hash([0x44; 48])],
                author_certificate: owner_dev.certificate,
            },
            &wk_v2,
        );
        let mut covered_accounts = vec![
            CoveredAccountSequence {
                account: owner.account,
                sequence: owner.sequence(),
            },
            CoveredAccountSequence {
                account: member.account,
                sequence: member.sequence(),
            },
        ];
        covered_accounts.sort();
        let upgrade = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![v1_tip],
                auth_parents: vec![v1_tip],
                created: 10_000,
                author_account: owner.account,
                author_certificate: owner_dev.certificate,
                author_account_sequence: owner.sequence(),
                operation: OperationV2::ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2 {
                    reason: KeyReplacementReasonV2::ProtocolUpgrade,
                    key_id: wk_v2_id,
                    key_parents: vec![Hash([0x44; 48])],
                    covered_accounts,
                    previous_keys: vec![ChainedKey {
                        key_id: Hash([0x44; 48]),
                        ciphertext: meta_v2(ws, wk_v2_id, &wk_v2, owner_dev.certificate, 0)
                            .ciphertext,
                    }],
                }),
            },
        )
        .unwrap();
        let mut upgraded = v1_restored;
        upgraded
            .replay_object(&AnyObject::AuthorizationEntryV2(upgrade).to_object())
            .unwrap();
        assert!(upgraded.is_v2());
        assert!(upgraded.has_legacy_v1_entries());

        let up_cp = upgraded.to_checkpoint_bytes();
        let up_restored = FederatedWorkspaceView::from_checkpoint_bytes(ws, &up_cp, &[]).unwrap();
        assert!(up_restored.is_v2());
        assert!(up_restored.has_legacy_v1_entries());
        assert_eq!(up_restored.current_state, upgraded.current_state);
        assert_eq!(up_restored.frozen_legacy_v1(), upgraded.frozen_legacy_v1());

        // Further v1 writes remain blocked after restoring the upgraded checkpoint.
        let forbidden_v1 = ws_fixture.entry(
            &owner,
            &owner_dev,
            Operation::ChangeMemberRole(ChangeMemberRole {
                account: member.account,
                role: ws_fixture.viewer,
            }),
        );
        let mut check_view = up_restored;
        assert_eq!(
            check_view.replay_object(&AnyObject::AuthorizationEntry(forbidden_v1).to_object()),
            Err(Rejection::Invalid)
        );
    }

    #[test]
    fn fresh_accounts_overlay_enforces_idle_device_revocation_immediately_on_wake() {
        let mut owner = TestAccount::new();
        let owner_dev = owner.device(DeviceKind::Full);
        let mut member = TestAccount::new();
        let compromised_dev = member.device(DeviceKind::Full);
        let _clean_dev = member.device(DeviceKind::Full);

        let ws = Id([0xd1; 16]);
        let wk0 = [0xd2; 32];
        let wk0_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace: ws,
                auth_parents: vec![],
                key_parents: vec![],
                author_certificate: owner_dev.certificate,
            },
            &wk0,
        );
        let create = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![],
                auth_parents: vec![],
                created: 1_000,
                author_account: owner.account,
                author_certificate: owner_dev.certificate,
                author_account_sequence: owner.sequence(),
                operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                    owner_fingerprint: owner.fingerprint(),
                    roles: vec![],
                    settings: WorkspaceSettingsV2 {
                        trash_retention_days: 30,
                        history_retention_days: 30,
                        private_settings: meta_v2(ws, wk0_id, &wk0, owner_dev.certificate, 0),
                    },
                    key_id: wk0_id,
                }),
            },
        )
        .unwrap();
        let h0 = authorization_entry_hash_v2(&create);

        let mut view = FederatedWorkspaceView::create_v2(
            &create,
            BTreeMap::from([(owner.account, owner.log()), (member.account, member.log())]),
        )
        .unwrap();

        let add_member = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![h0],
                auth_parents: vec![h0],
                created: 2_000,
                author_account: owner.account,
                author_certificate: owner_dev.certificate,
                author_account_sequence: owner.sequence(),
                operation: OperationV2::AddMember(AddMemberV2 {
                    account: member.account,
                    identity_fingerprint: member.fingerprint(),
                    role: Id::OWNER_ROLE,
                    home_server: None,
                    address: None,
                }),
            },
        )
        .unwrap();
        let h1 = authorization_entry_hash_v2(&add_member);
        view.replay_object(&AnyObject::AuthorizationEntryV2(add_member).to_object())
            .unwrap();
        assert!(!view.current_state().needs_key_replacement);

        // Workspace checkpoints and goes idle.
        let cp = view.to_checkpoint_bytes();

        // Pre-revocation: compromised_dev signs an entry at its old account_sequence
        // BEFORE member revokes compromised_dev on their `:account` scope, AND
        // attempts to sign a post-revocation entry referencing the new sequence.
        let pre_revocation_seq = member.sequence();
        member.revoke(&compromised_dev);
        let cert_sk = member.certification.clone_key();
        member.push(
            &cert_sk,
            sig_label::HOME_SERVER,
            AccountRecordBody::HomeServer(HomeServerRecord {
                server_name: b"member.example.org".to_vec(),
            }),
        );
        let fresh_member_log = member.log();
        assert!(fresh_member_log.sequence() > pre_revocation_seq);

        // Wake from checkpoint passing `fresh_accounts`.
        let mut woke = FederatedWorkspaceView::from_checkpoint_bytes(
            ws,
            &cp,
            std::slice::from_ref(&fresh_member_log),
        )
        .unwrap();

        // 1. Key replacement requirement & participating_servers reflect the fresh log immediately!
        assert!(
            woke.current_state().needs_key_replacement,
            "member device revocation while idle triggers needs_key_replacement on wake"
        );
        assert!(
            woke.participating_servers().contains("member.example.org"),
            "home_server update while idle is reflected immediately on wake"
        );

        // 2. Compromised device attempting to submit an authorization entry at the
        // current account sequence is rejected with Forbidden!
        let forged_entry = signed(
            &compromised_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![h1],
                auth_parents: vec![h1],
                created: 5_000,
                author_account: member.account,
                author_certificate: compromised_dev.certificate,
                author_account_sequence: fresh_member_log.sequence(),
                operation: OperationV2::DeleteWorkspace,
            },
        )
        .unwrap();
        assert_eq!(
            woke.apply(&Submission {
                objects: vec![AnyObject::AuthorizationEntryV2(forged_entry).to_object()],
            }),
            Err((0, Rejection::Forbidden))
        );
    }

    #[test]
    fn corrupt_truncated_wrong_id_and_oversized_length_checkpoints_are_rejected() {
        let mut owner = TestAccount::new();
        let owner_dev = owner.device(DeviceKind::Full);
        let ws = Id([0xe1; 16]);
        let wk0 = [0xe2; 32];
        let wk0_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace: ws,
                auth_parents: vec![],
                key_parents: vec![],
                author_certificate: owner_dev.certificate,
            },
            &wk0,
        );
        let create = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![],
                auth_parents: vec![],
                created: 1_000,
                author_account: owner.account,
                author_certificate: owner_dev.certificate,
                author_account_sequence: owner.sequence(),
                operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                    owner_fingerprint: owner.fingerprint(),
                    roles: vec![],
                    settings: WorkspaceSettingsV2 {
                        trash_retention_days: 30,
                        history_retention_days: 30,
                        private_settings: meta_v2(ws, wk0_id, &wk0, owner_dev.certificate, 0),
                    },
                    key_id: wk0_id,
                }),
            },
        )
        .unwrap();
        let view = FederatedWorkspaceView::create_v2(
            &create,
            BTreeMap::from([(owner.account, owner.log())]),
        )
        .unwrap();
        let cp = view.to_checkpoint_bytes();

        // Wrong workspace ID.
        assert_eq!(
            FederatedWorkspaceView::from_checkpoint_bytes(Id([0xff; 16]), &cp, &[]),
            Err(Error::InvalidValue)
        );

        // Account magic passed to workspace decoder and vice versa.
        let acct_cp = AccountView::new(owner.account).to_checkpoint_bytes();
        assert_eq!(
            FederatedWorkspaceView::from_checkpoint_bytes(ws, &acct_cp, &[]),
            Err(Error::InvalidValue)
        );
        assert_eq!(
            AccountView::from_checkpoint_bytes(owner.account, &cp),
            Err(Error::InvalidValue)
        );

        // Wrong format version.
        let mut bad_ver = cp.clone();
        bad_ver[8..12].copy_from_slice(&99u32.to_be_bytes());
        assert_eq!(
            FederatedWorkspaceView::from_checkpoint_bytes(ws, &bad_ver, &[]),
            Err(Error::InvalidValue)
        );

        // Trailing bytes.
        let mut trailing = cp.clone();
        trailing.push(0);
        assert_eq!(
            FederatedWorkspaceView::from_checkpoint_bytes(ws, &trailing, &[]),
            Err(Error::TrailingBytes)
        );

        // Truncated at various offsets.
        for cut in [0, 4, 8, 12, 28, cp.len() / 2, cp.len() - 1] {
            assert!(
                FederatedWorkspaceView::from_checkpoint_bytes(ws, &cp[..cut], &[]).is_err(),
                "truncated at {cut} must fail"
            );
        }

        // Malicious u32::MAX node count must fail immediately with Truncated without OOM.
        let mut huge_count = Vec::new();
        huge_count.extend_from_slice(&WORKSPACE_CHECKPOINT_MAGIC);
        huge_count.extend_from_slice(&CHECKPOINT_FORMAT_VERSION.to_be_bytes());
        huge_count.extend_from_slice(&ws.0);
        huge_count.extend_from_slice(&[0xaa; 48]); // root
        huge_count.extend_from_slice(&u32::MAX.to_be_bytes()); // nodes count = 4B
        assert_eq!(
            FederatedWorkspaceView::from_checkpoint_bytes(ws, &huge_count, &[]),
            Err(Error::Truncated)
        );
    }

    #[test]
    fn replay_stored_objects_rolls_back_entire_batch_on_rejection() {
        let mut owner = TestAccount::new();
        let owner_dev = owner.device(DeviceKind::Full);
        let ws = Id([0xf1; 16]);
        let wk0 = [0xf2; 32];
        let wk0_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace: ws,
                auth_parents: vec![],
                key_parents: vec![],
                author_certificate: owner_dev.certificate,
            },
            &wk0,
        );
        let create = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![],
                auth_parents: vec![],
                created: 1_000,
                author_account: owner.account,
                author_certificate: owner_dev.certificate,
                author_account_sequence: owner.sequence(),
                operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                    owner_fingerprint: owner.fingerprint(),
                    roles: vec![],
                    settings: WorkspaceSettingsV2 {
                        trash_retention_days: 30,
                        history_retention_days: 30,
                        private_settings: meta_v2(ws, wk0_id, &wk0, owner_dev.certificate, 0),
                    },
                    key_id: wk0_id,
                }),
            },
        )
        .unwrap();
        let h0 = authorization_entry_hash_v2(&create);
        let mut view = FederatedWorkspaceView::create_v2(
            &create,
            BTreeMap::from([(owner.account, owner.log())]),
        )
        .unwrap();
        let before = view.clone();

        let res = Id([0xf3; 16]);
        let rk = [0xf4; 32];
        let item = build_resource_key_item_v2(
            ws,
            res,
            wk0_id,
            &wk0,
            &rk,
            &[],
            &owner_dev.certificate,
            0,
            0,
        )
        .unwrap();
        let rk_obj = AnyObject::ResourceKeysV2(
            ResourceKeysV2::sign(
                ws,
                wk0_id,
                SignerV2 {
                    certificate: owner_dev.certificate,
                    account_sequence: owner.sequence(),
                    authorization: AuthorizationRefV2::single(h0),
                },
                vec![item],
                &owner_dev.key,
            )
            .unwrap(),
        )
        .to_object();
        let bad_obj = crate::sync::Object {
            object_type: crate::sync::ObjectType::ResourceKeysV2,
            bytes: vec![1, 2, 3],
        };

        assert_eq!(
            view.replay_stored_objects(&[rk_obj, bad_obj]),
            Err((1, Rejection::Invalid))
        );
        assert_eq!(view, before, "failed batch rolls back earlier admissions");
    }
}
