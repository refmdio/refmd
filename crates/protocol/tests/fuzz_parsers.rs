//! Structure-aware, structural-mutation, and BVA fuzzing of `refmd-protocol`
//! wire parsers, cryptographic decoders, text parsers, and view admission
//! boundaries — backed by the single canonical `refmd_protocol::fuzz` module.

use std::sync::OnceLock;

use proptest::prelude::*;
use refmd_protocol::account::{
    AccountRecord, AccountRecordBody, AccountRecordContent, AuthorityRecord,
};
use refmd_protocol::content::{ContentHeader, UpdateBatch, seal_update_batch};
use refmd_protocol::federation::{
    AuthorizationRefV2, ContentHeaderV2, OldServerVerifyKey, S2sRequestToSign, ServerKeyDocument,
    ServerKeyDocumentContent, ServerVerifyKey, SignerV2, UpdateBatchV2, is_valid_server_name,
    seal_update_batch_v2, sign_s2s_request, verify_s2s_request, verify_server_key_rotation,
};
use refmd_protocol::fuzz::{
    check_all_inner_payloads, check_all_object_types, check_all_wire_structures, check_canonical,
    check_text_parsers, fuzz_account_view, fuzz_inner_payloads, fuzz_text_parsers,
    fuzz_wire_objects, fuzz_wire_structures, fuzz_workspace_views, mutate_bytes,
    workspace_view_fixtures,
};
use refmd_protocol::keys::RESOURCE_KEY_TREE;
use refmd_protocol::suite::{
    KemSuite, SignatureSuite, kem::DecapsulationKey, signature::SigningKey,
};
use refmd_protocol::sync::{
    AccountView, Object, ObjectBatch, ObjectType, ServerOperation, ServerRequest,
    ServerRequestContent, StoredObject, Submission,
};
use refmd_protocol::wire::codec::{MAX_STRUCTURE_SIZE, Reader, Writer};
use refmd_protocol::wire::label::{aead as aead_label, hpke as hpke_label, signature as sig_label};
use refmd_protocol::wire::ops;
use refmd_protocol::wire::{
    AeadCiphertext, AuthorizationRef, Decode, Encode, Error, Hash, HpkeCiphertext, Id,
    KemPublicKey, Signature, SignaturePublicKey, Signer, decode, encode,
};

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

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// Fuzzes every `ObjectType` parser (all 43 v1/v2 account and workspace
    /// object types) and the unified `fuzz_wire_objects` adapter.
    #[test]
    fn fuzz_all_object_types_never_panic_and_are_canonical(
        bytes in adversarial_bytes(),
    ) {
        check_all_object_types(&bytes);
        fuzz_wire_objects(&bytes);
    }

    /// Fuzzes all top-level transport, cryptographic, S2S, presence, and
    /// auxiliary wire decoders via the unified oracle.
    #[test]
    fn fuzz_top_level_and_aux_wire_structures(
        bytes in adversarial_bytes(),
    ) {
        check_all_wire_structures(&bytes);
        fuzz_wire_structures(&bytes);
    }

    /// Fuzzes ALL ~140+ inner decrypted payload and auxiliary wire decoders via
    /// the unified single-source table.
    #[test]
    fn fuzz_all_inner_and_auxiliary_decode_types(
        bytes in adversarial_bytes(),
    ) {
        check_all_inner_payloads(&bytes);
        fuzz_inner_payloads(&bytes);
    }

    /// Fuzzes `AccountView::apply` against arbitrary untrusted `Submission` payloads.
    #[test]
    fn fuzz_account_view_admission_with_untrusted_bytes(
        account_bytes in prop::array::uniform16(any::<u8>()),
        type_idx in 0usize..ObjectType::ALL.len(),
        payload in adversarial_bytes(),
    ) {
        let mut view = AccountView::new(Id(account_bytes));
        let object = Object {
            object_type: ObjectType::ALL[type_idx],
            bytes: payload.clone(),
        };
        let submission = Submission {
            objects: vec![object],
        };
        let result = view.apply(&submission);
        prop_assert!(result.is_err());
        prop_assert!(view.log().is_none());

        let mut combined = Vec::with_capacity(17 + payload.len());
        combined.extend_from_slice(&account_bytes);
        combined.push(((type_idx as u8) << 1) | 1);
        combined.extend_from_slice(&payload);
        fuzz_account_view(&combined);
    }

    /// Fuzzes human-facing text parsers with arbitrary multi-line Unicode.
    #[test]
    fn fuzz_text_parsers_never_panic(
        input in any::<String>(),
        password in any::<String>(),
    ) {
        check_text_parsers(&input, &password);
        fuzz_text_parsers(input.as_bytes());
    }

    /// Fuzzes `ObjectBatch::decode_lossy` on arbitrary bytes and mixed known/unknown batches.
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

        if ObjectType::from_value(unknown_type).is_err() {
            let mut inner = Writer::default();
            let known_obj = StoredObject {
                position: pos_known,
                stored: 1_700_000_000,
                object: Object {
                    object_type: ObjectType::AccountRecord,
                    bytes: payload.clone(),
                },
            };
            known_obj.encode(&mut inner);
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

    /// Fuzzes `TreeLabels::verify` across overflow boundaries and tamper probes.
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

    /// Fuzzes `S2sRequestToSign::validate` and verifies postconditions.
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

/// Builds genuine ML-DSA-87 signed and ML-KEM/AES-GCM encrypted wire
/// structures and subjects them to systematic mutation, truncation, trailing
/// bytes, and cross-type confusion.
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

    let mut rng: u64 = 0x5EED_F00D_CAFE_BABEu64;
    let mut next_u64 = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };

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

        assert!(decode::<AccountRecord>(&account_record_bytes[..pos]).is_err());
        let mut extended = account_record_bytes.clone();
        extended.push(step as u8);
        assert_eq!(
            decode::<AccountRecord>(&extended),
            Err(Error::TrailingBytes)
        );
    }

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

        for _ in 0..128 {
            let op = next_u64() as u8;
            let pos = next_u64() as usize;
            let extra_len = (next_u64() as usize) % 24;
            let extra: Vec<u8> = (0..extra_len).map(|_| next_u64() as u8).collect();
            let mutated = mutate_bytes(original, op, pos, &extra);

            match name {
                "AccountRecord" => check_canonical::<AccountRecord>(&mutated),
                "UpdateBatch" => check_canonical::<UpdateBatch>(&mutated),
                "UpdateBatchV2" => check_canonical::<UpdateBatchV2>(&mutated),
                "ServerRequest" => check_canonical::<ServerRequest>(&mutated),
                "HpkeCiphertext" => {
                    check_canonical::<HpkeCiphertext>(&mutated);
                    if mutated != original
                        && let Ok(ct) = decode::<HpkeCiphertext>(&mutated)
                    {
                        assert!(
                            ops::open(&kem_key, hpke_label::WORKSPACE_KEY, &account, &ct).is_err()
                        );
                    }
                }
                "AeadCiphertext" => {
                    check_canonical::<AeadCiphertext>(&mutated);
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
                    check_canonical::<S2sRequestToSign>(&mutated);
                    if mutated != original
                        && let Ok(req) = decode::<S2sRequestToSign>(&mutated)
                    {
                        assert!(verify_s2s_request(&req, &s2s_sig, &verifying_key).is_err());
                    }
                }
                "ServerKeyDocument" => {
                    check_canonical::<ServerKeyDocument>(&mutated);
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

#[test]
fn wire_decode_enforces_size_limits_and_rejects_empty_or_1b_inputs() {
    // 0B & 1B
    assert!(decode::<Submission>(&[]).is_err());
    assert!(decode::<Submission>(&[0x00]).is_err());
    assert!(decode::<Object>(&[]).is_err());
    assert!(decode::<Object>(&[0x01]).is_err());

    // Exact MAX_STRUCTURE_SIZE + 1 rejected upfront.
    let oversized = vec![0u8; MAX_STRUCTURE_SIZE + 1];
    assert_eq!(decode::<Submission>(&oversized), Err(Error::TooLarge));
    assert_eq!(decode::<Object>(&oversized), Err(Error::TooLarge));
    assert_eq!(decode::<UpdateBatchV2>(&oversized), Err(Error::TooLarge));
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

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

    /// Fuzzes `WorkspaceView::apply` (v1) and `FederatedWorkspaceView::apply` (v2)
    /// using the single canonical `workspace_view_fixtures()`.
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

        let mut v2 = fixtures.v2_view.clone();
        let v2_heads_before = v2.current_state().frontier.heads.clone();
        prop_assert!(v2.apply(&submission).is_err());
        prop_assert_eq!(&v2.current_state().frontier.heads, &v2_heads_before);

        let mutated_v1 = mutate_bytes(&fixtures.v1_create_bytes, op, pos, &extra);
        let sub_mut_v1 = Submission {
            objects: vec![Object {
                object_type: ObjectType::AuthorizationEntry,
                bytes: mutated_v1.clone(),
            }],
        };
        prop_assert!(v1.apply(&sub_mut_v1).is_err());
        prop_assert_eq!(v1.log().len(), v1_len_before);

        let mutated_v2 = mutate_bytes(&fixtures.v2_create_bytes, op, pos, &extra);
        let sub_mut_v2 = Submission {
            objects: vec![Object {
                object_type: ObjectType::AuthorizationEntryV2,
                bytes: mutated_v2.clone(),
            }],
        };
        prop_assert!(v2.apply(&sub_mut_v2).is_err());
        prop_assert_eq!(&v2.current_state().frontier.heads, &v2_heads_before);

        let mut v1_adapter = Vec::with_capacity(1 + mutated_v1.len());
        v1_adapter.push(0);
        v1_adapter.extend_from_slice(&encode(&sub_mut_v1));
        fuzz_workspace_views(&v1_adapter);

        let mut v2_adapter = Vec::with_capacity(1 + mutated_v2.len());
        v2_adapter.push(2);
        v2_adapter.extend_from_slice(&encode(&sub_mut_v2));
        fuzz_workspace_views(&v2_adapter);
    }
}
