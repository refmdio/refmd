//! SHA-384, HKDF-SHA384, and HMAC-SHA384 (algorithms, section 2.4).

use hmac::{KeyInit, Mac};
use sha2::{Digest, Sha256, Sha384};
use zeroize::Zeroizing;

use super::Error;

/// The length of a SHA-384 output.
pub const HASH_LEN: usize = 48;

/// SHA-384 of the concatenation of `parts`.
pub fn sha384(parts: &[&[u8]]) -> [u8; HASH_LEN] {
    let mut hasher = Sha384::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

/// HKDF-SHA384, writing `output.len()` bytes.
///
/// Protocol derivations use a zero-length `salt`, and their `info` value
/// begins with a label (wire format, section 3.2). Fails only if `output` is
/// longer than 255 hash lengths.
pub fn hkdf_sha384(
    salt: &[u8],
    input_keying_material: &[u8],
    info: &[&[u8]],
    output: &mut [u8],
) -> Result<(), Error> {
    hkdf::Hkdf::<Sha384>::new(Some(salt), input_keying_material)
        .expand_multi_info(info, output)
        .map_err(|_| Error::InvalidLength)
}

/// PBKDF2-HMAC-SHA256 deriving a 32-byte key (used for password-protected share
/// link URLs).
pub fn pbkdf2_hmac_sha256(
    password: &[u8],
    salt: &[u8],
    iterations: u32,
) -> Zeroizing<[u8; 32]> {
    type HmacSha256 = hmac::Hmac<Sha256>;
    let mut mac = HmacSha256::new_from_slice(password).expect("HMAC accepts keys of any length");
    mac.update(salt);
    mac.update(&1u32.to_be_bytes());
    let mut u: [u8; 32] = mac.finalize().into_bytes().into();
    let mut out = Zeroizing::new(u);
    for _ in 1..iterations {
        let mut mac = HmacSha256::new_from_slice(password).expect("HMAC accepts keys of any length");
        mac.update(&u);
        u = mac.finalize().into_bytes().into();
        for (dst, src) in out.iter_mut().zip(u.iter()) {
            *dst ^= *src;
        }
    }
    out
}

/// HMAC-SHA384 of the concatenation of `parts` under `key`.
#[cfg(test)]
pub fn hmac_sha384(key: &[u8], parts: &[&[u8]]) -> [u8; HASH_LEN] {
    let mut mac = <hmac::Hmac<Sha384> as KeyInit>::new_from_slice(key)
        .expect("HMAC accepts keys of any length");
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

/// Whether HMAC-SHA384 of `parts` under `key` equals `tag`, in constant time.
#[cfg(test)]
pub fn hmac_sha384_verify(key: &[u8], parts: &[&[u8]], tag: &[u8]) -> bool {
    let mut mac = <hmac::Hmac<Sha384> as KeyInit>::new_from_slice(key)
        .expect("HMAC accepts keys of any length");
    for part in parts {
        mac.update(part);
    }
    mac.verify_slice(tag).is_ok()
}
