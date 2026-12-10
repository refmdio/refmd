//! Tests of the wire codec, labels, and operations.

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;

use super::codec::{MAX_STRUCTURE_SIZE, Reader, Writer, prefix_size};
use super::label::{aead, derivation, hash, hpke, signature};
use super::ops::{self, SenderCounter};
use super::*;
use crate::suite::{self, ContentSuite, KemSuite, SignatureSuite, kem};

/// The label table of the specification, as label to roles.
fn specified_labels() -> BTreeMap<String, BTreeSet<String>> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/crypto/wire-format.md"
    );
    let document = std::fs::read_to_string(path).expect("wire format specification");
    let section = &document
        [document.find("## 10. Labels").unwrap()..document.find("## 11. Rationale").unwrap()];
    let mut labels = BTreeMap::new();
    for line in section.lines().filter(|line| line.starts_with("| `refmd.")) {
        let cells: Vec<&str> = line.split('|').map(str::trim).collect();
        let label = cells[1].trim_matches('`').to_owned();
        let roles = cells[2]
            .split(" and ")
            .map(|role| role.trim().to_owned())
            .collect();
        assert!(
            labels.insert(label, roles).is_none(),
            "duplicate label in the specification"
        );
    }
    labels
}

#[test]
fn labels_match_the_specification() {
    let mut implemented: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut add = |role: &str, labels: Vec<&'static str>| {
        for label in labels {
            implemented
                .entry(label.to_owned())
                .or_default()
                .insert(role.to_owned());
        }
    };
    add(
        "Signature",
        signature::ALL.iter().map(|label| label.as_str()).collect(),
    );
    add(
        "AEAD",
        aead::ALL.iter().map(|label| label.as_str()).collect(),
    );
    add(
        "HPKE",
        hpke::ALL.iter().map(|label| label.as_str()).collect(),
    );
    add(
        "Derivation",
        derivation::ALL.iter().map(|label| label.as_str()).collect(),
    );
    add(
        "Hash",
        hash::ALL.iter().map(|label| label.as_str()).collect(),
    );
    assert_eq!(implemented, specified_labels());
}

#[test]
fn prefix_sizes_follow_the_ceiling() {
    assert_eq!(prefix_size(255), 1);
    assert_eq!(prefix_size(256), 2);
    assert_eq!(prefix_size(0xffff), 2);
    assert_eq!(prefix_size(0x1_0000), 4);
    assert_eq!(prefix_size(0xffff_ffff), 4);
}

#[test]
fn labeled_input_has_the_specified_layout() {
    let input = ops::labeled_input(b"refmd.v1.x", &0x0102u16);
    let mut expected = vec![10];
    expected.extend_from_slice(b"refmd.v1.x");
    expected.extend_from_slice(&[0, 0, 0, 2, 1, 2]);
    assert_eq!(input, expected);
}

#[test]
fn decoding_rejects_non_canonical_inputs() {
    // Trailing bytes and truncation.
    assert_eq!(decode::<u16>(&[0, 1, 2]), Err(Error::TrailingBytes));
    assert_eq!(decode::<u32>(&[0, 1]), Err(Error::Truncated));
    // Presence bytes other than 0 or 1.
    let mut reader = Reader::new(&[2, 0, 0]);
    assert_eq!(reader.optional::<u16>(), Err(Error::InvalidPresence(2)));
    // Vector lengths outside their bounds.
    let mut reader = Reader::new(&[0]);
    assert_eq!(reader.opaque(1, 255), Err(Error::InvalidLength));
    let mut reader = Reader::new(&[3, 1, 2, 3]);
    assert_eq!(reader.opaque(0, 2), Err(Error::InvalidLength));
    // A vector whose elements do not fill it exactly.
    let mut reader = Reader::new(&[3, 0, 1, 2]);
    assert_eq!(reader.vector::<u16>(0, 255), Err(Error::InvalidLength));
    // Unknown suites.
    let mut writer = Writer::default();
    writer.u16(0x0002);
    writer.opaque(0xffff, &[0; 4627]);
    assert_eq!(
        decode::<Signature>(&writer.into_bytes()),
        Err(Error::InvalidEnumeration(2))
    );
    // Sizes that differ from the suite's.
    let mut writer = Writer::default();
    writer.u16(0x0001);
    writer.opaque(0xffff, &[0; 4626]);
    assert_eq!(
        decode::<Signature>(&writer.into_bytes()),
        Err(Error::InvalidLength)
    );
    // Oversized structures.
    assert_eq!(
        decode::<u8>(&vec![0; MAX_STRUCTURE_SIZE + 1]),
        Err(Error::TooLarge)
    );
}

#[test]
fn public_keys_round_trip_and_invalid_keys_are_rejected() {
    let signing = suite::signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap();
    let public = SignaturePublicKey(signing.verifying_key());
    assert_eq!(
        decode::<SignaturePublicKey>(&encode(&public)).unwrap(),
        public
    );

    let decapsulation =
        kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).unwrap();
    let public = KemPublicKey(decapsulation.encapsulation_key());
    let encoded = encode(&public);
    assert_eq!(decode::<KemPublicKey>(&encoded).unwrap(), public);
    // A coefficient of q = 3329 fails the FIPS 203 modulus check.
    let mut invalid = encoded.clone();
    invalid[4] = 0x01;
    invalid[5] = 0x0d;
    assert_eq!(
        decode::<KemPublicKey>(&invalid),
        Err(Error::Suite(suite::Error::InvalidKey))
    );
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Example {
    id: Id,
    sequence: u64,
}

impl Encode for Example {
    fn encode(&self, writer: &mut Writer) {
        self.id.encode(writer);
        writer.u64(self.sequence);
    }
}

impl Decode for Example {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            id: Id::decode(reader)?,
            sequence: reader.u64()?,
        })
    }
}

#[test]
fn signed_structures_verify_only_under_their_label_and_key() {
    let key = suite::signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap();
    let public = SignaturePublicKey(key.verifying_key());
    let example = Example {
        id: Id::random().unwrap(),
        sequence: 7,
    };
    let signed = ops::signed(&key, signature::AUTHORIZATION_ENTRY, example.clone()).unwrap();
    let decoded: Signed<Example> = decode(&encode(&signed)).unwrap();
    assert_eq!(decoded, signed);
    ops::verify_signed(&public, signature::AUTHORIZATION_ENTRY, &decoded).unwrap();
    assert!(ops::verify_signed(&public, signature::DEVICE_CERTIFICATE, &decoded).is_err());
    let other = SignaturePublicKey(
        suite::signature::SigningKey::generate(SignatureSuite::MlDsa87)
            .unwrap()
            .verifying_key(),
    );
    assert!(ops::verify_signed(&other, signature::AUTHORIZATION_ENTRY, &decoded).is_err());
    let altered = Signed {
        tbs: Example {
            sequence: 8,
            ..example
        },
        signature: decoded.signature,
    };
    assert!(ops::verify_signed(&public, signature::AUTHORIZATION_ENTRY, &altered).is_err());
}

#[test]
fn derive_is_hkdf_over_the_labeled_input() {
    let key = [7; 32];
    let context = Id([1; 16]);
    let mut expected = [0; 32];
    let info = ops::labeled_input(b"refmd.v1.content-key", &context);
    suite::hash::hkdf_sha384(&[], &key, &[&info], &mut expected).unwrap();
    assert_eq!(
        *ops::derive_key(&key, derivation::CONTENT_KEY, &context).unwrap(),
        expected
    );
}

#[test]
fn sealed_deliveries_bind_their_label_and_context() {
    let recipient =
        kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).unwrap();
    let context = Example {
        id: Id([3; 16]),
        sequence: 1,
    };
    let sealed = ops::seal(
        &recipient.encapsulation_key(),
        hpke::WORKSPACE_KEY,
        &context,
        b"key",
    )
    .unwrap();
    let decoded: HpkeCiphertext = decode(&encode(&sealed)).unwrap();
    assert_eq!(
        ops::open(&recipient, hpke::WORKSPACE_KEY, &context, &decoded)
            .unwrap()
            .as_slice(),
        b"key"
    );
    assert!(ops::open(&recipient, hpke::GUEST_KEY, &context, &decoded).is_err());
    let other = Example {
        sequence: 2,
        ..context
    };
    assert!(ops::open(&recipient, hpke::WORKSPACE_KEY, &other, &decoded).is_err());
}

#[test]
fn sender_keys_differ_by_label_certificate_and_generation() {
    let key = [9; 32];
    let first = ops::sender_key(&key, aead::UPDATE_BATCH, &Hash([1; 48]), 0).unwrap();
    assert_ne!(
        *first,
        *ops::sender_key(&key, aead::SNAPSHOT, &Hash([1; 48]), 0).unwrap()
    );
    assert_ne!(
        *first,
        *ops::sender_key(&key, aead::UPDATE_BATCH, &Hash([2; 48]), 0).unwrap()
    );
    assert_ne!(
        *first,
        *ops::sender_key(&key, aead::UPDATE_BATCH, &Hash([1; 48]), 1).unwrap()
    );
}

#[test]
fn sender_counters_move_to_the_next_generation_before_the_limit() {
    let mut counter = SenderCounter {
        generation: 4,
        count: SenderCounter::LIMIT - 1,
    };
    assert_eq!(counter.reserve(), Ok(4));
    assert_eq!(counter.count, SenderCounter::LIMIT);
    assert_eq!(counter.reserve(), Ok(5));
    assert_eq!(
        counter,
        SenderCounter {
            generation: 5,
            count: 1
        }
    );
    let mut exhausted = SenderCounter {
        generation: u32::MAX,
        count: SenderCounter::LIMIT,
    };
    assert_eq!(exhausted.reserve(), Err(Error::InvalidValue));
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

    #[test]
    fn aead_ciphertexts_round_trip_and_bind_their_inputs(
        key in prop::array::uniform32(any::<u8>()),
        certificate in prop::array::uniform32(any::<u8>()),
        generation in any::<u32>(),
        sequence in any::<u64>(),
        plaintext in prop::collection::vec(any::<u8>(), 0..256),
    ) {
        let certificate = Hash([certificate, [0; 32]].concat()[..48].try_into().unwrap());
        let context = Example { id: Id([5; 16]), sequence };
        let ciphertext = ops::encrypt(&key, aead::UPDATE_BATCH, &context, &plaintext, &certificate, generation).unwrap();
        prop_assert_eq!(ciphertext.suite, ContentSuite::Aes256Gcm);
        let decoded: AeadCiphertext = decode(&encode(&ciphertext)).unwrap();
        prop_assert_eq!(&decoded, &ciphertext);
        let opened = ops::decrypt(&key, aead::UPDATE_BATCH, &context, &decoded).unwrap();
        prop_assert_eq!(opened.as_slice(), plaintext.as_slice());

        prop_assert!(ops::decrypt(&key, aead::SNAPSHOT, &context, &decoded).is_err());
        let other = Example { sequence: sequence.wrapping_add(1), ..context.clone() };
        prop_assert!(ops::decrypt(&key, aead::UPDATE_BATCH, &other, &decoded).is_err());
        let shifted = AeadCiphertext { generation: generation.wrapping_add(1), ..decoded.clone() };
        prop_assert!(ops::decrypt(&key, aead::UPDATE_BATCH, &context, &shifted).is_err());
    }

    #[test]
    fn truncating_an_encoding_fails_to_decode(cut in 0usize..48 + 8 + 16) {
        let reference = AuthorizationRef { sequence: 3, entry: Hash([4; 48]) };
        let encoded = encode(&reference);
        prop_assume!(cut < encoded.len());
        prop_assert_eq!(decode::<AuthorizationRef>(&encoded[..cut]), Err(Error::Truncated));
    }
}

#[test]
fn replaying_verified_structures_skips_only_signature_checks() {
    use crate::suite::signature::SigningKey;
    use crate::wire::label::signature as label;
    use crate::wire::ops::{replay_verified, signed, verify_signed};

    let key = SigningKey::generate(crate::suite::SignatureSuite::MlDsa87).unwrap();
    let other = SigningKey::generate(crate::suite::SignatureSuite::MlDsa87).unwrap();
    let structure = signed(&key, label::UPDATE_BATCH, Id([1; 16])).unwrap();
    let wrong = crate::wire::SignaturePublicKey(other.verifying_key());
    assert!(verify_signed(&wrong, label::UPDATE_BATCH, &structure).is_err());
    assert!(replay_verified(|| verify_signed(&wrong, label::UPDATE_BATCH, &structure)).is_ok());
    // The scope ends with its body, even when the body panics.
    assert!(verify_signed(&wrong, label::UPDATE_BATCH, &structure).is_err());
    #[cfg(not(target_arch = "wasm32"))]
    {
        let panicked = std::panic::catch_unwind(|| replay_verified(|| panic!("in the body")));
        assert!(panicked.is_err());
        assert!(verify_signed(&wrong, label::UPDATE_BATCH, &structure).is_err());
        // Other threads are not affected.
        replay_verified(|| {
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    assert!(verify_signed(&wrong, label::UPDATE_BATCH, &structure).is_err());
                });
            });
        });
    }
}
