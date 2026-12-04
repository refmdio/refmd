//! Properties of the suites on random inputs.

use proptest::prelude::*;

use crate::suite::{ContentSuite, Error, KemSuite, SignatureSuite, content, kem, signature};

const KEM: KemSuite = KemSuite::MlKem1024HkdfSha384Aes256Gcm;
const SIG: SignatureSuite = SignatureSuite::MlDsa87;
const AES: ContentSuite = ContentSuite::Aes256Gcm;

proptest! {
    #![proptest_config(ProptestConfig { cases: 32, ..ProptestConfig::default() })]

    #[test]
    fn hpke_round_trips_and_binds_its_inputs(
        seed in prop::array::uniform32(any::<u8>()),
        info in prop::collection::vec(any::<u8>(), 0..64),
        aad in prop::collection::vec(any::<u8>(), 0..64),
        plaintext in prop::collection::vec(any::<u8>(), 0..512),
        flip in any::<prop::sample::Index>(),
    ) {
        let seed = [seed, seed].concat();
        let key = kem::DecapsulationKey::from_seed(KEM, &seed).unwrap();
        let sealed = key.encapsulation_key().seal(&info, &aad, &plaintext).unwrap();
        prop_assert_eq!(sealed.enc.len(), kem::ENC_LEN);
        let opened = key.open(&sealed.enc, &info, &aad, &sealed.ciphertext).unwrap();
        prop_assert_eq!(opened.as_slice(), plaintext.as_slice());

        let mut other_info = info.clone();
        other_info.push(0);
        prop_assert_eq!(key.open(&sealed.enc, &other_info, &aad, &sealed.ciphertext).err(), Some(Error::Decryption));
        let mut tampered = sealed.ciphertext.clone();
        let index = flip.index(tampered.len());
        tampered[index] ^= 1;
        prop_assert_eq!(key.open(&sealed.enc, &info, &aad, &tampered).err(), Some(Error::Decryption));
    }

    #[test]
    fn signatures_verify_only_with_their_context_and_message(
        seed in prop::array::uniform32(any::<u8>()),
        message in prop::collection::vec(any::<u8>(), 0..256),
        flip in any::<prop::sample::Index>(),
    ) {
        let key = signature::SigningKey::from_seed(SIG, &seed).unwrap();
        let public = key.verifying_key();
        let signature = key.sign(b"refmd.v1.a", &message).unwrap();
        prop_assert_eq!(signature.len(), signature::SIGNATURE_LEN);
        prop_assert!(public.verify(b"refmd.v1.a", &message, &signature).is_ok());
        prop_assert_eq!(public.verify(b"refmd.v1.b", &message, &signature), Err(Error::InvalidSignature));
        let mut tampered = signature.clone();
        let index = flip.index(tampered.len());
        tampered[index] ^= 1;
        prop_assert_eq!(public.verify(b"refmd.v1.a", &message, &tampered), Err(Error::InvalidSignature));
        prop_assert_eq!(key.sign(b"", &message), Err(Error::InvalidContext));
        prop_assert_eq!(key.sign(&[b'x'; 256], &message), Err(Error::InvalidContext));
    }

    #[test]
    fn hedged_signing_differs_between_calls(seed in prop::array::uniform32(any::<u8>())) {
        let key = signature::SigningKey::from_seed(SIG, &seed).unwrap();
        prop_assert_ne!(key.sign(b"refmd.v1.a", b"m").unwrap(), key.sign(b"refmd.v1.a", b"m").unwrap());
    }

    #[test]
    fn content_encryption_round_trips_with_fresh_nonces(
        key in prop::array::uniform32(any::<u8>()),
        aad in prop::collection::vec(any::<u8>(), 0..64),
        plaintext in prop::collection::vec(any::<u8>(), 0..512),
    ) {
        let first = content::encrypt(AES, &key, &aad, &plaintext).unwrap();
        let second = content::encrypt(AES, &key, &aad, &plaintext).unwrap();
        prop_assert_ne!(first.nonce, second.nonce);
        prop_assert_eq!(first.ciphertext.len(), plaintext.len() + content::TAG_LEN);
        let opened = content::decrypt(AES, &key, &first.nonce, &aad, &first.ciphertext).unwrap();
        prop_assert_eq!(opened.as_slice(), plaintext.as_slice());
        let mut other_aad = aad.clone();
        other_aad.push(1);
        prop_assert_eq!(content::decrypt(AES, &key, &first.nonce, &other_aad, &first.ciphertext).err(), Some(Error::Decryption));
    }

    #[test]
    fn keys_round_trip_through_their_seeds(seed in prop::collection::vec(any::<u8>(), 64)) {
        let key = kem::DecapsulationKey::from_seed(KEM, &seed).unwrap();
        prop_assert_eq!(key.seed().as_slice(), seed.as_slice());
        let public = kem::EncapsulationKey::from_bytes(KEM, key.encapsulation_key().as_bytes()).unwrap();
        prop_assert_eq!(public, key.encapsulation_key());

        let signing = signature::SigningKey::from_seed(SIG, &seed[..32]).unwrap();
        let signing_seed = signing.seed();
        prop_assert_eq!(signing_seed.as_slice(), &seed[..32]);
    }
}

#[test]
fn suite_identifiers_round_trip_and_unknown_ones_are_rejected() {
    assert_eq!(KemSuite::from_id(0x0001), Ok(KEM));
    assert_eq!(SignatureSuite::from_id(0x0001), Ok(SIG));
    assert_eq!(ContentSuite::from_id(0x0001), Ok(AES));
    assert_eq!(KEM.id(), 0x0001);
    for id in [0x0000, 0x0002, 0xffff] {
        assert_eq!(KemSuite::from_id(id), Err(Error::UnsupportedSuite(id)));
        assert_eq!(
            SignatureSuite::from_id(id),
            Err(Error::UnsupportedSuite(id))
        );
        assert_eq!(ContentSuite::from_id(id), Err(Error::UnsupportedSuite(id)));
    }
}

#[test]
fn wrong_lengths_are_rejected() {
    assert_eq!(
        kem::DecapsulationKey::from_seed(KEM, &[0; 63]).err(),
        Some(Error::InvalidLength)
    );
    assert_eq!(
        kem::EncapsulationKey::from_bytes(KEM, &[0; 1567]).err(),
        Some(Error::InvalidLength)
    );
    assert_eq!(
        signature::SigningKey::from_seed(SIG, &[0; 4896]).err(),
        Some(Error::InvalidLength)
    );
    assert_eq!(
        signature::VerifyingKey::from_bytes(SIG, &[0; 2591]).err(),
        Some(Error::InvalidLength)
    );
    assert_eq!(
        content::encrypt(AES, &[0; 16], b"", b"").err(),
        Some(Error::InvalidLength)
    );
    assert_eq!(
        content::decrypt(AES, &[0; 32], &[0; 12], b"", &[0; 15]).err(),
        Some(Error::Decryption)
    );
}
