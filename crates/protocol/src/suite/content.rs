//! Content encryption suites (algorithms, section 2.3).

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use zeroize::Zeroizing;

use super::{ContentSuite, Error, random};

/// The length of a symmetric key.
pub const KEY_LEN: usize = 32;
/// The length of an AES-256-GCM nonce.
pub const NONCE_LEN: usize = 12;
/// The length of an AES-256-GCM authentication tag.
pub const TAG_LEN: usize = 16;

/// A ciphertext with the nonce it was encrypted under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Encrypted {
    /// The random nonce.
    pub nonce: [u8; NONCE_LEN],
    /// The ciphertext followed by the authentication tag.
    pub ciphertext: Vec<u8>,
}

/// Encrypts `plaintext` with associated data `aad` under `key`, with a fresh
/// random nonce.
pub fn encrypt(
    suite: ContentSuite,
    key: &[u8],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Encrypted, Error> {
    let nonce = random::bytes::<NONCE_LEN>()?;
    let ciphertext = encrypt_with_nonce(suite, key, &nonce, aad, plaintext)?;
    Ok(Encrypted { nonce, ciphertext })
}

/// Encrypts under a given nonce, as known-answer tests require.
pub(crate) fn encrypt_with_nonce(
    suite: ContentSuite,
    key: &[u8],
    nonce: &[u8],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, Error> {
    match suite {
        ContentSuite::Aes256Gcm => {
            let cipher = cipher(key)?;
            let nonce = Nonce::try_from(nonce).map_err(|_| Error::InvalidLength)?;
            cipher
                .encrypt(
                    &nonce,
                    Payload {
                        msg: plaintext,
                        aad,
                    },
                )
                .map_err(|_| Error::InvalidLength)
        }
    }
}

/// Decrypts `ciphertext`, which includes the authentication tag.
pub fn decrypt(
    suite: ContentSuite,
    key: &[u8],
    nonce: &[u8],
    aad: &[u8],
    ciphertext: &[u8],
) -> Result<Zeroizing<Vec<u8>>, Error> {
    match suite {
        ContentSuite::Aes256Gcm => {
            let cipher = cipher(key)?;
            let nonce = Nonce::try_from(nonce).map_err(|_| Error::Decryption)?;
            if ciphertext.len() < TAG_LEN {
                return Err(Error::Decryption);
            }
            cipher
                .decrypt(
                    &nonce,
                    Payload {
                        msg: ciphertext,
                        aad,
                    },
                )
                .map(Zeroizing::new)
                .map_err(|_| Error::Decryption)
        }
    }
}

fn cipher(key: &[u8]) -> Result<Aes256Gcm, Error> {
    if key.len() != KEY_LEN {
        return Err(Error::InvalidLength);
    }
    Aes256Gcm::new_from_slice(key).map_err(|_| Error::InvalidLength)
}
