//! The test vector of draft-ietf-hpke-pq-05, Appendix A.3, for suite 0x0001.

use std::collections::HashMap;

use super::vectors::{array, hex, text};
use crate::suite::random::Prefilled;
use crate::suite::{KemSuite, kem};

/// Named hexadecimal values of a vector.
type Fields = HashMap<String, Vec<u8>>;

/// The fields of Appendix A.3: the base setup values, then the encryptions.
fn appendix_a3() -> (Fields, Vec<Fields>) {
    let document = text("ietf/draft-ietf-hpke-pq-05.txt");
    let start = document
        .find("\nA.3.  ML-KEM-1024, HKDF-SHA384, AES-256-GCM\n")
        .expect("Appendix A.3");
    let end = start + document[start..].find("\nA.4.  ").expect("Appendix A.4");
    // Join continuation lines: a value continues on lines without a colon.
    let mut fields: Vec<(String, String)> = Vec::new();
    for line in document[start..end].lines() {
        let line = line.trim();
        if line.is_empty()
            || line.starts_with("Barnes")
            || line.starts_with("Internet-Draft")
            || line.contains('\u{c}')
        {
            continue;
        }
        if let Some((name, value)) = line.split_once(':') {
            fields.push((name.trim().to_owned(), value.trim().to_owned()));
        } else if let Some((_, value)) = fields.last_mut()
            && line.chars().all(|character| character.is_ascii_hexdigit())
        {
            value.push_str(line);
        }
    }
    let mut setup = HashMap::new();
    let mut encryptions = Vec::new();
    let mut current: Option<Fields> = None;
    for (name, value) in fields {
        let decodable = !value.is_empty()
            && value.chars().all(|character| character.is_ascii_hexdigit())
            && value.len() % 2 == 0;
        match name.as_str() {
            "sequence number" => {
                encryptions.extend(current.take());
                current = Some(HashMap::new());
            }
            _ if !decodable => {}
            _ => match current.as_mut() {
                Some(encryption) => {
                    encryption.insert(name, hex(&value));
                }
                None => {
                    setup.insert(name, hex(&value));
                }
            },
        }
    }
    encryptions.extend(current);
    (setup, encryptions)
}

#[test]
fn draft_vector_for_suite_0x0001() {
    let (setup, encryptions) = appendix_a3();
    assert!(text("ietf/draft-ietf-hpke-pq-05.txt").contains("A.3.  ML-KEM-1024, HKDF-SHA384, AES-256-GCM\n\nA.3.1.  Base Setup Information\n\n  mode: 0\n  kem_id: 66\n  kdf_id: 2\n  aead_id: 2\n"));
    let suite = KemSuite::MlKem1024HkdfSha384Aes256Gcm;
    let key = kem::DecapsulationKey::from_seed(suite, &setup["skRm"]).unwrap();
    assert_eq!(key.encapsulation_key().as_bytes(), setup["pkRm"].as_slice());

    // Single-shot HPKE is the first encryption of the context.
    let first = &encryptions[0];
    assert_eq!(first["nonce"], setup["base_nonce"]);
    let mut randomness = Prefilled::from_bytes(array(&setup["ikmE"]));
    let sealed = key
        .encapsulation_key()
        .seal_with_rng(&setup["info"], &first["aad"], &first["pt"], &mut randomness)
        .unwrap();
    assert_eq!(sealed.enc, setup["enc"]);
    assert_eq!(sealed.ciphertext, first["ct"]);
    let opened = key
        .open(&setup["enc"], &setup["info"], &first["aad"], &first["ct"])
        .unwrap();
    assert_eq!(opened.as_slice(), first["pt"].as_slice());
}
