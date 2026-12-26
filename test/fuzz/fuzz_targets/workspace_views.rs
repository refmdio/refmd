#![no_main]

use std::collections::BTreeMap;
use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use refmd_protocol::account::{
    AccountLog, AccountRecordBody, AccountRecordContent, AuthorityRecord, DeviceCertificate,
    DeviceKind, account_record_hash,
};
use refmd_protocol::authorization::{
    AuthorizationEntryContent, CreateWorkspace, EncryptedMetadata, Operation, WorkspaceSettings,
};
use refmd_protocol::federation::{
    AuthorizationEntryContentV2, CreateWorkspaceV2, EncryptedMetadataV2, FederatedWorkspaceView,
    OperationV2, WorkspaceKeyIdContext, WorkspaceSettingsV2, workspace_key_id,
};
use refmd_protocol::keys::{WorkspaceEpoch, workspace_key_check};
use refmd_protocol::suite::{
    KemSuite, SignatureSuite, kem::DecapsulationKey, signature::SigningKey,
};
use refmd_protocol::sync::{Object, ObjectType, Submission, WorkspaceView};
use refmd_protocol::wire::label::{aead as aead_label, signature as sig_label};
use refmd_protocol::wire::ops;
use refmd_protocol::wire::{Hash, Id, KemPublicKey, SignaturePublicKey, decode};

struct BaseViews {
    v1: WorkspaceView,
    v2: FederatedWorkspaceView,
}

fn base_views() -> &'static BaseViews {
    static BASE: OnceLock<BaseViews> = OnceLock::new();
    BASE.get_or_init(|| {
        let identity = SigningKey::generate(SignatureSuite::MlDsa87).expect("identity key");
        let certification =
            SigningKey::generate(SignatureSuite::MlDsa87).expect("certification key");
        let device_signing = SigningKey::generate(SignatureSuite::MlDsa87).expect("device key");
        let device_kem =
            DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).expect("device kem");

        let account = Id([0x11; 16]);
        let device = Id([0x22; 16]);
        let workspace_v1 = Id([0x33; 16]);
        let workspace_v2 = Id([0x44; 16]);

        let authority = ops::signed(
            &identity,
            sig_label::AUTHORITY_RECORD,
            AccountRecordContent {
                account,
                sequence: 0,
                previous: Hash::ZERO,
                created: 1_700_000_000,
                body: AccountRecordBody::Authority(AuthorityRecord {
                    generation: 0,
                    identity_key: SignaturePublicKey(identity.verifying_key()),
                    certification_key: SignaturePublicKey(certification.verifying_key()),
                }),
            },
        )
        .expect("authority record");
        let auth_hash = account_record_hash(&authority);

        let cert_record = ops::signed(
            &certification,
            sig_label::DEVICE_CERTIFICATE,
            AccountRecordContent {
                account,
                sequence: 1,
                previous: auth_hash,
                created: 1_700_000_001,
                body: AccountRecordBody::DeviceCertificate(DeviceCertificate {
                    device,
                    signing_key: SignaturePublicKey(device_signing.verifying_key()),
                    encryption_key: KemPublicKey(device_kem.encapsulation_key()),
                    kind: DeviceKind::Full,
                    name: b"fuzzer".to_vec(),
                }),
            },
        )
        .expect("device cert");
        let cert_hash = account_record_hash(&cert_record);

        let account_log = AccountLog::verify([&authority, &cert_record]).expect("account log");
        let owner_fp = account_log.fingerprint();

        let wk = [0x55u8; 32];
        let meta_ct_v1 = ops::encrypt(
            &wk,
            aead_label::WORKSPACE_METADATA,
            &workspace_v1,
            b"fuzz",
            &cert_hash,
            0,
        )
        .expect("v1 meta ct");

        let entry_v1 = ops::signed(
            &device_signing,
            sig_label::AUTHORIZATION_ENTRY,
            AuthorizationEntryContent {
                workspace: workspace_v1,
                sequence: 0,
                previous: Hash::ZERO,
                created: 1_700_000_002,
                author_account: account,
                author_certificate: cert_hash,
                author_account_sequence: 1,
                operation: Operation::CreateWorkspace(CreateWorkspace {
                    owner_fingerprint: owner_fp,
                    roles: vec![],
                    settings: WorkspaceSettings {
                        trash_retention_days: 30,
                        history_retention_days: 30,
                        private_settings: EncryptedMetadata {
                            epoch: 0,
                            ciphertext: meta_ct_v1,
                        },
                    },
                    key_check: workspace_key_check(
                        &WorkspaceEpoch {
                            workspace: workspace_v1,
                            epoch: 0,
                        },
                        &wk,
                    ),
                }),
            },
        )
        .expect("v1 create workspace");

        let mut accounts_v1 = BTreeMap::new();
        accounts_v1.insert(account, account_log.clone());
        let v1 = WorkspaceView::create(&entry_v1, accounts_v1).expect("v1 view");

        let wk_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace: workspace_v2,
                auth_parents: vec![],
                key_parents: vec![],
                author_certificate: cert_hash,
            },
            &wk,
        );
        let meta_ct_v2 = ops::encrypt(
            &wk,
            aead_label::WORKSPACE_METADATA_V2,
            &workspace_v2,
            b"fuzz",
            &cert_hash,
            0,
        )
        .expect("v2 meta ct");

        let entry_v2 = ops::signed(
            &device_signing,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: workspace_v2,
                parents: vec![],
                auth_parents: vec![],
                created: 1_700_000_002,
                author_account: account,
                author_certificate: cert_hash,
                author_account_sequence: 1,
                operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                    owner_fingerprint: owner_fp,
                    roles: vec![],
                    settings: WorkspaceSettingsV2 {
                        trash_retention_days: 30,
                        history_retention_days: 30,
                        private_settings: EncryptedMetadataV2 {
                            workspace_key_id: wk_id,
                            ciphertext: meta_ct_v2,
                        },
                    },
                    key_id: wk_id,
                }),
            },
        )
        .expect("v2 create workspace");

        let mut accounts_v2 = BTreeMap::new();
        accounts_v2.insert(account, account_log);
        let v2 = FederatedWorkspaceView::create_v2(&entry_v2, accounts_v2).expect("v2 view");

        BaseViews { v1, v2 }
    })
}

fuzz_target!(|data: &[u8]| {
    let Some((&mode, rest)) = data.split_first() else {
        return;
    };
    let base = base_views();

    let submission = if mode & 1 == 0 {
        let Ok(sub) = decode::<Submission>(rest) else {
            return;
        };
        sub
    } else {
        let object_type = ObjectType::ALL[(mode as usize >> 2) % ObjectType::ALL.len()];
        Submission {
            objects: vec![Object {
                object_type,
                bytes: rest.to_vec(),
            }],
        }
    };

    if mode & 2 == 0 {
        let mut view = base.v1.clone();
        let _ = view.apply(&submission);
    } else {
        let mut view = base.v2.clone();
        let _ = view.apply(&submission);
    }
});
