//! Adversarial and conformance tests for Content-Addressed Key DAG,
//! two-pass Power-Tier State Resolution, frozen legacy v1 migration ratchet,
//! federated consent invites, S2S authentication, and resource key DAGs.

use std::collections::BTreeMap;

use super::*;
use crate::account::{AccountLog, AccountRecordBody, DeviceKind, HomeServerRecord};
use crate::authorization::{
    AuthorizationEntry, AuthorizationEntryContent, ChangeMemberRole, CreateWorkspace,
    EncryptedMetadata, Operation, Permission, Permissions, RemoveMember, WorkspaceSettings,
    authorization_entry_hash,
};
use crate::content::Coverage;
use crate::keys::{KeyItemType, WorkspaceEpoch, workspace_key_check};
use crate::suite::{KemSuite, SignatureSuite, kem, signature};
use crate::testing::CloneKey;
use crate::wire::label::{aead, signature as sig_label};
use crate::wire::ops::{encrypt, encrypt_v2, signed};
use crate::wire::{Hash, Id, KemPublicKey, SignaturePublicKey, decode, encode};

struct TestAccount {
    account: Id,
    certification: signature::SigningKey,
    device_signing: signature::SigningKey,
    device_certificate: Hash,
    log: AccountLog,
}

impl TestAccount {
    fn new(_tag: u8) -> Self {
        let mut inner = crate::testing::TestAccount::new();
        let dev = inner.device(DeviceKind::Full);
        let log = inner.log();
        Self {
            account: inner.account,
            certification: inner.certification.clone_key(),
            device_signing: dev.key,
            device_certificate: dev.certificate,
            log,
        }
    }

    fn device_public(&self) -> SignaturePublicKey {
        SignaturePublicKey(self.device_signing.verifying_key())
    }
}

fn dummy_meta_v2(ws_key_id: Hash, wk: &[u8; 32], cert: Hash) -> EncryptedMetadataV2 {
    let ct = encrypt_v2(
        wk,
        aead::WORKSPACE_METADATA_V2,
        &WorkspaceKeyContextId {
            workspace: Id([1; 16]),
            workspace_key_id: ws_key_id,
        },
        b"meta",
        &cert,
        0,
    )
    .unwrap();
    EncryptedMetadataV2 {
        workspace_key_id: ws_key_id,
        ciphertext: ct,
    }
}

fn sign_v2(
    ws: Id,
    parents: Vec<Hash>,
    auth_parents: Vec<Hash>,
    created: u64,
    author: &TestAccount,
    op: OperationV2,
) -> AuthorizationEntryV2 {
    let mut parents = parents;
    parents.sort();
    parents.dedup();
    let mut auth_parents = auth_parents;
    auth_parents.sort();
    auth_parents.dedup();
    signed(
        &author.device_signing,
        sig_label::AUTHORIZATION_ENTRY_V2,
        AuthorizationEntryContentV2 {
            workspace: ws,
            parents,
            auth_parents,
            created,
            author_account: author.account,
            author_certificate: author.device_certificate,
            author_account_sequence: author.log.sequence(),
            operation: op,
        },
    )
    .unwrap()
}

fn create_ws_v2(ws: Id, owner: &TestAccount, key: &[u8; 32]) -> (AuthorizationEntryV2, Hash) {
    let key_id = workspace_key_id(
        &WorkspaceKeyIdContext {
            workspace: ws,
            auth_parents: vec![],
            key_parents: vec![],
            author_certificate: owner.device_certificate,
        },
        key,
    );
    let entry = sign_v2(
        ws,
        vec![],
        vec![],
        1_000,
        owner,
        OperationV2::CreateWorkspace(CreateWorkspaceV2 {
            owner_fingerprint: owner.log.fingerprint(),
            roles: vec![],
            settings: WorkspaceSettingsV2 {
                trash_retention_days: 30,
                history_retention_days: 365,
                private_settings: dummy_meta_v2(key_id, key, owner.device_certificate),
            },
            key_id,
        }),
    );
    (entry, key_id)
}

#[test]
fn federated_handle_and_server_name_validation() {
    assert!(is_valid_server_name(b"refmd.io"));
    assert!(is_valid_server_name(b"app.refmd.io:443"));
    assert!(!is_valid_server_name(b"RefMD.io"));
    assert!(!is_valid_server_name(b"127.0.0.1"));
    assert!(!is_valid_server_name(b"[::1]:443"));
    assert!(!is_valid_server_name(b"refmd.io."));
    assert!(!is_valid_server_name(b"localhost"));
    assert!(!is_valid_server_name(b"refmd.io:0"));

    let handle = FederatedHandle::parse("@Alice.1:RefMD.io").expect("valid handle");
    assert_eq!(handle.to_canonical(), "@alice.1:refmd.io");
    // Reserved localpart rejected
    assert!(FederatedHandle::parse("@admin:refmd.io").is_none());
    // CLI 22-char protocol ID `@<base64url>` without colon is cleanly distinguished
    assert!(FederatedHandle::parse("@AAAAAAAAAAAAAAAAAAAAAA").is_none());
}

#[test]
fn home_server_record_in_account_log() {
    let mut alice = TestAccount::new(1);
    let body = AccountRecordBody::HomeServer(HomeServerRecord {
        server_name: b"refmd.io".to_vec(),
    });
    let content = alice.log.next_content(2_000, body);
    let record = signed(&alice.certification, sig_label::HOME_SERVER, content).unwrap();
    let encoded = encode(&record);
    let decoded: crate::account::AccountRecord = decode(&encoded).unwrap();
    alice.log.apply(&decoded).unwrap();
    assert_eq!(alice.log.home_server(), Some("refmd.io"));
}

#[test]
fn defeats_shallow_depth_anchoring_and_hash_grinding_attacks() {
    let alice = TestAccount::new(1); // Creator-Owner (Tier 4)
    let bob = TestAccount::new(2); // Co-Owner (Tier 3)
    let carol = TestAccount::new(3); // Sub-Admin (Tier 2)
    let sockpuppet = TestAccount::new(4);
    let mut accounts: BTreeMap<Id, AccountLog> = BTreeMap::new();
    for a in [&alice, &bob, &carol, &sockpuppet] {
        accounts.insert(a.account, a.log.clone());
    }

    let ws = Id([9; 16]);
    let wk0 = [0x11; 32];
    let (e0, _) = create_ws_v2(ws, &alice, &wk0);
    let h0 = authorization_entry_hash_v2(&e0);
    let mut dag = AuthorizationDag::create_v2(&e0, &accounts).unwrap();

    // e1: Alice adds Bob as Co-Owner
    let e1 = sign_v2(
        ws,
        vec![h0],
        vec![h0],
        1_100,
        &alice,
        OperationV2::AddMember(AddMemberV2 {
            account: bob.account,
            identity_fingerprint: bob.log.fingerprint(),
            role: Id::OWNER_ROLE,
            home_server: Some(b"server-b.example".to_vec()),
            address: None,
        }),
    );
    let h1 = dag.insert_v2(&e1, &accounts).unwrap();

    // e2..e6: linear progress, then e7: Alice removes Bob
    let mut tip = h1;
    for i in 0..5u64 {
        let e = sign_v2(
            ws,
            vec![tip],
            vec![h0],
            1_200 + i,
            &alice,
            OperationV2::ChangeSettings(WorkspaceSettingsV2 {
                trash_retention_days: 30 + i as u32,
                history_retention_days: 365,
                private_settings: dummy_meta_v2(
                    dag.resolve_current(&accounts)
                        .unwrap()
                        .active_workspace_keys
                        .into_iter()
                        .next()
                        .unwrap(),
                    &wk0,
                    alice.device_certificate,
                ),
            }),
        );
        tip = dag.insert_v2(&e, &accounts).unwrap();
    }

    // e_remove: Alice removes Bob at depth 7
    let e_remove = sign_v2(
        ws,
        vec![tip],
        vec![h1],
        2_000,
        &alice,
        OperationV2::RemoveMember(RemoveMember {
            account: bob.account,
        }),
    );
    let h_remove = dag.insert_v2(&e_remove, &accounts).unwrap();

    // ATTACK: Evicted Co-Owner Bob anchors at shallow depth (parent = h1, depth 2!)
    // and tries BOTH RemoveMember(Alice) AND DeleteWorkspace, grinding `created`.
    let e_evil_remove = sign_v2(
        ws,
        vec![h1],
        vec![h1],
        1_101,
        &bob,
        OperationV2::RemoveMember(RemoveMember {
            account: alice.account,
        }),
    );
    let h_evil_remove = dag.insert_v2(&e_evil_remove, &accounts).unwrap();

    let e_evil_delete = sign_v2(
        ws,
        vec![h1],
        vec![h1],
        1_102,
        &bob,
        OperationV2::DeleteWorkspace,
    );
    let h_evil_delete = dag.insert_v2(&e_evil_delete, &accounts).unwrap();

    let resolved = dag
        .resolve(
            &AuthorizationRefV2::from_heads(vec![h_remove, h_evil_remove, h_evil_delete]).unwrap(),
            &accounts,
        )
        .unwrap();

    // Creator-Owner (Tier 4) strictly defeats Co-Owner (Tier 3) regardless of depth!
    assert!(
        !resolved.deleted,
        "evicted co-owner must NOT delete workspace"
    );
    assert!(resolved.members.contains_key(&alice.account));
    assert!(!resolved.members.contains_key(&bob.account));
    assert!(resolved.needs_key_replacement);
}

#[test]
fn lww_tier_protection_and_hash_bound_role_ids() {
    let alice = TestAccount::new(1);
    let admin = TestAccount::new(2);
    let target = TestAccount::new(3);
    let mut accounts: BTreeMap<Id, AccountLog> = BTreeMap::new();
    for a in [&alice, &admin, &target] {
        accounts.insert(a.account, a.log.clone());
    }

    let ws = Id([10; 16]);
    let wk0 = [0x22; 32];
    let (e0, wk0_id) = create_ws_v2(ws, &alice, &wk0);
    let h0 = authorization_entry_hash_v2(&e0);
    let mut dag = AuthorizationDag::create_v2(&e0, &accounts).unwrap();

    let admin_salt = [1u8; 16];
    let admin_role = derive_role_id(ws, alice.account, alice.device_certificate, admin_salt);
    let viewer_salt = [2u8; 16];
    let viewer_role = derive_role_id(ws, alice.account, alice.device_certificate, viewer_salt);
    let editor_salt = [3u8; 16];
    let editor_role = derive_role_id(ws, alice.account, alice.device_certificate, editor_salt);

    // Forged role ID bait-and-switch is rejected at insert time.
    let forged_role = sign_v2(
        ws,
        vec![h0],
        vec![h0],
        1_050,
        &admin,
        OperationV2::DefineRole(RoleDefinitionV2 {
            role: viewer_role, // derived for Alice, NOT admin!
            salt: viewer_salt,
            permissions: Permissions::ALL,
            name: dummy_meta_v2(wk0_id, &wk0, admin.device_certificate),
        }),
    );
    assert_eq!(
        dag.insert_v2(&forged_role, &accounts),
        Err(DagError::InvalidRoleId)
    );

    // Define roles properly.
    let d1 = dag
        .insert_v2(
            &sign_v2(
                ws,
                vec![h0],
                vec![h0],
                1_100,
                &alice,
                OperationV2::DefineRole(RoleDefinitionV2 {
                    role: admin_role,
                    salt: admin_salt,
                    permissions: Permissions::of(&[Permission::ManageMembers, Permission::Edit]),
                    name: dummy_meta_v2(wk0_id, &wk0, alice.device_certificate),
                }),
            ),
            &accounts,
        )
        .unwrap();
    let d2 = dag
        .insert_v2(
            &sign_v2(
                ws,
                vec![d1],
                vec![h0],
                1_101,
                &alice,
                OperationV2::DefineRole(RoleDefinitionV2 {
                    role: viewer_role,
                    salt: viewer_salt,
                    permissions: Permissions::NONE,
                    name: dummy_meta_v2(wk0_id, &wk0, alice.device_certificate),
                }),
            ),
            &accounts,
        )
        .unwrap();
    let d3 = dag
        .insert_v2(
            &sign_v2(
                ws,
                vec![d2],
                vec![h0],
                1_102,
                &alice,
                OperationV2::DefineRole(RoleDefinitionV2 {
                    role: editor_role,
                    salt: editor_salt,
                    permissions: Permissions::of(&[Permission::Edit]),
                    name: dummy_meta_v2(wk0_id, &wk0, alice.device_certificate),
                }),
            ),
            &accounts,
        )
        .unwrap();
    let a1 = dag
        .insert_v2(
            &sign_v2(
                ws,
                vec![d3],
                vec![d1],
                1_103,
                &alice,
                OperationV2::AddMember(AddMemberV2 {
                    account: admin.account,
                    identity_fingerprint: admin.log.fingerprint(),
                    role: admin_role,
                    home_server: None,
                    address: None,
                }),
            ),
            &accounts,
        )
        .unwrap();
    let a2 = dag
        .insert_v2(
            &sign_v2(
                ws,
                vec![a1],
                vec![d3],
                1_104,
                &alice,
                OperationV2::AddMember(AddMemberV2 {
                    account: target.account,
                    identity_fingerprint: target.log.fingerprint(),
                    role: editor_role,
                    home_server: None,
                    address: None,
                }),
            ),
            &accounts,
        )
        .unwrap();

    // Concurrent: Owner Alice demotes target to Viewer; Sub-Admin tries to promote target to Admin!
    let owner_demote = dag
        .insert_v2(
            &sign_v2(
                ws,
                vec![a2],
                vec![a2, d2],
                1_200,
                &alice,
                OperationV2::ChangeMemberRole(ChangeMemberRole {
                    account: target.account,
                    role: viewer_role,
                }),
            ),
            &accounts,
        )
        .unwrap();
    let subadmin_promote = dag
        .insert_v2(
            &sign_v2(
                ws,
                vec![a2],
                vec![a1, a2],
                1_201,
                &admin,
                OperationV2::ChangeMemberRole(ChangeMemberRole {
                    account: target.account,
                    role: admin_role,
                }),
            ),
            &accounts,
        )
        .unwrap();

    let resolved = dag
        .resolve(
            &AuthorizationRefV2::from_heads(vec![owner_demote, subadmin_promote]).unwrap(),
            &accounts,
        )
        .unwrap();
    // LWW tier protection ensures Sub-Admin CANNOT overwrite Owner's concurrent role decision.
    assert_eq!(resolved.members[&target.account].role, viewer_role);
}

#[test]
fn concurrent_partition_key_rotations_converge_under_universal_dominance() {
    let alice = TestAccount::new(1);
    let carol = TestAccount::new(2);
    let mallory = TestAccount::new(3);
    let eve = TestAccount::new(4);
    let mut accounts: BTreeMap<Id, AccountLog> = BTreeMap::new();
    for a in [&alice, &carol, &mallory, &eve] {
        accounts.insert(a.account, a.log.clone());
    }

    let ws = Id([11; 16]);
    let wk0 = [0x30; 32];
    let (e0, wk0_id) = create_ws_v2(ws, &alice, &wk0);
    let mut dag = AuthorizationDag::create_v2(&e0, &accounts).unwrap();
    let mut tip = authorization_entry_hash_v2(&e0);

    for m in [&carol, &mallory, &eve] {
        tip = dag
            .insert_v2(
                &sign_v2(
                    ws,
                    vec![tip],
                    vec![tip],
                    1_100,
                    &alice,
                    OperationV2::AddMember(AddMemberV2 {
                        account: m.account,
                        identity_fingerprint: m.log.fingerprint(),
                        role: Id::OWNER_ROLE,
                        home_server: None,
                        address: None,
                    }),
                ),
                &accounts,
            )
            .unwrap();
    }

    // Partition Branch A: Alice removes Mallory and rotates to K_A
    let rem_m = dag
        .insert_v2(
            &sign_v2(
                ws,
                vec![tip],
                vec![tip],
                2_000,
                &alice,
                OperationV2::RemoveMember(RemoveMember {
                    account: mallory.account,
                }),
            ),
            &accounts,
        )
        .unwrap();
    let wk_a = [0xA1; 32];
    let wk_a_id = workspace_key_id(
        &WorkspaceKeyIdContext {
            workspace: ws,
            auth_parents: vec![rem_m],
            key_parents: vec![wk0_id],
            author_certificate: alice.device_certificate,
        },
        &wk_a,
    );
    let chain_a = chain_workspace_key_v2(
        &wk_a,
        &WorkspaceKeyChainContextV2 {
            workspace: ws,
            new_key_id: wk_a_id,
            parent_key_id: wk0_id,
        },
        &wk0,
        &alice.device_certificate,
        0,
    )
    .unwrap();
    let rot_a = dag
        .insert_v2(
            &sign_v2(
                ws,
                vec![rem_m],
                vec![rem_m],
                2_001,
                &alice,
                OperationV2::ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2 {
                    reason: KeyReplacementReasonV2::MemberRemoved,
                    key_id: wk_a_id,
                    key_parents: vec![wk0_id],
                    covered_accounts: vec![],
                    previous_keys: vec![chain_a],
                }),
            ),
            &accounts,
        )
        .unwrap();

    // Partition Branch B: Carol removes Eve and rotates to K_B
    let rem_e = dag
        .insert_v2(
            &sign_v2(
                ws,
                vec![tip],
                vec![tip],
                2_000,
                &carol,
                OperationV2::RemoveMember(RemoveMember {
                    account: eve.account,
                }),
            ),
            &accounts,
        )
        .unwrap();
    let wk_b = [0xB2; 32];
    let wk_b_id = workspace_key_id(
        &WorkspaceKeyIdContext {
            workspace: ws,
            auth_parents: vec![rem_e],
            key_parents: vec![wk0_id],
            author_certificate: carol.device_certificate,
        },
        &wk_b,
    );
    let chain_b = chain_workspace_key_v2(
        &wk_b,
        &WorkspaceKeyChainContextV2 {
            workspace: ws,
            new_key_id: wk_b_id,
            parent_key_id: wk0_id,
        },
        &wk0,
        &carol.device_certificate,
        0,
    )
    .unwrap();
    let rot_b = dag
        .insert_v2(
            &sign_v2(
                ws,
                vec![rem_e],
                vec![rem_e],
                2_001,
                &carol,
                OperationV2::ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2 {
                    reason: KeyReplacementReasonV2::MemberRemoved,
                    key_id: wk_b_id,
                    key_parents: vec![wk0_id],
                    covered_accounts: vec![],
                    previous_keys: vec![chain_b],
                }),
            ),
            &accounts,
        )
        .unwrap();

    // Partition heals: BOTH K_A and K_B are valid, AND universal dominance requires a merge key K_M!
    let merged_pre = dag.resolve_current(&accounts).unwrap();
    assert_eq!(merged_pre.active_workspace_keys.len(), 2);
    assert!(merged_pre.active_workspace_keys.contains(&wk_a_id));
    assert!(merged_pre.active_workspace_keys.contains(&wk_b_id));
    assert!(
        merged_pre.needs_key_replacement,
        "universal C5 invariant: neither K_A nor K_B excludes both Mallory and Eve"
    );

    // Alice emits merge key K_M chaining BOTH K_A and K_B.
    let mut key_parents = vec![wk_a_id, wk_b_id];
    key_parents.sort();
    let mut auth_parents = vec![rot_a, rot_b];
    auth_parents.sort();
    let wk_m = [0xCC; 32];
    let wk_m_id = workspace_key_id(
        &WorkspaceKeyIdContext {
            workspace: ws,
            auth_parents: auth_parents.clone(),
            key_parents: key_parents.clone(),
            author_certificate: alice.device_certificate,
        },
        &wk_m,
    );
    let mut prev_keys = Vec::new();
    for kp in &key_parents {
        let pk = if *kp == wk_a_id { &wk_a } else { &wk_b };
        prev_keys.push(
            chain_workspace_key_v2(
                &wk_m,
                &WorkspaceKeyChainContextV2 {
                    workspace: ws,
                    new_key_id: wk_m_id,
                    parent_key_id: *kp,
                },
                pk,
                &alice.device_certificate,
                0,
            )
            .unwrap(),
        );
    }
    let rot_m = dag
        .insert_v2(
            &sign_v2(
                ws,
                auth_parents.clone(),
                auth_parents,
                3_000,
                &alice,
                OperationV2::ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2 {
                    reason: KeyReplacementReasonV2::MemberRemoved,
                    key_id: wk_m_id,
                    key_parents,
                    covered_accounts: vec![],
                    previous_keys: prev_keys.clone(),
                }),
            ),
            &accounts,
        )
        .unwrap();

    let converged = dag
        .resolve(&AuthorizationRefV2::single(rot_m), &accounts)
        .unwrap();
    assert_eq!(converged.active_workspace_keys.len(), 1);
    assert!(converged.active_workspace_keys.contains(&wk_m_id));
    assert!(!converged.needs_key_replacement);

    // Surviving member Carol can unchain BOTH K_A and K_B from K_M and read both partitions!
    let recovered_a = unchain_workspace_key_v2(
        &wk_m,
        &WorkspaceKeyChainContextV2 {
            workspace: ws,
            new_key_id: wk_m_id,
            parent_key_id: wk_a_id,
        },
        prev_keys.iter().find(|c| c.key_id == wk_a_id).unwrap(),
    )
    .unwrap();
    assert_eq!(*recovered_a, wk_a);

    let recovered_b = unchain_workspace_key_v2(
        &wk_m,
        &WorkspaceKeyChainContextV2 {
            workspace: ws,
            new_key_id: wk_m_id,
            parent_key_id: wk_b_id,
        },
        prev_keys.iter().find(|c| c.key_id == wk_b_id).unwrap(),
    )
    .unwrap();
    assert_eq!(*recovered_b, wk_b);

    // Eclipse detector catches edits referencing pre-removal Branch B frontier.
    assert!(
        dag.is_stale_branch_change(&AuthorizationRefV2::single(rot_b), &accounts)
            .unwrap()
    );
    assert!(
        !dag.is_stale_branch_change(&AuthorizationRefV2::single(rot_m), &accounts)
            .unwrap()
    );
}

#[test]
fn legacy_v1_one_way_ratchet_and_clean_protocol_upgrade() {
    let alice = TestAccount::new(1);
    let mut accounts: BTreeMap<Id, AccountLog> = BTreeMap::new();
    accounts.insert(alice.account, alice.log.clone());

    let ws = Id([12; 16]);
    let wk_v1 = [0x55; 32];
    let epoch0 = WorkspaceEpoch {
        workspace: ws,
        epoch: 0,
    };
    let v1_key_check = workspace_key_check(&epoch0, &wk_v1);
    let v1_meta = EncryptedMetadata {
        epoch: 0,
        ciphertext: encrypt(
            &wk_v1,
            aead::WORKSPACE_METADATA,
            &epoch0,
            b"v1-ws",
            &alice.device_certificate,
            0,
        )
        .unwrap(),
    };
    let v1_create: AuthorizationEntry = signed(
        &alice.device_signing,
        sig_label::AUTHORIZATION_ENTRY,
        AuthorizationEntryContent {
            workspace: ws,
            sequence: 0,
            previous: Hash::ZERO,
            created: 1_000,
            author_account: alice.account,
            author_certificate: alice.device_certificate,
            author_account_sequence: alice.log.sequence(),
            operation: Operation::CreateWorkspace(CreateWorkspace {
                owner_fingerprint: alice.log.fingerprint(),
                roles: vec![],
                settings: WorkspaceSettings {
                    trash_retention_days: 30,
                    history_retention_days: 365,
                    private_settings: v1_meta.clone(),
                },
                key_check: v1_key_check,
            }),
        },
    )
    .unwrap();
    let v1_root_hash = authorization_entry_hash(&v1_create);

    let mut dag = AuthorizationDag::create_legacy_v1(&v1_create, &accounts).unwrap();
    assert!(!dag.has_v2_entries());

    // Upgrade cleanly via ReplaceWorkspaceKeyV2(ProtocolUpgrade) with fresh WK_v2 chaining WK_v1!
    let wk_v2 = [0x66; 32];
    let wk_v2_id = workspace_key_id(
        &WorkspaceKeyIdContext {
            workspace: ws,
            auth_parents: vec![v1_root_hash],
            key_parents: vec![v1_key_check],
            author_certificate: alice.device_certificate,
        },
        &wk_v2,
    );
    let boundary_chain = chain_workspace_key_v2(
        &wk_v2,
        &WorkspaceKeyChainContextV2 {
            workspace: ws,
            new_key_id: wk_v2_id,
            parent_key_id: v1_key_check,
        },
        &wk_v1,
        &alice.device_certificate,
        0,
    )
    .unwrap();
    let upgrade_entry = sign_v2(
        ws,
        vec![v1_root_hash],
        vec![v1_root_hash],
        2_000,
        &alice,
        OperationV2::ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2 {
            reason: KeyReplacementReasonV2::ProtocolUpgrade,
            key_id: wk_v2_id,
            key_parents: vec![v1_key_check],
            covered_accounts: vec![],
            previous_keys: vec![boundary_chain],
        }),
    );
    let h_up = dag.insert_v2(&upgrade_entry, &accounts).unwrap();
    assert!(dag.has_v2_entries());

    let state = dag
        .resolve(&AuthorizationRefV2::single(h_up), &accounts)
        .unwrap();
    assert_eq!(state.active_workspace_keys.len(), 1);
    assert!(state.active_workspace_keys.contains(&wk_v2_id));
    assert!(!state.workspace_keys[&wk_v2_id].is_legacy_v1);

    // One-way ratchet: attempting to append a legacy v1 entry after upgrade is rejected!
    let downgrade_v1: AuthorizationEntry = signed(
        &alice.device_signing,
        sig_label::AUTHORIZATION_ENTRY,
        AuthorizationEntryContent {
            workspace: ws,
            sequence: 1,
            previous: v1_root_hash,
            created: 2_100,
            author_account: alice.account,
            author_certificate: alice.device_certificate,
            author_account_sequence: alice.log.sequence(),
            operation: Operation::ChangeSettings(WorkspaceSettings {
                trash_retention_days: 15,
                history_retention_days: 365,
                private_settings: v1_meta,
            }),
        },
    )
    .unwrap();
    assert_eq!(
        dag.insert_legacy_v1(&downgrade_v1, &accounts),
        Err(DagError::DowngradeRejected)
    );
}

#[test]
fn federated_consent_invite_and_accept_invite_flow() {
    let alice = TestAccount::new(1);
    let bob = TestAccount::new(2);
    let mut accounts: BTreeMap<Id, AccountLog> = BTreeMap::new();
    accounts.insert(alice.account, alice.log.clone());
    accounts.insert(bob.account, bob.log.clone());

    let ws = Id([13; 16]);
    let wk0 = [0x77; 32];
    let (e0, _) = create_ws_v2(ws, &alice, &wk0);
    let h0 = authorization_entry_hash_v2(&e0);
    let mut dag = AuthorizationDag::create_v2(&e0, &accounts).unwrap();

    // Stage 1: Off-DAG FederatedInvite signed by Alice
    let invite: FederatedInvite = signed(
        &alice.device_signing,
        sig_label::FEDERATED_INVITE,
        FederatedInviteContent {
            workspace: ws,
            invite_id: Id([99; 16]),
            inviter_account: alice.account,
            invitee_account: bob.account,
            invitee_fingerprint: bob.log.fingerprint(),
            invitee_home_server: Some(b"bob.example".to_vec()),
            role: Id::OWNER_ROLE,
            created: 1_500,
            expires: 2_500,
            signer: SignerV2 {
                certificate: alice.device_certificate,
                account_sequence: alice.log.sequence(),
                authorization: AuthorizationRefV2::single(h0),
            },
            preview: None,
        },
    )
    .unwrap();

    // Stage 2: Expired acceptance fails deterministically (no wall clock needed)
    let expired_acc: InviteAcceptance = signed(
        &bob.device_signing,
        sig_label::INVITE_ACCEPTANCE,
        InviteAcceptanceContent {
            invite_hash: federated_invite_hash(&invite),
            workspace: ws,
            invitee_account: bob.account,
            invitee_certificate: bob.device_certificate,
            invitee_account_sequence: bob.log.sequence(),
            created: 2_501,
        },
    )
    .unwrap();
    let expired_entry = sign_v2(
        ws,
        vec![h0],
        vec![h0],
        2_501,
        &bob,
        OperationV2::AcceptInvite(Box::new(AcceptInvite {
            invite: invite.clone(),
            acceptance: expired_acc,
        })),
    );
    assert_eq!(
        dag.insert_v2(&expired_entry, &accounts),
        Err(DagError::InvalidInvite)
    );

    // Valid acceptance adds Bob deterministically!
    let valid_acc: InviteAcceptance = signed(
        &bob.device_signing,
        sig_label::INVITE_ACCEPTANCE,
        InviteAcceptanceContent {
            invite_hash: federated_invite_hash(&invite),
            workspace: ws,
            invitee_account: bob.account,
            invitee_certificate: bob.device_certificate,
            invitee_account_sequence: bob.log.sequence(),
            created: 2_000,
        },
    )
    .unwrap();
    let accept_entry = sign_v2(
        ws,
        vec![h0],
        vec![h0],
        2_000,
        &bob,
        OperationV2::AcceptInvite(Box::new(AcceptInvite {
            invite,
            acceptance: valid_acc,
        })),
    );
    let h_acc = dag.insert_v2(&accept_entry, &accounts).unwrap();
    let state = dag
        .resolve(&AuthorizationRefV2::single(h_acc), &accounts)
        .unwrap();
    assert!(state.members.contains_key(&bob.account));
    assert_eq!(
        state.members[&bob.account].home_server.as_deref(),
        Some("bob.example")
    );
}

#[test]
fn resource_key_dag_prevents_forged_roots_and_base_snapshot_hijack() {
    let alice = TestAccount::new(1);
    let mut accounts: BTreeMap<Id, AccountLog> = BTreeMap::new();
    accounts.insert(alice.account, alice.log.clone());
    let ws = Id([14; 16]);
    let res = Id([15; 16]);
    let wk0 = [0x88; 32];
    let (e0, wk0_id) = create_ws_v2(ws, &alice, &wk0);
    let h0 = authorization_entry_hash_v2(&e0);
    let dag = AuthorizationDag::create_v2(&e0, &accounts).unwrap();

    let rk0 = [0x01; 32];
    let item0 = build_resource_key_item_v2(
        ws,
        res,
        wk0_id,
        &wk0,
        &rk0,
        &[],
        &alice.device_certificate,
        0,
        0,
    )
    .unwrap();
    let batch0 = ResourceKeysV2::sign(
        ws,
        wk0_id,
        SignerV2 {
            certificate: alice.device_certificate,
            account_sequence: alice.log.sequence(),
            authorization: AuthorizationRefV2::single(h0),
        },
        vec![item0.clone()],
        &alice.device_signing,
    )
    .unwrap();
    batch0.verify(&alice.device_public()).unwrap();
    let excerpt0 = batch0.excerpt(0).unwrap();
    excerpt0.verify(&alice.device_public()).unwrap();
    let unwrapped = item0
        .unwrap_key(ws, wk0_id, &wk0, &alice.device_certificate)
        .unwrap();
    assert_eq!(*unwrapped, rk0);

    let mut rk_dag = ResourceKeyDag::default();
    rk_dag
        .insert(ResourceKeyNode {
            key_id: item0.key_id,
            workspace_key_id: wk0_id,
            authorization: AuthorizationRefV2::single(h0),
            key_parents: vec![],
            author_certificate: alice.device_certificate,
            is_legacy_v1: false,
        })
        .unwrap();

    // Forged second root (`key_parents: []`) MUST be rejected!
    assert_eq!(
        rk_dag.insert(ResourceKeyNode {
            key_id: Hash([0x99; 48]),
            workspace_key_id: wk0_id,
            authorization: AuthorizationRefV2::single(h0),
            key_parents: vec![],
            author_certificate: alice.device_certificate,
            is_legacy_v1: false,
        }),
        Err(ResourceKeyDagError::DuplicateRoot)
    );

    // Base snapshot selection rejects empty snapshot hijacking a covered snapshot!
    let c0 = SnapshotCandidate {
        index: 0,
        authorization: AuthorizationRefV2::single(h0),
        sender_certificate: Hash([2; 48]),
        header_sequence: 10,
        covers: vec![Coverage {
            sender_certificate: Hash([5; 48]),
            last_sequence: 50,
        }],
    };
    let c_evil_empty = SnapshotCandidate {
        index: 1,
        authorization: AuthorizationRefV2::single(h0),
        sender_certificate: Hash([1; 48]), // smaller cert hash!
        header_sequence: 999,
        covers: vec![], // empty covers!
    };
    assert_eq!(select_base_snapshot_v2(&dag, &[c0, c_evil_empty]), Some(0));
}

#[test]
fn s2s_request_signing_and_server_key_tofu_rotation() {
    let sk1 = signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap();
    let pk1 = SignaturePublicKey(sk1.verifying_key());
    let sk2 = signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap();
    let pk2 = SignaturePublicKey(sk2.verifying_key());

    let doc1 = ServerKeyDocument::sign(
        ServerKeyDocumentContent {
            server_name: b"refmd.io".to_vec(),
            valid_until_ts: 10_000 + 86_400_000,
            verify_keys: vec![ServerVerifyKey {
                key_id: b"mldsa87:1".to_vec(),
                key: pk1.clone(),
            }],
            old_verify_keys: vec![],
        },
        b"mldsa87:1".to_vec(),
        &sk1,
        &[],
    )
    .unwrap();
    doc1.verify(b"refmd.io", 10_000, None).unwrap();
    // Delegation confusion attack: wrong server_name rejected!
    assert!(doc1.verify(b"attacker.example", 10_000, None).is_err());

    // Key rotation WITH attestation from pinned sk1 succeeds; WITHOUT fails!
    let doc2_unattested = ServerKeyDocument::sign(
        ServerKeyDocumentContent {
            server_name: b"refmd.io".to_vec(),
            valid_until_ts: 20_000 + 86_400_000,
            verify_keys: vec![ServerVerifyKey {
                key_id: b"mldsa87:2".to_vec(),
                key: pk2.clone(),
            }],
            old_verify_keys: vec![OldServerVerifyKey {
                key_id: b"mldsa87:1".to_vec(),
                key: pk1.clone(),
                expired_ts: 20_000,
            }],
        },
        b"mldsa87:2".to_vec(),
        &sk2,
        &[],
    )
    .unwrap();
    assert!(
        doc2_unattested
            .verify(b"refmd.io", 20_000, Some((b"mldsa87:1", &pk1)))
            .is_err()
    );

    let doc2_attested = ServerKeyDocument::sign(
        doc2_unattested.signed.tbs.clone(),
        b"mldsa87:2".to_vec(),
        &sk2,
        &[(b"mldsa87:1", &sk1)],
    )
    .unwrap();
    doc2_attested
        .verify(b"refmd.io", 20_000, Some((b"mldsa87:1", &pk1)))
        .unwrap();

    // S2S HTTP request signing & destination binding
    let req = S2sRequestToSign {
        suite: SignatureSuite::MlDsa87,
        key_id: b"mldsa87:2".to_vec(),
        origin: b"refmd.io".to_vec(),
        destination: b"peer.example".to_vec(),
        method: b"PUT".to_vec(),
        path_and_query: b"/_refmd/federation/v1/transactions/tx1".to_vec(),
        timestamp: 20_000,
        nonce: [42u8; 16],
        body_sha384: s2s_body_hash(b"payload"),
    };
    let sig = sign_s2s_request(&req, &sk2).unwrap();
    verify_s2s_request(&req, &sig, &pk2).unwrap();

    // Forwarding attack to another destination fails verification!
    let mut forwarded = req.clone();
    forwarded.destination = b"victim.example".to_vec();
    assert!(verify_s2s_request(&forwarded, &sig, &pk2).is_err());

    // ScopedKeysV2 & PresenceV2 round-trip smoke check
    let kem_dk = kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).unwrap();
    let alice = TestAccount::new(1);
    let scoped_ctx = ScopedKeysContextV2 {
        account: alice.account,
        device: Id([7; 16]),
        device_certificate: Hash([8; 48]),
    };
    let scoped = deliver_scoped_keys_v2(
        scoped_ctx,
        &ScopedKeysV2 {
            items: vec![KeyItemV2 {
                kind: KeyItemType::WorkspaceKey,
                workspace: Id([1; 16]),
                resource: None,
                key_id: Hash([3; 48]),
                key: zeroize::Zeroizing::new([0x44; 32]),
            }],
        },
        &KemPublicKey(kem_dk.encapsulation_key()),
        alice.device_certificate,
        alice.log.sequence(),
        &alice.device_signing,
    )
    .unwrap();
    let opened =
        open_scoped_keys_v2(&scoped, &scoped_ctx, &alice.device_public(), &kem_dk).unwrap();
    assert_eq!(opened.items.len(), 1);
    assert_eq!(*opened.items[0].key, [0x44; 32]);

    let pctx = PresenceContextV2 {
        workspace: Id([1; 16]),
        resource: Id([2; 16]),
        resource_key_id: Hash([3; 48]),
    };
    let pmsg = seal_presence_v2(
        pctx,
        b"cursor:10",
        &[0x55; 32],
        &alice.device_certificate,
        0,
    )
    .unwrap();
    let pplain = open_presence_v2(&pmsg, &[0x55; 32]).unwrap();
    assert_eq!(pplain.as_slice(), b"cursor:10");
}

#[test]
fn federated_workspace_view_admits_v2_objects_and_enforces_purge_tombstone() {
    use crate::sync::{AnyObject, Rejection, Submission};

    let alice = TestAccount::new(1);
    let mut accounts = BTreeMap::new();
    accounts.insert(alice.account, alice.log.clone());

    let ws = Id([0x77; 16]);
    let wk0 = [0x21; 32];
    let (create_entry, wk0_id) = create_ws_v2(ws, &alice, &wk0);
    let h0 = authorization_entry_hash_v2(&create_entry);

    let mut view = FederatedWorkspaceView::create_v2(&create_entry, accounts).unwrap();
    assert!(view.is_v2());
    assert_eq!(view.current_state().frontier.heads, vec![h0]);

    let res_id = Id([0x88; 16]);
    let rk0 = [0x31; 32];
    let item = build_resource_key_item_v2(
        ws,
        res_id,
        wk0_id,
        &wk0,
        &rk0,
        &[],
        &alice.device_certificate,
        0,
        0,
    )
    .unwrap();
    let rk0_id = item.key_id;
    let signer = SignerV2 {
        certificate: alice.device_certificate,
        account_sequence: alice.log.sequence(),
        authorization: AuthorizationRefV2 { heads: vec![h0] },
    };
    let batch = ResourceKeysV2::sign(
        ws,
        wk0_id,
        signer.clone(),
        vec![item],
        &alice.device_signing,
    )
    .unwrap();

    let header = ContentHeaderV2 {
        workspace: ws,
        resource: res_id,
        resource_key_id: rk0_id,
        signer: signer.clone(),
        sequence: 1,
    };
    let update =
        seal_update_batch_v2(header.clone(), b"hello v2", &rk0, &alice.device_signing, 0).unwrap();

    let sub = Submission {
        objects: vec![
            AnyObject::ResourceKeysV2(batch).to_object(),
            AnyObject::UpdateBatchV2(update.clone()).to_object(),
        ],
    };
    let admitted = view.apply(&sub).unwrap();
    assert_eq!(admitted.len(), 2);
    assert!(!admitted[1].existing);

    // Identical resubmission is idempotent (`existing == true`)
    let dup = view
        .apply(&Submission {
            objects: vec![AnyObject::UpdateBatchV2(update).to_object()],
        })
        .unwrap();
    assert!(dup[0].existing);

    // Purge tombstone permanently blocks further writes to the resource
    let tombstone = signed(
        &alice.device_signing,
        sig_label::RESOURCE_PURGE,
        ResourcePurgeTombstoneContent {
            workspace: ws,
            resource: res_id,
            created: 5_000,
            signer: signer.clone(),
        },
    )
    .unwrap();
    view.apply(&Submission {
        objects: vec![AnyObject::ResourcePurgeTombstone(tombstone).to_object()],
    })
    .unwrap();
    assert!(view.is_resource_purged(&res_id));

    let post_purge = seal_update_batch_v2(
        ContentHeaderV2 {
            sequence: 2,
            ..header
        },
        b"zombie write",
        &rk0,
        &alice.device_signing,
        1,
    )
    .unwrap();
    assert_eq!(
        view.apply(&Submission {
            objects: vec![AnyObject::UpdateBatchV2(post_purge).to_object()],
        }),
        Err((0, Rejection::Forbidden))
    );
}

#[test]
fn audit_regressions_tofu_replay_folder_link_condorcet_and_covered_bounds() {
    // 1. B10 / Crypto-B1: MITM TOFU key-injection bypass attempt MUST fail
    let sk_pinned = signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap();
    let pk_pinned = SignaturePublicKey(sk_pinned.verifying_key());
    let sk_evil = signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap();
    let pk_evil = SignaturePublicKey(sk_evil.verifying_key());
    let forged_doc = ServerKeyDocument::sign(
        ServerKeyDocumentContent {
            server_name: b"refmd.io".to_vec(),
            valid_until_ts: 100_000,
            verify_keys: vec![
                ServerVerifyKey {
                    key_id: b"mldsa87:1".to_vec(),
                    key: pk_pinned.clone(),
                },
                ServerVerifyKey {
                    key_id: b"mldsa87:evil".to_vec(),
                    key: pk_evil.clone(),
                },
            ],
            old_verify_keys: vec![],
        },
        b"mldsa87:evil".to_vec(),
        &sk_evil,
        &[],
    )
    .unwrap();
    // Even though `pk_pinned` appears passively in `verify_keys`, `forged_doc`
    // was NOT signed or attested by `sk_pinned` -> MUST FAIL!
    assert!(
        forged_doc
            .verify(b"refmd.io", 50_000, Some((b"mldsa87:1", &pk_pinned)))
            .is_err()
    );

    // 2. M2: server-name validation rejects privileged ports & numeric TLDs
    assert!(!is_valid_server_name(b"refmd.io:80"));
    assert!(is_valid_server_name(b"refmd.io:443"));
    assert!(is_valid_server_name(b"refmd.io:8448"));
    assert!(!is_valid_server_name(b"0x7f.0.0.1"));
    assert!(!is_valid_server_name(b"foo.123"));

    // 3. B4: covered_accounts with u64::MAX is rejected with AccountAhead
    let alice = TestAccount::new(1);
    let mut accounts = BTreeMap::new();
    accounts.insert(alice.account, alice.log.clone());
    let ws = Id([0x51; 16]);
    let wk0 = [0x11; 32];
    let (e0, wk0_id) = create_ws_v2(ws, &alice, &wk0);
    let h0 = authorization_entry_hash_v2(&e0);
    let mut dag = AuthorizationDag::create_v2(&e0, &accounts).unwrap();
    let wk1 = [0x22; 32];
    let wk1_id = workspace_key_id(
        &WorkspaceKeyIdContext {
            workspace: ws,
            auth_parents: vec![h0],
            key_parents: vec![wk0_id],
            author_certificate: alice.device_certificate,
        },
        &wk1,
    );
    let bogus_cov = sign_v2(
        ws,
        vec![h0],
        vec![h0],
        2_000,
        &alice,
        OperationV2::ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2 {
            reason: KeyReplacementReasonV2::Manual,
            key_id: wk1_id,
            key_parents: vec![wk0_id],
            previous_keys: vec![
                chain_workspace_key_v2(
                    &wk1,
                    &WorkspaceKeyChainContextV2 {
                        workspace: ws,
                        new_key_id: wk1_id,
                        parent_key_id: wk0_id,
                    },
                    &wk0,
                    &alice.device_certificate,
                    0,
                )
                .unwrap(),
            ],
            covered_accounts: vec![CoveredAccountSequence {
                account: alice.account,
                sequence: u64::MAX,
            }],
        }),
    );
    assert_eq!(
        dag.insert_v2(&bogus_cov, &accounts),
        Err(DagError::AccountAhead)
    );

    // 4. B5: Folder share link revocation triggers needs_new_version on child doc
    let folder_id = Id([0x61; 16]);
    let child_doc_id = Id([0x62; 16]);
    let link_id = Id([0x63; 16]);
    let grant_sk = signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap();
    let h_link = dag
        .insert_v2(
            &sign_v2(
                ws,
                vec![h0],
                vec![h0],
                3_000,
                &alice,
                OperationV2::CreateShareLink(CreateShareLinkV2 {
                    link: link_id,
                    resource: folder_id,
                    level: crate::authorization::ShareLevel::Edit,
                    expires: None,
                    guest_limit: None,
                    grant_key: SignaturePublicKey(grant_sk.verifying_key()),
                    access_token: Hash([0x99; 48]),
                    invitee_name: None,
                }),
            ),
            &accounts,
        )
        .unwrap();
    let mut rdag = ResourceKeyDag::default();
    let rk0_id = Hash([0xaa; 48]);
    rdag.insert(ResourceKeyNode {
        key_id: rk0_id,
        workspace_key_id: wk0_id,
        authorization: AuthorizationRefV2 {
            heads: vec![h_link],
        },
        key_parents: vec![],
        author_certificate: alice.device_certificate,
        is_legacy_v1: false,
    })
    .unwrap();
    rdag.record_link_wrap(rk0_id, link_id);
    let state_before_revoke = dag.resolve_current(&accounts).unwrap();
    assert!(!rdag.needs_new_version(&dag, &state_before_revoke, child_doc_id));
    // Now revoke the folder share link -> child_doc_id MUST require new version!
    let _h_rev = dag
        .insert_v2(
            &sign_v2(
                ws,
                vec![h_link],
                vec![h_link],
                4_000,
                &alice,
                OperationV2::RevokeShareLink(crate::authorization::RevokeShareLink {
                    link: link_id,
                }),
            ),
            &accounts,
        )
        .unwrap();
    let state_after_revoke = dag.resolve_current(&accounts).unwrap();
    assert!(rdag.needs_new_version(&dag, &state_after_revoke, child_doc_id));

    // Transitive poison quarantine: poisoning rk0 also quarantines child rk1
    let rk1_id = Hash([0xbb; 48]);
    rdag.insert(ResourceKeyNode {
        key_id: rk1_id,
        workspace_key_id: wk0_id,
        authorization: AuthorizationRefV2 {
            heads: vec![h_link],
        },
        key_parents: vec![rk0_id],
        author_certificate: alice.device_certificate,
        is_legacy_v1: false,
    })
    .unwrap();
    rdag.mark_poisoned(rk0_id);
    assert!(!rdag.contains_valid(&rk0_id));
    assert!(!rdag.contains_valid(&rk1_id));

    // 5. M1: Condorcet cycle candidates return identical winner across all permutations
    let auth = AuthorizationRefV2 { heads: vec![h0] };
    let cand_a = SnapshotCandidate {
        index: 0,
        authorization: auth.clone(),
        sender_certificate: Hash([0x01; 48]),
        header_sequence: 1,
        covers: vec![Coverage {
            sender_certificate: Hash([0xaa; 48]),
            last_sequence: 1,
        }],
    };
    let cand_b = SnapshotCandidate {
        index: 1,
        authorization: auth.clone(),
        sender_certificate: Hash([0x03; 48]),
        header_sequence: 1,
        covers: vec![Coverage {
            sender_certificate: Hash([0xaa; 48]),
            last_sequence: 2,
        }],
    };
    let cand_c = SnapshotCandidate {
        index: 2,
        authorization: auth,
        sender_certificate: Hash([0x02; 48]),
        header_sequence: 1,
        covers: vec![Coverage {
            sender_certificate: Hash([0xbb; 48]),
            last_sequence: 1,
        }],
    };
    let perms = [
        [cand_a.clone(), cand_b.clone(), cand_c.clone()],
        [cand_a.clone(), cand_c.clone(), cand_b.clone()],
        [cand_b.clone(), cand_a.clone(), cand_c.clone()],
        [cand_b.clone(), cand_c.clone(), cand_a.clone()],
        [cand_c.clone(), cand_a.clone(), cand_b.clone()],
        [cand_c, cand_b, cand_a],
    ];
    let first_winner = select_base_snapshot_v2(&dag, &perms[0]);
    for p in &perms[1..] {
        assert_eq!(select_base_snapshot_v2(&dag, p), first_winner);
    }
}

#[test]
fn apply_with_accounts_rolls_back_on_rejection_and_retains_on_accept() {
    use crate::account::KeyRecord;
    use crate::sync::{AnyObject, Submission};

    let owner = TestAccount::new(1);
    let mut bob = TestAccount::new(2);
    let bob_enc_rec = signed(
        &bob.certification,
        sig_label::ACCOUNT_ENCRYPTION_KEY,
        bob.log.next_content(
            5,
            AccountRecordBody::AccountEncryptionKey(KeyRecord {
                generation: 0,
                key: crate::testing::kem_public(),
            }),
        ),
    )
    .unwrap();
    bob.log.apply(&bob_enc_rec).unwrap();
    let stranger = TestAccount::new(3);
    let ws = Id([0x55; 16]);
    let wk = [0x22; 32];

    let (create, wk_id) = create_ws_v2(ws, &owner, &wk);
    let h0 = authorization_entry_hash_v2(&create);
    let mut accounts = BTreeMap::new();
    accounts.insert(owner.account, owner.log.clone());
    let mut view = FederatedWorkspaceView::create_v2(&create, accounts).unwrap();

    // Rejected submission signed by non-member must roll back extra_accounts completely.
    let forged = sign_v2(
        ws,
        vec![h0],
        vec![h0],
        20,
        &stranger,
        OperationV2::AddMember(AddMemberV2 {
            account: bob.account,
            identity_fingerprint: bob.log.fingerprint(),
            role: Id::OWNER_ROLE,
            home_server: None,
            address: None,
        }),
    );
    let bad_sub = Submission {
        objects: vec![AnyObject::AuthorizationEntryV2(forged).to_object()],
    };
    assert!(
        view.apply_with_accounts(&bad_sub, &[bob.log.clone(), stranger.log.clone()])
            .is_err()
    );
    assert!(!view.directory().accounts.contains_key(&bob.account));
    assert!(!view.directory().accounts.contains_key(&stranger.account));

    // Accepted AddMember + WorkspaceKeyDeliveryV2 retains bob, and drops unreferenced stranger.
    let add_bob = sign_v2(
        ws,
        vec![h0],
        vec![h0],
        30,
        &owner,
        OperationV2::AddMember(AddMemberV2 {
            account: bob.account,
            identity_fingerprint: bob.log.fingerprint(),
            role: Id::OWNER_ROLE,
            home_server: None,
            address: None,
        }),
    );
    let h_add = authorization_entry_hash_v2(&add_bob);
    let bob_enc = bob.log.usable_encryption_key().unwrap();
    let delivery = deliver_workspace_key_v2(
        WorkspaceKeyContextV2 {
            workspace: ws,
            workspace_key_id: wk_id,
            recipient_account: bob.account,
            encryption_generation: bob_enc.generation,
        },
        &wk,
        &bob_enc.key,
        SignerV2 {
            certificate: owner.device_certificate,
            account_sequence: owner.log.sequence(),
            authorization: AuthorizationRefV2 { heads: vec![h_add] },
        },
        &owner.device_signing,
    )
    .unwrap();
    let good_sub = Submission {
        objects: vec![
            AnyObject::AuthorizationEntryV2(add_bob).to_object(),
            AnyObject::WorkspaceKeyDeliveryV2(delivery).to_object(),
        ],
    };
    let admitted = view
        .apply_with_accounts(&good_sub, &[bob.log.clone(), stranger.log.clone()])
        .unwrap();
    assert_eq!(admitted.len(), 2);
    assert!(view.directory().accounts.contains_key(&bob.account));
    assert!(
        !view.directory().accounts.contains_key(&stranger.account),
        "unreferenced extra account must be pruned after apply"
    );
}

#[test]
fn out_of_scope_restricted_device_has_no_effective_permissions_and_historical_revocation_covered() {
    use crate::account::ScopeEntry;

    // Build an account that had a full device revoked BEFORE the workspace was created.
    let mut inner = crate::testing::TestAccount::new();
    let active_dev = inner.device(DeviceKind::Full);
    let old_dev = inner.device(DeviceKind::Full);
    inner.revoke(&old_dev);
    let owner = TestAccount {
        account: inner.account,
        certification: inner.certification.clone_key(),
        device_signing: active_dev.key,
        device_certificate: active_dev.certificate,
        log: inner.log(),
    };

    // Brand-new workspace created AFTER historical device revocation must NOT
    // immediately require key replacement.
    let ws_a = Id([0xA1; 16]);
    let ws_b = Id([0xB2; 16]);
    let wk = [0x33; 32];
    let (create, _) = create_ws_v2(ws_a, &owner, &wk);
    let accounts = BTreeMap::from([(owner.account, owner.log.clone())]);
    let view = FederatedWorkspaceView::create_v2(&create, accounts).unwrap();
    assert!(!view.current_state().needs_key_replacement);

    // Restricted device scoped ONLY to ws_b must have `None` (not `Some(NONE)`)
    // effective permissions in ws_a.
    let foreign_restricted = DeviceKind::Restricted(vec![ScopeEntry {
        workspace: ws_b,
        resource: None,
        permissions: Permissions::ALL,
    }]);
    assert!(
        view.current_state()
            .effective_permissions(&owner.account, &foreign_restricted)
            .is_none()
    );
    let in_scope_restricted = DeviceKind::Restricted(vec![ScopeEntry {
        workspace: ws_a,
        resource: None,
        permissions: Permissions::of(&[Permission::Edit]),
    }]);
    assert_eq!(
        view.current_state()
            .effective_permissions(&owner.account, &in_scope_restricted),
        Some(Permissions::of(&[Permission::Edit]))
    );
}

#[test]
fn notification_v2_rejects_oversized_excerpt_and_link_keys_v2_rejects_duplicates() {
    let owner = TestAccount::new(11);
    let ws = Id([0x61; 16]);
    let res = Id([0x62; 16]);
    let link = Id([0x63; 16]);
    let recipient_pk = crate::testing::kem_public();
    let signer = SignerV2 {
        certificate: owner.device_certificate,
        account_sequence: owner.log.sequence(),
        authorization: AuthorizationRefV2 {
            heads: vec![Hash([0x11; 48])],
        },
    };

    let oversized = crate::content::NotificationBody {
        kind: crate::content::NotificationType::Mention,
        workspace: ws,
        resource: res,
        comment: None,
        excerpt: vec![b'x'; crate::content::NOTIFICATION_EXCERPT + 1],
        created: 100,
    };
    let err = seal_notification_v2(
        NotificationContextV2 {
            workspace: ws,
            recipient_account: owner.account,
            encryption_generation: 0,
            signer: signer.clone(),
        },
        &oversized,
        &recipient_pk,
        &owner.device_signing,
    )
    .unwrap_err();
    assert_eq!(err, crate::wire::Error::InvalidLength);

    let rk = [0x44; 32];
    let rk_id = resource_key_id(
        &ResourceKeyIdContext {
            workspace: ws,
            resource: res,
            workspace_key_id: Hash([0x22; 48]),
            key_parents: vec![],
            author_certificate: owner.device_certificate,
        },
        &rk,
    );
    let lk = [0x55; 32];
    let dup_err = wrap_link_keys_v2(
        ws,
        link,
        &lk,
        &[(res, rk_id, &rk), (res, rk_id, &rk)],
        signer,
        &owner.device_signing,
        0,
    )
    .unwrap_err();
    assert_eq!(dup_err, crate::wire::Error::InvalidValue);
}

#[test]
fn resource_key_excerpt_v2_admits_viewer_rotation_when_resource_needs_new_version() {
    use crate::sync::{AnyObject, Submission};

    let owner = TestAccount::new(12);
    let viewer = TestAccount::new(13);
    let removed = TestAccount::new(14);
    let ws = Id([0x71; 16]);
    let res = Id([0x72; 16]);
    let wk1 = [0x21; 32];
    let wk2 = [0x22; 32];
    let rk1 = [0x31; 32];
    let rk2 = [0x32; 32];

    let (create, wk1_id) = create_ws_v2(ws, &owner, &wk1);
    let h0 = authorization_entry_hash_v2(&create);

    // Define a Viewer role (no Edit / no ManageWorkspace) and add both `viewer` and `removed`.
    let viewer_salt = [0x01; 16];
    let viewer_role = derive_role_id(ws, owner.account, owner.device_certificate, viewer_salt);
    let role_name = dummy_meta_v2(wk1_id, &wk1, owner.device_certificate);
    let define_viewer = sign_v2(
        ws,
        vec![h0],
        vec![h0],
        10,
        &owner,
        OperationV2::DefineRole(RoleDefinitionV2 {
            role: viewer_role,
            salt: viewer_salt,
            permissions: Permissions::NONE,
            name: role_name,
        }),
    );
    let h1 = authorization_entry_hash_v2(&define_viewer);

    let add_viewer = sign_v2(
        ws,
        vec![h1],
        vec![h1],
        11,
        &owner,
        OperationV2::AddMember(AddMemberV2 {
            account: viewer.account,
            identity_fingerprint: viewer.log.fingerprint(),
            role: viewer_role,
            home_server: None,
            address: None,
        }),
    );
    let h2 = authorization_entry_hash_v2(&add_viewer);

    let add_removed = sign_v2(
        ws,
        vec![h2],
        vec![h2],
        12,
        &owner,
        OperationV2::AddMember(AddMemberV2 {
            account: removed.account,
            identity_fingerprint: removed.log.fingerprint(),
            role: viewer_role,
            home_server: None,
            address: None,
        }),
    );
    let h3 = authorization_entry_hash_v2(&add_removed);

    let accounts = BTreeMap::from([
        (owner.account, owner.log.clone()),
        (viewer.account, viewer.log.clone()),
        (removed.account, removed.log.clone()),
    ]);
    let mut view = FederatedWorkspaceView::create_v2(&create, accounts)
        .unwrap()
        .for_guest();
    view.apply(&Submission {
        objects: vec![
            AnyObject::AuthorizationEntryV2(define_viewer).to_object(),
            AnyObject::AuthorizationEntryV2(add_viewer).to_object(),
            AnyObject::AuthorizationEntryV2(add_removed).to_object(),
        ],
    })
    .unwrap();

    // Owner creates initial resource key `rk1` under `wk1`.
    let rk1_item = build_resource_key_item_v2(
        ws,
        res,
        wk1_id,
        &wk1,
        &rk1,
        &[],
        &owner.device_certificate,
        0,
        0,
    )
    .unwrap();
    let rk1_id = rk1_item.key_id;
    let rk1_batch = ResourceKeysV2::sign(
        ws,
        wk1_id,
        SignerV2 {
            certificate: owner.device_certificate,
            account_sequence: owner.log.sequence(),
            authorization: AuthorizationRefV2 { heads: vec![h3] },
        },
        vec![rk1_item],
        &owner.device_signing,
    )
    .unwrap();
    view.apply(&Submission {
        objects: vec![AnyObject::ResourceKeysV2(rk1_batch).to_object()],
    })
    .unwrap();

    // Owner removes `removed` and rotates the workspace key to `wk2`.
    let remove_entry = sign_v2(
        ws,
        vec![h3],
        vec![h3],
        13,
        &owner,
        OperationV2::RemoveMember(RemoveMember {
            account: removed.account,
        }),
    );
    let h4 = authorization_entry_hash_v2(&remove_entry);

    let wk2_id = workspace_key_id(
        &WorkspaceKeyIdContext {
            workspace: ws,
            auth_parents: vec![h4],
            key_parents: vec![wk1_id],
            author_certificate: owner.device_certificate,
        },
        &wk2,
    );
    let chained_wk1 = chain_workspace_key_v2(
        &wk2,
        &WorkspaceKeyChainContextV2 {
            workspace: ws,
            new_key_id: wk2_id,
            parent_key_id: wk1_id,
        },
        &wk1,
        &owner.device_certificate,
        0,
    )
    .unwrap();
    let rotate_wk = sign_v2(
        ws,
        vec![h4],
        vec![h4],
        14,
        &owner,
        OperationV2::ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2 {
            reason: KeyReplacementReasonV2::MemberRemoved,
            key_id: wk2_id,
            key_parents: vec![wk1_id],
            previous_keys: vec![chained_wk1],
            covered_accounts: vec![],
        }),
    );
    let h5 = authorization_entry_hash_v2(&rotate_wk);
    view.apply(&Submission {
        objects: vec![
            AnyObject::AuthorizationEntryV2(remove_entry).to_object(),
            AnyObject::AuthorizationEntryV2(rotate_wk).to_object(),
        ],
    })
    .unwrap();

    // Now the full-device Viewer (without Edit/ManageWorkspace) rotates `res`
    // because `needs_new_version` is true, and submits a `ResourceKeyExcerptV2`.
    let rk2_item = build_resource_key_item_v2(
        ws,
        res,
        wk2_id,
        &wk2,
        &rk2,
        &[(rk1_id, &rk1)],
        &viewer.device_certificate,
        0,
        0,
    )
    .unwrap();
    let rk2_batch = ResourceKeysV2::sign(
        ws,
        wk2_id,
        SignerV2 {
            certificate: viewer.device_certificate,
            account_sequence: viewer.log.sequence(),
            authorization: AuthorizationRefV2 { heads: vec![h5] },
        },
        vec![rk2_item],
        &viewer.device_signing,
    )
    .unwrap();
    let excerpt = rk2_batch.excerpt(0).unwrap();
    view.apply(&Submission {
        objects: vec![AnyObject::ResourceKeyExcerptV2(excerpt).to_object()],
    })
    .expect("excerpt admission must allow full-device viewer rotation just like ResourceKeysV2");
}
