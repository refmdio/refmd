//! NIST ACVP vectors for the functions the suites use.
//!
//! ML-KEM-1024 key generation from seeds, encapsulation, decapsulation, and
//! encapsulation key checks; ML-DSA-87 key generation from seeds, and signing
//! and verification through the external interface in pure mode. Vectors for
//! expanded private keys test the libraries underneath, because the suites
//! never accept such keys as input.
//! Vectors for expanded keys use the libraries' deprecated expanded-key
//! interfaces, which exist for such tests.
#![allow(deprecated)]

use ml_kem::kem::Decapsulate;

use super::vectors::{array, assert_bytes, bytes, load, string, tests};
use crate::suite::signature::{self, SigningKey, VerifyingKey};
use crate::suite::{Error, KemSuite, SignatureSuite, kem};

const KEM: KemSuite = KemSuite::MlKem1024HkdfSha384Aes256Gcm;

fn parameter_set(group: &serde_json::Value, name: &str) -> bool {
    group["parameterSet"] == name
}

#[test]
fn ml_kem_key_generation() {
    let file = load("acvp/ML-KEM-keyGen-FIPS203.json");
    for (_, test) in tests(&file, |group| parameter_set(group, "ML-KEM-1024")) {
        let seed = [bytes(test, "d"), bytes(test, "z")].concat();
        let key = kem::DecapsulationKey::from_seed(KEM, &seed).unwrap();
        assert_bytes(
            key.encapsulation_key().as_bytes(),
            &bytes(test, "ek"),
            format_args!("tcId {}", test["tcId"]),
        );
        let library =
            ml_kem::DecapsulationKey::<ml_kem::MlKem1024>::from_seed(array::<64>(&seed).into());
        use ml_kem::ExpandedKeyEncoding;
        assert_bytes(
            library.to_expanded_bytes().as_slice(),
            &bytes(test, "dk"),
            format_args!("tcId {}", test["tcId"]),
        );
    }
}

#[test]
fn ml_kem_encapsulation_and_decapsulation() {
    let file = load("acvp/ML-KEM-encapDecap-FIPS203.json");
    for (group, test) in tests(&file, |group| parameter_set(group, "ML-KEM-1024")) {
        let id = &test["tcId"];
        match string(group, "function") {
            "encapsulation" => {
                let ek = ml_kem::EncapsulationKey::<ml_kem::MlKem1024>::new(
                    bytes(test, "ek").as_slice().try_into().unwrap(),
                )
                .unwrap();
                let (c, k) = ek.encapsulate_deterministic(&array::<32>(&bytes(test, "m")).into());
                assert_bytes(c.as_slice(), &bytes(test, "c"), format_args!("tcId {id}"));
                assert_bytes(k.as_slice(), &bytes(test, "k"), format_args!("tcId {id}"));
            }
            "decapsulation" => {
                let dk = ml_kem::DecapsulationKey::<ml_kem::MlKem1024>::from_expanded(
                    bytes(test, "dk").as_slice().try_into().unwrap(),
                )
                .unwrap();
                // A modified ciphertext yields the implicit-rejection key,
                // which the vector also gives.
                let k = dk.decapsulate(bytes(test, "c").as_slice().try_into().unwrap());
                assert_bytes(&k, &bytes(test, "k"), format_args!("tcId {id}"));
            }
            "encapsulationKeyCheck" => {
                let accepted = kem::EncapsulationKey::from_bytes(KEM, &bytes(test, "ek")).is_ok();
                assert_eq!(accepted, test["testPassed"] == true, "tcId {id}");
            }
            "decapsulationKeyCheck" => {
                // The suites accept decapsulation keys only as seeds.
            }
            other => panic!("unknown function {other}"),
        }
    }
}

#[test]
fn ml_dsa_key_generation() {
    let file = load("acvp/ML-DSA-keyGen-FIPS204.json");
    for (_, test) in tests(&file, |group| parameter_set(group, "ML-DSA-87")) {
        let key = SigningKey::from_seed(SignatureSuite::MlDsa87, &bytes(test, "seed")).unwrap();
        assert_bytes(
            key.verifying_key().as_bytes(),
            &bytes(test, "pk"),
            format_args!("tcId {}", test["tcId"]),
        );
        assert_bytes(
            key.inner.expanded_key().to_expanded().as_slice(),
            &bytes(test, "sk"),
            format_args!("tcId {}", test["tcId"]),
        );
    }
}

fn external_pure(group: &serde_json::Value) -> bool {
    parameter_set(group, "ML-DSA-87")
        && group["signatureInterface"] == "external"
        && group["preHash"] == "pure"
}

#[test]
fn ml_dsa_signing() {
    let file = load("acvp/ML-DSA-sigGen-FIPS204.json");
    for (group, test) in tests(&file, external_pure) {
        let id = &test["tcId"];
        let expanded = ml_dsa::ExpandedSigningKey::<ml_dsa::MlDsa87>::from_expanded(
            bytes(test, "sk").as_slice().try_into().unwrap(),
        );
        let randomness = if group["deterministic"] == true {
            [0; 32]
        } else {
            array(&bytes(test, "rnd"))
        };
        let signature = signature::sign_expanded(
            &expanded,
            &bytes(test, "context"),
            &bytes(test, "message"),
            &randomness,
        )
        .unwrap();
        assert_bytes(
            &signature,
            &bytes(test, "signature"),
            format_args!("tcId {id}"),
        );
    }
}

#[test]
fn ml_dsa_verification() {
    let file = load("acvp/ML-DSA-sigVer-FIPS204.json");
    for (_, test) in tests(&file, external_pure) {
        let id = &test["tcId"];
        let key = VerifyingKey::from_bytes(SignatureSuite::MlDsa87, &bytes(test, "pk")).unwrap();
        let context = bytes(test, "context");
        let result = if context.is_empty() {
            assert_eq!(key.verify(&context, b"", b""), Err(Error::InvalidContext));
            signature::verify_decoded(
                &key.inner,
                &context,
                &bytes(test, "message"),
                &bytes(test, "signature"),
            )
        } else {
            key.verify(&context, &bytes(test, "message"), &bytes(test, "signature"))
        };
        assert_eq!(result.is_ok(), test["testPassed"] == true, "tcId {id}");
    }
}
