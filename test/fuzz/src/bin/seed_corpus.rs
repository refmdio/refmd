//! Generates structurally valid initial seed corpora and BVA seeds under
//! `test/fuzz/corpus/` (or an optional CLI directory argument) so libFuzzer
//! explores deep parser, cryptographic, and CRDT internals.

use std::fs;
use std::path::{Path, PathBuf};

use refmd_engine::document::Document;
use refmd_git::ssh_keys::{SshKeyKind, SshKeyPair};
use refmd_git::{object, pack, pkt};
use refmd_model::zip;
use refmd_nvim::msgpack::{self, Value};
use refmd_nvim::protocol::{encode_notification, encode_response, encode_ui_attach};
use refmd_protocol::account::{
    AccountPreferencesBody, AccountRecordBody, AccountRecordContent, AccountSecretsContext,
    AuthorityRecord, EnrollmentDeclineContent, EnrollmentRequest, EnrollmentResponseContent,
    EnrollmentRevealContent, RecoveryBackup, RecoveryBackupContext, RecoveryKey,
};
use refmd_protocol::authorization::{EncryptedMetadata, ShareLevel};
use refmd_protocol::content::{
    AttachmentManifestContent, AuditContext, AuditEntryContent, AuditOperation, AuditRecord,
    CommentBody, CommentEventContent, CommentEventType, ContentHeader, MemberProfileContent,
    NotificationBody, NotificationContent, NotificationContext, NotificationType, SnapshotContent,
    seal_update_batch,
};
use refmd_protocol::federation::{
    AttachmentManifestContentV2, AuditContextV2, AuditEntryContentV2, AuditKeyContextV2,
    AuditKeyDeliveryContentV2, AuthorizationRefV2, CommentEventContentV2, ContentHeaderV2,
    EncryptedMetadataV2, GuestKeyContextV2, GuestKeyDeliveryContentV2, GuestProfileContentV2,
    LinkKeyItemV2, LinkKeysContentV2, MemberProfileContentV2, NotificationContentV2,
    NotificationContextV2, ResourceKeyBatchContentV2, ResourceKeyExcerptV2, ResourceKeyItemV2,
    ResourceKeysV2, ResourcePurgeTombstoneContent, ResourceTrashEventContent, S2sRequestToSign,
    ScopedKeysContextV2, ScopedKeysDeliveryContentV2, ServerKeyDocument, ServerKeyDocumentContent,
    ServerVerifyKey, SignerV2, SnapshotContentV2, TrashAction, WorkspaceKeyContextV2,
    WorkspaceKeyDeliveryContentV2, seal_update_batch_v2,
};
use refmd_protocol::fuzz::workspace_view_fixtures;
use refmd_protocol::keys::{
    AuditKeyContext, AuditKeyDeliveryContent, GuestCertificateContent, GuestKeyContext,
    GuestKeyDeliveryContent, GuestProfileContent, LinkKeyItem, LinkKeysContent,
    ResourceKeyBatchContent, ResourceKeyExcerpt, ResourceKeyItem, ResourceKeys, ScopedKeysContext,
    ScopedKeysDeliveryContent, ShareLinkUrl, WorkspaceKeyContext, WorkspaceKeyDeliveryContent,
};
use refmd_protocol::suite::{
    KemSuite, SignatureSuite, kem::DecapsulationKey, signature::SigningKey,
};
use refmd_protocol::sync::{
    AccountSecretsTransfer, Object, ObjectType, ServerOperation, ServerRequestContent, Submission,
};
use refmd_protocol::wire::label::{aead as aead_label, hpke as hpke_label, signature as sig_label};
use refmd_protocol::wire::ops;
use refmd_protocol::wire::{
    AuthorizationRef, Hash, Id, KemPublicKey, SignaturePublicKey, Signer, encode,
};

fn write_seed(root: &Path, target: &str, name: &str, data: &[u8]) {
    let dir = root.join(target);
    fs::create_dir_all(&dir).expect("create corpus dir");
    fs::write(dir.join(name), data).expect("write seed");
}

fn write_bva_variants(root: &Path, target: &str, name: &str, valid: &[u8]) {
    write_seed(root, target, name, valid);
    write_seed(root, target, "bva_empty", &[]);
    write_seed(
        root,
        target,
        "bva_1_byte",
        &[valid.first().copied().unwrap_or(0)],
    );
    if valid.len() > 1 {
        write_seed(
            root,
            target,
            &format!("{name}_truncated_by_1"),
            &valid[..valid.len() - 1],
        );
    }
    let mut trailing = valid.to_vec();
    trailing.push(0x42);
    write_seed(root, target, &format!("{name}_trailing_byte"), &trailing);
}

fn tagged(tag: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + payload.len());
    out.push(tag);
    out.extend_from_slice(payload);
    out
}

fn main() {
    let root: PathBuf = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("corpus"));

    // 1. Real CRDT seeds (Loro update, Loro snapshot, stored snapshot + update).
    {
        let mut doc = Document::fuzz_new(200).expect("new doc");
        doc.set_title("Seed Note").expect("set title");
        doc.replace_body("# Title\n\nBody with **bold**, `code`, and [[Other Note]].\n")
            .expect("set body");
        doc.set_tags(&["rust".to_owned(), "fuzz".to_owned()])
            .expect("set tags");
        doc.set_plugin_data("journal", Some(r#"{"day":"2026-12-18"}"#))
            .expect("set plugin data");

        let update = doc
            .fuzz_take_update()
            .expect("take update")
            .expect("non-empty update");
        let snapshot = doc.fuzz_snapshot().expect("snapshot");

        write_bva_variants(&root, "crdt_import", "seed_update", &tagged(0, &update));
        write_seed(&root, "crdt_import", "seed_snapshot", &tagged(1, &snapshot));

        let mut pair = Vec::with_capacity(1 + snapshot.len() + update.len());
        pair.push(2);
        pair.extend_from_slice(&snapshot);
        pair.extend_from_slice(&update);
        write_seed(&root, "crdt_import", "seed_stored_pair", &pair);
    }

    // 2. Exhaustive ObjectType seeds (ALL 43 variants — NO wildcard arm!).
    {
        let signing_key = SigningKey::generate(SignatureSuite::MlDsa87).expect("signing key");
        let verifying_key = SignaturePublicKey(signing_key.verifying_key());
        let kem_key =
            DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).expect("kem key");
        let kem_pub = KemPublicKey(kem_key.encapsulation_key());

        let account = Id([0x11; 16]);
        let device = Id([0x12; 16]);
        let workspace = Id([0x22; 16]);
        let resource = Id([0x33; 16]);
        let link = Id([0x34; 16]);
        let guest = Id([0x35; 16]);
        let cert_hash = Hash([0x44; 48]);
        let key_id_hash = Hash([0x77; 48]);
        let sym_key = [0x55u8; 32];

        let signer_v1 = Signer {
            authorization: AuthorizationRef {
                sequence: 1,
                entry: Hash([0x66; 48]),
            },
            account_sequence: 1,
            certificate: cert_hash,
        };
        let signer_v2 = SignerV2 {
            authorization: AuthorizationRefV2 {
                heads: vec![Hash([0x88; 48])],
            },
            account_sequence: 1,
            certificate: cert_hash,
        };
        let header_v1 = ContentHeader {
            workspace,
            resource,
            key_version: 1,
            signer: signer_v1,
            sequence: 1,
        };
        let header_v2 = ContentHeaderV2 {
            workspace,
            resource,
            resource_key_id: key_id_hash,
            signer: signer_v2.clone(),
            sequence: 1,
        };

        let hpke_ct =
            ops::seal(&kem_pub.0, hpke_label::WORKSPACE_KEY, &account, b"wk").expect("hpke");
        let aead_ct = ops::encrypt(
            &sym_key,
            aead_label::UPDATE_BATCH,
            &resource,
            b"body",
            &cert_hash,
            0,
        )
        .expect("aead");

        let fixtures = workspace_view_fixtures();

        let account_record_content = AccountRecordContent {
            account,
            sequence: 1,
            previous: Hash::ZERO,
            created: 1_700_000_000,
            body: AccountRecordBody::Authority(AuthorityRecord {
                generation: 0,
                identity_key: verifying_key.clone(),
                certification_key: verifying_key.clone(),
            }),
        };
        let account_record = ops::signed(
            &signing_key,
            sig_label::AUTHORITY_RECORD,
            account_record_content.clone(),
        )
        .expect("account record");
        let account_record_bytes = encode(&account_record);

        let rk_item_v1 = ResourceKeyItem {
            resource,
            version: 1,
            wrapped: aead_ct.clone(),
            key_check: Hash([0x98; 48]),
            previous: None,
        };
        let rk_batch_v1 = ops::signed(
            &signing_key,
            sig_label::RESOURCE_KEY,
            ResourceKeyBatchContent {
                workspace,
                epoch: 0,
                signer: signer_v1,
                item_count: 1,
                items: Hash([0x99; 48]),
            },
        )
        .expect("rk batch v1");

        let rk_item_v2 = ResourceKeyItemV2 {
            resource,
            key_id: key_id_hash,
            key_parents: vec![],
            wrapped: aead_ct.clone(),
            previous_keys: vec![],
        };
        let rk_batch_v2 = ops::signed(
            &signing_key,
            sig_label::RESOURCE_KEY_V2,
            ResourceKeyBatchContentV2 {
                workspace,
                workspace_key_id: key_id_hash,
                signer: signer_v2.clone(),
                item_count: 1,
                items: Hash([0x99; 48]),
            },
        )
        .expect("rk batch v2");

        // Exhaustive match over ALL 43 ObjectType variants (no `_ =>` wildcard!).
        for (idx, &object_type) in ObjectType::ALL.iter().enumerate() {
            let bytes: Vec<u8> = match object_type {
                ObjectType::AccountRecord => account_record_bytes.clone(),
                ObjectType::RecoveryBackup => encode(&RecoveryBackup {
                    context: RecoveryBackupContext {
                        account,
                        recovery_generation: 0,
                        backup_sequence: 1,
                    },
                    ciphertext: hpke_ct.clone(),
                }),
                ObjectType::EnrollmentRequest => encode(&EnrollmentRequest {
                    account,
                    device,
                    signing_key: verifying_key.clone(),
                    encryption_key: kem_pub.clone(),
                    nonce_commitment: cert_hash,
                    created: 1_700_000_000,
                    description: b"seed-device".to_vec(),
                }),
                ObjectType::EnrollmentResponse => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::ENROLLMENT_RESPONSE,
                        EnrollmentResponseContent {
                            account,
                            request: cert_hash,
                            encryption_generation: 0,
                            nonce: [0x11; 32],
                            existing_certificate: cert_hash,
                        },
                    )
                    .expect("enrollment response"),
                ),
                ObjectType::EnrollmentReveal => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::ENROLLMENT_REVEAL,
                        EnrollmentRevealContent {
                            account,
                            request: cert_hash,
                            existing_nonce: [0x11; 32],
                            nonce: [0x22; 32],
                        },
                    )
                    .expect("enrollment reveal"),
                ),
                ObjectType::AccountSecrets => encode(&AccountSecretsTransfer {
                    context: AccountSecretsContext {
                        account,
                        device,
                        authority_generation: 0,
                        encryption_generation: 0,
                    },
                    sealed: hpke_ct.clone(),
                }),
                ObjectType::ScopedKeysDelivery => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::SCOPED_KEYS,
                        ScopedKeysDeliveryContent {
                            context: ScopedKeysContext {
                                account,
                                device,
                                device_certificate: cert_hash,
                            },
                            sender_certificate: cert_hash,
                            sender_account_sequence: 1,
                            sealed: hpke_ct.clone(),
                        },
                    )
                    .expect("scoped keys v1"),
                ),
                ObjectType::EnrollmentDecline => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::ENROLLMENT_DECLINE,
                        EnrollmentDeclineContent {
                            account,
                            request: cert_hash,
                            existing_certificate: cert_hash,
                        },
                    )
                    .expect("enrollment decline"),
                ),
                ObjectType::AccountPreferences => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::ACCOUNT_PREFERENCES,
                        AccountPreferencesBody {
                            account,
                            signer_certificate: cert_hash,
                            authority_generation: 0,
                            ciphertext: aead_ct.clone(),
                        },
                    )
                    .expect("account preferences"),
                ),
                ObjectType::ScopedKeysDeliveryV2 => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::SCOPED_KEYS_V2,
                        ScopedKeysDeliveryContentV2 {
                            context: ScopedKeysContextV2 {
                                account,
                                device,
                                device_certificate: cert_hash,
                            },
                            sender_certificate: cert_hash,
                            account_sequence: 1,
                            sealed: hpke_ct.clone(),
                        },
                    )
                    .expect("scoped keys v2"),
                ),
                ObjectType::AuthorizationEntry => fixtures.v1_create_bytes.clone(),
                ObjectType::WorkspaceKeyDelivery => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::WORKSPACE_KEY,
                        WorkspaceKeyDeliveryContent {
                            context: WorkspaceKeyContext {
                                workspace,
                                epoch: 0,
                                recipient_account: account,
                                encryption_generation: 0,
                            },
                            signer: signer_v1,
                            sealed: hpke_ct.clone(),
                        },
                    )
                    .expect("wk delivery v1"),
                ),
                ObjectType::AuditKeyDelivery => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::AUDIT_KEY,
                        AuditKeyDeliveryContent {
                            context: AuditKeyContext {
                                workspace,
                                audit_generation: 0,
                                recipient_account: account,
                                encryption_generation: 0,
                            },
                            signer: signer_v1,
                            sealed: hpke_ct.clone(),
                        },
                    )
                    .expect("audit key v1"),
                ),
                ObjectType::ResourceKeys => encode(&ResourceKeys {
                    batch: rk_batch_v1.clone(),
                    items: vec![rk_item_v1.clone()],
                }),
                ObjectType::ResourceKeyExcerpt => encode(&ResourceKeyExcerpt {
                    batch: rk_batch_v1.clone(),
                    index: 0,
                    item: rk_item_v1.clone(),
                    path: vec![],
                }),
                ObjectType::LinkKeys => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::LINK_KEY,
                        LinkKeysContent {
                            workspace,
                            link,
                            signer: signer_v1,
                            items: vec![LinkKeyItem {
                                resource,
                                version: 1,
                                wrapped: aead_ct.clone(),
                            }],
                        },
                    )
                    .expect("link keys v1"),
                ),
                ObjectType::GuestCertificate => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::GUEST_CERTIFICATE,
                        GuestCertificateContent {
                            workspace,
                            link,
                            guest,
                            signing_key: verifying_key.clone(),
                            encryption_key: kem_pub.clone(),
                            level: ShareLevel::Comment,
                            expires: Some(1_800_000_000),
                        },
                    )
                    .expect("guest cert"),
                ),
                ObjectType::GuestProfile => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::GUEST_PROFILE,
                        GuestProfileContent {
                            workspace,
                            link,
                            guest_certificate: cert_hash,
                            key_version: 1,
                            display_name: aead_ct.clone(),
                        },
                    )
                    .expect("guest profile v1"),
                ),
                ObjectType::GuestKeyDelivery => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::GUEST_KEY,
                        GuestKeyDeliveryContent {
                            context: GuestKeyContext {
                                workspace,
                                link,
                                guest_certificate: cert_hash,
                            },
                            signer: signer_v1,
                            sealed: hpke_ct.clone(),
                        },
                    )
                    .expect("guest key v1"),
                ),
                ObjectType::UpdateBatch => encode(
                    &seal_update_batch(header_v1, &sym_key, b"hello", 0, &signing_key)
                        .expect("v1 update"),
                ),
                ObjectType::Snapshot => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::SNAPSHOT,
                        SnapshotContent {
                            header: header_v1,
                            covers: vec![],
                            ciphertext: aead_ct.clone(),
                        },
                    )
                    .expect("snapshot v1"),
                ),
                ObjectType::AttachmentManifest => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::ATTACHMENT,
                        AttachmentManifestContent {
                            header: header_v1,
                            attachment: resource,
                            chunk_count: 1,
                            chunks: cert_hash,
                        },
                    )
                    .expect("attachment v1"),
                ),
                ObjectType::CommentEvent => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::COMMENT_EVENT,
                        CommentEventContent {
                            header: header_v1,
                            kind: CommentEventType::Post,
                            comment: resource,
                            body: aead_ct.clone(),
                        },
                    )
                    .expect("comment v1"),
                ),
                ObjectType::AuditEntry => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::AUDIT_ENTRY,
                        AuditEntryContent {
                            context: AuditContext {
                                workspace,
                                audit_generation: 0,
                                signer: signer_v1,
                            },
                            sealed: hpke_ct.clone(),
                        },
                    )
                    .expect("audit entry v1"),
                ),
                ObjectType::Notification => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::NOTIFICATION,
                        NotificationContent {
                            context: NotificationContext {
                                workspace,
                                recipient_account: account,
                                encryption_generation: 0,
                                signer: signer_v1,
                            },
                            sealed: hpke_ct.clone(),
                        },
                    )
                    .expect("notification v1"),
                ),
                ObjectType::MemberProfile => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::MEMBER_PROFILE,
                        MemberProfileContent {
                            workspace,
                            signer: signer_v1,
                            revision: 1,
                            name: EncryptedMetadata {
                                epoch: 0,
                                ciphertext: aead_ct.clone(),
                            },
                        },
                    )
                    .expect("member profile v1"),
                ),
                ObjectType::AuthorizationEntryV2 => fixtures.v2_create_bytes.clone(),
                ObjectType::WorkspaceKeyDeliveryV2 => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::WORKSPACE_KEY_V2,
                        WorkspaceKeyDeliveryContentV2 {
                            context: WorkspaceKeyContextV2 {
                                workspace,
                                workspace_key_id: key_id_hash,
                                recipient_account: account,
                                encryption_generation: 0,
                            },
                            signer: signer_v2.clone(),
                            sealed: hpke_ct.clone(),
                        },
                    )
                    .expect("wk delivery v2"),
                ),
                ObjectType::AuditKeyDeliveryV2 => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::AUDIT_KEY_V2,
                        AuditKeyDeliveryContentV2 {
                            context: AuditKeyContextV2 {
                                workspace,
                                audit_key_id: key_id_hash,
                                recipient_account: account,
                                encryption_generation: 0,
                            },
                            signer: signer_v2.clone(),
                            sealed: hpke_ct.clone(),
                        },
                    )
                    .expect("audit key v2"),
                ),
                ObjectType::ResourceKeysV2 => encode(&ResourceKeysV2 {
                    batch: rk_batch_v2.clone(),
                    items: vec![rk_item_v2.clone()],
                }),
                ObjectType::ResourceKeyExcerptV2 => encode(&ResourceKeyExcerptV2 {
                    batch: rk_batch_v2.clone(),
                    index: 0,
                    item: rk_item_v2.clone(),
                    path: vec![],
                }),
                ObjectType::LinkKeysV2 => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::LINK_KEY_V2,
                        LinkKeysContentV2 {
                            workspace,
                            link,
                            signer: signer_v2.clone(),
                            items: vec![LinkKeyItemV2 {
                                resource,
                                resource_key_id: key_id_hash,
                                wrapped: aead_ct.clone(),
                            }],
                        },
                    )
                    .expect("link keys v2"),
                ),
                ObjectType::GuestProfileV2 => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::GUEST_PROFILE_V2,
                        GuestProfileContentV2 {
                            workspace,
                            resource,
                            resource_key_id: key_id_hash,
                            signer: signer_v2.clone(),
                            display_name: aead_ct.clone(),
                        },
                    )
                    .expect("guest profile v2"),
                ),
                ObjectType::GuestKeyDeliveryV2 => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::GUEST_KEY_V2,
                        GuestKeyDeliveryContentV2 {
                            context: GuestKeyContextV2 {
                                workspace,
                                link,
                                guest_certificate: cert_hash,
                            },
                            signer: signer_v2.clone(),
                            sealed: hpke_ct.clone(),
                        },
                    )
                    .expect("guest key v2"),
                ),
                ObjectType::UpdateBatchV2 => encode(
                    &seal_update_batch_v2(
                        header_v2.clone(),
                        b"hello v2",
                        &sym_key,
                        &signing_key,
                        0,
                    )
                    .expect("v2 update"),
                ),
                ObjectType::SnapshotV2 => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::SNAPSHOT_V2,
                        SnapshotContentV2 {
                            header: header_v2.clone(),
                            covers: vec![],
                            ciphertext: aead_ct.clone(),
                        },
                    )
                    .expect("snapshot v2"),
                ),
                ObjectType::AttachmentManifestV2 => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::ATTACHMENT_V2,
                        AttachmentManifestContentV2 {
                            header: header_v2.clone(),
                            attachment: resource,
                            chunk_count: 1,
                            chunks: cert_hash,
                        },
                    )
                    .expect("attachment v2"),
                ),
                ObjectType::CommentEventV2 => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::COMMENT_EVENT_V2,
                        CommentEventContentV2 {
                            header: header_v2.clone(),
                            comment: resource,
                            kind: CommentEventType::Post,
                            ciphertext: aead_ct.clone(),
                        },
                    )
                    .expect("comment v2"),
                ),
                ObjectType::AuditEntryV2 => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::AUDIT_ENTRY_V2,
                        AuditEntryContentV2 {
                            context: AuditContextV2 {
                                workspace,
                                audit_key_id: key_id_hash,
                                signer: signer_v2.clone(),
                            },
                            sealed: hpke_ct.clone(),
                        },
                    )
                    .expect("audit entry v2"),
                ),
                ObjectType::NotificationV2 => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::NOTIFICATION_V2,
                        NotificationContentV2 {
                            context: NotificationContextV2 {
                                workspace,
                                recipient_account: account,
                                encryption_generation: 0,
                                signer: signer_v2.clone(),
                            },
                            sealed: hpke_ct.clone(),
                        },
                    )
                    .expect("notification v2"),
                ),
                ObjectType::MemberProfileV2 => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::MEMBER_PROFILE_V2,
                        MemberProfileContentV2 {
                            workspace,
                            account,
                            revision: 1,
                            signer: signer_v2.clone(),
                            name: EncryptedMetadataV2 {
                                workspace_key_id: key_id_hash,
                                ciphertext: aead_ct.clone(),
                            },
                        },
                    )
                    .expect("member profile v2"),
                ),
                ObjectType::ResourceTrashEvent => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::RESOURCE_TRASH,
                        ResourceTrashEventContent {
                            workspace,
                            resource,
                            action: TrashAction::Trash,
                            parents: vec![],
                            created: 1_700_000_000,
                            signer: signer_v2.clone(),
                        },
                    )
                    .expect("resource trash event"),
                ),
                ObjectType::ResourcePurgeTombstone => encode(
                    &ops::signed(
                        &signing_key,
                        sig_label::RESOURCE_PURGE,
                        ResourcePurgeTombstoneContent {
                            workspace,
                            resource,
                            created: 1_700_000_000,
                            signer: signer_v2.clone(),
                        },
                    )
                    .expect("resource purge tombstone"),
                ),
            };

            // Self-check every single generated seed decodes canonically!
            let obj = Object {
                object_type,
                bytes: bytes.clone(),
            };
            let parsed = obj.parse().expect("seed object must decode");
            assert_eq!(parsed.to_object().bytes, bytes);

            let seed_name = format!("seed_{idx:02}_{object_type:?}").to_ascii_lowercase();
            let framed = tagged(idx as u8, &bytes);
            if idx == 0 {
                write_bva_variants(&root, "wire_objects", &seed_name, &framed);
            } else {
                write_seed(&root, "wire_objects", &seed_name, &framed);
            }
        }

        // wire_structures seeds
        let server_req = ServerRequestContent {
            workspace,
            resource,
            operation: ServerOperation::Trash,
            created: 1_700_000_000,
            content: Hash::ZERO,
            signer: signer_v1,
        }
        .sign(&signing_key)
        .expect("server request");

        let s2s_req = S2sRequestToSign {
            suite: SignatureSuite::MlDsa87,
            key_id: b"k1".to_vec(),
            origin: b"alpha.example".to_vec(),
            destination: b"beta.example".to_vec(),
            method: b"POST".to_vec(),
            path_and_query: b"/_refmd/federation/v1/submit".to_vec(),
            timestamp: 1_700_000_000,
            nonce: [0xbb; 16],
            body_sha384: Hash([0xaa; 48]),
        };
        let server_key_doc = ServerKeyDocument::sign(
            ServerKeyDocumentContent {
                server_name: b"alpha.example".to_vec(),
                valid_until_ts: 1_800_000_000,
                verify_keys: vec![ServerVerifyKey {
                    key_id: b"k1".to_vec(),
                    key: verifying_key,
                }],
                old_verify_keys: vec![],
            },
            b"k1".to_vec(),
            &signing_key,
            &[],
        )
        .expect("server key doc");

        let submission = Submission {
            objects: vec![Object {
                object_type: ObjectType::AccountRecord,
                bytes: account_record_bytes,
            }],
        };
        let submission_bytes = encode(&submission);

        write_bva_variants(
            &root,
            "wire_structures",
            "seed_submission",
            &tagged(0, &submission_bytes),
        );
        write_seed(
            &root,
            "wire_structures",
            "seed_server_request",
            &tagged(5, &encode(&server_req)),
        );
        write_seed(
            &root,
            "wire_structures",
            "seed_server_key_doc",
            &tagged(11, &encode(&server_key_doc)),
        );
        write_seed(
            &root,
            "wire_structures",
            "seed_s2s_req",
            &tagged(12, &encode(&s2s_req)),
        );
        write_seed(
            &root,
            "wire_structures",
            "seed_hpke",
            &tagged(17, &encode(&hpke_ct)),
        );
        write_seed(
            &root,
            "wire_structures",
            "seed_aead",
            &tagged(18, &encode(&aead_ct)),
        );

        // inner_payloads seeds
        let comment_body = CommentBody {
            thread: resource,
            start: b"a".to_vec(),
            end: b"b".to_vec(),
            created: 1_700_000_000,
            text: b"Looks good!".to_vec(),
        };
        let audit_record = AuditRecord {
            operation: AuditOperation::Create,
            resource,
            time: 1_700_000_000,
        };
        let notification_body = NotificationBody {
            kind: NotificationType::Mention,
            workspace,
            resource,
            comment: None,
            excerpt: b"hi @alice".to_vec(),
            created: 1_700_000_000,
        };
        write_bva_variants(
            &root,
            "inner_payloads",
            "seed_comment",
            &tagged(0, &encode(&comment_body)),
        );
        write_seed(
            &root,
            "inner_payloads",
            "seed_audit",
            &tagged(1, &encode(&audit_record)),
        );
        write_seed(
            &root,
            "inner_payloads",
            "seed_notification",
            &tagged(2, &encode(&notification_body)),
        );
        write_seed(
            &root,
            "inner_payloads",
            "seed_account_content",
            &tagged(5, &encode(&account_record_content)),
        );
        write_seed(
            &root,
            "inner_payloads",
            "seed_header_v1",
            &tagged(23, &encode(&header_v1)),
        );
        write_seed(
            &root,
            "inner_payloads",
            "seed_header_v2",
            &tagged(24, &encode(&header_v2)),
        );

        // account_view & workspace_views v1/v2 sequence seeds
        let mut av_seed = Vec::new();
        av_seed.extend_from_slice(&account.0);
        av_seed.push(0);
        av_seed.extend_from_slice(&submission_bytes);
        write_bva_variants(&root, "account_view", "seed_submission", &av_seed);

        let v1_sub = encode(&Submission {
            objects: vec![Object {
                object_type: ObjectType::AuthorizationEntry,
                bytes: fixtures.v1_create_bytes.clone(),
            }],
        });
        let v2_sub = encode(&Submission {
            objects: vec![Object {
                object_type: ObjectType::AuthorizationEntryV2,
                bytes: fixtures.v2_create_bytes.clone(),
            }],
        });
        write_bva_variants(&root, "workspace_views", "seed_v1", &tagged(0, &v1_sub));
        write_seed(&root, "workspace_views", "seed_v2", &tagged(2, &v2_sub));

        // text_parsers seeds
        let rk = RecoveryKey::generate().expect("recovery key");
        write_bva_variants(
            &root,
            "text_parsers",
            "seed_recovery",
            rk.to_text().as_bytes(),
        );
        write_seed(
            &root,
            "text_parsers",
            "seed_handle",
            b"@alice:alpha.example:8448",
        );
        let share = ShareLinkUrl {
            host: "refmd.example".to_owned(),
            loopback_http: false,
            workspace,
            link: resource,
            secret: zeroize::Zeroizing::new([0x2a; 32]),
        };
        write_seed(
            &root,
            "text_parsers",
            "seed_share_url",
            share.to_url().as_bytes(),
        );
    }

    // 3. Git codec seeds (valid packfile, delta payload, pkt-line stream, tree, commit).
    {
        let blob1 = object::Object::new(object::Kind::Blob, b"# README\nHello Git!\n".to_vec());
        let blob2 = object::Object::new(
            object::Kind::Blob,
            b"# README\nHello Git!\nSecond line added.\n".to_vec(),
        );
        let tree_data = object::encode_tree(&[object::TreeEntry {
            mode: object::MODE_FILE.to_owned(),
            name: "README.md".to_owned(),
            id: blob2.id(),
        }]);
        let tree = object::Object::new(object::Kind::Tree, tree_data.clone());
        let sig = object::Signature {
            name: "RefMD".to_owned(),
            email: "fuzzer@refmd.example".to_owned(),
            time: 1_700_000_000,
        };
        let commit_data = object::encode_commit(tree.id(), &[], &sig, "Initial commit\n");
        let commit = object::Object::new(object::Kind::Commit, commit_data.clone());
        let packfile = pack::write(&[blob1.clone(), blob2.clone(), tree, commit]);

        // Construct a minimal valid Git delta (source_size, target_size, copy + insert).
        let mut delta_pair = Vec::new();
        delta_pair.extend_from_slice(&blob1.data);
        // Delta header: src len (20), dst len (26), copy 20 bytes from 0, insert "delta\n"
        delta_pair.extend_from_slice(&[20, 26, 0x90, 20, 6]);
        delta_pair.extend_from_slice(b"delta\n");

        let mut pkt_stream = Vec::new();
        pkt::line(
            &mut pkt_stream,
            "0000000000000000000000000000000000000000 HEAD\0side-band-64k",
        );
        pkt::flush(&mut pkt_stream);

        write_bva_variants(&root, "git_codec", "seed_pack", &tagged(0, &packfile));
        write_seed(&root, "git_codec", "seed_delta", &tagged(1, &delta_pair));
        write_seed(&root, "git_codec", "seed_pkt", &tagged(2, &pkt_stream));
        write_seed(&root, "git_codec", "seed_tree", &tagged(4, &tree_data));
        write_seed(&root, "git_codec", "seed_commit", &tagged(5, &commit_data));
        write_seed(
            &root,
            "git_codec",
            "seed_remote",
            &tagged(6, b"ssh://git@github.com:22/refmdio/refmd.git"),
        );
        write_seed(
            &root,
            "git_codec",
            "seed_merge_multiline",
            &tagged(9, b"line1\nline2\n\0line1\nlocal\n\0line1\nremote\n"),
        );
    }

    // 4. Plugins & Markdown seeds (multiline SVG, manifest, LF/CRLF front matter, wiki, fuzzy).
    {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 40">
  <style>.a{fill:#333}</style>
  <rect width="120" height="40"/>
  <text x="10" y="25" class="a">Diagram</text>
</svg>"#;
        let manifest = br#"{"id":"sample","name":"Sample","version":"0.1.0","api":1,"scope":"personal","capabilities":["read_documents"]}"#;
        let front_matter_lf = b"---\ntitle: Architecture\ntags:\n  - rust\n  - crypto\ndraft: false\n---\n# Heading\n| A | B |\n| - | - |\n| 1 | 2 |\n- [x] Done\n";
        let front_matter_crlf =
            b"---\r\ntitle: Windows Note\r\ndraft: true\r\n---\r\n# Heading\r\n- [ ] Task\r\n";
        let wiki = b"[[Architecture#Heading|Arch]]";
        let fuzzy = b"rust !draft 'exact ^prefix suffix$";

        write_bva_variants(&root, "plugins_and_markdown", "seed_svg", &tagged(0, svg));
        write_seed(
            &root,
            "plugins_and_markdown",
            "seed_manifest",
            &tagged(3, manifest),
        );
        write_seed(
            &root,
            "plugins_and_markdown",
            "seed_front_matter_lf",
            &tagged(4, front_matter_lf),
        );
        write_seed(
            &root,
            "plugins_and_markdown",
            "seed_front_matter_crlf",
            &tagged(4, front_matter_crlf),
        );
        write_seed(&root, "plugins_and_markdown", "seed_wiki", &tagged(5, wiki));
        write_seed(
            &root,
            "plugins_and_markdown",
            "seed_fuzzy",
            &tagged(7, fuzzy),
        );
        write_seed(
            &root,
            "plugins_and_markdown",
            "seed_publication",
            &tagged(9, front_matter_lf),
        );
    }

    // 5. Git transport seeds (OpenSSH key PEM, host-key sig, exec cmd, RPC JSON, TLS record).
    {
        let keypair =
            SshKeyPair::generate(SshKeyKind::Ed25519, "seed@refmd").expect("generate ed25519 key");
        let pem = keypair
            .to_openssh_private_key()
            .expect("serialize openssh key");
        write_bva_variants(
            &root,
            "git_transport",
            "seed_openssh_key",
            &tagged(0, pem.as_bytes()),
        );

        let pub_blob = keypair.public_key_blob();
        let exchange_hash = b"refmd-seed-exchange-hash-32bytes";
        let sig_blob = keypair.sign_ssh(exchange_hash);
        let mut host_sig_payload = Vec::new();
        host_sig_payload.extend_from_slice(&(pub_blob.len() as u16).to_le_bytes());
        host_sig_payload.extend_from_slice(&(sig_blob.len() as u16).to_le_bytes());
        host_sig_payload.extend_from_slice(&pub_blob);
        host_sig_payload.extend_from_slice(&sig_blob);
        host_sig_payload.extend_from_slice(exchange_hash);
        write_seed(
            &root,
            "git_transport",
            "seed_host_key_sig",
            &tagged(1, &host_sig_payload),
        );

        write_seed(
            &root,
            "git_transport",
            "seed_exec_cmd",
            &tagged(2, b"refmdio/refmd.git"),
        );

        let rpc_exec = serde_json::json!({
            "username": "git",
            "private_key": pem,
            "service": "git-upload-pack",
            "repo_path": "refmdio/refmd.git",
            "protocol_v2": true,
            "stdin": ""
        });
        write_seed(
            &root,
            "git_transport",
            "seed_rpc_exec",
            &tagged(3, rpc_exec.to_string().as_bytes()),
        );

        let rpc_keygen = serde_json::json!({
            "algorithm": "ssh-ed25519",
            "comment": "seed@refmd"
        });
        write_seed(
            &root,
            "git_transport",
            "seed_rpc_keygen",
            &tagged(4, rpc_keygen.to_string().as_bytes()),
        );

        // Minimal TLS record header probe for tls-http state machine.
        write_seed(
            &root,
            "git_transport",
            "seed_tls_record",
            &tagged(5, &[0x16, 0x03, 0x03, 0x00, 0x04, 0x02, 0x00, 0x00, 0x00]),
        );
    }

    // 6. Transfer & Web API seeds (deflated multi-file ZIP, transfer markdown, RPC JSON).
    {
        let multi_zip = zip::write_entries(&[
            ("notes/index.md", b"# Index\n\nWelcome!\n", true),
            (
                "notes/sub/guide.md",
                b"---\ntags: [rust]\n---\nGuide.\n",
                true,
            ),
            ("attachments/info.txt", b"stored payload", false),
        ])
        .expect("build deflated multi-file zip");
        write_bva_variants(
            &root,
            "transfer_and_web_api",
            "seed_deflated_multi_zip",
            &tagged(0, &multi_zip),
        );

        let transfer_md = b"---\ntags: [rust, notes]\naliases: [Intro]\n---\nSee [[Architecture|Arch]] and [guide](./guide.md) #inline-tag\n";
        write_seed(
            &root,
            "transfer_and_web_api",
            "seed_transfer_md",
            &tagged(1, transfer_md),
        );

        let rpc_req = br#"{"id":1,"call":{"method":"remove_local_data","account":"AAAA"}}"#;
        write_seed(
            &root,
            "transfer_and_web_api",
            "seed_rpc_request",
            &tagged(3, rpc_req),
        );

        let worker_msg = br#"{"kind":"caught_up"}"#;
        write_seed(
            &root,
            "transfer_and_web_api",
            "seed_worker_message",
            &tagged(5, worker_msg),
        );
    }

    // 7. Neovim MessagePack-RPC & VFS seeds (`nvim_msgpack`).
    {
        let ui_attach = encode_ui_attach(1, 120, 40);
        write_bva_variants(
            &root,
            "nvim_msgpack",
            "seed_ui_attach",
            &tagged(0, &ui_attach),
        );

        let resp = encode_response(1, Value::Nil, Value::Bool(true));
        write_seed(
            &root,
            "nvim_msgpack",
            "seed_rpc_response",
            &tagged(0, &resp),
        );

        let redraw = encode_notification(
            "redraw",
            vec![Value::Array(vec![
                Value::from("cmdline_show"),
                Value::Array(vec![Value::from(":w")]),
            ])],
        );
        write_seed(&root, "nvim_msgpack", "seed_redraw", &tagged(0, &redraw));

        let mut depth_64 = Vec::with_capacity(65);
        depth_64.resize(64, 0x91);
        depth_64.push(0xc0);
        write_seed(
            &root,
            "nvim_msgpack",
            "seed_depth_64",
            &tagged(0, &depth_64),
        );

        let mut encoded_map = Vec::new();
        msgpack::encode(
            &Value::Map(vec![
                (Value::from("k"), Value::Int(-42)),
                (Value::from("b"), Value::Bin(vec![1, 2, 3])),
            ]),
            &mut encoded_map,
        );
        write_seed(&root, "nvim_msgpack", "seed_map", &tagged(0, &encoded_map));

        write_seed(
            &root,
            "nvim_msgpack",
            "seed_ring_read",
            &tagged(1, &[16, 0, 12, 0, 5, 0, 10, 0]),
        );
        write_seed(
            &root,
            "nvim_msgpack",
            "seed_vfs_path",
            &tagged(2, b"home/.config\0../.local/share/nvim"),
        );
    }

    println!("Seeded corpora under {}", root.display());
}
