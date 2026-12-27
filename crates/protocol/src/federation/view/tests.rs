use std::collections::BTreeMap;

use super::*;
use crate::account::DeviceKind;
use crate::federation::{
    AuthorizationEntryContentV2, AuthorizationRefV2, ContentHeaderV2, CreateWorkspaceV2,
    EncryptedMetadataV2, ResourceKeysV2, SignerV2, WorkspaceKeyContextId, WorkspaceKeyIdContext,
    WorkspaceSettingsV2, build_resource_key_item_v2, seal_update_batch_v2, workspace_key_id,
    workspace_metadata_key_v2,
};
use crate::testing::{CloneKey, TestAccount};
use crate::wire::label::aead;
use crate::wire::ops::{encrypt_v2, signed};

#[test]
fn replay_object_and_v2_content_apply_preserve_sequence_tracking_and_atomic_rollback() {
    let mut acct = TestAccount::new();
    let dev = acct.device(DeviceKind::Full);
    let log = acct.log();
    let ws = Id([0x91; 16]);
    let res = Id([0x92; 16]);
    let wk = [0x41; 32];
    let rk = [0x52; 32];

    let wk_id = workspace_key_id(
        &WorkspaceKeyIdContext {
            workspace: ws,
            auth_parents: vec![],
            key_parents: vec![],
            author_certificate: dev.certificate,
        },
        &wk,
    );
    let meta_ctx = WorkspaceKeyContextId {
        workspace: ws,
        workspace_key_id: wk_id,
    };
    let meta_key = workspace_metadata_key_v2(&wk, &meta_ctx).unwrap();
    let private_settings = EncryptedMetadataV2 {
        workspace_key_id: wk_id,
        ciphertext: encrypt_v2(
            meta_key.as_slice(),
            aead::WORKSPACE_METADATA_V2,
            &meta_ctx,
            b"test",
            &dev.certificate,
            0,
        )
        .unwrap(),
    };
    let create = signed(
        &dev.key,
        sig_label::AUTHORIZATION_ENTRY_V2,
        AuthorizationEntryContentV2 {
            workspace: ws,
            parents: vec![],
            auth_parents: vec![],
            author_account: acct.account,
            author_account_sequence: log.sequence(),
            author_certificate: dev.certificate,
            created: 1,
            operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                owner_fingerprint: log.fingerprint(),
                roles: vec![],
                settings: WorkspaceSettingsV2 {
                    trash_retention_days: 30,
                    history_retention_days: 30,
                    private_settings,
                },
                key_id: wk_id,
            }),
        },
    )
    .unwrap();
    let h0 = authorization_entry_hash_v2(&create);
    let mut view =
        FederatedWorkspaceView::create_v2(&create, BTreeMap::from([(acct.account, log.clone())]))
            .unwrap();

    let signer = SignerV2 {
        authorization: AuthorizationRefV2 { heads: vec![h0] },
        account_sequence: log.sequence(),
        certificate: dev.certificate,
    };
    let rk_item =
        build_resource_key_item_v2(ws, res, wk_id, &wk, &rk, &[], &dev.certificate, 0, 0).unwrap();
    let rk_id = rk_item.key_id;
    let rk_obj = AnyObject::ResourceKeysV2(
        ResourceKeysV2::sign(ws, wk_id, signer.clone(), vec![rk_item], &dev.key).unwrap(),
    )
    .to_object();
    view.replay_object(&rk_obj).unwrap();

    let mk_update = |sequence: u64, body: &[u8], generation: u32| {
        let batch = seal_update_batch_v2(
            ContentHeaderV2 {
                workspace: ws,
                resource: res,
                resource_key_id: rk_id,
                signer: signer.clone(),
                sequence,
            },
            body,
            &rk,
            &dev.key,
            generation,
        )
        .unwrap();
        AnyObject::UpdateBatchV2(batch).to_object()
    };

    let u1_a = mk_update(1, b"first", 0);
    let u1_b = mk_update(1, b"equivocated", 1);
    let u2_a = mk_update(2, b"second", 2);
    let u2_b = mk_update(2, b"second-conflict", 3);

    // 1. replay_object records sequence=1 and rejects equivocated sequence=1.
    let admitted_u1 = view.replay_object(&u1_a).unwrap();
    assert!(!admitted_u1.existing);
    assert!(view.replay_object(&u1_a).unwrap().existing);
    assert_eq!(view.replay_object(&u1_b), Err(Rejection::Duplicate));

    // 2. Multi-object content apply rolls back newly inserted sequence=2 when
    //    a later object in the same submission fails, while preserving sequence=1.
    let failed = view.apply(&Submission {
        objects: vec![u2_a.clone(), u2_b.clone()],
    });
    assert_eq!(failed, Err((1, Rejection::Duplicate)));
    // Sequence 1 is still tracked:
    assert_eq!(view.replay_object(&u1_b), Err(Rejection::Duplicate));
    // Sequence 2 was rolled back cleanly so u2_b can now be admitted fresh:
    let admitted_u2 = view
        .apply(&Submission {
            objects: vec![u2_b],
        })
        .unwrap();
    assert!(!admitted_u2[0].existing);
    assert_eq!(
        view.apply(&Submission {
            objects: vec![u2_a],
        }),
        Err((0, Rejection::Duplicate))
    );
}

#[test]
fn replay_object_rolls_back_dag_heads_when_concurrently_removed_member_entry_is_forbidden() {
    use crate::authorization::RemoveMember;
    use crate::federation::{AddMemberV2, RoleDefinitionV2, derive_role_id};

    let mut owner_acct = TestAccount::new();
    let owner_dev = owner_acct.device(DeviceKind::Full);
    let owner_log = owner_acct.log();

    let mut bob_acct = TestAccount::new();
    let bob_dev = bob_acct.device(DeviceKind::Full);
    let bob_log = bob_acct.log();

    let ws = Id([0xA7; 16]);
    let wk = [0x61; 32];
    let wk_id = workspace_key_id(
        &WorkspaceKeyIdContext {
            workspace: ws,
            auth_parents: vec![],
            key_parents: vec![],
            author_certificate: owner_dev.certificate,
        },
        &wk,
    );
    let meta_ctx = WorkspaceKeyContextId {
        workspace: ws,
        workspace_key_id: wk_id,
    };
    let meta_key = workspace_metadata_key_v2(&wk, &meta_ctx).unwrap();
    let enc_meta = |plaintext: &[u8], generation: u32| EncryptedMetadataV2 {
        workspace_key_id: wk_id,
        ciphertext: encrypt_v2(
            meta_key.as_slice(),
            aead::WORKSPACE_METADATA_V2,
            &meta_ctx,
            plaintext,
            &owner_dev.certificate,
            generation,
        )
        .unwrap(),
    };

    let admin_salt = [0x11; 16];
    let admin_role = derive_role_id(ws, owner_acct.account, owner_dev.certificate, admin_salt);
    let create = signed(
        &owner_dev.key,
        sig_label::AUTHORIZATION_ENTRY_V2,
        AuthorizationEntryContentV2 {
            workspace: ws,
            parents: vec![],
            auth_parents: vec![],
            author_account: owner_acct.account,
            author_account_sequence: owner_log.sequence(),
            author_certificate: owner_dev.certificate,
            created: 1,
            operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                owner_fingerprint: owner_log.fingerprint(),
                roles: vec![RoleDefinitionV2 {
                    role: admin_role,
                    salt: admin_salt,
                    name: enc_meta(b"Admin", 0),
                    permissions: Permissions::ALL,
                }],
                settings: WorkspaceSettingsV2 {
                    trash_retention_days: 30,
                    history_retention_days: 30,
                    private_settings: enc_meta(b"ws", 1),
                },
                key_id: wk_id,
            }),
        },
    )
    .unwrap();
    let h0 = authorization_entry_hash_v2(&create);

    let mut view = FederatedWorkspaceView::create_v2(
        &create,
        BTreeMap::from([
            (owner_acct.account, owner_log.clone()),
            (bob_acct.account, bob_log.clone()),
        ]),
    )
    .unwrap();

    // Owner adds Bob with `admin_role` (`Permissions::ALL`).
    let add_bob = signed(
        &owner_dev.key,
        sig_label::AUTHORIZATION_ENTRY_V2,
        AuthorizationEntryContentV2 {
            workspace: ws,
            parents: vec![h0],
            auth_parents: vec![h0],
            author_account: owner_acct.account,
            author_account_sequence: owner_log.sequence(),
            author_certificate: owner_dev.certificate,
            created: 2,
            operation: OperationV2::AddMember(AddMemberV2 {
                account: bob_acct.account,
                identity_fingerprint: bob_log.fingerprint(),
                role: admin_role,
                home_server: None,
                address: None,
            }),
        },
    )
    .unwrap();
    let h_add = authorization_entry_hash_v2(&add_bob);
    view.replay_object(&AnyObject::AuthorizationEntryV2(add_bob).to_object())
        .unwrap();

    // Owner removes Bob at `h_remove` (referencing `h_add`).
    let remove_bob = signed(
        &owner_dev.key,
        sig_label::AUTHORIZATION_ENTRY_V2,
        AuthorizationEntryContentV2 {
            workspace: ws,
            parents: vec![h_add],
            auth_parents: vec![h_add],
            author_account: owner_acct.account,
            author_account_sequence: owner_log.sequence(),
            author_certificate: owner_dev.certificate,
            created: 3,
            operation: OperationV2::RemoveMember(RemoveMember {
                account: bob_acct.account,
            }),
        },
    )
    .unwrap();
    let h_remove = authorization_entry_hash_v2(&remove_bob);
    view.replay_object(&AnyObject::AuthorizationEntryV2(remove_bob).to_object())
        .unwrap();

    let heads_before = view.dag().all_heads();
    let current_heads_before = view.dag().current_heads();
    assert_eq!(heads_before, vec![h_remove]);

    // Concurrently (referencing `h_add`), Bob signed a valid `DefineRole`
    // entry `bob_entry`, which passes `dag.insert_v2` signature/parent checks
    // and is then rejected as `Rejection::Forbidden` by state resolution.
    let bob_role_salt = [0x22; 16];
    let bob_role = derive_role_id(ws, bob_acct.account, bob_dev.certificate, bob_role_salt);
    let bob_role_name = EncryptedMetadataV2 {
        workspace_key_id: wk_id,
        ciphertext: encrypt_v2(
            meta_key.as_slice(),
            aead::WORKSPACE_METADATA_V2,
            &meta_ctx,
            b"BobRole",
            &bob_dev.certificate,
            0,
        )
        .unwrap(),
    };
    let bob_entry = signed(
        &bob_dev.key,
        sig_label::AUTHORIZATION_ENTRY_V2,
        AuthorizationEntryContentV2 {
            workspace: ws,
            parents: vec![h_add],
            auth_parents: vec![h_add],
            author_account: bob_acct.account,
            author_account_sequence: bob_log.sequence(),
            author_certificate: bob_dev.certificate,
            created: 4,
            operation: OperationV2::DefineRole(RoleDefinitionV2 {
                role: bob_role,
                salt: bob_role_salt,
                name: bob_role_name,
                permissions: Permissions::NONE,
            }),
        },
    )
    .unwrap();
    let h_bob = authorization_entry_hash_v2(&bob_entry);
    let bob_obj = AnyObject::AuthorizationEntryV2(bob_entry).to_object();

    assert_eq!(view.replay_object(&bob_obj), Err(Rejection::Forbidden));
    assert!(
        view.dag().node(&h_bob).is_none(),
        "rejected DAG node must be rolled back on replay_object Err"
    );
    assert_eq!(view.dag().all_heads(), heads_before);
    assert_eq!(view.dag().current_heads(), current_heads_before);
}

#[test]
fn verify_member_signer_returns_pending_when_account_log_is_behind_new_device() {
    let mut acct = TestAccount::new();
    let dev1 = acct.device(DeviceKind::Full);
    let stale_log = acct.log();
    let ws = Id([0xB1; 16]);
    let res = Id([0xB2; 16]);
    let wk = [0x31; 32];
    let rk = [0x32; 32];

    let wk_id = workspace_key_id(
        &WorkspaceKeyIdContext {
            workspace: ws,
            auth_parents: vec![],
            key_parents: vec![],
            author_certificate: dev1.certificate,
        },
        &wk,
    );
    let meta_ctx = WorkspaceKeyContextId {
        workspace: ws,
        workspace_key_id: wk_id,
    };
    let meta_key = workspace_metadata_key_v2(&wk, &meta_ctx).unwrap();
    let private_settings = EncryptedMetadataV2 {
        workspace_key_id: wk_id,
        ciphertext: encrypt_v2(
            meta_key.as_slice(),
            aead::WORKSPACE_METADATA_V2,
            &meta_ctx,
            b"ws",
            &dev1.certificate,
            0,
        )
        .unwrap(),
    };
    let create = signed(
        &dev1.key,
        sig_label::AUTHORIZATION_ENTRY_V2,
        AuthorizationEntryContentV2 {
            workspace: ws,
            parents: vec![],
            auth_parents: vec![],
            author_account: acct.account,
            author_account_sequence: stale_log.sequence(),
            author_certificate: dev1.certificate,
            created: 1,
            operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                owner_fingerprint: stale_log.fingerprint(),
                roles: vec![],
                settings: WorkspaceSettingsV2 {
                    trash_retention_days: 30,
                    history_retention_days: 30,
                    private_settings,
                },
                key_id: wk_id,
            }),
        },
    )
    .unwrap();
    let h0 = authorization_entry_hash_v2(&create);
    let mut view = FederatedWorkspaceView::create_v2(
        &create,
        BTreeMap::from([(acct.account, stale_log.clone())]),
    )
    .unwrap();

    let rk_item =
        build_resource_key_item_v2(ws, res, wk_id, &wk, &rk, &[], &dev1.certificate, 0, 0).unwrap();
    let rk_id = rk_item.key_id;
    let rk_obj = AnyObject::ResourceKeysV2(
        ResourceKeysV2::sign(
            ws,
            wk_id,
            SignerV2 {
                authorization: AuthorizationRefV2 { heads: vec![h0] },
                account_sequence: stale_log.sequence(),
                certificate: dev1.certificate,
            },
            vec![rk_item],
            &dev1.key,
        )
        .unwrap(),
    )
    .to_object();
    view.replay_object(&rk_obj).unwrap();

    // Enroll a second device on `acct`, advancing `account_sequence`, without
    // updating `view`'s AccountLog yet.
    let dev2 = acct.device(DeviceKind::Full);
    let fresh_log = acct.log();
    assert!(fresh_log.sequence() > stale_log.sequence());

    let batch = seal_update_batch_v2(
        ContentHeaderV2 {
            workspace: ws,
            resource: res,
            resource_key_id: rk_id,
            signer: SignerV2 {
                authorization: AuthorizationRefV2 { heads: vec![h0] },
                account_sequence: fresh_log.sequence(),
                certificate: dev2.certificate,
            },
            sequence: 1,
        },
        b"from new device",
        &rk,
        &dev2.key,
        0,
    )
    .unwrap();
    let sub = Submission {
        objects: vec![AnyObject::UpdateBatchV2(batch).to_object()],
    };

    // Before `fresh_log` arrives, the view must park this as Pending, NOT Forbidden.
    assert_eq!(view.apply(&sub), Err((0, Rejection::Pending)));

    // Once `fresh_log` arrives, admission succeeds.
    view.update_account(fresh_log);
    assert!(view.apply(&sub).is_ok());
}

#[test]
fn recipient_encryption_generation_pending_when_ahead_and_ok_on_historical_replay() {
    use crate::federation::{AddMemberV2, WorkspaceKeyContextV2, deliver_workspace_key_v2};

    let mut alice = TestAccount::new();
    let alice_dev = alice.device(DeviceKind::Full);
    let alice_log = alice.log();

    let mut bob = TestAccount::new();
    let bob_dev1 = bob.device(DeviceKind::Full);
    let bob_dev2 = bob.device(DeviceKind::Full);
    let cert_key = bob.certification.clone_key();
    bob.push(
        &cert_key,
        sig_label::ACCOUNT_ENCRYPTION_KEY,
        crate::account::AccountRecordBody::AccountEncryptionKey(crate::account::KeyRecord {
            generation: 0,
            key: crate::testing::kem_public(),
        }),
    );
    let bob_log_gen0 = bob.log();
    let bob_enc0 = bob_log_gen0.usable_encryption_key().unwrap().clone();
    assert_eq!(bob_enc0.generation, 0);

    let ws = Id([0xC1; 16]);
    let wk = [0x71; 32];
    let wk_id = workspace_key_id(
        &WorkspaceKeyIdContext {
            workspace: ws,
            auth_parents: vec![],
            key_parents: vec![],
            author_certificate: alice_dev.certificate,
        },
        &wk,
    );
    let meta_ctx = WorkspaceKeyContextId {
        workspace: ws,
        workspace_key_id: wk_id,
    };
    let meta_key = workspace_metadata_key_v2(&wk, &meta_ctx).unwrap();
    let private_settings = EncryptedMetadataV2 {
        workspace_key_id: wk_id,
        ciphertext: encrypt_v2(
            meta_key.as_slice(),
            aead::WORKSPACE_METADATA_V2,
            &meta_ctx,
            b"ws",
            &alice_dev.certificate,
            0,
        )
        .unwrap(),
    };
    let create = signed(
        &alice_dev.key,
        sig_label::AUTHORIZATION_ENTRY_V2,
        AuthorizationEntryContentV2 {
            workspace: ws,
            parents: vec![],
            auth_parents: vec![],
            author_account: alice.account,
            author_account_sequence: alice_log.sequence(),
            author_certificate: alice_dev.certificate,
            created: 1,
            operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                owner_fingerprint: alice_log.fingerprint(),
                roles: vec![],
                settings: WorkspaceSettingsV2 {
                    trash_retention_days: 30,
                    history_retention_days: 30,
                    private_settings,
                },
                key_id: wk_id,
            }),
        },
    )
    .unwrap();
    let h0 = authorization_entry_hash_v2(&create);

    let mut view = FederatedWorkspaceView::create_v2(
        &create,
        BTreeMap::from([
            (alice.account, alice_log.clone()),
            (bob.account, bob_log_gen0.clone()),
        ]),
    )
    .unwrap();

    let add_bob = signed(
        &alice_dev.key,
        sig_label::AUTHORIZATION_ENTRY_V2,
        AuthorizationEntryContentV2 {
            workspace: ws,
            parents: vec![h0],
            auth_parents: vec![h0],
            author_account: alice.account,
            author_account_sequence: alice_log.sequence(),
            author_certificate: alice_dev.certificate,
            created: 2,
            operation: OperationV2::AddMember(AddMemberV2 {
                account: bob.account,
                identity_fingerprint: bob_log_gen0.fingerprint(),
                role: Id::OWNER_ROLE,
                home_server: None,
                address: None,
            }),
        },
    )
    .unwrap();
    let h_add = authorization_entry_hash_v2(&add_bob);
    view.replay_object(&AnyObject::AuthorizationEntryV2(add_bob).to_object())
        .unwrap();

    let signer = SignerV2 {
        authorization: AuthorizationRefV2 { heads: vec![h_add] },
        account_sequence: alice_log.sequence(),
        certificate: alice_dev.certificate,
    };
    let delivery_gen0 = AnyObject::WorkspaceKeyDeliveryV2(
        deliver_workspace_key_v2(
            WorkspaceKeyContextV2 {
                workspace: ws,
                workspace_key_id: wk_id,
                recipient_account: bob.account,
                encryption_generation: 0,
            },
            &wk,
            &bob_enc0.key,
            signer.clone(),
            &alice_dev.key,
        )
        .unwrap(),
    )
    .to_object();

    // Bob revokes dev2 and rotates encryption key to generation 1.
    let _ = bob_dev1;
    bob.revoke(&bob_dev2);
    let cert_key = bob.certification.clone_key();
    bob.push(
        &cert_key,
        sig_label::ACCOUNT_ENCRYPTION_KEY,
        crate::account::AccountRecordBody::AccountEncryptionKey(crate::account::KeyRecord {
            generation: 1,
            key: crate::testing::kem_public(),
        }),
    );
    let bob_log_gen1 = bob.log();
    let bob_enc1 = bob_log_gen1.usable_encryption_key().unwrap().clone();
    assert_eq!(bob_enc1.generation, 1);

    let delivery_gen1 = AnyObject::WorkspaceKeyDeliveryV2(
        deliver_workspace_key_v2(
            WorkspaceKeyContextV2 {
                workspace: ws,
                workspace_key_id: wk_id,
                recipient_account: bob.account,
                encryption_generation: 1,
            },
            &wk,
            &bob_enc1.key,
            signer,
            &alice_dev.key,
        )
        .unwrap(),
    )
    .to_object();

    // 1. View still has bob_log_gen0 -> delivery_gen1 must be Pending (not Invalid).
    assert_eq!(
        view.apply(&Submission {
            objects: vec![delivery_gen1.clone()],
        }),
        Err((0, Rejection::Pending))
    );

    // 2. Update view to bob_log_gen1 -> delivery_gen1 succeeds.
    view.update_account(bob_log_gen1);
    assert!(
        view.apply(&Submission {
            objects: vec![delivery_gen1],
        })
        .is_ok()
    );

    // 3. Live admission of stale delivery_gen0 is still Invalid,
    //    but historical replay via `replay_object` succeeds!
    assert_eq!(
        view.apply(&Submission {
            objects: vec![delivery_gen0.clone()],
        }),
        Err((0, Rejection::Invalid))
    );
    assert!(view.replay_object(&delivery_gen0).is_ok());
}

#[test]
fn delivery_before_add_member_returns_pending_and_after_removal_returns_forbidden() {
    use crate::authorization::RemoveMember;
    use crate::federation::{AddMemberV2, WorkspaceKeyContextV2, deliver_workspace_key_v2};

    let mut alice = TestAccount::new();
    let alice_dev = alice.device(DeviceKind::Full);
    let alice_log = alice.log();

    let mut bob = TestAccount::new();
    let _bob_dev = bob.device(DeviceKind::Full);
    let cert_key = bob.certification.clone_key();
    bob.push(
        &cert_key,
        sig_label::ACCOUNT_ENCRYPTION_KEY,
        crate::account::AccountRecordBody::AccountEncryptionKey(crate::account::KeyRecord {
            generation: 0,
            key: crate::testing::kem_public(),
        }),
    );
    let bob_log = bob.log();
    let bob_enc = bob_log.usable_encryption_key().unwrap().clone();

    let ws = Id([0xD1; 16]);
    let wk = [0x81; 32];
    let wk_id = workspace_key_id(
        &WorkspaceKeyIdContext {
            workspace: ws,
            auth_parents: vec![],
            key_parents: vec![],
            author_certificate: alice_dev.certificate,
        },
        &wk,
    );
    let meta_ctx = WorkspaceKeyContextId {
        workspace: ws,
        workspace_key_id: wk_id,
    };
    let meta_key = workspace_metadata_key_v2(&wk, &meta_ctx).unwrap();
    let private_settings = EncryptedMetadataV2 {
        workspace_key_id: wk_id,
        ciphertext: encrypt_v2(
            meta_key.as_slice(),
            aead::WORKSPACE_METADATA_V2,
            &meta_ctx,
            b"ws",
            &alice_dev.certificate,
            0,
        )
        .unwrap(),
    };
    let create = signed(
        &alice_dev.key,
        sig_label::AUTHORIZATION_ENTRY_V2,
        AuthorizationEntryContentV2 {
            workspace: ws,
            parents: vec![],
            auth_parents: vec![],
            author_account: alice.account,
            author_account_sequence: alice_log.sequence(),
            author_certificate: alice_dev.certificate,
            created: 1,
            operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                owner_fingerprint: alice_log.fingerprint(),
                roles: vec![],
                settings: WorkspaceSettingsV2 {
                    trash_retention_days: 30,
                    history_retention_days: 30,
                    private_settings,
                },
                key_id: wk_id,
            }),
        },
    )
    .unwrap();
    let h0 = authorization_entry_hash_v2(&create);

    let mut view = FederatedWorkspaceView::create_v2(
        &create,
        BTreeMap::from([
            (alice.account, alice_log.clone()),
            (bob.account, bob_log.clone()),
        ]),
    )
    .unwrap();

    // Delivery citing h0 (before AddMember / AcceptInvite arrives) must be Pending.
    let delivery = AnyObject::WorkspaceKeyDeliveryV2(
        deliver_workspace_key_v2(
            WorkspaceKeyContextV2 {
                workspace: ws,
                workspace_key_id: wk_id,
                recipient_account: bob.account,
                encryption_generation: bob_enc.generation,
            },
            &wk,
            &bob_enc.key,
            SignerV2 {
                authorization: AuthorizationRefV2 { heads: vec![h0] },
                account_sequence: alice_log.sequence(),
                certificate: alice_dev.certificate,
            },
            &alice_dev.key,
        )
        .unwrap(),
    )
    .to_object();

    assert_eq!(
        view.apply(&Submission {
            objects: vec![delivery.clone()],
        }),
        Err((0, Rejection::Pending))
    );

    // Once AddMember(bob) arrives, retrying delivery succeeds.
    let add_bob = signed(
        &alice_dev.key,
        sig_label::AUTHORIZATION_ENTRY_V2,
        AuthorizationEntryContentV2 {
            workspace: ws,
            parents: vec![h0],
            auth_parents: vec![h0],
            author_account: alice.account,
            author_account_sequence: alice_log.sequence(),
            author_certificate: alice_dev.certificate,
            created: 2,
            operation: OperationV2::AddMember(AddMemberV2 {
                account: bob.account,
                identity_fingerprint: bob_log.fingerprint(),
                role: Id::OWNER_ROLE,
                home_server: None,
                address: None,
            }),
        },
    )
    .unwrap();
    let h_add = authorization_entry_hash_v2(&add_bob);
    view.replay_object(&AnyObject::AuthorizationEntryV2(add_bob).to_object())
        .unwrap();
    assert!(
        view.apply(&Submission {
            objects: vec![delivery.clone()],
        })
        .is_ok()
    );

    // Once bob is removed, delivery to bob must be Forbidden (not Pending).
    let remove_bob = signed(
        &alice_dev.key,
        sig_label::AUTHORIZATION_ENTRY_V2,
        AuthorizationEntryContentV2 {
            workspace: ws,
            parents: vec![h_add],
            auth_parents: vec![h_add],
            author_account: alice.account,
            author_account_sequence: alice_log.sequence(),
            author_certificate: alice_dev.certificate,
            created: 3,
            operation: OperationV2::RemoveMember(RemoveMember {
                account: bob.account,
            }),
        },
    )
    .unwrap();
    view.replay_object(&AnyObject::AuthorizationEntryV2(remove_bob).to_object())
        .unwrap();
    assert_eq!(
        view.apply(&Submission {
            objects: vec![delivery],
        }),
        Err((0, Rejection::Forbidden))
    );
}

#[test]
fn admit_content_v2_returns_pending_for_unseen_rotated_resource_key() {
    let mut acct = TestAccount::new();
    let dev = acct.device(DeviceKind::Full);
    let log = acct.log();
    let ws = Id([0xE1; 16]);
    let res = Id([0xE2; 16]);
    let wk = [0x91; 32];
    let rk1 = [0x92; 32];
    let rk2 = [0x93; 32];

    let wk_id = workspace_key_id(
        &WorkspaceKeyIdContext {
            workspace: ws,
            auth_parents: vec![],
            key_parents: vec![],
            author_certificate: dev.certificate,
        },
        &wk,
    );
    let meta_ctx = WorkspaceKeyContextId {
        workspace: ws,
        workspace_key_id: wk_id,
    };
    let meta_key = workspace_metadata_key_v2(&wk, &meta_ctx).unwrap();
    let private_settings = EncryptedMetadataV2 {
        workspace_key_id: wk_id,
        ciphertext: encrypt_v2(
            meta_key.as_slice(),
            aead::WORKSPACE_METADATA_V2,
            &meta_ctx,
            b"ws",
            &dev.certificate,
            0,
        )
        .unwrap(),
    };
    let create = signed(
        &dev.key,
        sig_label::AUTHORIZATION_ENTRY_V2,
        AuthorizationEntryContentV2 {
            workspace: ws,
            parents: vec![],
            auth_parents: vec![],
            author_account: acct.account,
            author_account_sequence: log.sequence(),
            author_certificate: dev.certificate,
            created: 1,
            operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                owner_fingerprint: log.fingerprint(),
                roles: vec![],
                settings: WorkspaceSettingsV2 {
                    trash_retention_days: 30,
                    history_retention_days: 30,
                    private_settings,
                },
                key_id: wk_id,
            }),
        },
    )
    .unwrap();
    let h0 = authorization_entry_hash_v2(&create);
    let mut view =
        FederatedWorkspaceView::create_v2(&create, BTreeMap::from([(acct.account, log.clone())]))
            .unwrap();

    let signer = SignerV2 {
        authorization: AuthorizationRefV2 { heads: vec![h0] },
        account_sequence: log.sequence(),
        certificate: dev.certificate,
    };
    let rk1_item =
        build_resource_key_item_v2(ws, res, wk_id, &wk, &rk1, &[], &dev.certificate, 0, 0).unwrap();
    let rk1_id = rk1_item.key_id;
    let rk1_obj = AnyObject::ResourceKeysV2(
        ResourceKeysV2::sign(ws, wk_id, signer.clone(), vec![rk1_item], &dev.key).unwrap(),
    )
    .to_object();
    view.replay_object(&rk1_obj).unwrap();

    // Build rotated rk2 (chained onto rk1) and an UpdateBatchV2 under rk2.
    let rk2_item = build_resource_key_item_v2(
        ws,
        res,
        wk_id,
        &wk,
        &rk2,
        &[(rk1_id, &rk1)],
        &dev.certificate,
        1,
        1,
    )
    .unwrap();
    let rk2_id = rk2_item.key_id;
    let rk2_obj = AnyObject::ResourceKeysV2(
        ResourceKeysV2::sign(ws, wk_id, signer.clone(), vec![rk2_item], &dev.key).unwrap(),
    )
    .to_object();

    let update_rk2 = AnyObject::UpdateBatchV2(
        seal_update_batch_v2(
            ContentHeaderV2 {
                workspace: ws,
                resource: res,
                resource_key_id: rk2_id,
                signer: signer.clone(),
                sequence: 1,
            },
            b"encrypted under rk2",
            &rk2,
            &dev.key,
            0,
        )
        .unwrap(),
    )
    .to_object();

    // Before rk2_obj arrives, update_rk2 must be Pending (not Forbidden).
    assert_eq!(
        view.apply(&Submission {
            objects: vec![update_rk2.clone()],
        }),
        Err((0, Rejection::Pending))
    );

    // Once rk2_obj arrives, update_rk2 succeeds, while superseded rk1 is Forbidden.
    view.replay_object(&rk2_obj).unwrap();
    assert!(
        view.apply(&Submission {
            objects: vec![update_rk2],
        })
        .is_ok()
    );
    let stale_rk1_update = AnyObject::UpdateBatchV2(
        seal_update_batch_v2(
            ContentHeaderV2 {
                workspace: ws,
                resource: res,
                resource_key_id: rk1_id,
                signer,
                sequence: 2,
            },
            b"stale rk1",
            &rk1,
            &dev.key,
            1,
        )
        .unwrap(),
    )
    .to_object();
    assert_eq!(
        view.apply(&Submission {
            objects: vec![stale_rk1_update],
        }),
        Err((0, Rejection::Forbidden))
    );
}
