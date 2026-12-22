//! Structure-aware and byte-level fuzzing of RefMD's wire parsers,
//! cryptographic decoders, text parsers, and view admission boundaries.
//!
//! Runs on stable Rust as part of `cargo test -p refmd-protocol` so every CI
//! build exercises untrusted-input parsing against panics, non-canonical
//! decodes, and cross-type confusion.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use proptest::prelude::*;
use refmd_protocol::account::{
    AccountLog, AccountPreferencesBody, AccountRecord, AccountRecordBody, AccountRecordContent,
    AccountSecrets, AccountSecretsContext, AuthorityRecord, DeviceCertificate, DeviceKind,
    DeviceRevocation, EnrollmentDeclineContent, EnrollmentNonce, EnrollmentNonceContext,
    EnrollmentRequest, EnrollmentResponseContent, EnrollmentRevealContent, EnrollmentTranscript,
    HomeServerRecord, KeyRecord, PreferenceEntry, PreferencesContext, PreferencesPayload,
    RecoveryBackup, RecoveryBackupContent, RecoveryBackupContext, RecoveryKey, ScopeEntry,
};
use refmd_protocol::authorization::{
    AddMember, AuthorizationEntry, AuthorizationEntryContent, ChangeMemberRole, ChangeShareLink,
    CreateShareLink, CreateWorkspace, DeleteRole, EncryptedMetadata, KeyReplacementReason,
    Operation, Permissions, PrivateSettings, RecommendedPlugin, RemoveMember, ReplaceWorkspaceKey,
    RevokeShareLink, RoleDefinition, SetAuditKey, ShareLevel, WorkspaceSettings,
};
use refmd_protocol::content::{
    AttachmentChunks, AttachmentManifestContent, AuditContext, AuditEntryContent, AuditOperation,
    AuditRecord, CommentBody, CommentEventContent, CommentEventType, ContentHeader, Coverage,
    MemberNameContext, MemberProfileContent, NotificationBody, NotificationContent,
    NotificationContext, NotificationType, PresenceContext, PresenceMessage, SnapshotContent,
    UpdateBatch, UpdateBatchContent, seal_update_batch,
};
use refmd_protocol::federation::{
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
    SnapshotContentV2, TrashAction, UpdateBatchContentV2, UpdateBatchV2, WorkspaceKeyContextId,
    WorkspaceKeyContextV2, WorkspaceKeyDeliveryContentV2, WorkspaceKeyIdContext,
    WorkspaceSettingsV2, is_valid_handle_localpart, is_valid_server_name, seal_update_batch_v2,
    sign_s2s_request, verify_s2s_request, verify_server_key_rotation, workspace_key_id,
};
use refmd_protocol::keys::{
    AuditKeyContext, AuditKeyDeliveryContent, GuestCertificateContent, GuestKeyContext,
    GuestKeyDeliveryContent, GuestKeyItem, GuestKeys, GuestProfileContent, GuestRenewal,
    GuestRenewalContent, KeyItem, KeyItemType, LinkId, LinkKeyItem, LinkKeysContent,
    RESOURCE_KEY_TREE, ResourceKeyBatchContent, ResourceKeyExcerpt, ResourceKeyItem, ResourceKeys,
    ResourceVersion, ScopedKeys, ScopedKeysContext, ScopedKeysDeliveryContent, ShareLinkUrl,
    WorkspaceEpoch, WorkspaceKeyContext, WorkspaceKeyDeliveryContent, is_loopback,
    workspace_key_check,
};
use refmd_protocol::suite::{
    KemSuite, SignatureSuite, kem::DecapsulationKey, signature::SigningKey,
};
use refmd_protocol::sync::{
    AccountSecretsTransfer, AccountView, Invitation, InvitationContent, Object, ObjectBatch,
    ObjectType, ResourceObjectsRequest, ServerOperation, ServerRequest, ServerRequestContent,
    StoredObject, Submission, WorkspaceView,
};
use refmd_protocol::wire::codec::{MAX_STRUCTURE_SIZE, Reader, Writer};
use refmd_protocol::wire::label::{aead as aead_label, hpke as hpke_label, signature as sig_label};
use refmd_protocol::wire::ops;
use refmd_protocol::wire::{
    AeadCiphertext, AuthorizationRef, Decode, Encode, Error, Hash, HpkeCiphertext, Id,
    KemPublicKey, Signature, SignaturePublicKey, Signer, decode, encode,
};

/// Decodes `bytes` as `T` and enforces canonical encoding bijectivity:
/// if decoding succeeds, re-encoding must reproduce `bytes` byte-for-byte.
fn fuzz_decode_canonical<T: Decode + Encode>(bytes: &[u8]) {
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

/// Applies deterministic mutations to a valid encoded payload: bit flips,
/// truncation, trailing bytes, byte deletion, or length-prefix corruption.
fn mutate_bytes(seed_bytes: &[u8], op: u8, pos: usize, extra: &[u8]) -> Vec<u8> {
    let mut out = seed_bytes.to_vec();
    if out.is_empty() {
        out.extend_from_slice(extra);
        return out;
    }
    let idx = pos % out.len();
    match op % 6 {
        // Flip a single non-zero bitmask at `idx`.
        0 => {
            let mask = 1u8 << ((op >> 3) & 7);
            out[idx] ^= mask;
        }
        // Truncate strictly shorter than original.
        1 => {
            out.truncate(idx);
        }
        // Append trailing bytes.
        2 => {
            if extra.is_empty() {
                out.push(0x42);
            } else {
                out.extend_from_slice(extra);
            }
        }
        // Delete a slice of 1..=16 bytes.
        3 => {
            let end = (idx + 1 + (extra.len() % 16)).min(out.len());
            out.drain(idx..end);
        }
        // Overwrite a window with fuzz bytes.
        4 => {
            for (offset, &b) in extra.iter().enumerate() {
                if idx + offset < out.len() {
                    out[idx + offset] = b;
                }
            }
        }
        // Corrupt a length-prefix-like boundary with extreme values.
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

/// Generates adversarial byte buffers mixing arbitrary data with TLS 1.3-style
/// length prefixes and boundary lengths.
fn adversarial_bytes() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        prop::collection::vec(any::<u8>(), 0..512),
        (
            prop::sample::select(vec![
                vec![0x00],
                vec![0x01],
                vec![0xff],
                vec![0x00, 0x00],
                vec![0x00, 0x01],
                vec![0xff, 0xff],
                vec![0x00, 0x00, 0x00, 0x00],
                vec![0x00, 0x00, 0x00, 0x01],
                vec![0x7f, 0xff, 0xff, 0xff],
                vec![0xff, 0xff, 0xff, 0xff],
            ]),
            prop::collection::vec(any::<u8>(), 0..256),
        )
            .prop_map(|(mut prefix, rest)| {
                prefix.extend_from_slice(&rest);
                prefix
            }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// Fuzzes every `ObjectType` parser (all 43 v1/v2 account and workspace
    /// object types) against arbitrary and boundary-prefixed byte streams.
    #[test]
    fn fuzz_all_object_types_never_panic_and_are_canonical(
        bytes in adversarial_bytes(),
    ) {
        for &object_type in ObjectType::ALL {
            let object = Object {
                object_type,
                bytes: bytes.clone(),
            };
            if let Ok(parsed) = object.parse() {
                let reencoded = parsed.to_object();
                prop_assert_eq!(reencoded.object_type, object_type);
                prop_assert_eq!(reencoded.bytes, bytes.clone());
            }
        }
    }

    /// Fuzzes all top-level transport, cryptographic, S2S, presence, and
    /// auxiliary wire decoders for panic-freedom and canonical round-trip.
    #[test]
    fn fuzz_top_level_and_aux_wire_structures(
        bytes in adversarial_bytes(),
    ) {
        fuzz_decode_canonical::<Submission>(&bytes);
        fuzz_decode_canonical::<Object>(&bytes);
        fuzz_decode_canonical::<StoredObject>(&bytes);
        fuzz_decode_canonical::<ObjectBatch>(&bytes);
        fuzz_decode_canonical::<ResourceObjectsRequest>(&bytes);
        fuzz_decode_canonical::<ServerRequest>(&bytes);
        fuzz_decode_canonical::<Invitation>(&bytes);
        fuzz_decode_canonical::<GuestRenewal>(&bytes);
        fuzz_decode_canonical::<PresenceMessage>(&bytes);
        fuzz_decode_canonical::<PresenceMessageV2>(&bytes);
        fuzz_decode_canonical::<AttachmentChunks>(&bytes);
        fuzz_decode_canonical::<ServerKeyDocument>(&bytes);
        fuzz_decode_canonical::<S2sRequestToSign>(&bytes);
        fuzz_decode_canonical::<KeyRotationAttestation>(&bytes);
        fuzz_decode_canonical::<SignaturePublicKey>(&bytes);
        fuzz_decode_canonical::<KemPublicKey>(&bytes);
        fuzz_decode_canonical::<Signature>(&bytes);
        fuzz_decode_canonical::<HpkeCiphertext>(&bytes);
        fuzz_decode_canonical::<AeadCiphertext>(&bytes);
        fuzz_decode_canonical::<AuthorizationRef>(&bytes);
        fuzz_decode_canonical::<AuthorizationRefV2>(&bytes);
        fuzz_decode_canonical::<Signer>(&bytes);
        fuzz_decode_canonical::<SignerV2>(&bytes);
    }

    /// Fuzzes `AccountView::apply` (the exact admission boundary exposed via
    /// the server NIF) against arbitrary untrusted `Submission` payloads.
    #[test]
    fn fuzz_account_view_admission_with_untrusted_bytes(
        account_bytes in prop::array::uniform16(any::<u8>()),
        type_idx in 0usize..ObjectType::ALL.len(),
        payload in adversarial_bytes(),
    ) {
        let mut view = AccountView::new(Id(account_bytes));
        let object = Object {
            object_type: ObjectType::ALL[type_idx],
            bytes: payload,
        };
        let submission = Submission {
            objects: vec![object],
        };
        let result = view.apply(&submission);
        // Arbitrary random bytes must never satisfy ML-DSA-87 verification
        // or admit a record into an empty account view.
        prop_assert!(result.is_err());
        prop_assert!(view.log().is_none());
    }

    /// Fuzzes human-facing text parsers (recovery keys, share links, federated
    /// handles, server names, loopback hostnames) with arbitrary Unicode.
    #[test]
    fn fuzz_text_parsers_never_panic(
        input in any::<String>(),
        password in any::<String>(),
    ) {
        if let Ok(key) = RecoveryKey::from_text(&input) {
            let formatted = key.to_text();
            let reparsed = RecoveryKey::from_text(&formatted)
                .expect("formatted recovery key must re-parse");
            let reformatted = reparsed.to_text();
            prop_assert_eq!(reformatted.as_str(), formatted.as_str());
        }

        let _ = ShareLinkUrl::is_password_protected(&input);
        let _ = ShareLinkUrl::parse(&input);
        let _ = ShareLinkUrl::parse_with_password(&input, &password);

        if let Some(handle) = FederatedHandle::parse(&input) {
            let canonical = handle.to_canonical();
            let reparsed = FederatedHandle::parse(&canonical)
                .expect("canonical handle must re-parse");
            prop_assert_eq!(reparsed, handle);
        }

        let _ = is_valid_handle_localpart(&input);
        let _ = is_valid_server_name(input.as_bytes());
        let _ = is_loopback(&input);
    }
}

/// Builds a suite of genuine ML-DSA-87 signed and ML-KEM/AES-GCM encrypted
/// wire structures and subjects them to systematic mutation fuzzing,
/// truncation, trailing-byte injection, and cross-type confusion.
#[test]
fn fuzz_mutated_valid_signed_and_encrypted_structures() {
    let signing_key = SigningKey::generate(SignatureSuite::MlDsa87).expect("signing key");
    let verifying_key = SignaturePublicKey(signing_key.verifying_key());
    let kem_key =
        DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).expect("kem key");
    let kem_pub = KemPublicKey(kem_key.encapsulation_key());

    let account = Id([0x11; 16]);
    let workspace = Id([0x22; 16]);
    let resource = Id([0x33; 16]);
    let cert_hash = Hash([0x44; 48]);
    let sym_key = [0x55u8; 32];

    // 1. Signed AccountRecord (Authority)
    let account_record: AccountRecord = ops::signed(
        &signing_key,
        sig_label::AUTHORITY_RECORD,
        AccountRecordContent {
            account,
            sequence: 1,
            previous: Hash::ZERO,
            created: 1_700_000_000,
            body: AccountRecordBody::Authority(AuthorityRecord {
                generation: 1,
                identity_key: verifying_key.clone(),
                certification_key: verifying_key.clone(),
            }),
        },
    )
    .expect("sign account record");
    let account_record_bytes = encode(&account_record);

    // 2. Signed + encrypted UpdateBatch (v1)
    let update_v1: UpdateBatch = seal_update_batch(
        ContentHeader {
            workspace,
            resource,
            key_version: 1,
            signer: Signer {
                authorization: AuthorizationRef {
                    sequence: 1,
                    entry: Hash([0x66; 48]),
                },
                account_sequence: 1,
                certificate: cert_hash,
            },
            sequence: 1,
        },
        &sym_key,
        b"collaborative update payload",
        0,
        &signing_key,
    )
    .expect("seal v1 update batch");
    let update_v1_bytes = encode(&update_v1);

    // 3. Signed + encrypted UpdateBatchV2
    let update_v2: UpdateBatchV2 = seal_update_batch_v2(
        ContentHeaderV2 {
            workspace,
            resource,
            resource_key_id: Hash([0x77; 48]),
            signer: SignerV2 {
                authorization: AuthorizationRefV2 {
                    heads: vec![Hash([0x88; 48])],
                },
                account_sequence: 1,
                certificate: cert_hash,
            },
            sequence: 1,
        },
        b"v2 collaborative update payload",
        &sym_key,
        &signing_key,
        0,
    )
    .expect("seal v2 update batch");
    let update_v2_bytes = encode(&update_v2);

    // 4. Signed ServerRequest
    let server_request: ServerRequest = ServerRequestContent {
        workspace,
        resource,
        operation: ServerOperation::Trash,
        created: 1_700_000_000,
        content: Hash::ZERO,
        signer: Signer {
            authorization: AuthorizationRef {
                sequence: 1,
                entry: Hash([0x66; 48]),
            },
            account_sequence: 1,
            certificate: cert_hash,
        },
    }
    .sign(&signing_key)
    .expect("sign server request");
    let server_request_bytes = encode(&server_request);

    // 5. HPKE ciphertext & AEAD ciphertext
    let hpke_ct = ops::seal(
        &kem_pub.0,
        hpke_label::WORKSPACE_KEY,
        &account,
        b"secret workspace key material",
    )
    .expect("hpke seal");
    let hpke_bytes = encode(&hpke_ct);

    let aead_ct = ops::encrypt(
        &sym_key,
        aead_label::UPDATE_BATCH,
        &resource,
        b"plaintext content",
        &cert_hash,
        0,
    )
    .expect("aead encrypt");
    let aead_bytes = encode(&aead_ct);

    // 6. S2S signed request & ServerKeyDocument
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
    let s2s_sig = sign_s2s_request(&s2s_req, &signing_key).expect("sign s2s");
    let s2s_req_bytes = encode(&s2s_req);

    let server_key_doc = ServerKeyDocument::sign(
        ServerKeyDocumentContent {
            server_name: b"alpha.example".to_vec(),
            valid_until_ts: 1_800_000_000,
            verify_keys: vec![ServerVerifyKey {
                key_id: b"k1".to_vec(),
                key: verifying_key.clone(),
            }],
            old_verify_keys: vec![],
        },
        b"k1".to_vec(),
        &signing_key,
        &[],
    )
    .expect("sign server key document");
    let server_key_doc_bytes = encode(&server_key_doc);

    // Deterministic xorshift64 PRNG for dense, reproducible mutation sweeps.
    let mut rng: u64 = 0x5EED_F00D_CAFE_BABEu64;
    let mut next_u64 = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };

    // Sweep 1: Mutate signed AccountRecord — any bit flip must fail decode or
    // fail AccountView signature/structural verification.
    for step in 0..256u32 {
        let pos = (next_u64() as usize) % account_record_bytes.len();
        let mut flipped = account_record_bytes.clone();
        flipped[pos] ^= 1u8 << (step & 7);

        if let Ok(decoded) = decode::<AccountRecord>(&flipped) {
            assert_eq!(encode(&decoded), flipped);
            assert!(
                ops::verify_signed(&verifying_key, sig_label::AUTHORITY_RECORD, &decoded).is_err(),
                "bit-flipped AccountRecord at byte {pos} unexpectedly verified"
            );
            let mut view = AccountView::new(account);
            let sub = Submission {
                objects: vec![Object {
                    object_type: ObjectType::AccountRecord,
                    bytes: flipped.clone(),
                }],
            };
            assert!(
                view.apply(&sub).is_err(),
                "AccountView admitted bit-flipped AccountRecord at byte {pos}"
            );
        }

        // Truncation and trailing bytes must always fail decode.
        assert!(decode::<AccountRecord>(&account_record_bytes[..pos]).is_err());
        let mut extended = account_record_bytes.clone();
        extended.push(step as u8);
        assert_eq!(
            decode::<AccountRecord>(&extended),
            Err(Error::TrailingBytes)
        );
    }

    // Sweep 2: Mutate UpdateBatch (v1), UpdateBatchV2, ServerRequest, HPKE,
    // AEAD, S2sRequestToSign, and ServerKeyDocument.
    let corpora: &[(&str, &[u8], Option<ObjectType>)] = &[
        (
            "AccountRecord",
            &account_record_bytes,
            Some(ObjectType::AccountRecord),
        ),
        (
            "UpdateBatch",
            &update_v1_bytes,
            Some(ObjectType::UpdateBatch),
        ),
        (
            "UpdateBatchV2",
            &update_v2_bytes,
            Some(ObjectType::UpdateBatchV2),
        ),
        ("ServerRequest", &server_request_bytes, None),
        ("HpkeCiphertext", &hpke_bytes, None),
        ("AeadCiphertext", &aead_bytes, None),
        ("S2sRequestToSign", &s2s_req_bytes, None),
        ("ServerKeyDocument", &server_key_doc_bytes, None),
    ];

    for &(name, original, maybe_object_type) in corpora {
        // Cross-type confusion: attempt decoding each valid payload as every
        // other ObjectType.
        for &other_type in ObjectType::ALL {
            if Some(other_type) == maybe_object_type {
                continue;
            }
            let obj = Object {
                object_type: other_type,
                bytes: original.to_vec(),
            };
            if let Ok(parsed) = obj.parse() {
                assert_eq!(parsed.to_object().bytes, original);
            }
        }

        // 128 structured mutations per corpus item.
        for _ in 0..128 {
            let op = next_u64() as u8;
            let pos = next_u64() as usize;
            let extra_len = (next_u64() as usize) % 24;
            let extra: Vec<u8> = (0..extra_len).map(|_| next_u64() as u8).collect();
            let mutated = mutate_bytes(original, op, pos, &extra);

            match name {
                "AccountRecord" => fuzz_decode_canonical::<AccountRecord>(&mutated),
                "UpdateBatch" => fuzz_decode_canonical::<UpdateBatch>(&mutated),
                "UpdateBatchV2" => fuzz_decode_canonical::<UpdateBatchV2>(&mutated),
                "ServerRequest" => fuzz_decode_canonical::<ServerRequest>(&mutated),
                "HpkeCiphertext" => {
                    fuzz_decode_canonical::<HpkeCiphertext>(&mutated);
                    if mutated != original
                        && let Ok(ct) = decode::<HpkeCiphertext>(&mutated)
                    {
                        assert!(
                            ops::open(&kem_key, hpke_label::WORKSPACE_KEY, &account, &ct).is_err()
                        );
                    }
                }
                "AeadCiphertext" => {
                    fuzz_decode_canonical::<AeadCiphertext>(&mutated);
                    if mutated != original
                        && let Ok(ct) = decode::<AeadCiphertext>(&mutated)
                    {
                        assert!(
                            ops::decrypt(&sym_key, aead_label::UPDATE_BATCH, &resource, &ct)
                                .is_err()
                        );
                    }
                }
                "S2sRequestToSign" => {
                    fuzz_decode_canonical::<S2sRequestToSign>(&mutated);
                    if mutated != original
                        && let Ok(req) = decode::<S2sRequestToSign>(&mutated)
                    {
                        assert!(verify_s2s_request(&req, &s2s_sig, &verifying_key).is_err());
                    }
                }
                "ServerKeyDocument" => {
                    fuzz_decode_canonical::<ServerKeyDocument>(&mutated);
                    if mutated != original
                        && let Ok(doc) = decode::<ServerKeyDocument>(&mutated)
                    {
                        assert!(doc.verify(b"alpha.example", 1_700_000_000, None).is_err());
                    }
                }
                _ => unreachable!(),
            }
        }
    }
}

/// Verifies `Reader::vector` terminates cleanly with `Error::InvalidLength`
/// even if a `Decode` type consumes zero bytes, preventing infinite-loop DoS.
#[test]
fn reader_vector_rejects_zero_byte_element_without_looping() {
    #[derive(Debug, PartialEq, Eq)]
    struct ZeroBytes;

    impl Decode for ZeroBytes {
        fn decode(_reader: &mut Reader<'_>) -> Result<Self, Error> {
            Ok(Self)
        }
    }

    let mut writer = Writer::default();
    writer.opaque(255, &[0x01, 0x02]);
    let bytes = writer.into_bytes();
    let mut reader = Reader::new(&bytes);
    assert_eq!(
        reader.vector::<ZeroBytes>(0, 255),
        Err(Error::InvalidLength)
    );
}

/// Verifies oversized payloads above `MAX_STRUCTURE_SIZE` are rejected upfront.
#[test]
fn decode_rejects_oversized_top_level_structures() {
    let oversized = vec![0u8; MAX_STRUCTURE_SIZE + 1];
    assert_eq!(decode::<Submission>(&oversized), Err(Error::TooLarge));
    assert_eq!(decode::<Object>(&oversized), Err(Error::TooLarge));
    assert_eq!(decode::<UpdateBatchV2>(&oversized), Err(Error::TooLarge));
}

struct RotationFixture {
    content: ServerKeyDocumentContent,
    new_pk: SignaturePublicKey,
    pinned_pk: SignaturePublicKey,
    doc_sig: Signature,
    rotation_sig: Signature,
}

fn rotation_fixture() -> &'static RotationFixture {
    static FIXTURE: OnceLock<RotationFixture> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let pinned_sk = SigningKey::generate(SignatureSuite::MlDsa87).expect("pinned key");
        let new_sk = SigningKey::generate(SignatureSuite::MlDsa87).expect("new key");
        let pinned_pk = SignaturePublicKey(pinned_sk.verifying_key());
        let new_pk = SignaturePublicKey(new_sk.verifying_key());
        let content = ServerKeyDocumentContent {
            server_name: b"alpha.example".to_vec(),
            valid_until_ts: 1_900_000_000_000,
            verify_keys: vec![ServerVerifyKey {
                key_id: b"k2".to_vec(),
                key: new_pk.clone(),
            }],
            old_verify_keys: vec![OldServerVerifyKey {
                key_id: b"k1".to_vec(),
                key: pinned_pk.clone(),
                expired_ts: 1_800_000_000_000,
            }],
        };
        let doc_sig = ops::sign(&new_sk, sig_label::SERVER_KEYS, &content).expect("doc sig");
        let rotation_sig =
            ops::sign(&pinned_sk, sig_label::SERVER_KEYS, &content).expect("rotation sig");
        RotationFixture {
            content,
            new_pk,
            pinned_pk,
            doc_sig,
            rotation_sig,
        }
    })
}

struct WorkspaceViewFixtures {
    v1_view: WorkspaceView,
    v2_view: FederatedWorkspaceView,
    v1_create_bytes: Vec<u8>,
    v2_create_bytes: Vec<u8>,
}

fn workspace_view_fixtures() -> &'static WorkspaceViewFixtures {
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
        let authority_hash = refmd_protocol::account::account_record_hash(&authority_rec);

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
        let cert_hash = refmd_protocol::account::account_record_hash(&cert_rec);

        let mut account_log = AccountLog::first(&authority_rec).expect("first authority");
        account_log.apply(&cert_rec).expect("apply device cert");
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

fn arbitrary_hash() -> impl Strategy<Value = Hash> {
    prop::collection::vec(any::<u8>(), 48).prop_map(|v| {
        let arr: [u8; 48] = v.try_into().expect("48 bytes");
        Hash(arr)
    })
}

fn boundary_u64() -> impl Strategy<Value = u64> {
    prop_oneof![
        Just(0u64),
        Just(1u64),
        Just(2u64),
        Just(u64::MAX - 1),
        Just(u64::MAX),
        any::<u64>(),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// Fuzzes EVERY remaining public `Decode` type across `account`,
    /// `authorization`, `content`, `keys`, `federation`, `sync`, and `wire`
    /// (including all inner decrypted payload types for both v1 and v2) for
    /// panic-freedom and canonical decode-reencode bijectivity.
    #[test]
    fn fuzz_all_inner_and_auxiliary_decode_types(
        bytes in adversarial_bytes(),
    ) {
        // Account inner decrypted payloads & structures
        fuzz_decode_canonical::<AccountSecrets>(&bytes);
        fuzz_decode_canonical::<AccountSecretsContext>(&bytes);
        fuzz_decode_canonical::<PreferencesContext>(&bytes);
        fuzz_decode_canonical::<PreferenceEntry>(&bytes);
        fuzz_decode_canonical::<PreferencesPayload>(&bytes);
        fuzz_decode_canonical::<AccountPreferencesBody>(&bytes);
        fuzz_decode_canonical::<RecoveryBackupContent>(&bytes);
        fuzz_decode_canonical::<RecoveryBackupContext>(&bytes);
        fuzz_decode_canonical::<RecoveryBackup>(&bytes);
        fuzz_decode_canonical::<EnrollmentRequest>(&bytes);
        fuzz_decode_canonical::<EnrollmentNonce>(&bytes);
        fuzz_decode_canonical::<EnrollmentNonceContext>(&bytes);
        fuzz_decode_canonical::<EnrollmentResponseContent>(&bytes);
        fuzz_decode_canonical::<EnrollmentRevealContent>(&bytes);
        fuzz_decode_canonical::<EnrollmentDeclineContent>(&bytes);
        fuzz_decode_canonical::<EnrollmentTranscript>(&bytes);
        fuzz_decode_canonical::<AccountRecordContent>(&bytes);
        fuzz_decode_canonical::<AuthorityRecord>(&bytes);
        fuzz_decode_canonical::<ScopeEntry>(&bytes);
        fuzz_decode_canonical::<DeviceCertificate>(&bytes);
        fuzz_decode_canonical::<DeviceRevocation>(&bytes);
        fuzz_decode_canonical::<KeyRecord>(&bytes);
        fuzz_decode_canonical::<HomeServerRecord>(&bytes);

        // Authorization v1 structures & inner decrypted settings
        fuzz_decode_canonical::<AuthorizationEntryContent>(&bytes);
        fuzz_decode_canonical::<EncryptedMetadata>(&bytes);
        fuzz_decode_canonical::<RoleDefinition>(&bytes);
        fuzz_decode_canonical::<WorkspaceSettings>(&bytes);
        fuzz_decode_canonical::<PrivateSettings>(&bytes);
        fuzz_decode_canonical::<RecommendedPlugin>(&bytes);
        fuzz_decode_canonical::<CreateWorkspace>(&bytes);
        fuzz_decode_canonical::<AddMember>(&bytes);
        fuzz_decode_canonical::<ChangeMemberRole>(&bytes);
        fuzz_decode_canonical::<RemoveMember>(&bytes);
        fuzz_decode_canonical::<DeleteRole>(&bytes);
        fuzz_decode_canonical::<RevokeShareLink>(&bytes);
        fuzz_decode_canonical::<ShareLevel>(&bytes);
        fuzz_decode_canonical::<CreateShareLink>(&bytes);
        fuzz_decode_canonical::<ChangeShareLink>(&bytes);
        fuzz_decode_canonical::<KeyReplacementReason>(&bytes);
        fuzz_decode_canonical::<ReplaceWorkspaceKey>(&bytes);
        fuzz_decode_canonical::<SetAuditKey>(&bytes);
        fuzz_decode_canonical::<Permissions>(&bytes);

        // Content v1 inner decrypted payloads & headers
        fuzz_decode_canonical::<ContentHeader>(&bytes);
        fuzz_decode_canonical::<UpdateBatchContent>(&bytes);
        fuzz_decode_canonical::<Coverage>(&bytes);
        fuzz_decode_canonical::<SnapshotContent>(&bytes);
        fuzz_decode_canonical::<AttachmentManifestContent>(&bytes);
        fuzz_decode_canonical::<CommentEventType>(&bytes);
        fuzz_decode_canonical::<CommentEventContent>(&bytes);
        fuzz_decode_canonical::<CommentBody>(&bytes);
        fuzz_decode_canonical::<AuditOperation>(&bytes);
        fuzz_decode_canonical::<AuditRecord>(&bytes);
        fuzz_decode_canonical::<AuditContext>(&bytes);
        fuzz_decode_canonical::<AuditEntryContent>(&bytes);
        fuzz_decode_canonical::<NotificationType>(&bytes);
        fuzz_decode_canonical::<NotificationBody>(&bytes);
        fuzz_decode_canonical::<NotificationContext>(&bytes);
        fuzz_decode_canonical::<NotificationContent>(&bytes);
        fuzz_decode_canonical::<PresenceContext>(&bytes);
        fuzz_decode_canonical::<MemberNameContext>(&bytes);
        fuzz_decode_canonical::<MemberProfileContent>(&bytes);

        // Keys v1 inner decrypted payloads & deliveries
        fuzz_decode_canonical::<WorkspaceEpoch>(&bytes);
        fuzz_decode_canonical::<ResourceVersion>(&bytes);
        fuzz_decode_canonical::<LinkId>(&bytes);
        fuzz_decode_canonical::<WorkspaceKeyContext>(&bytes);
        fuzz_decode_canonical::<WorkspaceKeyDeliveryContent>(&bytes);
        fuzz_decode_canonical::<ResourceKeyItem>(&bytes);
        fuzz_decode_canonical::<ResourceKeyBatchContent>(&bytes);
        fuzz_decode_canonical::<ResourceKeys>(&bytes);
        fuzz_decode_canonical::<ResourceKeyExcerpt>(&bytes);
        fuzz_decode_canonical::<LinkKeyItem>(&bytes);
        fuzz_decode_canonical::<LinkKeysContent>(&bytes);
        fuzz_decode_canonical::<GuestCertificateContent>(&bytes);
        fuzz_decode_canonical::<GuestProfileContent>(&bytes);
        fuzz_decode_canonical::<GuestKeyContext>(&bytes);
        fuzz_decode_canonical::<GuestKeyDeliveryContent>(&bytes);
        fuzz_decode_canonical::<GuestKeyItem>(&bytes);
        fuzz_decode_canonical::<GuestKeys>(&bytes);
        fuzz_decode_canonical::<GuestRenewalContent>(&bytes);
        fuzz_decode_canonical::<KeyItemType>(&bytes);
        fuzz_decode_canonical::<KeyItem>(&bytes);
        fuzz_decode_canonical::<ScopedKeys>(&bytes);
        fuzz_decode_canonical::<ScopedKeysContext>(&bytes);
        fuzz_decode_canonical::<ScopedKeysDeliveryContent>(&bytes);
        fuzz_decode_canonical::<AuditKeyContext>(&bytes);
        fuzz_decode_canonical::<AuditKeyDeliveryContent>(&bytes);

        // Federation v2 DAG, invites, trash/purge, S2S, and keys/content inner payloads
        fuzz_decode_canonical::<ChainedKey>(&bytes);
        fuzz_decode_canonical::<EncryptedMetadataV2>(&bytes);
        fuzz_decode_canonical::<RoleDefinitionV2>(&bytes);
        fuzz_decode_canonical::<WorkspaceSettingsV2>(&bytes);
        fuzz_decode_canonical::<CreateWorkspaceV2>(&bytes);
        fuzz_decode_canonical::<AddMemberV2>(&bytes);
        fuzz_decode_canonical::<CreateShareLinkV2>(&bytes);
        fuzz_decode_canonical::<KeyReplacementReasonV2>(&bytes);
        fuzz_decode_canonical::<CoveredAccountSequence>(&bytes);
        fuzz_decode_canonical::<ReplaceWorkspaceKeyV2>(&bytes);
        fuzz_decode_canonical::<SetAuditKeyV2>(&bytes);
        fuzz_decode_canonical::<FederatedInviteContent>(&bytes);
        fuzz_decode_canonical::<InviteAcceptanceContent>(&bytes);
        fuzz_decode_canonical::<AcceptInvite>(&bytes);
        fuzz_decode_canonical::<AuthorizationEntryContentV2>(&bytes);
        fuzz_decode_canonical::<TrashAction>(&bytes);
        fuzz_decode_canonical::<ResourceTrashEventContent>(&bytes);
        fuzz_decode_canonical::<ResourcePurgeTombstoneContent>(&bytes);
        fuzz_decode_canonical::<WorkspaceKeyContextV2>(&bytes);
        fuzz_decode_canonical::<WorkspaceKeyDeliveryContentV2>(&bytes);
        fuzz_decode_canonical::<ResourceKeyItemV2>(&bytes);
        fuzz_decode_canonical::<ResourceKeyBatchContentV2>(&bytes);
        fuzz_decode_canonical::<ResourceKeysV2>(&bytes);
        fuzz_decode_canonical::<ResourceKeyExcerptV2>(&bytes);
        fuzz_decode_canonical::<LinkKeyItemV2>(&bytes);
        fuzz_decode_canonical::<LinkKeysContentV2>(&bytes);
        fuzz_decode_canonical::<GuestKeyItemV2>(&bytes);
        fuzz_decode_canonical::<GuestKeysV2>(&bytes);
        fuzz_decode_canonical::<GuestKeyContextV2>(&bytes);
        fuzz_decode_canonical::<GuestKeyDeliveryContentV2>(&bytes);
        fuzz_decode_canonical::<GuestProfileContentV2>(&bytes);
        fuzz_decode_canonical::<KeyItemV2>(&bytes);
        fuzz_decode_canonical::<ScopedKeysV2>(&bytes);
        fuzz_decode_canonical::<ScopedKeysContextV2>(&bytes);
        fuzz_decode_canonical::<ScopedKeysDeliveryContentV2>(&bytes);
        fuzz_decode_canonical::<AuditKeyContextV2>(&bytes);
        fuzz_decode_canonical::<AuditKeyDeliveryContentV2>(&bytes);
        fuzz_decode_canonical::<AuditContextV2>(&bytes);
        fuzz_decode_canonical::<AuditEntryContentV2>(&bytes);
        fuzz_decode_canonical::<ContentHeaderV2>(&bytes);
        fuzz_decode_canonical::<UpdateBatchContentV2>(&bytes);
        fuzz_decode_canonical::<SnapshotContentV2>(&bytes);
        fuzz_decode_canonical::<AttachmentManifestContentV2>(&bytes);
        fuzz_decode_canonical::<CommentEventContentV2>(&bytes);
        fuzz_decode_canonical::<NotificationContextV2>(&bytes);
        fuzz_decode_canonical::<NotificationContentV2>(&bytes);
        fuzz_decode_canonical::<MemberProfileContentV2>(&bytes);
        fuzz_decode_canonical::<PresenceContextV2>(&bytes);
        fuzz_decode_canonical::<ServerVerifyKey>(&bytes);
        fuzz_decode_canonical::<OldServerVerifyKey>(&bytes);
        fuzz_decode_canonical::<ServerKeyDocumentContent>(&bytes);

        // Sync & wire primitives
        fuzz_decode_canonical::<ObjectType>(&bytes);
        fuzz_decode_canonical::<AccountSecretsTransfer>(&bytes);
        fuzz_decode_canonical::<InvitationContent>(&bytes);
        fuzz_decode_canonical::<ServerOperation>(&bytes);
        fuzz_decode_canonical::<ServerRequestContent>(&bytes);
        fuzz_decode_canonical::<Id>(&bytes);
        fuzz_decode_canonical::<Hash>(&bytes);
    }

    /// Fuzzes `ObjectBatch::decode_lossy` on arbitrary bytes and on mixed
    /// known/unknown `ObjectType` batches.
    #[test]
    fn fuzz_object_batch_decode_lossy(
        bytes in adversarial_bytes(),
        unknown_type in 100u16..=u16::MAX,
        pos_known in any::<u64>(),
        pos_unknown in any::<u64>(),
        payload in prop::collection::vec(any::<u8>(), 1..64),
        caught_up in any::<bool>(),
    ) {
        if let Ok((batch, skipped)) = ObjectBatch::decode_lossy(&bytes) {
            for &(_, raw_type) in &skipped {
                prop_assert!(ObjectType::from_value(raw_type).is_err());
            }
            for stored in &batch.objects {
                prop_assert!(ObjectType::from_value(stored.object.object_type.value()).is_ok());
            }
        }

        // Construct a syntactically valid batch containing one known and one
        // unknown ObjectType entry, and verify decode_lossy keeps the known
        // object and reports the unknown one.
        if ObjectType::from_value(unknown_type).is_err() {
            let mut inner = Writer::default();
            // Known StoredObject
            let known_obj = StoredObject {
                position: pos_known,
                stored: 1_700_000_000,
                object: Object {
                    object_type: ObjectType::AccountRecord,
                    bytes: payload.clone(),
                },
            };
            known_obj.encode(&mut inner);
            // Unknown StoredObject
            inner.u64(pos_unknown);
            inner.u64(1_700_000_001);
            inner.u16(unknown_type);
            inner.opaque(0xffff_ffff, &payload);

            let mut outer = Writer::default();
            outer.opaque(0xffff_ffff, &inner.into_bytes());
            outer.u8(u8::from(caught_up));
            let wire = outer.into_bytes();

            let (batch, skipped) = ObjectBatch::decode_lossy(&wire)
                .expect("mixed batch with valid framing must decode lossily");
            prop_assert_eq!(batch.caught_up, caught_up);
            prop_assert_eq!(batch.objects.len(), 1);
            prop_assert_eq!(&batch.objects[0], &known_obj);
            prop_assert_eq!(skipped, vec![(pos_unknown, unknown_type)]);
        }
    }

    /// Fuzzes `TreeLabels::verify` (Merkle inclusion proof verification) with
    /// arbitrary indices, sizes (including overflow boundaries), and paths,
    /// plus round-trip and mutation checks on genuine trees.
    #[test]
    fn fuzz_merkle_verify_and_boundaries(
        leaf in arbitrary_hash(),
        root in arbitrary_hash(),
        index in boundary_u64(),
        size in boundary_u64(),
        path in prop::collection::vec(arbitrary_hash(), 0..70),
        leaves in prop::collection::vec(arbitrary_hash(), 1..=16),
        flip_bit in 0u8..8,
    ) {
        let verified = RESOURCE_KEY_TREE.verify(&leaf, index, size, &path, &root);
        if size == 0 || index >= size {
            prop_assert!(!verified);
        }

        // Genuine tree verification and tamper rejection.
        let genuine_root = RESOURCE_KEY_TREE.root(&leaves);
        let idx = (index as usize) % leaves.len();
        let genuine_path = RESOURCE_KEY_TREE.path(&leaves, idx);
        prop_assert!(RESOURCE_KEY_TREE.verify(
            &leaves[idx],
            idx as u64,
            leaves.len() as u64,
            &genuine_path,
            &genuine_root,
        ));

        let mut bad_leaf = leaves[idx];
        bad_leaf.0[0] ^= 1u8 << flip_bit;
        prop_assert!(!RESOURCE_KEY_TREE.verify(
            &bad_leaf,
            idx as u64,
            leaves.len() as u64,
            &genuine_path,
            &genuine_root,
        ));

        let mut bad_root = genuine_root;
        bad_root.0[47] ^= 1u8 << flip_bit;
        prop_assert!(!RESOURCE_KEY_TREE.verify(
            &leaves[idx],
            idx as u64,
            leaves.len() as u64,
            &genuine_path,
            &bad_root,
        ));
    }

    /// Fuzzes `S2sRequestToSign::validate` across arbitrary and boundary-sized
    /// fields and verifies every postcondition on acceptance.
    #[test]
    fn fuzz_s2s_request_validate(
        key_id in prop::collection::vec(any::<u8>(), 0..300),
        origin in prop::collection::vec(any::<u8>(), 0..300),
        destination in prop::collection::vec(any::<u8>(), 0..300),
        method in prop::collection::vec(any::<u8>(), 0..64),
        path_and_query in prop::collection::vec(any::<u8>(), 0..512),
        timestamp in any::<u64>(),
        nonce in prop::array::uniform16(any::<u8>()),
        body_sha384 in arbitrary_hash(),
    ) {
        let req = S2sRequestToSign {
            suite: SignatureSuite::MlDsa87,
            key_id: key_id.clone(),
            origin: origin.clone(),
            destination: destination.clone(),
            method: method.clone(),
            path_and_query: path_and_query.clone(),
            timestamp,
            nonce,
            body_sha384,
        };
        if req.validate().is_ok() {
            prop_assert!(!key_id.is_empty() && key_id.len() <= 255);
            prop_assert!(is_valid_server_name(&origin));
            prop_assert!(is_valid_server_name(&destination));
            prop_assert!(!method.is_empty() && method.len() <= 32);
            prop_assert!(!path_and_query.is_empty() && path_and_query.len() <= 65535);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// Fuzzes `verify_server_key_rotation` with mutated content, mutated
    /// signatures, and arbitrary signature bytes.
    #[test]
    fn fuzz_verify_server_key_rotation(
        op in any::<u8>(),
        pos in any::<usize>(),
        extra in prop::collection::vec(any::<u8>(), 0..32),
        mutate_target in 0u8..4,
        ts_delta in 1u64..10_000,
    ) {
        let f = rotation_fixture();
        prop_assert!(
            verify_server_key_rotation(
                &f.content,
                &f.new_pk,
                &f.doc_sig,
                &f.pinned_pk,
                &f.rotation_sig,
            )
            .is_ok()
        );

        match mutate_target {
            // Mutate document content.
            0 => {
                let mut bad_content = f.content.clone();
                bad_content.valid_until_ts = bad_content.valid_until_ts.wrapping_add(ts_delta);
                prop_assert!(
                    verify_server_key_rotation(
                        &bad_content,
                        &f.new_pk,
                        &f.doc_sig,
                        &f.pinned_pk,
                        &f.rotation_sig,
                    )
                    .is_err()
                );
            }
            // Mutate new-key document signature bytes.
            1 => {
                let mut sig = f.doc_sig.clone();
                sig.value = mutate_bytes(&sig.value, op, pos, &extra);
                if sig.value != f.doc_sig.value {
                    prop_assert!(
                        verify_server_key_rotation(
                            &f.content,
                            &f.new_pk,
                            &sig,
                            &f.pinned_pk,
                            &f.rotation_sig,
                        )
                        .is_err()
                    );
                }
            }
            // Mutate pinned-key rotation signature bytes.
            2 => {
                let mut sig = f.rotation_sig.clone();
                sig.value = mutate_bytes(&sig.value, op, pos, &extra);
                if sig.value != f.rotation_sig.value {
                    prop_assert!(
                        verify_server_key_rotation(
                            &f.content,
                            &f.new_pk,
                            &f.doc_sig,
                            &f.pinned_pk,
                            &sig,
                        )
                        .is_err()
                    );
                }
            }
            // Swap keys so neither signature matches its expected key.
            _ => {
                prop_assert!(
                    verify_server_key_rotation(
                        &f.content,
                        &f.pinned_pk,
                        &f.doc_sig,
                        &f.new_pk,
                        &f.rotation_sig,
                    )
                    .is_err()
                );
            }
        }
    }

    /// Fuzzes `WorkspaceView::apply` (v1) and `FederatedWorkspaceView::apply`
    /// (v2) with arbitrary and mutated `Submission` payloads. Must never panic,
    /// must reject untrusted payloads, and must roll back cleanly on error.
    #[test]
    fn fuzz_workspace_view_v1_and_v2_apply(
        raw_objects in prop::collection::vec(
            (0usize..ObjectType::ALL.len(), adversarial_bytes()),
            1..=3,
        ),
        op in any::<u8>(),
        pos in any::<usize>(),
        extra in prop::collection::vec(any::<u8>(), 0..24),
    ) {
        let fixtures = workspace_view_fixtures();

        // 1. Arbitrary objects against v1 WorkspaceView
        let submission = Submission {
            objects: raw_objects
                .iter()
                .map(|(idx, payload)| Object {
                    object_type: ObjectType::ALL[*idx],
                    bytes: payload.clone(),
                })
                .collect(),
        };
        let mut v1 = fixtures.v1_view.clone();
        let v1_len_before = v1.log().len();
        prop_assert!(v1.apply(&submission).is_err());
        prop_assert_eq!(v1.log().len(), v1_len_before);

        // 2. Arbitrary objects against v2 FederatedWorkspaceView
        let mut v2 = fixtures.v2_view.clone();
        let v2_heads_before = v2.current_state().frontier.heads.clone();
        prop_assert!(v2.apply(&submission).is_err());
        prop_assert_eq!(&v2.current_state().frontier.heads, &v2_heads_before);

        // 3. Mutated valid CreateWorkspace entries against both views
        let mutated_v1 = mutate_bytes(&fixtures.v1_create_bytes, op, pos, &extra);
        let sub_mut_v1 = Submission {
            objects: vec![Object {
                object_type: ObjectType::AuthorizationEntry,
                bytes: mutated_v1,
            }],
        };
        prop_assert!(v1.apply(&sub_mut_v1).is_err());
        prop_assert_eq!(v1.log().len(), v1_len_before);

        let mutated_v2 = mutate_bytes(&fixtures.v2_create_bytes, op, pos, &extra);
        let sub_mut_v2 = Submission {
            objects: vec![Object {
                object_type: ObjectType::AuthorizationEntryV2,
                bytes: mutated_v2,
            }],
        };
        prop_assert!(v2.apply(&sub_mut_v2).is_err());
        prop_assert_eq!(&v2.current_state().frontier.heads, &v2_heads_before);
    }
}
