//! Single-source fuzz harnesses, canonical-encoding oracles, and view fixtures
//! for `refmd-protocol`.
//!
//! Used by both `test/fuzz/fuzz_targets/*.rs` (libFuzzer) and
//! `crates/protocol/tests/fuzz_parsers.rs` (proptest / BVA).

use std::collections::BTreeMap;
use std::sync::OnceLock;

use crate::account::{
    AccountLog, AccountPreferencesBody, AccountRecord, AccountRecordBody, AccountRecordContent,
    AccountSecrets, AccountSecretsContext, AuthorityRecord, DeviceCertificate, DeviceKind,
    DeviceRevocation, EnrollmentDeclineContent, EnrollmentNonce, EnrollmentNonceContext,
    EnrollmentRequest, EnrollmentResponseContent, EnrollmentRevealContent, EnrollmentTranscript,
    HomeServerRecord, KeyRecord, PreferenceEntry, PreferencesContext, PreferencesPayload,
    RecoveryBackup, RecoveryBackupContent, RecoveryBackupContext, RecoveryKey, ScopeEntry,
    account_record_hash,
};
use crate::authorization::{
    AddMember, AuthorizationEntry, AuthorizationEntryContent, ChangeMemberRole, ChangeShareLink,
    CreateShareLink, CreateWorkspace, DeleteRole, EncryptedMetadata, KeyReplacementReason,
    Operation, Permissions, PrivateSettings, RecommendedPlugin, RemoveMember, ReplaceWorkspaceKey,
    RevokeShareLink, RoleDefinition, SetAuditKey, ShareLevel, WorkspaceSettings,
};
use crate::content::{
    AttachmentChunks, AttachmentManifestContent, AuditContext, AuditEntryContent, AuditOperation,
    AuditRecord, CommentBody, CommentEventContent, CommentEventType, ContentHeader, Coverage,
    MemberNameContext, MemberProfileContent, NotificationBody, NotificationContent,
    NotificationContext, NotificationType, PresenceContext, PresenceMessage, SnapshotContent,
    UpdateBatchContent,
};
use crate::federation::{
    AcceptInvite, AddMemberV2, AttachmentManifestContentV2, AuditContextV2, AuditEntryContentV2,
    AuditKeyContextV2, AuditKeyDeliveryContentV2, AuthorizationEntryContentV2,
    AuthorizationEntryV2, AuthorizationRefV2, ChainedKey, CommentEventContentV2, ContentHeaderV2,
    CoveredAccountSequence, CreateShareLinkV2, CreateWorkspaceV2, EncryptedMetadataV2,
    FederatedHandle, FederatedInviteContent, FederatedWorkspaceView, GuestKeyContextV2,
    GuestKeyDeliveryContentV2, GuestKeyItemV2, GuestKeysV2, GuestProfileContentV2,
    InviteAcceptanceContent, KeyItemV2, KeyReplacementReasonV2, KeyRotationAttestation,
    LinkKeyItemV2, LinkKeysContentV2, MemberProfileContentV2, NotificationContentV2,
    NotificationContextV2, OldServerVerifyKey, OperationV2, PresenceContextV2, PresenceMessageV2,
    ReplaceWorkspaceKeyV2, ResourceKeyBatchContentV2, ResourceKeyExcerptV2, ResourceKeyItemV2,
    ResourceKeysV2, ResourcePurgeTombstoneContent, ResourceTrashEventContent, RoleDefinitionV2,
    S2sRequestToSign, ScopedKeysContextV2, ScopedKeysDeliveryContentV2, ScopedKeysV2,
    ServerKeyDocument, ServerKeyDocumentContent, ServerVerifyKey, SetAuditKeyV2, SignerV2,
    SnapshotContentV2, TrashAction, UpdateBatchContentV2, WorkspaceKeyContextId,
    WorkspaceKeyContextV2, WorkspaceKeyDeliveryContentV2, WorkspaceKeyIdContext,
    WorkspaceSettingsV2, is_valid_handle_localpart, is_valid_server_name, verify_s2s_request,
    verify_server_key_rotation, workspace_key_id,
};
use crate::keys::{
    AuditKeyContext, AuditKeyDeliveryContent, GuestCertificateContent, GuestKeyContext,
    GuestKeyDeliveryContent, GuestKeyItem, GuestKeys, GuestProfileContent, GuestRenewal,
    GuestRenewalContent, KeyItem, KeyItemType, LinkId, LinkKeyItem, LinkKeysContent,
    RESOURCE_KEY_TREE, ResourceKeyBatchContent, ResourceKeyExcerpt, ResourceKeyItem, ResourceKeys,
    ResourceVersion, ScopedKeys, ScopedKeysContext, ScopedKeysDeliveryContent, ShareLinkUrl,
    WorkspaceEpoch, WorkspaceKeyContext, WorkspaceKeyDeliveryContent, is_loopback,
    workspace_key_check,
};
use crate::suite::{KemSuite, SignatureSuite, kem::DecapsulationKey, signature::SigningKey};
use crate::sync::{
    AccountSecretsTransfer, AccountView, Invitation, InvitationContent, Object, ObjectBatch,
    ObjectType, ResourceObjectsRequest, ServerOperation, ServerRequest, ServerRequestContent,
    StoredObject, Submission, WorkspaceView,
};
use crate::wire::label::{aead as aead_label, signature as sig_label};
use crate::wire::ops;
use crate::wire::{
    AeadCiphertext, AuthorizationRef, Decode, Encode, Hash, HpkeCiphertext, Id, KemPublicKey,
    Reader, Signature, SignaturePublicKey, Signer, decode, encode,
};

/// Decodes `bytes` as `T` and enforces canonical encoding bijectivity:
/// if decoding succeeds, re-encoding must reproduce `bytes` byte-for-byte.
pub fn check_canonical<T: Decode + Encode>(bytes: &[u8]) {
    if let Ok(value) = decode::<T>(bytes) {
        let reencoded = encode(&value);
        assert_eq!(
            reencoded,
            bytes,
            "non-canonical decode accepted for {}",
            std::any::type_name::<T>()
        );
    }
}

/// Applies deterministic header-preserving structural mutations to a valid
/// encoded payload: bit flips, truncation, trailing bytes, slice deletion,
/// window overwrite, or length-prefix corruption.
pub fn mutate_bytes(seed_bytes: &[u8], op: u8, pos: usize, extra: &[u8]) -> Vec<u8> {
    let mut out = seed_bytes.to_vec();
    if out.is_empty() {
        out.extend_from_slice(extra);
        return out;
    }
    let idx = pos % out.len();
    match op % 6 {
        0 => {
            let mask = 1u8 << ((op >> 3) & 7);
            out[idx] ^= mask;
        }
        1 => {
            out.truncate(idx);
        }
        2 => {
            if extra.is_empty() {
                out.push(0x42);
            } else {
                out.extend_from_slice(extra);
            }
        }
        3 => {
            let end = (idx + 1 + (extra.len() % 16)).min(out.len());
            out.drain(idx..end);
        }
        4 => {
            for (offset, &b) in extra.iter().enumerate() {
                if idx + offset < out.len() {
                    out[idx + offset] = b;
                }
            }
        }
        _ => {
            let pattern: &[u8] = match (op >> 3) % 4 {
                0 => &[0xff, 0xff],
                1 => &[0x00, 0x00, 0x00, 0x00],
                2 => &[0x7f, 0xff, 0xff, 0xff],
                _ => &[0xff, 0xff, 0xff, 0xff],
            };
            for (offset, &b) in pattern.iter().enumerate() {
                if idx + offset < out.len() {
                    out[idx + offset] = b;
                }
            }
        }
    }
    if out == seed_bytes {
        out[idx] ^= 0x01;
    }
    out
}

/// Checks `Object::parse` + canonical re-encoding for one `ObjectType`.
pub fn check_object_type(object_type: ObjectType, payload: &[u8]) {
    let object = Object {
        object_type,
        bytes: payload.to_vec(),
    };
    if let Ok(parsed) = object.parse() {
        let reencoded = parsed.to_object();
        assert_eq!(reencoded.object_type, object_type);
        assert_eq!(
            reencoded.bytes, payload,
            "non-canonical decode accepted for {object_type:?}"
        );
    }
}

/// Sweeps every `ObjectType` in `ObjectType::ALL` against `payload`.
pub fn check_all_object_types(payload: &[u8]) {
    for &object_type in ObjectType::ALL {
        check_object_type(object_type, payload);
    }
}

/// Unified libFuzzer entrypoint for `wire_objects`.
pub fn fuzz_wire_objects(data: &[u8]) {
    let Some((&tag, payload)) = data.split_first() else {
        return;
    };
    if tag & 0x80 == 0 {
        let object_type = ObjectType::ALL[(tag as usize) % ObjectType::ALL.len()];
        check_object_type(object_type, payload);
    } else {
        check_all_object_types(payload);
    }
}

fn fuzz_merkle_verify(payload: &[u8]) {
    if payload.len() < 48 + 48 + 8 + 8 {
        return;
    }
    let mut leaf = [0u8; 48];
    leaf.copy_from_slice(&payload[..48]);
    let mut root = [0u8; 48];
    root.copy_from_slice(&payload[48..96]);
    let index = u64::from_le_bytes(payload[96..104].try_into().expect("8 bytes"));
    let size = u64::from_le_bytes(payload[104..112].try_into().expect("8 bytes"));
    let path: Vec<Hash> = payload[112..]
        .as_chunks::<48>()
        .0
        .iter()
        .take(64)
        .map(|&h| Hash(h))
        .collect();
    let _ = RESOURCE_KEY_TREE.verify(&Hash(leaf), index, size, &path, &Hash(root));
}

/// Checks canonical decoding of all 23 top-level transport, cryptographic,
/// S2S, presence, and auxiliary wire structures.
pub fn check_all_wire_structures(payload: &[u8]) {
    check_canonical::<Submission>(payload);
    check_canonical::<Object>(payload);
    check_canonical::<StoredObject>(payload);
    check_canonical::<ObjectBatch>(payload);
    check_canonical::<ResourceObjectsRequest>(payload);
    check_canonical::<ServerRequest>(payload);
    check_canonical::<Invitation>(payload);
    check_canonical::<GuestRenewal>(payload);
    check_canonical::<PresenceMessage>(payload);
    check_canonical::<PresenceMessageV2>(payload);
    check_canonical::<AttachmentChunks>(payload);
    check_canonical::<ServerKeyDocument>(payload);
    check_canonical::<S2sRequestToSign>(payload);
    check_canonical::<KeyRotationAttestation>(payload);
    check_canonical::<SignaturePublicKey>(payload);
    check_canonical::<KemPublicKey>(payload);
    check_canonical::<Signature>(payload);
    check_canonical::<HpkeCiphertext>(payload);
    check_canonical::<AeadCiphertext>(payload);
    check_canonical::<AuthorizationRef>(payload);
    check_canonical::<AuthorizationRefV2>(payload);
    check_canonical::<Signer>(payload);
    check_canonical::<SignerV2>(payload);
}

/// Unified libFuzzer entrypoint for `wire_structures`.
pub fn fuzz_wire_structures(data: &[u8]) {
    let Some((&selector, payload)) = data.split_first() else {
        return;
    };

    match selector % 27 {
        0 => check_canonical::<Submission>(payload),
        1 => check_canonical::<Object>(payload),
        2 => check_canonical::<StoredObject>(payload),
        3 => {
            check_canonical::<ObjectBatch>(payload);
            let _ = ObjectBatch::decode_lossy(payload);
        }
        4 => check_canonical::<ResourceObjectsRequest>(payload),
        5 => check_canonical::<ServerRequest>(payload),
        6 => check_canonical::<Invitation>(payload),
        7 => check_canonical::<GuestRenewal>(payload),
        8 => check_canonical::<PresenceMessage>(payload),
        9 => check_canonical::<PresenceMessageV2>(payload),
        10 => check_canonical::<AttachmentChunks>(payload),
        11 => {
            check_canonical::<ServerKeyDocument>(payload);
            if let Ok(doc) = decode::<ServerKeyDocument>(payload) {
                let _ = doc.verify(&doc.signed.tbs.server_name, 1_700_000_000, None);
                if let (Some(vk), Some(att)) = (
                    doc.signed.tbs.verify_keys.first(),
                    doc.rotation_attestations.first(),
                ) {
                    let pinned = doc
                        .signed
                        .tbs
                        .old_verify_keys
                        .first()
                        .map_or(&vk.key, |old| &old.key);
                    let _ = doc.verify(
                        &doc.signed.tbs.server_name,
                        1_700_000_000,
                        Some((att.previous_key_id.as_slice(), pinned)),
                    );
                    let _ = verify_server_key_rotation(
                        &doc.signed.tbs,
                        &vk.key,
                        &doc.signed.signature,
                        pinned,
                        &att.signature,
                    );
                }
            }
        }
        12 => {
            check_canonical::<S2sRequestToSign>(payload);
            if let Ok(req) = decode::<S2sRequestToSign>(payload) {
                let _ = req.validate();
            }
        }
        13 => check_canonical::<KeyRotationAttestation>(payload),
        14 => check_canonical::<SignaturePublicKey>(payload),
        15 => check_canonical::<KemPublicKey>(payload),
        16 => check_canonical::<Signature>(payload),
        17 => check_canonical::<HpkeCiphertext>(payload),
        18 => check_canonical::<AeadCiphertext>(payload),
        19 => check_canonical::<AuthorizationRef>(payload),
        20 => check_canonical::<AuthorizationRefV2>(payload),
        21 => check_canonical::<Signer>(payload),
        22 => check_canonical::<SignerV2>(payload),
        23 => {
            let _ = ObjectBatch::decode_lossy(payload);
        }
        24 => fuzz_merkle_verify(payload),
        25 => {
            let mut reader = Reader::new(payload);
            if let (Ok(req), Ok(sig), Ok(pk)) = (
                S2sRequestToSign::decode(&mut reader),
                Signature::decode(&mut reader),
                SignaturePublicKey::decode(&mut reader),
            ) {
                let _ = req.validate();
                let _ = verify_s2s_request(&req, &sig, &pk);
            }
        }
        _ => {
            let mut reader = Reader::new(payload);
            if let (Ok(content), Ok(new_pk), Ok(doc_sig), Ok(pinned_pk), Ok(rot_sig)) = (
                ServerKeyDocumentContent::decode(&mut reader),
                SignaturePublicKey::decode(&mut reader),
                Signature::decode(&mut reader),
                SignaturePublicKey::decode(&mut reader),
                Signature::decode(&mut reader),
            ) {
                let _ =
                    verify_server_key_rotation(&content, &new_pk, &doc_sig, &pinned_pk, &rot_sig);
            }
        }
    }
}

/// Single canonical list of all inner decrypted payloads and auxiliary wire
/// types across `account`, `authorization`, `content`, `keys`, `federation`,
/// `sync`, and `wire`.
macro_rules! for_all_inner_payloads {
    ($macro:ident) => {
        $macro![
            // Core inner payloads (first 36 keep stable libFuzzer selector indices)
            CommentBody,
            AuditRecord,
            NotificationBody,
            EncryptedMetadata,
            EncryptedMetadataV2,
            AccountRecordContent,
            DeviceCertificate,
            AuthorizationEntryContent,
            AuthorizationEntryContentV2,
            FederatedInviteContent,
            InviteAcceptanceContent,
            ResourceKeyBatchContent,
            ResourceKeyBatchContentV2,
            ResourceKeyItem,
            ResourceKeyItemV2,
            LinkKeysContent,
            LinkKeysContentV2,
            GuestKeys,
            GuestKeysV2,
            ScopedKeys,
            ScopedKeysV2,
            WorkspaceKeyDeliveryContent,
            WorkspaceKeyDeliveryContentV2,
            ContentHeader,
            ContentHeaderV2,
            UpdateBatchContent,
            UpdateBatchContentV2,
            SnapshotContent,
            SnapshotContentV2,
            AccountSecrets,
            PreferencesPayload,
            RecoveryBackupContent,
            EnrollmentNonce,
            EnrollmentNonceContext,
            EnrollmentTranscript,
            PrivateSettings,
            // Remaining Account inner payloads & structures
            AccountSecretsContext,
            PreferencesContext,
            PreferenceEntry,
            AccountPreferencesBody,
            RecoveryBackupContext,
            RecoveryBackup,
            EnrollmentRequest,
            EnrollmentResponseContent,
            EnrollmentRevealContent,
            EnrollmentDeclineContent,
            AuthorityRecord,
            ScopeEntry,
            DeviceRevocation,
            KeyRecord,
            HomeServerRecord,
            // Remaining Authorization v1 structures
            RoleDefinition,
            WorkspaceSettings,
            RecommendedPlugin,
            CreateWorkspace,
            AddMember,
            ChangeMemberRole,
            RemoveMember,
            DeleteRole,
            RevokeShareLink,
            ShareLevel,
            CreateShareLink,
            ChangeShareLink,
            KeyReplacementReason,
            ReplaceWorkspaceKey,
            SetAuditKey,
            Permissions,
            // Remaining Content v1 structures
            Coverage,
            AttachmentManifestContent,
            CommentEventType,
            CommentEventContent,
            AuditOperation,
            AuditContext,
            AuditEntryContent,
            NotificationType,
            NotificationContext,
            NotificationContent,
            PresenceContext,
            MemberNameContext,
            MemberProfileContent,
            // Remaining Keys v1 structures
            WorkspaceEpoch,
            ResourceVersion,
            LinkId,
            WorkspaceKeyContext,
            ResourceKeys,
            ResourceKeyExcerpt,
            LinkKeyItem,
            GuestCertificateContent,
            GuestProfileContent,
            GuestKeyContext,
            GuestKeyDeliveryContent,
            GuestKeyItem,
            GuestRenewalContent,
            KeyItemType,
            KeyItem,
            ScopedKeysContext,
            ScopedKeysDeliveryContent,
            AuditKeyContext,
            AuditKeyDeliveryContent,
            // Remaining Federation v2 structures
            ChainedKey,
            RoleDefinitionV2,
            WorkspaceSettingsV2,
            CreateWorkspaceV2,
            AddMemberV2,
            CreateShareLinkV2,
            KeyReplacementReasonV2,
            CoveredAccountSequence,
            ReplaceWorkspaceKeyV2,
            SetAuditKeyV2,
            AcceptInvite,
            TrashAction,
            ResourceTrashEventContent,
            ResourcePurgeTombstoneContent,
            WorkspaceKeyContextV2,
            ResourceKeysV2,
            ResourceKeyExcerptV2,
            LinkKeyItemV2,
            GuestKeyItemV2,
            GuestKeyContextV2,
            GuestKeyDeliveryContentV2,
            GuestProfileContentV2,
            KeyItemV2,
            ScopedKeysContextV2,
            ScopedKeysDeliveryContentV2,
            AuditKeyContextV2,
            AuditKeyDeliveryContentV2,
            AuditContextV2,
            AuditEntryContentV2,
            AttachmentManifestContentV2,
            CommentEventContentV2,
            NotificationContextV2,
            NotificationContentV2,
            MemberProfileContentV2,
            PresenceContextV2,
            ServerVerifyKey,
            OldServerVerifyKey,
            ServerKeyDocumentContent,
            // Sync & wire primitives
            ObjectType,
            AccountSecretsTransfer,
            InvitationContent,
            ServerOperation,
            ServerRequestContent,
            Id,
            Hash
        ]
    };
}

const INNER_PAYLOAD_DECODERS: &[fn(&[u8])] = {
    macro_rules! make_table {
        ($($ty:ty),+ $(,)?) => {
            &[$(check_canonical::<$ty> as fn(&[u8])),+]
        };
    }
    for_all_inner_payloads!(make_table)
};

/// Sweeps ALL ~140+ inner and auxiliary `Decode + Encode` types against `payload`.
pub fn check_all_inner_payloads(payload: &[u8]) {
    for decoder in INNER_PAYLOAD_DECODERS {
        decoder(payload);
    }
}

/// Unified libFuzzer entrypoint for `inner_payloads`.
///
/// Routes by `selector % N` (or sweeps every inner payload type when
/// `selector == 0xff`).
pub fn fuzz_inner_payloads(data: &[u8]) {
    let Some((&selector, payload)) = data.split_first() else {
        return;
    };
    if selector == 0xff {
        check_all_inner_payloads(payload);
    } else {
        INNER_PAYLOAD_DECODERS[(selector as usize) % INNER_PAYLOAD_DECODERS.len()](payload);
    }
}

/// Unified libFuzzer entrypoint for `account_view`.
pub fn fuzz_account_view(data: &[u8]) {
    if data.len() < 17 {
        return;
    }
    let mut account_id = [0u8; 16];
    account_id.copy_from_slice(&data[..16]);
    let mode = data[16];
    let rest = &data[17..];

    let mut view = AccountView::new(Id(account_id));

    if mode & 1 == 0 {
        if let Ok(submission) = decode::<Submission>(rest) {
            let _ = submission.referenced_accounts(64);
            let _ = view.apply(&submission);
        }
    } else {
        let object_type = ObjectType::ALL[(mode as usize >> 1) % ObjectType::ALL.len()];
        let submission = Submission {
            objects: vec![Object {
                object_type,
                bytes: rest.to_vec(),
            }],
        };
        let _ = submission.referenced_accounts(64);
        let _ = view.apply(&submission);
    }
}

/// Single canonical v1 (`WorkspaceView`) and v2 (`FederatedWorkspaceView`)
/// fixture shared between libFuzzer and proptest.
pub struct WorkspaceViewFixtures {
    pub v1_view: WorkspaceView,
    pub v2_view: FederatedWorkspaceView,
    pub v1_create_bytes: Vec<u8>,
    pub v2_create_bytes: Vec<u8>,
}

pub fn workspace_view_fixtures() -> &'static WorkspaceViewFixtures {
    static FIXTURES: OnceLock<WorkspaceViewFixtures> = OnceLock::new();
    FIXTURES.get_or_init(|| {
        let identity = SigningKey::generate(SignatureSuite::MlDsa87).expect("identity key");
        let certification =
            SigningKey::generate(SignatureSuite::MlDsa87).expect("certification key");
        let device_sk = SigningKey::generate(SignatureSuite::MlDsa87).expect("device key");
        let device_kem =
            DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).expect("device kem");

        let account = Id([0xA1; 16]);
        let authority_rec: AccountRecord = ops::signed(
            &identity,
            sig_label::AUTHORITY_RECORD,
            AccountRecordContent {
                account,
                sequence: 0,
                previous: Hash::ZERO,
                created: 1_000,
                body: AccountRecordBody::Authority(AuthorityRecord {
                    generation: 0,
                    identity_key: SignaturePublicKey(identity.verifying_key()),
                    certification_key: SignaturePublicKey(certification.verifying_key()),
                }),
            },
        )
        .expect("sign authority");
        let authority_hash = account_record_hash(&authority_rec);

        let cert_rec: AccountRecord = ops::signed(
            &certification,
            sig_label::DEVICE_CERTIFICATE,
            AccountRecordContent {
                account,
                sequence: 1,
                previous: authority_hash,
                created: 1_001,
                body: AccountRecordBody::DeviceCertificate(DeviceCertificate {
                    device: Id([0xD1; 16]),
                    signing_key: SignaturePublicKey(device_sk.verifying_key()),
                    encryption_key: KemPublicKey(device_kem.encapsulation_key()),
                    kind: DeviceKind::Full,
                    name: Vec::new(),
                }),
            },
        )
        .expect("sign device cert");
        let cert_hash = account_record_hash(&cert_rec);

        let account_log = AccountLog::verify([&authority_rec, &cert_rec]).expect("account log");
        let accounts = BTreeMap::from([(account, account_log.clone())]);

        // v1 WorkspaceView baseline
        let ws_v1 = Id([0x10; 16]);
        let wk_v1 = [0x42u8; 32];
        let v1_meta_ct = ops::encrypt(
            &wk_v1,
            aead_label::WORKSPACE_METADATA,
            &WorkspaceEpoch {
                workspace: ws_v1,
                epoch: 0,
            },
            b"meta",
            &cert_hash,
            0,
        )
        .expect("encrypt v1 meta");
        let create_v1: AuthorizationEntry = ops::signed(
            &device_sk,
            sig_label::AUTHORIZATION_ENTRY,
            AuthorizationEntryContent {
                workspace: ws_v1,
                sequence: 0,
                previous: Hash::ZERO,
                created: 2_000,
                author_account: account,
                author_certificate: cert_hash,
                author_account_sequence: account_log.sequence(),
                operation: Operation::CreateWorkspace(CreateWorkspace {
                    owner_fingerprint: account_log.fingerprint(),
                    roles: vec![],
                    settings: WorkspaceSettings {
                        trash_retention_days: 30,
                        history_retention_days: 365,
                        private_settings: EncryptedMetadata {
                            epoch: 0,
                            ciphertext: v1_meta_ct,
                        },
                    },
                    key_check: workspace_key_check(
                        &WorkspaceEpoch {
                            workspace: ws_v1,
                            epoch: 0,
                        },
                        &wk_v1,
                    ),
                }),
            },
        )
        .expect("sign v1 create");
        let v1_create_bytes = encode(&create_v1);
        let v1_view = WorkspaceView::create(&create_v1, accounts.clone()).expect("v1 view");

        // v2 FederatedWorkspaceView baseline
        let ws_v2 = Id([0x20; 16]);
        let wk_v2 = [0x43u8; 32];
        let wk_v2_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace: ws_v2,
                auth_parents: vec![],
                key_parents: vec![],
                author_certificate: cert_hash,
            },
            &wk_v2,
        );
        let v2_meta_ct = ops::encrypt_v2(
            &wk_v2,
            aead_label::WORKSPACE_METADATA_V2,
            &WorkspaceKeyContextId {
                workspace: ws_v2,
                workspace_key_id: wk_v2_id,
            },
            b"meta",
            &cert_hash,
            0,
        )
        .expect("encrypt v2 meta");
        let create_v2: AuthorizationEntryV2 = ops::signed(
            &device_sk,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws_v2,
                parents: vec![],
                auth_parents: vec![],
                created: 2_000,
                author_account: account,
                author_certificate: cert_hash,
                author_account_sequence: account_log.sequence(),
                operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                    owner_fingerprint: account_log.fingerprint(),
                    roles: vec![],
                    settings: WorkspaceSettingsV2 {
                        trash_retention_days: 30,
                        history_retention_days: 365,
                        private_settings: EncryptedMetadataV2 {
                            workspace_key_id: wk_v2_id,
                            ciphertext: v2_meta_ct,
                        },
                    },
                    key_id: wk_v2_id,
                }),
            },
        )
        .expect("sign v2 create");
        let v2_create_bytes = encode(&create_v2);
        let v2_view =
            FederatedWorkspaceView::create_v2(&create_v2, accounts).expect("v2 federated view");

        WorkspaceViewFixtures {
            v1_view,
            v2_view,
            v1_create_bytes,
            v2_create_bytes,
        }
    })
}

/// Unified libFuzzer entrypoint for `workspace_views` (v1 & v2).
pub fn fuzz_workspace_views(data: &[u8]) {
    let Some((&mode, rest)) = data.split_first() else {
        return;
    };
    let base = workspace_view_fixtures();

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
        let mut view = base.v1_view.clone();
        let _ = view.apply(&submission);
    } else {
        let mut view = base.v2_view.clone();
        let _ = view.apply(&submission);
    }
}

/// Checks human-facing text parsers and their canonical round-trip invariants.
pub fn check_text_parsers(text: &str, password: &str) {
    if let Ok(key) = RecoveryKey::from_text(text) {
        let formatted = key.to_text();
        let reparsed =
            RecoveryKey::from_text(&formatted).expect("formatted recovery key must re-parse");
        assert_eq!(reparsed.to_text().as_str(), formatted.as_str());
    }

    let _ = ShareLinkUrl::is_password_protected(text);
    let _ = ShareLinkUrl::parse(text);
    let _ = ShareLinkUrl::parse_with_password(text, password);

    if let Some(handle) = FederatedHandle::parse(text) {
        let canonical = handle.to_canonical();
        let reparsed = FederatedHandle::parse(&canonical).expect("canonical handle must re-parse");
        assert_eq!(reparsed, handle);
    }

    let _ = is_valid_handle_localpart(text);
    let _ = is_valid_server_name(text.as_bytes());
    let _ = is_loopback(text);
}

/// Unified libFuzzer entrypoint for `text_parsers`.
pub fn fuzz_text_parsers(data: &[u8]) {
    let _ = is_valid_server_name(data);
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    if let Some((url, password)) = text.split_once('\0') {
        check_text_parsers(url, password);
    } else {
        check_text_parsers(text, "");
    }
}
