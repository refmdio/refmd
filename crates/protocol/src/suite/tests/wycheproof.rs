//! Wycheproof vectors.
#![allow(deprecated)]

use ml_kem::kem::Decapsulate;

use super::vectors::{array, assert_bytes, bytes, load, tests};
use crate::suite::random::Prefilled;
use crate::suite::signature::{self, SigningKey, VerifyingKey};
use crate::suite::{ContentSuite, Error, KemSuite, SignatureSuite, content, hash, kem};

const KEM: KemSuite = KemSuite::MlKem1024HkdfSha384Aes256Gcm;

fn valid(test: &serde_json::Value) -> bool {
    match test["result"].as_str() {
        Some("valid") => true,
        Some("invalid") => false,
        other => panic!("tcId {}: unexpected result {other:?}", test["tcId"]),
    }
}

fn flagged(test: &serde_json::Value, flag: &str) -> bool {
    test["flags"]
        .as_array()
        .is_some_and(|flags| flags.iter().any(|value| value == flag))
}

/// Cases of the internal interface, which signs an externally computed μ or a
/// message without the context prefix. The suites use only the external
/// interface.
fn internal(test: &serde_json::Value) -> bool {
    flagged(test, "Internal")
}

#[test]
fn ml_kem_key_generation_from_seed() {
    let file = load("wycheproof/mlkem_1024_keygen_seed_test.json");
    for (_, test) in tests(&file, |_| true) {
        let key = kem::DecapsulationKey::from_seed(KEM, &bytes(test, "seed")).unwrap();
        assert_bytes(
            key.encapsulation_key().as_bytes(),
            &bytes(test, "ek"),
            format_args!("tcId {}", test["tcId"]),
        );
        assert_eq!(key.seed().as_slice(), bytes(test, "seed"));
    }
}

#[test]
fn ml_kem_encapsulation() {
    let file = load("wycheproof/mlkem_1024_encaps_test.json");
    for (_, test) in tests(&file, |_| true) {
        let id = &test["tcId"];
        let ek = bytes(test, "ek");
        match kem::EncapsulationKey::from_bytes(KEM, &ek) {
            Ok(_) => {
                assert!(valid(test), "tcId {id}: invalid key accepted");
                let library = ml_kem::EncapsulationKey::<ml_kem::MlKem1024>::new(
                    ek.as_slice().try_into().unwrap(),
                )
                .unwrap();
                let (c, k) =
                    library.encapsulate_deterministic(&array::<32>(&bytes(test, "m")).into());
                assert_bytes(c.as_slice(), &bytes(test, "c"), format_args!("tcId {id}"));
                assert_bytes(k.as_slice(), &bytes(test, "K"), format_args!("tcId {id}"));
            }
            Err(error) => {
                assert!(!valid(test), "tcId {id}: valid key rejected");
                assert!(
                    matches!(error, Error::InvalidKey | Error::InvalidLength),
                    "tcId {id}"
                );
            }
        }
    }
}

#[test]
fn ml_kem_decapsulation_from_seed() {
    let file = load("wycheproof/mlkem_1024_test.json");
    for (_, test) in tests(&file, |_| true) {
        let id = &test["tcId"];
        let seed = bytes(test, "seed");
        let key = match kem::DecapsulationKey::from_seed(KEM, &seed) {
            Ok(key) => key,
            Err(error) => {
                assert_eq!(error, Error::InvalidLength, "tcId {id}");
                assert!(!valid(test), "tcId {id}");
                continue;
            }
        };
        assert_bytes(
            key.encapsulation_key().as_bytes(),
            &bytes(test, "ek"),
            format_args!("tcId {id}"),
        );
        let library =
            ml_kem::DecapsulationKey::<ml_kem::MlKem1024>::from_seed(array::<64>(&seed).into());
        let c = bytes(test, "c");
        match <&ml_kem::Ciphertext<ml_kem::MlKem1024>>::try_from(c.as_slice()) {
            Ok(c) => {
                let k = library.decapsulate(c);
                assert_eq!(k.as_slice() == bytes(test, "K"), valid(test), "tcId {id}");
            }
            Err(_) => assert!(!valid(test), "tcId {id}"),
        }
    }
}

#[test]
fn ml_kem_rejects_expanded_decapsulation_keys() {
    let file = load("wycheproof/mlkem_1024_semi_expanded_decaps_test.json");
    for (_, test) in tests(&file, |_| true) {
        assert_eq!(
            kem::DecapsulationKey::from_seed(KEM, &bytes(test, "dk")).err(),
            Some(Error::InvalidLength),
            "tcId {}",
            test["tcId"]
        );
    }
}

#[test]
fn ml_dsa_signing_from_seed() {
    let file = load("wycheproof/mldsa_87_sign_seed_test.json");
    for (group, test) in tests(&file, |_| true) {
        let id = &test["tcId"];
        let key = match SigningKey::from_seed(SignatureSuite::MlDsa87, &bytes(group, "privateSeed"))
        {
            Ok(key) => key,
            Err(error) => {
                assert_eq!(error, Error::InvalidLength, "tcId {id}");
                assert!(!valid(test), "tcId {id}");
                continue;
            }
        };
        assert_bytes(
            key.verifying_key().as_bytes(),
            &bytes(group, "publicKey"),
            format_args!("tcId {id}"),
        );
        if internal(test) {
            continue;
        }
        let context = bytes(test, "ctx");
        let message = bytes(test, "msg");
        let randomness = test
            .get("rnd")
            .map(|_| array(&bytes(test, "rnd")))
            .unwrap_or([0; 32]);
        let result = if context.is_empty() {
            assert_eq!(key.sign(&context, &message), Err(Error::InvalidContext));
            signature::sign_expanded(key.inner.expanded_key(), &context, &message, &randomness)
        } else {
            key.sign_with_randomness(&context, &message, &randomness)
        };
        match result {
            Ok(signature) => {
                assert!(valid(test), "tcId {id}");
                assert_bytes(&signature, &bytes(test, "sig"), format_args!("tcId {id}"));
            }
            Err(error) => {
                assert!(!valid(test), "tcId {id}");
                assert_eq!(error, Error::InvalidContext, "tcId {id}");
            }
        }
    }
}

#[test]
fn ml_dsa_signing_with_expanded_keys_in_the_library() {
    let file = load("wycheproof/mldsa_87_sign_noseed_test.json");
    for (group, test) in tests(&file, |_| true) {
        let id = &test["tcId"];
        let encoded = bytes(group, "privateKey");
        let Ok(encoded) = encoded.as_slice().try_into() else {
            assert!(!valid(test), "tcId {id}");
            continue;
        };
        if internal(test) || flagged(test, "InvalidPrivateKey") {
            // The suites never accept expanded keys, so their validation is not
            // part of any suite.
            continue;
        }
        let expanded = ml_dsa::ExpandedSigningKey::<ml_dsa::MlDsa87>::from_expanded(encoded);
        let randomness = test
            .get("rnd")
            .map(|_| array(&bytes(test, "rnd")))
            .unwrap_or([0; 32]);
        match signature::sign_expanded(
            &expanded,
            &bytes(test, "ctx"),
            &bytes(test, "msg"),
            &randomness,
        ) {
            Ok(signature) => {
                assert!(valid(test), "tcId {id}");
                assert_bytes(&signature, &bytes(test, "sig"), format_args!("tcId {id}"));
            }
            Err(error) => {
                assert!(!valid(test), "tcId {id}");
                assert_eq!(error, Error::InvalidContext, "tcId {id}");
            }
        }
    }
}

#[test]
fn ml_dsa_verification() {
    let file = load("wycheproof/mldsa_87_verify_test.json");
    for (group, test) in tests(&file, |_| true) {
        let id = &test["tcId"];
        let key =
            match VerifyingKey::from_bytes(SignatureSuite::MlDsa87, &bytes(group, "publicKey")) {
                Ok(key) => key,
                Err(error) => {
                    assert_eq!(error, Error::InvalidLength, "tcId {id}");
                    assert!(!valid(test), "tcId {id}");
                    continue;
                }
            };
        let context = bytes(test, "ctx");
        let (message, signature) = (bytes(test, "msg"), bytes(test, "sig"));
        let result = if context.is_empty() {
            assert_eq!(
                key.verify(&context, &message, &signature),
                Err(Error::InvalidContext)
            );
            signature::verify_decoded(&key.inner, &context, &message, &signature)
        } else {
            key.verify(&context, &message, &signature)
        };
        assert_eq!(result.is_ok(), valid(test), "tcId {id}");
    }
}

/// The inputs of an HPKE decryption case.
struct HpkeCase {
    key: kem::DecapsulationKey,
    info: Vec<u8>,
    aad: Vec<u8>,
    pt: Vec<u8>,
    enc: Vec<u8>,
    ct: Vec<u8>,
}

fn hpke_case(test: &serde_json::Value) -> HpkeCase {
    let key = kem::DecapsulationKey::from_seed(KEM, &bytes(test, "skRm")).unwrap();
    assert_bytes(
        key.encapsulation_key().as_bytes(),
        &bytes(test, "pkRm"),
        format_args!("tcId {}", test["tcId"]),
    );
    HpkeCase {
        key,
        info: bytes(test, "info"),
        aad: bytes(test, "aad"),
        pt: bytes(test, "pt"),
        enc: bytes(test, "enc"),
        ct: bytes(test, "ct"),
    }
}

#[test]
fn hpke_encapsulation() {
    let file = load("wycheproof/hpke_mlkem1024_encap_test.json");
    for (_, test) in tests(&file, |_| true) {
        let id = &test["tcId"];
        let public = match kem::EncapsulationKey::from_bytes(KEM, &bytes(test, "pkRm")) {
            Ok(public) => public,
            Err(_) => {
                assert!(!valid(test), "tcId {id}");
                continue;
            }
        };
        assert!(valid(test), "tcId {id}");
        let (info, aad, pt) = (bytes(test, "info"), bytes(test, "aad"), bytes(test, "pt"));
        let mut randomness = Prefilled::from_bytes(array(&bytes(test, "ikmE")));
        let sealed = public
            .seal_with_rng(&info, &aad, &pt, &mut randomness)
            .unwrap();
        assert_bytes(&sealed.enc, &bytes(test, "enc"), format_args!("tcId {id}"));
        assert_bytes(
            &sealed.ciphertext,
            &bytes(test, "ct"),
            format_args!("tcId {id}"),
        );
    }
}

#[test]
fn hpke_decryption() {
    let file = load("wycheproof/hpke_mlkem1024_decrypt_test.json");
    for (_, test) in tests(&file, |_| true) {
        let id = &test["tcId"];
        let HpkeCase {
            key,
            info,
            aad,
            pt,
            enc,
            ct,
        } = hpke_case(test);
        match test["result"].as_str().unwrap() {
            "valid" => {
                assert_bytes(
                    &key.open(&enc, &info, &aad, &ct).unwrap(),
                    &pt,
                    format_args!("tcId {id}"),
                );
                let ikm = bytes(test, "ikmE");
                if !ikm.is_empty() {
                    let mut randomness = Prefilled::from_bytes(array(&ikm));
                    let sealed = key
                        .encapsulation_key()
                        .seal_with_rng(&info, &aad, &pt, &mut randomness)
                        .unwrap();
                    assert_bytes(&sealed.enc, &enc, format_args!("tcId {id}"));
                    assert_bytes(&sealed.ciphertext, &ct, format_args!("tcId {id}"));
                }
            }
            "invalid" => assert_eq!(
                key.open(&enc, &info, &aad, &ct).err(),
                Some(Error::Decryption),
                "tcId {id}"
            ),
            // Acceptable cases are outside the behavior that the suite
            // specifies, so either outcome is permitted.
            _ => {}
        }
    }
}

#[test]
fn hpke_first_message_of_each_sequence() {
    // Single-shot HPKE uses sequence number 0 only.
    let file = load("wycheproof/hpke_mlkem1024_sequence_test.json");
    for (_, test) in tests(&file, |_| true) {
        let key = kem::DecapsulationKey::from_seed(KEM, &bytes(test, "skRm")).unwrap();
        let (info, enc) = (bytes(test, "info"), bytes(test, "enc"));
        for decryption in test["decryptions"].as_array().unwrap() {
            if decryption["sequenceNumber"] == 0 && decryption["result"] == "valid" {
                let opened = key
                    .open(
                        &enc,
                        &info,
                        &bytes(decryption, "aad"),
                        &bytes(decryption, "ct"),
                    )
                    .unwrap();
                assert_bytes(
                    opened.as_slice(),
                    &bytes(decryption, "pt"),
                    format_args!("tcId {}", test["tcId"]),
                );
            }
        }
    }
}

#[test]
fn aes_256_gcm() {
    let file = load("wycheproof/aes_gcm_test.json");
    let selected = tests(&file, |group| {
        group["keySize"] == 256 && group["tagSize"] == 128
    });
    for (group, test) in selected {
        let id = &test["tcId"];
        let (key, iv, aad, msg) = (
            bytes(test, "key"),
            bytes(test, "iv"),
            bytes(test, "aad"),
            bytes(test, "msg"),
        );
        let sealed = [bytes(test, "ct"), bytes(test, "tag")].concat();
        let opened = content::decrypt(ContentSuite::Aes256Gcm, &key, &iv, &aad, &sealed);
        if group["ivSize"] != 96 {
            assert_eq!(
                opened.err(),
                Some(Error::Decryption),
                "tcId {id}: nonce of another size accepted"
            );
            continue;
        }
        if valid(test) {
            assert_eq!(opened.unwrap().as_slice(), msg, "tcId {id}");
            let encrypted =
                content::encrypt_with_nonce(ContentSuite::Aes256Gcm, &key, &iv, &aad, &msg)
                    .unwrap();
            assert_eq!(encrypted, sealed, "tcId {id}");
        } else {
            assert_eq!(opened.err(), Some(Error::Decryption), "tcId {id}");
        }
    }
}

#[test]
fn hkdf_sha384() {
    let file = load("wycheproof/hkdf_sha384_test.json");
    for (_, test) in tests(&file, |_| true) {
        let id = &test["tcId"];
        let size = test["size"].as_u64().unwrap() as usize;
        let mut output = vec![0; size];
        let result = hash::hkdf_sha384(
            &bytes(test, "salt"),
            &bytes(test, "ikm"),
            &[&bytes(test, "info")],
            &mut output,
        );
        if valid(test) {
            result.unwrap();
            assert_bytes(&output, &bytes(test, "okm"), format_args!("tcId {id}"));
        } else {
            assert_eq!(result, Err(Error::InvalidLength), "tcId {id}");
        }
    }
}

#[test]
fn hmac_sha384() {
    let file = load("wycheproof/hmac_sha384_test.json");
    for (_, test) in tests(&file, |group| group["tagSize"] == 384) {
        let id = &test["tcId"];
        let (key, message, tag) = (bytes(test, "key"), bytes(test, "msg"), bytes(test, "tag"));
        assert_eq!(
            hash::hmac_sha384(&key, &[&message]).as_slice() == tag,
            valid(test),
            "tcId {id}"
        );
        assert_eq!(
            hash::hmac_sha384_verify(&key, &[&message], &tag),
            valid(test),
            "tcId {id}"
        );
    }
}
