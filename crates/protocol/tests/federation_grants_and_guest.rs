//! Equivalence Partitioning (EP), Boundary Value Analysis (BVA), and
//! authorization state-transition tests for v2 federated grants
//! (`federation::view::grants`) and v2 guest key delivery & profiles
//! (`federation::keys::guest`).

use std::collections::BTreeMap;

use refmd_protocol::acceptance::{
    AcceptError, INVITATION_CLOCK_SKEW, INVITATION_LIFETIME, SERVER_REQUEST_WINDOW,
};
use refmd_protocol::account::{
    AccountLog, AccountRecord, AccountRecordBody, AccountRecordContent, AuthorityRecord,
    DeviceCertificate, DeviceKind, DeviceRevocation, ScopeEntry, account_fingerprint,
    account_record_hash,
};
use refmd_protocol::authorization::{Permission, Permissions};
use refmd_protocol::content::Coverage;
use refmd_protocol::federation::{
    AddMemberV2, AuthorizationEntryContentV2, AuthorizationRefV2, ContentHeaderV2,
    CreateWorkspaceV2, EncryptedMetadataV2, FederatedInvite, FederatedInviteContent,
    FederatedWorkspaceView, GuestKeyContextV2, GuestKeyItemV2, GuestKeysV2, OperationV2,
    ResourceKeyIdContext, ResourceKeysV2, RoleDefinitionV2, SignerV2, WorkspaceSettingsV2,
    build_resource_key_item_v2, deliver_guest_keys_v2, derive_role_id, federated_invite_hash,
    open_guest_delivery_v2, open_guest_profile_v2, resource_key_id, seal_guest_profile_v2,
    seal_snapshot_v2, verify_federated_invite, verify_federated_invite_against_state,
};
use refmd_protocol::suite::{ContentSuite, KemSuite, SignatureSuite, kem, signature};
use refmd_protocol::sync::{
    AnyObject, Invitation, InvitationContent, ServerOperation, ServerRequest, ServerRequestContent,
    Submission, invitation_email,
};
use refmd_protocol::wire::label::signature as sig_label;
use refmd_protocol::wire::ops::signed;
use refmd_protocol::wire::{
    AeadCiphertext, Error, Hash, Id, KemPublicKey, SignaturePublicKey, Timestamp,
};
use refmd_protocol::wire::{AuthorizationRef, Signer};
use rstest::rstest;
use zeroize::Zeroizing;

struct TestDevice {
    device_id: Id,
    key: signature::SigningKey,
    cert: Hash,
    seq: u64,
}

struct TestAccount {
    account: Id,
    identity: signature::SigningKey,
    cert_key: signature::SigningKey,
    records: Vec<AccountRecord>,
    auth_gen: u32,
}

impl TestAccount {
    fn new(seed: u8) -> (Self, TestDevice) {
        let account = Id([seed; 16]);
        let identity = signature::SigningKey::from_seed(SignatureSuite::MlDsa87, &[seed; 32])
            .expect("identity key");
        let cert_key =
            signature::SigningKey::from_seed(SignatureSuite::MlDsa87, &[seed.wrapping_add(1); 32])
                .expect("cert key");
        let auth_rec = signed(
            &identity,
            sig_label::AUTHORITY_RECORD,
            AccountRecordContent {
                account,
                sequence: 0,
                previous: Hash::ZERO,
                created: 1,
                body: AccountRecordBody::Authority(AuthorityRecord {
                    generation: 0,
                    identity_key: SignaturePublicKey(identity.verifying_key()),
                    certification_key: SignaturePublicKey(cert_key.verifying_key()),
                }),
            },
        )
        .expect("authority record");
        let mut acct = Self {
            account,
            identity,
            cert_key,
            records: vec![auth_rec],
            auth_gen: 0,
        };
        let full = acct.add_device(seed.wrapping_add(10), DeviceKind::Full, 2);
        (acct, full)
    }

    fn log(&self) -> AccountLog {
        AccountLog::verify(&self.records).expect("verify account log")
    }

    fn push_record(
        &mut self,
        signer: &signature::SigningKey,
        label: refmd_protocol::wire::label::SignatureLabel,
        body: AccountRecordBody,
        created: Timestamp,
    ) -> Hash {
        let last = self.records.last().expect("at least one record");
        let content = AccountRecordContent {
            account: self.account,
            sequence: last.tbs.sequence + 1,
            previous: account_record_hash(last),
            created,
            body,
        };
        let rec: AccountRecord = signed(signer, label, content).expect("sign account record");
        let hash = account_record_hash(&rec);
        self.records.push(rec);
        hash
    }

    fn add_device(&mut self, seed: u8, kind: DeviceKind, created: Timestamp) -> TestDevice {
        let device_id = Id([seed; 16]);
        let key = signature::SigningKey::from_seed(SignatureSuite::MlDsa87, &[seed; 32])
            .expect("device signing key");
        let enc_pk = kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm)
            .expect("device kem")
            .encapsulation_key();
        let cert_key = signature::SigningKey::from_seed(
            SignatureSuite::MlDsa87,
            self.cert_key.seed().as_slice(),
        )
        .expect("clone cert key");
        let cert = self.push_record(
            &cert_key,
            sig_label::DEVICE_CERTIFICATE,
            AccountRecordBody::DeviceCertificate(DeviceCertificate {
                device: device_id,
                signing_key: SignaturePublicKey(key.verifying_key()),
                encryption_key: KemPublicKey(enc_pk),
                kind,
                name: b"test".to_vec(),
            }),
            created,
        );
        TestDevice {
            device_id,
            key,
            cert,
            seq: self.records.last().unwrap().tbs.sequence,
        }
    }

    fn revoke_device(&mut self, device: &TestDevice, created: Timestamp) {
        self.auth_gen += 1;
        self.cert_key =
            signature::SigningKey::generate(SignatureSuite::MlDsa87).expect("new cert key");
        let id_key = signature::SigningKey::from_seed(
            SignatureSuite::MlDsa87,
            self.identity.seed().as_slice(),
        )
        .expect("clone id key");
        self.push_record(
            &id_key,
            sig_label::AUTHORITY_RECORD,
            AccountRecordBody::Authority(AuthorityRecord {
                generation: self.auth_gen,
                identity_key: SignaturePublicKey(self.identity.verifying_key()),
                certification_key: SignaturePublicKey(self.cert_key.verifying_key()),
            }),
            created,
        );
        let cert_key = signature::SigningKey::from_seed(
            SignatureSuite::MlDsa87,
            self.cert_key.seed().as_slice(),
        )
        .expect("clone cert key");
        self.push_record(
            &cert_key,
            sig_label::DEVICE_REVOCATION,
            AccountRecordBody::DeviceRevocation(DeviceRevocation {
                device: device.device_id,
                certificate: device.cert,
            }),
            created + 1,
        );
    }

    fn fingerprint(&self) -> Hash {
        account_fingerprint(&SignaturePublicKey(self.identity.verifying_key()))
    }
}

fn dummy_metadata_v2(cert: Hash) -> EncryptedMetadataV2 {
    EncryptedMetadataV2 {
        workspace_key_id: Hash([2u8; 48]),
        ciphertext: AeadCiphertext {
            suite: ContentSuite::Aes256Gcm,
            sender_certificate: cert,
            generation: 0,
            nonce: vec![0u8; 12],
            ciphertext: vec![0u8; 16],
        },
    }
}

struct V2Fixture {
    workspace: Id,
    owner: TestAccount,
    owner_dev: TestDevice,
    admin: TestAccount,
    admin_dev: TestDevice,
    editor: TestAccount,
    editor_dev: TestDevice,
    viewer: TestAccount,
    viewer_dev: TestDevice,
    outsider: TestAccount,
    outsider_dev: TestDevice,
    editor_role: Id,
    viewer_role: Id,
    view: FederatedWorkspaceView,
}

impl V2Fixture {
    fn new() -> Self {
        let workspace = Id([0x55; 16]);
        let (owner, owner_dev) = TestAccount::new(10);
        let (admin, admin_dev) = TestAccount::new(30);
        let (editor, editor_dev) = TestAccount::new(50);
        let (viewer, viewer_dev) = TestAccount::new(70);
        let (outsider, outsider_dev) = TestAccount::new(90);

        let admin_salt = [1u8; 16];
        let editor_salt = [2u8; 16];
        let viewer_salt = [3u8; 16];
        let admin_role = derive_role_id(workspace, owner.account, owner_dev.cert, admin_salt);
        let editor_role = derive_role_id(workspace, owner.account, owner_dev.cert, editor_salt);
        let viewer_role = derive_role_id(workspace, owner.account, owner_dev.cert, viewer_salt);

        let roles = vec![
            RoleDefinitionV2 {
                role: admin_role,
                salt: admin_salt,
                permissions: Permissions::of(&[
                    Permission::Edit,
                    Permission::Delete,
                    Permission::Purge,
                    Permission::Publish,
                    Permission::ManageMembers,
                    Permission::Comment,
                ]),
                name: dummy_metadata_v2(owner_dev.cert),
            },
            RoleDefinitionV2 {
                role: editor_role,
                salt: editor_salt,
                permissions: Permissions::of(&[
                    Permission::Edit,
                    Permission::Delete,
                    Permission::Comment,
                ]),
                name: dummy_metadata_v2(owner_dev.cert),
            },
            RoleDefinitionV2 {
                role: viewer_role,
                salt: viewer_salt,
                permissions: Permissions::NONE,
                name: dummy_metadata_v2(owner_dev.cert),
            },
        ];

        let mut logs = BTreeMap::new();
        logs.insert(owner.account, owner.log());
        logs.insert(admin.account, admin.log());
        logs.insert(editor.account, editor.log());
        logs.insert(viewer.account, viewer.log());
        logs.insert(outsider.account, outsider.log());

        let create = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace,
                parents: Vec::new(),
                auth_parents: Vec::new(),
                created: 10,
                author_account: owner.account,
                author_certificate: owner_dev.cert,
                author_account_sequence: owner.log().sequence(),
                operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                    owner_fingerprint: owner.fingerprint(),
                    roles,
                    settings: WorkspaceSettingsV2 {
                        trash_retention_days: 30,
                        history_retention_days: 365,
                        private_settings: dummy_metadata_v2(owner_dev.cert),
                    },
                    key_id: Hash([2u8; 48]),
                }),
            },
        )
        .expect("create workspace");
        let mut view = FederatedWorkspaceView::create_v2(&create, logs).expect("view");

        for (acct, role_id, ts) in [
            (&admin, admin_role, 11),
            (&editor, editor_role, 12),
            (&viewer, viewer_role, 13),
        ] {
            let parents = view.dag().current_heads().heads;
            let add = signed(
                &owner_dev.key,
                sig_label::AUTHORIZATION_ENTRY_V2,
                AuthorizationEntryContentV2 {
                    workspace,
                    parents: parents.clone(),
                    auth_parents: parents,
                    created: ts,
                    author_account: owner.account,
                    author_certificate: owner_dev.cert,
                    author_account_sequence: owner.log().sequence(),
                    operation: OperationV2::AddMember(AddMemberV2 {
                        account: acct.account,
                        identity_fingerprint: acct.fingerprint(),
                        role: role_id,
                        home_server: None,
                        address: None,
                    }),
                },
            )
            .expect("add member");
            view.apply(&Submission {
                objects: vec![AnyObject::AuthorizationEntryV2(add).to_object()],
            })
            .expect("apply add member");
        }

        Self {
            workspace,
            owner,
            owner_dev,
            admin,
            admin_dev,
            editor,
            editor_dev,
            viewer,
            viewer_dev,
            outsider,
            outsider_dev,
            editor_role,
            viewer_role,
            view,
        }
    }

    fn delete_workspace(&mut self, created: Timestamp) {
        let parents = self.view.dag().current_heads().heads;
        let del = signed(
            &self.owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: self.workspace,
                parents: parents.clone(),
                auth_parents: parents,
                created,
                author_account: self.owner.account,
                author_certificate: self.owner_dev.cert,
                author_account_sequence: self.owner.log().sequence(),
                operation: OperationV2::DeleteWorkspace,
            },
        )
        .expect("delete workspace");
        self.view
            .apply(&Submission {
                objects: vec![AnyObject::AuthorizationEntryV2(del).to_object()],
            })
            .expect("apply delete");
    }

    fn sign_server_req(
        workspace: Id,
        resource: Id,
        operation: ServerOperation,
        content: Hash,
        dev: &TestDevice,
        account_seq: u64,
        created: Timestamp,
    ) -> ServerRequest {
        signed(
            &dev.key,
            sig_label::SERVER_REQUEST,
            ServerRequestContent {
                workspace,
                resource,
                operation,
                content,
                created,
                signer: Signer {
                    authorization: AuthorizationRef {
                        sequence: 0,
                        entry: Hash::ZERO,
                    },
                    account_sequence: account_seq,
                    certificate: dev.cert,
                },
            },
        )
        .expect("sign server request")
    }

    fn sign_invitation(
        workspace: Id,
        email: &str,
        role: Id,
        dev: &TestDevice,
        account_seq: u64,
        created: Timestamp,
    ) -> Invitation {
        signed(
            &dev.key,
            sig_label::INVITATION,
            InvitationContent {
                workspace,
                email: invitation_email(email),
                role,
                created,
                signer: Signer {
                    authorization: AuthorizationRef {
                        sequence: 0,
                        entry: Hash::ZERO,
                    },
                    account_sequence: account_seq,
                    certificate: dev.cert,
                },
            },
        )
        .expect("sign invitation")
    }

    #[allow(clippy::too_many_arguments)]
    fn sign_fed_invite(
        &self,
        workspace: Id,
        inviter: &TestAccount,
        inviter_dev: &TestDevice,
        inviter_seq: u64,
        invitee: &TestAccount,
        role: Id,
        expires: Timestamp,
        created: Timestamp,
    ) -> FederatedInvite {
        signed(
            &inviter_dev.key,
            sig_label::FEDERATED_INVITE,
            FederatedInviteContent {
                workspace,
                invite_id: Id([0xAA; 16]),
                inviter_account: inviter.account,
                invitee_account: invitee.account,
                invitee_fingerprint: invitee.fingerprint(),
                invitee_home_server: Some(b"remote.example".to_vec()),
                role,
                expires,
                created,
                signer: SignerV2 {
                    authorization: self.view.dag().current_heads(),
                    account_sequence: inviter_seq,
                    certificate: inviter_dev.cert,
                },
                preview: None,
            },
        )
        .expect("sign federated invite")
    }
}

// ============================================================================
// 1. FederatedWorkspaceView::accept_server_request (v2) EP/BVA & Permissions
// ============================================================================

#[rstest]
#[case::trash_by_owner(ServerOperation::Trash, Hash::ZERO, 0i64, Ok(()))]
#[case::restore_by_owner(ServerOperation::Restore, Hash::ZERO, 0i64, Ok(()))]
#[case::purge_by_owner(ServerOperation::Purge, Hash::ZERO, 0i64, Ok(()))]
#[case::publish_with_content_hash(ServerOperation::Publish, Hash([0x11; 48]), 0i64, Ok(()))]
#[case::withdraw_with_zero_hash(ServerOperation::Withdraw, Hash::ZERO, 0i64, Ok(()))]
#[case::publish_with_zero_hash_invalid(
    ServerOperation::Publish,
    Hash::ZERO,
    0i64,
    Err(AcceptError::Invalid)
)]
#[case::trash_with_nonzero_hash_invalid(ServerOperation::Trash, Hash([0x11; 48]), 0i64, Err(AcceptError::Invalid))]
#[case::exact_past_window_edge_ok(ServerOperation::Trash, Hash::ZERO, -(SERVER_REQUEST_WINDOW as i64), Ok(()))]
#[case::past_window_by_1ms_expired(ServerOperation::Trash, Hash::ZERO, -(SERVER_REQUEST_WINDOW as i64) - 1, Err(AcceptError::Expired))]
#[case::exact_future_window_edge_ok(ServerOperation::Trash, Hash::ZERO, SERVER_REQUEST_WINDOW as i64, Ok(()))]
#[case::future_window_by_1ms_expired(ServerOperation::Trash, Hash::ZERO, (SERVER_REQUEST_WINDOW as i64) + 1, Err(AcceptError::Expired))]
fn v2_accept_server_request_enforces_content_hash_and_replay_window(
    #[case] op: ServerOperation,
    #[case] content: Hash,
    #[case] delta_ms: i64,
    #[case] expected: Result<(), AcceptError>,
) {
    let fx = V2Fixture::new();
    let now: Timestamp = 1_000_000;
    let created = (now as i64 + delta_ms) as Timestamp;
    let req = V2Fixture::sign_server_req(
        fx.workspace,
        Id([0x77; 16]),
        op,
        content,
        &fx.owner_dev,
        fx.owner.log().sequence(),
        created,
    );
    let res = fx.view.accept_server_request(&req, now);
    match expected {
        Ok(()) => assert_eq!(res, Ok(fx.owner.account)),
        Err(err) => assert_eq!(res, Err(err)),
    }
}

#[test]
fn v2_accept_server_request_authorization_and_state_transitions() {
    let mut fx = V2Fixture::new();
    let res_id = Id([0x77; 16]);
    let now = 500_000;

    // Wrong workspace -> Invalid.
    let wrong_ws = V2Fixture::sign_server_req(
        Id([0xEE; 16]),
        res_id,
        ServerOperation::Trash,
        Hash::ZERO,
        &fx.owner_dev,
        fx.owner.log().sequence(),
        now,
    );
    assert_eq!(
        fx.view.accept_server_request(&wrong_ws, now),
        Err(AcceptError::Invalid)
    );

    // Editor can Trash (has Delete) but cannot Purge or Publish.
    let editor_trash = V2Fixture::sign_server_req(
        fx.workspace,
        res_id,
        ServerOperation::Trash,
        Hash::ZERO,
        &fx.editor_dev,
        fx.editor.log().sequence(),
        now,
    );
    assert_eq!(
        fx.view.accept_server_request(&editor_trash, now),
        Ok(fx.editor.account)
    );
    let editor_purge = V2Fixture::sign_server_req(
        fx.workspace,
        res_id,
        ServerOperation::Purge,
        Hash::ZERO,
        &fx.editor_dev,
        fx.editor.log().sequence(),
        now,
    );
    assert_eq!(
        fx.view.accept_server_request(&editor_purge, now),
        Err(AcceptError::Forbidden)
    );

    // Viewer cannot Trash.
    let viewer_trash = V2Fixture::sign_server_req(
        fx.workspace,
        res_id,
        ServerOperation::Trash,
        Hash::ZERO,
        &fx.viewer_dev,
        fx.viewer.log().sequence(),
        now,
    );
    assert_eq!(
        fx.view.accept_server_request(&viewer_trash, now),
        Err(AcceptError::Forbidden)
    );

    // Outsider -> InvalidSigner.
    let outsider_req = V2Fixture::sign_server_req(
        fx.workspace,
        res_id,
        ServerOperation::Trash,
        Hash::ZERO,
        &fx.outsider_dev,
        fx.outsider.log().sequence(),
        now,
    );
    assert_eq!(
        fx.view.accept_server_request(&outsider_req, now),
        Err(AcceptError::InvalidSigner)
    );

    // Tampered signature -> InvalidSignature.
    let mut tampered = editor_trash.clone();
    tampered.signature.value[0] ^= 0xFF;
    assert_eq!(
        fx.view.accept_server_request(&tampered, now),
        Err(AcceptError::InvalidSignature)
    );

    // Future account_sequence not yet in directory -> Pending.
    let pending_req = V2Fixture::sign_server_req(
        fx.workspace,
        res_id,
        ServerOperation::Trash,
        Hash::ZERO,
        &fx.editor_dev,
        fx.editor.log().sequence() + 1,
        now,
    );
    assert_eq!(
        fx.view.accept_server_request(&pending_req, now),
        Err(AcceptError::Pending)
    );

    // Revoked device -> InvalidSigner.
    let extra_dev = fx.editor.add_device(61, DeviceKind::Full, 20);
    fx.view.update_account(fx.editor.log());
    let before_revoke = V2Fixture::sign_server_req(
        fx.workspace,
        res_id,
        ServerOperation::Trash,
        Hash::ZERO,
        &extra_dev,
        extra_dev.seq,
        now,
    );
    assert_eq!(
        fx.view.accept_server_request(&before_revoke, now),
        Ok(fx.editor.account)
    );
    fx.editor.revoke_device(&extra_dev, 21);
    fx.view.update_account(fx.editor.log());
    assert_eq!(
        fx.view.accept_server_request(&before_revoke, now),
        Err(AcceptError::InvalidSigner)
    );

    // Deleted workspace -> Deleted.
    fx.delete_workspace(30);
    assert_eq!(
        fx.view.accept_server_request(&editor_trash, now),
        Err(AcceptError::Deleted)
    );
}

// ============================================================================
// 2. FederatedWorkspaceView::accept_invitation (v2) EP/BVA & Role Escalation
// ============================================================================

#[rstest]
#[case::created_at_now(0i64, Ok(()))]
#[case::exact_clock_skew_future(INVITATION_CLOCK_SKEW as i64, Ok(()))]
#[case::over_clock_skew_future((INVITATION_CLOCK_SKEW as i64) + 1, Err(AcceptError::Expired))]
#[case::exact_lifetime_past(-(INVITATION_LIFETIME as i64), Ok(()))]
#[case::over_lifetime_past(-(INVITATION_LIFETIME as i64) - 1, Err(AcceptError::Expired))]
fn v2_accept_invitation_enforces_clock_skew_and_lifetime_bounds(
    #[case] delta_ms: i64,
    #[case] expected: Result<(), AcceptError>,
) {
    let fx = V2Fixture::new();
    let now: Timestamp = INVITATION_LIFETIME + 10_000;
    let created = (now as i64 + delta_ms) as Timestamp;
    let inv = V2Fixture::sign_invitation(
        fx.workspace,
        "NewUser@Example.COM",
        fx.editor_role,
        &fx.owner_dev,
        fx.owner.log().sequence(),
        created,
    );
    let res = fx.view.accept_invitation(&inv, "newuser@example.com", now);
    match expected {
        Ok(()) => {
            let grant = res.expect("accepted");
            assert_eq!(grant.inviter, fx.owner.account);
            assert_eq!(grant.role, fx.editor_role);
        }
        Err(err) => assert_eq!(res, Err(err)),
    }
}

#[test]
fn v2_accept_invitation_authorization_and_role_bounds() {
    let mut fx = V2Fixture::new();
    let now = 500_000;

    // Wrong workspace -> Invalid.
    let wrong_ws = V2Fixture::sign_invitation(
        Id([0xEE; 16]),
        "a@b.com",
        fx.viewer_role,
        &fx.owner_dev,
        fx.owner.log().sequence(),
        now,
    );
    assert_eq!(
        fx.view.accept_invitation(&wrong_ws, "a@b.com", now),
        Err(AcceptError::Invalid)
    );

    // Mismatched email -> Invalid.
    let valid_inv = V2Fixture::sign_invitation(
        fx.workspace,
        "a@b.com",
        fx.viewer_role,
        &fx.admin_dev,
        fx.admin.log().sequence(),
        now,
    );
    assert_eq!(
        fx.view.accept_invitation(&valid_inv, "other@b.com", now),
        Err(AcceptError::Invalid)
    );
    assert!(
        fx.view
            .accept_invitation(&valid_inv, "a@b.com", now)
            .is_ok()
    );

    // Admin cannot assign OWNER_ROLE -> Forbidden; Owner CAN assign OWNER_ROLE.
    let admin_owner_inv = V2Fixture::sign_invitation(
        fx.workspace,
        "a@b.com",
        Id::OWNER_ROLE,
        &fx.admin_dev,
        fx.admin.log().sequence(),
        now,
    );
    assert_eq!(
        fx.view.accept_invitation(&admin_owner_inv, "a@b.com", now),
        Err(AcceptError::Forbidden)
    );
    let owner_owner_inv = V2Fixture::sign_invitation(
        fx.workspace,
        "a@b.com",
        Id::OWNER_ROLE,
        &fx.owner_dev,
        fx.owner.log().sequence(),
        now,
    );
    assert!(
        fx.view
            .accept_invitation(&owner_owner_inv, "a@b.com", now)
            .is_ok()
    );

    // Unknown role -> Forbidden.
    let unknown_role_inv = V2Fixture::sign_invitation(
        fx.workspace,
        "a@b.com",
        Id([0x99; 16]),
        &fx.owner_dev,
        fx.owner.log().sequence(),
        now,
    );
    assert_eq!(
        fx.view.accept_invitation(&unknown_role_inv, "a@b.com", now),
        Err(AcceptError::Forbidden)
    );

    // Editor lacks ManageMembers -> Forbidden.
    let editor_inv = V2Fixture::sign_invitation(
        fx.workspace,
        "a@b.com",
        fx.viewer_role,
        &fx.editor_dev,
        fx.editor.log().sequence(),
        now,
    );
    assert_eq!(
        fx.view.accept_invitation(&editor_inv, "a@b.com", now),
        Err(AcceptError::Forbidden)
    );

    // Tampered signature -> InvalidSignature.
    let mut tampered = valid_inv.clone();
    tampered.signature.value[0] ^= 0x01;
    assert_eq!(
        fx.view.accept_invitation(&tampered, "a@b.com", now),
        Err(AcceptError::InvalidSignature)
    );

    // Deleted workspace -> Deleted.
    fx.delete_workspace(30);
    assert_eq!(
        fx.view.accept_invitation(&valid_inv, "a@b.com", now),
        Err(AcceptError::Deleted)
    );
}

// ============================================================================
// 3. verify_federated_invite & verify_federated_invite_against_state
// ============================================================================

#[rstest]
#[case::expired_at_exact_now(0, Err(AcceptError::Expired))]
#[case::min_valid_1ms_future(1, Ok(()))]
#[case::max_valid_exact_lifetime(INVITATION_LIFETIME, Ok(()))]
#[case::over_lifetime_by_1ms(INVITATION_LIFETIME + 1, Err(AcceptError::Expired))]
fn verify_federated_invite_enforces_ttl_and_max_lifetime(
    #[case] ttl_ms: u64,
    #[case] expected: Result<(), AcceptError>,
) {
    let fx = V2Fixture::new();
    let now: Timestamp = 100_000;
    let owner_log = fx.owner.log();
    let invite = fx.sign_fed_invite(
        fx.workspace,
        &fx.owner,
        &fx.owner_dev,
        owner_log.sequence(),
        &fx.outsider,
        fx.editor_role,
        now + ttl_ms,
        now,
    );
    let res = fx.view.verify_federated_invite(&invite, &owner_log, now);
    match expected {
        Ok(()) => assert_eq!(res, Ok(federated_invite_hash(&invite))),
        Err(err) => assert_eq!(res, Err(err)),
    }
}

#[test]
fn verify_federated_invite_restricted_device_and_state_matrix() {
    let mut fx = V2Fixture::new();
    let now = 100_000;
    let expires = now + 60_000;

    // Restricted device WITH workspace-wide ManageMembers -> allowed.
    let allowed_restricted = fx.owner.add_device(
        15,
        DeviceKind::Restricted(vec![ScopeEntry {
            workspace: fx.workspace,
            resource: None,
            permissions: Permissions::of(&[Permission::ManageMembers, Permission::Edit]),
        }]),
        20,
    );
    // Restricted device scoped to a single resource (not workspace-wide) -> Forbidden.
    let resource_scoped = fx.owner.add_device(
        16,
        DeviceKind::Restricted(vec![ScopeEntry {
            workspace: fx.workspace,
            resource: Some(Id([0x44; 16])),
            permissions: Permissions::of(&[Permission::ManageMembers]),
        }]),
        21,
    );
    // Restricted device without ManageMembers -> Forbidden.
    let no_manage = fx.owner.add_device(
        17,
        DeviceKind::Restricted(vec![ScopeEntry {
            workspace: fx.workspace,
            resource: None,
            permissions: Permissions::of(&[Permission::Edit]),
        }]),
        22,
    );
    let owner_log = fx.owner.log();
    fx.view.update_account(owner_log.clone());

    let inv_ok = fx.sign_fed_invite(
        fx.workspace,
        &fx.owner,
        &allowed_restricted,
        owner_log.sequence(),
        &fx.outsider,
        fx.viewer_role,
        expires,
        now,
    );
    assert!(
        fx.view
            .verify_federated_invite(&inv_ok, &owner_log, now)
            .is_ok()
    );

    // Restricted device with Edit+ManageMembers cannot assign Editor (which has Delete+Comment)
    // -> Forbidden by can_assign_role_decision!
    let inv_escalate = fx.sign_fed_invite(
        fx.workspace,
        &fx.owner,
        &allowed_restricted,
        owner_log.sequence(),
        &fx.outsider,
        fx.editor_role,
        expires,
        now,
    );
    assert_eq!(
        fx.view
            .verify_federated_invite(&inv_escalate, &owner_log, now),
        Err(AcceptError::Forbidden)
    );

    let inv_res_scoped = fx.sign_fed_invite(
        fx.workspace,
        &fx.owner,
        &resource_scoped,
        owner_log.sequence(),
        &fx.outsider,
        fx.viewer_role,
        expires,
        now,
    );
    assert_eq!(
        verify_federated_invite(&inv_res_scoped, &owner_log, now),
        Err(AcceptError::Forbidden)
    );

    let inv_no_manage = fx.sign_fed_invite(
        fx.workspace,
        &fx.owner,
        &no_manage,
        owner_log.sequence(),
        &fx.outsider,
        fx.viewer_role,
        expires,
        now,
    );
    assert_eq!(
        verify_federated_invite(&inv_no_manage, &owner_log, now),
        Err(AcceptError::Forbidden)
    );

    // Wrong inviter log (outsider's log for owner's invite) -> InvalidSigner.
    let outsider_log = fx.outsider.log();
    assert_eq!(
        verify_federated_invite(&inv_ok, &outsider_log, now),
        Err(AcceptError::InvalidSigner)
    );

    // account_sequence > inviter_log.sequence() -> InvalidSigner.
    let future_seq = fx.sign_fed_invite(
        fx.workspace,
        &fx.owner,
        &fx.owner_dev,
        owner_log.sequence() + 1,
        &fx.outsider,
        fx.viewer_role,
        expires,
        now,
    );
    assert_eq!(
        verify_federated_invite(&future_seq, &owner_log, now),
        Err(AcceptError::InvalidSigner)
    );

    // Revoked device -> InvalidSigner.
    fx.owner.revoke_device(&allowed_restricted, 23);
    let revoked_owner_log = fx.owner.log();
    assert_eq!(
        verify_federated_invite(&inv_ok, &revoked_owner_log, now),
        Err(AcceptError::InvalidSigner)
    );

    // Tampered signature -> InvalidSignature.
    let mut bad_sig = fx.sign_fed_invite(
        fx.workspace,
        &fx.owner,
        &fx.owner_dev,
        revoked_owner_log.sequence(),
        &fx.outsider,
        fx.viewer_role,
        expires,
        now,
    );
    bad_sig.signature.value[0] ^= 0xFF;
    assert_eq!(
        verify_federated_invite(&bad_sig, &revoked_owner_log, now),
        Err(AcceptError::InvalidSignature)
    );

    // Against state: wrong workspace -> Invalid.
    let wrong_ws = fx.sign_fed_invite(
        Id([0xEE; 16]),
        &fx.owner,
        &fx.owner_dev,
        revoked_owner_log.sequence(),
        &fx.outsider,
        fx.viewer_role,
        expires,
        now,
    );
    assert_eq!(
        verify_federated_invite_against_state(
            &wrong_ws,
            fx.view.current_state(),
            &revoked_owner_log,
            now
        ),
        Err(AcceptError::Invalid)
    );

    // Against state: non-member inviter -> Forbidden.
    let outsider_inv = fx.sign_fed_invite(
        fx.workspace,
        &fx.outsider,
        &fx.outsider_dev,
        outsider_log.sequence(),
        &fx.viewer,
        fx.viewer_role,
        expires,
        now,
    );
    assert_eq!(
        fx.view
            .verify_federated_invite(&outsider_inv, &outsider_log, now),
        Err(AcceptError::Forbidden)
    );

    // Against state: deleted workspace -> Deleted.
    let valid_owner_inv = fx.sign_fed_invite(
        fx.workspace,
        &fx.owner,
        &fx.owner_dev,
        revoked_owner_log.sequence(),
        &fx.outsider,
        fx.viewer_role,
        expires,
        now,
    );
    fx.view.update_account(revoked_owner_log.clone());
    fx.delete_workspace(30);
    assert_eq!(
        fx.view
            .verify_federated_invite(&valid_owner_inv, &revoked_owner_log, now),
        Err(AcceptError::Deleted)
    );
}

// ============================================================================
// 4. FederatedWorkspaceView::base_snapshot_v2
// ============================================================================

#[test]
fn v2_base_snapshot_selects_eligible_snapshot_and_filters_invalid_candidates() {
    let mut fx = V2Fixture::new();
    let resource = Id([0x88; 16]);
    let wk_id = Hash([2u8; 48]);
    let rk_bytes = [0x42u8; 32];
    let rk_id = resource_key_id(
        &ResourceKeyIdContext {
            workspace: fx.workspace,
            resource,
            workspace_key_id: wk_id,
            key_parents: Vec::new(),
            author_certificate: fx.owner_dev.cert,
        },
        &rk_bytes,
    );
    let auth_ref = fx.view.dag().current_heads();
    let rk_item = build_resource_key_item_v2(
        fx.workspace,
        resource,
        wk_id,
        &[0x11; 32],
        &rk_bytes,
        &[],
        &fx.owner_dev.cert,
        0,
        0,
    )
    .expect("build rk item");
    assert_eq!(rk_item.key_id, rk_id);
    let rk_batch = ResourceKeysV2::sign(
        fx.workspace,
        wk_id,
        SignerV2 {
            authorization: auth_ref.clone(),
            account_sequence: fx.owner.log().sequence(),
            certificate: fx.owner_dev.cert,
        },
        vec![rk_item],
        &fx.owner_dev.key,
    )
    .expect("rk batch");
    fx.view
        .apply(&Submission {
            objects: vec![AnyObject::ResourceKeysV2(rk_batch).to_object()],
        })
        .expect("apply rk batch");

    let mk_snap = |ws: Id,
                   res: Id,
                   key_id: Hash,
                   dev: &TestDevice,
                   seq: u64,
                   header_seq: u64,
                   covers: Vec<Coverage>| {
        seal_snapshot_v2(
            ContentHeaderV2 {
                workspace: ws,
                resource: res,
                resource_key_id: key_id,
                signer: SignerV2 {
                    authorization: auth_ref.clone(),
                    account_sequence: seq,
                    certificate: dev.cert,
                },
                sequence: header_seq,
            },
            covers,
            b"snapshot state",
            &rk_bytes,
            &dev.key,
            header_seq as u32,
        )
        .expect("seal snapshot")
    };

    // Unknown resource returns None.
    assert_eq!(fx.view.base_snapshot_v2(&Id([0x99; 16]), &[]), None);

    let cov_a = Coverage {
        sender_certificate: Hash([1u8; 48]),
        last_sequence: 1,
    };
    let cov_b = Coverage {
        sender_certificate: Hash([2u8; 48]),
        last_sequence: 1,
    };

    // Build invalid candidates + 2 valid candidates (one covering more updates).
    let wrong_ws = mk_snap(
        Id([0xEE; 16]),
        resource,
        rk_id,
        &fx.owner_dev,
        fx.owner.log().sequence(),
        1,
        vec![],
    );
    let wrong_key = mk_snap(
        fx.workspace,
        resource,
        Hash([0xCC; 48]),
        &fx.owner_dev,
        fx.owner.log().sequence(),
        2,
        vec![],
    );
    let viewer_snap = mk_snap(
        fx.workspace,
        resource,
        rk_id,
        &fx.viewer_dev,
        fx.viewer.log().sequence(),
        3,
        vec![],
    );
    let mut bad_sig = mk_snap(
        fx.workspace,
        resource,
        rk_id,
        &fx.owner_dev,
        fx.owner.log().sequence(),
        4,
        vec![],
    );
    bad_sig.signature.value[0] ^= 0xFF;

    let valid_base = mk_snap(
        fx.workspace,
        resource,
        rk_id,
        &fx.editor_dev,
        fx.editor.log().sequence(),
        5,
        vec![cov_a],
    );
    let valid_superset = mk_snap(
        fx.workspace,
        resource,
        rk_id,
        &fx.owner_dev,
        fx.owner.log().sequence(),
        6,
        vec![cov_a, cov_b],
    );

    let candidates = vec![
        wrong_ws,
        wrong_key,
        viewer_snap,
        bad_sig,
        valid_base,
        valid_superset,
    ];
    assert_eq!(fx.view.base_snapshot_v2(&resource, &candidates), Some(5));
}

// ============================================================================
// 5. v2 Federated Guest Key Delivery & Profile Sealing/Opening
// ============================================================================

#[test]
fn guest_key_delivery_v2_round_trip_and_tamper_rejection() {
    let sender = signature::SigningKey::from_seed(SignatureSuite::MlDsa87, &[11u8; 32]).unwrap();
    let other_sender =
        signature::SigningKey::from_seed(SignatureSuite::MlDsa87, &[22u8; 32]).unwrap();
    let guest_dk = kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).unwrap();
    let guest_ek = guest_dk.encapsulation_key();
    let wrong_dk = kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).unwrap();

    let ctx = GuestKeyContextV2 {
        workspace: Id([1u8; 16]),
        link: Id([2u8; 16]),
        guest_certificate: Hash([3u8; 48]),
    };
    let signer = SignerV2 {
        authorization: AuthorizationRefV2 {
            heads: vec![Hash([4u8; 48])],
        },
        account_sequence: 1,
        certificate: Hash([5u8; 48]),
    };

    // Empty keys list -> Error::InvalidLength.
    assert_eq!(
        deliver_guest_keys_v2(
            ctx,
            &GuestKeysV2 { items: vec![] },
            &KemPublicKey(guest_ek.clone()),
            signer.clone(),
            &sender,
        ),
        Err(Error::InvalidLength)
    );

    let item = GuestKeyItemV2 {
        resource: Id([6u8; 16]),
        resource_key_id: Hash([7u8; 48]),
        key: Zeroizing::new([0xAB; 32]),
    };
    // Debug formatting must not leak raw key material.
    let dbg = format!("{item:?}");
    assert!(dbg.contains("GuestKeyItemV2"));
    assert!(!dbg.contains("171")); // 0xAB = 171

    let keys = GuestKeysV2 {
        items: vec![
            item,
            GuestKeyItemV2 {
                resource: Id([8u8; 16]),
                resource_key_id: Hash([9u8; 48]),
                key: Zeroizing::new([0xCD; 32]),
            },
        ],
    };

    let delivery = deliver_guest_keys_v2(ctx, &keys, &KemPublicKey(guest_ek), signer, &sender)
        .expect("deliver guest keys");

    // Valid round-trip.
    let opened = open_guest_delivery_v2(
        &delivery,
        &ctx,
        &SignaturePublicKey(sender.verifying_key()),
        &guest_dk,
    )
    .expect("open delivery");
    assert_eq!(opened, keys);

    // Wrong workspace/link/guest_certificate context -> InvalidValue.
    for wrong_ctx in [
        GuestKeyContextV2 {
            workspace: Id([99u8; 16]),
            ..ctx
        },
        GuestKeyContextV2 {
            link: Id([99u8; 16]),
            ..ctx
        },
        GuestKeyContextV2 {
            guest_certificate: Hash([99u8; 48]),
            ..ctx
        },
    ] {
        assert_eq!(
            open_guest_delivery_v2(
                &delivery,
                &wrong_ctx,
                &SignaturePublicKey(sender.verifying_key()),
                &guest_dk,
            ),
            Err(Error::InvalidValue)
        );
    }

    // Wrong sender public key -> signature error.
    assert!(
        open_guest_delivery_v2(
            &delivery,
            &ctx,
            &SignaturePublicKey(other_sender.verifying_key()),
            &guest_dk,
        )
        .is_err()
    );

    // Wrong guest decapsulation key -> HPKE open error.
    assert!(
        open_guest_delivery_v2(
            &delivery,
            &ctx,
            &SignaturePublicKey(sender.verifying_key()),
            &wrong_dk,
        )
        .is_err()
    );

    // Tampered ciphertext -> signature/AEAD rejection.
    let mut tampered = delivery;
    tampered.tbs.sealed.ciphertext[0] ^= 0xFF;
    assert!(
        open_guest_delivery_v2(
            &tampered,
            &ctx,
            &SignaturePublicKey(sender.verifying_key()),
            &guest_dk,
        )
        .is_err()
    );
}

#[rstest]
#[case::ascii("Ada Lovelace")]
#[case::unicode("ゲスト太郎")]
#[case::empty("")]
fn guest_profile_v2_round_trip_and_tamper_rejection(#[case] name: &str) {
    let guest_key = signature::SigningKey::from_seed(SignatureSuite::MlDsa87, &[33u8; 32]).unwrap();
    let other_key = signature::SigningKey::from_seed(SignatureSuite::MlDsa87, &[44u8; 32]).unwrap();
    let workspace = Id([1u8; 16]);
    let resource = Id([2u8; 16]);
    let rk_id = Hash([3u8; 48]);
    let rk = [0x55u8; 32];
    let signer = SignerV2 {
        authorization: AuthorizationRefV2 {
            heads: vec![Hash([4u8; 48])],
        },
        account_sequence: 0,
        certificate: Hash([5u8; 48]),
    };

    let profile =
        seal_guest_profile_v2(workspace, resource, rk_id, signer, name, &rk, 7, &guest_key)
            .expect("seal profile");

    let opened = open_guest_profile_v2(
        &profile,
        &SignaturePublicKey(guest_key.verifying_key()),
        &rk,
    )
    .expect("open profile");
    assert_eq!(opened, name);

    // Mismatched display_name.sender_certificate != signer.certificate -> InvalidValue.
    let mut bad_cert = profile.clone();
    bad_cert.tbs.display_name.sender_certificate = Hash([0xFF; 48]);
    assert_eq!(
        open_guest_profile_v2(
            &bad_cert,
            &SignaturePublicKey(guest_key.verifying_key()),
            &rk
        ),
        Err(Error::InvalidValue)
    );

    // Wrong guest signing key -> error.
    assert!(
        open_guest_profile_v2(
            &profile,
            &SignaturePublicKey(other_key.verifying_key()),
            &rk
        )
        .is_err()
    );

    // Wrong resource key -> AEAD decryption error.
    assert!(
        open_guest_profile_v2(
            &profile,
            &SignaturePublicKey(guest_key.verifying_key()),
            &[0x66u8; 32]
        )
        .is_err()
    );

    // Tampered resource_key_id -> signature & AAD failure.
    let mut bad_rk_id = profile;
    bad_rk_id.tbs.resource_key_id = Hash([0x99; 48]);
    assert!(
        open_guest_profile_v2(
            &bad_rk_id,
            &SignaturePublicKey(guest_key.verifying_key()),
            &rk
        )
        .is_err()
    );
}
