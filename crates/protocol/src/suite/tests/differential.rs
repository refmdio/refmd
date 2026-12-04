//! Comparison of ML-KEM-1024 and ML-DSA-87 with libcrux on random inputs.

use crate::suite::random;
use crate::suite::signature::{self, SigningKey, VerifyingKey};
use crate::suite::{KemSuite, SignatureSuite, kem};

const ROUNDS: usize = 64;

#[test]
fn ml_kem_1024_matches_libcrux() {
    for _ in 0..ROUNDS {
        let seed = random::bytes::<64>().unwrap();
        let ours = kem::DecapsulationKey::from_seed(KemSuite::MlKem1024HkdfSha384Aes256Gcm, &seed)
            .unwrap();
        let theirs = libcrux_ml_kem::mlkem1024::generate_key_pair(seed);
        assert_eq!(
            ours.encapsulation_key().as_bytes(),
            theirs.public_key().as_slice()
        );

        // Encapsulate with libcrux and decapsulate with the library under the
        // suite, and the reverse.
        let m = random::bytes::<32>().unwrap();
        let (ciphertext, shared) = libcrux_ml_kem::mlkem1024::encapsulate(theirs.public_key(), m);
        let library = ml_kem::DecapsulationKey::<ml_kem::MlKem1024>::from_seed(seed.into());
        use ml_kem::kem::Decapsulate;
        let decapsulated = library.decapsulate(ciphertext.as_slice().into());
        assert_eq!(decapsulated.as_slice(), shared.as_slice());

        let (c, k) = library
            .encapsulation_key()
            .encapsulate_deterministic(&m.into());
        assert_eq!(c.as_slice(), ciphertext.as_slice());
        assert_eq!(k.as_slice(), shared.as_slice());
    }
}

#[test]
fn ml_dsa_87_matches_libcrux() {
    for _ in 0..ROUNDS {
        let seed = random::bytes::<32>().unwrap();
        let ours = SigningKey::from_seed(SignatureSuite::MlDsa87, &seed).unwrap();
        let theirs = libcrux_ml_dsa::ml_dsa_87::generate_key_pair(seed);
        assert_eq!(
            ours.verifying_key().as_bytes(),
            theirs.verification_key.as_slice()
        );

        let context = b"refmd.v1.test";
        let message = random::bytes::<200>().unwrap();
        let randomness = random::bytes::<32>().unwrap();
        let signature = ours
            .sign_with_randomness(context, &message, &randomness)
            .unwrap();
        let expected =
            libcrux_ml_dsa::ml_dsa_87::sign(&theirs.signing_key, &message, context, randomness)
                .unwrap();
        assert_eq!(signature, expected.as_slice());

        let key =
            VerifyingKey::from_bytes(SignatureSuite::MlDsa87, theirs.verification_key.as_slice())
                .unwrap();
        key.verify(context, &message, expected.as_slice()).unwrap();
        assert!(
            libcrux_ml_dsa::ml_dsa_87::verify(
                &theirs.verification_key,
                &message,
                context,
                &expected
            )
            .is_ok()
        );
        let _ = signature::SIGNATURE_LEN;
    }
}
