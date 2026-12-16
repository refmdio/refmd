//! Cryptographic operations over encoded structures (wire format, section 3).

use zeroize::Zeroizing;

use super::Error;
use super::codec::{Encode, Writer, encode};
use super::label::{AeadLabel, DerivationLabel, HashLabel, HpkeLabel, SignatureLabel, derivation};
use super::types::{AeadCiphertext, Hash, HpkeCiphertext, Signature, SignaturePublicKey, Signed};
use crate::suite::{ContentSuite, content, hash, kem, signature};

/// The encoding of `LabeledInput` with label `label` and the encoding of a
/// structure as context.
#[cfg_attr(hax, hax_lib::proverif::replace_body("refmd__labeled(label, context)"))]
pub fn labeled_input(label: &[u8], context: &impl Encode) -> Vec<u8> {
    let context = encode(context);
    let mut writer = Writer::default();
    writer.opaque(255, label);
    writer.opaque(0xffff_ffff, &context);
    writer.into_bytes()
}

/// *Hash(L, X)*.
#[cfg_attr(
    hax,
    hax_lib::proverif::replace_body(
        "refmd_protocol__wire__types__Hash__Hash(crypto__hash(refmd__labeled(label, context)))"
    )
)]
pub fn hash(label: HashLabel, context: &impl Encode) -> Hash {
    Hash(hash::sha384(&[&labeled_input(label.as_bytes(), context)]))
}

/// *Derive(K, L, X, n)*, writing `output.len()` bytes.
pub fn derive(
    key: &[u8],
    label: DerivationLabel,
    context: &impl Encode,
    output: &mut [u8],
) -> Result<(), Error> {
    let info = labeled_input(label.as_bytes(), context);
    hash::hkdf_sha384(&[], key, &[&info], output)?;
    Ok(())
}

/// *Derive(K, L, X, 32)*: a 32-byte key.
#[cfg_attr(
    hax,
    hax_lib::proverif::replace_body("crypto__kdf(key, refmd__labeled(label, context))")
)]
pub fn derive_key(
    key: &[u8],
    label: DerivationLabel,
    context: &impl Encode,
) -> Result<Zeroizing<[u8; 32]>, Error> {
    let mut output = Zeroizing::new([0; 32]);
    derive(key, label, context, output.as_mut())?;
    Ok(output)
}

/// *Sign(sk, L, X)*.
#[cfg_attr(
    hax,
    hax_lib::proverif::replace_body(
        "refmd_protocol__wire__types__Signature__Signature(refmd__signature_suite, crypto__sign(key, refmd__labeled(label, tbs)))"
    )
)]
pub fn sign(
    key: &signature::SigningKey,
    label: SignatureLabel,
    tbs: &impl Encode,
) -> Result<Signature, Error> {
    Ok(Signature {
        suite: key.suite(),
        value: key.sign(label.as_bytes(), &encode(tbs))?,
    })
}

/// *Verify(pk, L, X, s)*. A signature of another suite than the key's fails.
#[cfg_attr(
    hax,
    hax_lib::proverif::replace_body(
        "let refmd_protocol__wire__types__SignaturePublicKey__SignaturePublicKey(vk) = key in let refmd_protocol__wire__types__Signature__Signature(suite, value) = signature in crypto__sig_verify(vk, refmd__labeled(label, tbs), value)"
    )
)]
pub fn verify(
    key: &SignaturePublicKey,
    label: SignatureLabel,
    tbs: &impl Encode,
    signature: &Signature,
) -> Result<(), Error> {
    if signature.suite != key.0.suite() {
        return Err(crate::suite::Error::InvalidSignature.into());
    }
    if replaying() {
        return Ok(());
    }
    key.0
        .verify(label.as_bytes(), &encode(tbs), &signature.value)?;
    Ok(())
}

/// Builds `Signed T` with the signature *Sign(sk, L, tbs)*.
#[cfg_attr(
    hax,
    hax_lib::proverif::replace_body(
        "refmd_protocol__wire__types__Signed__Signed(tbs, refmd_protocol__wire__types__Signature__Signature(refmd__signature_suite, crypto__sign(key, refmd__labeled(label, tbs))))"
    )
)]
pub fn signed<T: Encode>(
    key: &signature::SigningKey,
    label: SignatureLabel,
    tbs: T,
) -> Result<Signed<T>, Error> {
    let signature = sign(key, label, &tbs)?;
    Ok(Signed { tbs, signature })
}

/// Verifies the signature of `Signed T` under `key`.
#[cfg_attr(
    hax,
    hax_lib::proverif::replace_body(
        "let refmd_protocol__wire__types__SignaturePublicKey__SignaturePublicKey(vk) = key in let refmd_protocol__wire__types__Signed__Signed(tbs, refmd_protocol__wire__types__Signature__Signature(suite, value)) = signed in crypto__sig_verify(vk, refmd__labeled(label, tbs), value)"
    )
)]
pub fn verify_signed<T: Encode>(
    key: &SignaturePublicKey,
    label: SignatureLabel,
    signed: &Signed<T>,
) -> Result<(), Error> {
    verify(key, label, &signed.tbs, &signed.signature)
}

/// *Seal(pk, L, X, p)*: HPKE single-shot base mode with an empty `aad`.
#[cfg_attr(
    hax,
    hax_lib::proverif::replace_body(
        "new shared: bitstring; refmd_protocol__wire__types__HpkeCiphertext__HpkeCiphertext(refmd__kem_suite, crypto__kem_encaps(key, shared), crypto__aead_enc(crypto__kdf(shared, refmd__labeled(label, context)), plaintext, empty))"
    )
)]
pub fn seal(
    key: &kem::EncapsulationKey,
    label: HpkeLabel,
    context: &impl Encode,
    plaintext: &[u8],
) -> Result<HpkeCiphertext, Error> {
    let info = labeled_input(label.as_bytes(), context);
    let sealed = key.seal(&info, &[], plaintext)?;
    Ok(HpkeCiphertext {
        suite: key.suite(),
        enc: sealed.enc,
        ciphertext: sealed.ciphertext,
    })
}

/// Opens *Seal(pk, L, X, p)*.
#[cfg_attr(
    hax,
    hax_lib::proverif::replace_body(
        "let refmd_protocol__wire__types__HpkeCiphertext__HpkeCiphertext(suite, enc, sealed) = ciphertext in crypto__aead_dec(crypto__kdf(crypto__kem_decaps(key, enc), refmd__labeled(label, context)), sealed, empty)"
    )
)]
pub fn open(
    key: &kem::DecapsulationKey,
    label: HpkeLabel,
    context: &impl Encode,
    ciphertext: &HpkeCiphertext,
) -> Result<Zeroizing<Vec<u8>>, Error> {
    if ciphertext.suite != key.suite() {
        return Err(crate::suite::Error::Decryption.into());
    }
    let info = labeled_input(label.as_bytes(), context);
    Ok(key.open(&ciphertext.enc, &info, &[], &ciphertext.ciphertext)?)
}

/// `SenderKeyContext`.
struct SenderKeyContext {
    purpose: AeadLabel,
    certificate: Hash,
    generation: u32,
}

impl Encode for SenderKeyContext {
    fn encode(&self, writer: &mut Writer) {
        self.purpose.encode(writer);
        self.certificate.encode(writer);
        writer.u32(self.generation);
    }
}

/// *SenderKey(K, L, c, g)*.
#[cfg_attr(
    hax,
    hax_lib::proverif::replace_body(
        "crypto__kdf(key, refmd__labeled(refmd__sender_key_label, rust_primitives__hax__Tuple3__Tuple3(label, certificate, generation)))"
    )
)]
pub fn sender_key(
    key: &[u8],
    label: AeadLabel,
    certificate: &Hash,
    generation: u32,
) -> Result<Zeroizing<[u8; 32]>, Error> {
    let context = SenderKeyContext {
        purpose: label,
        certificate: *certificate,
        generation,
    };
    derive_key(key, derivation::SENDER_KEY, &context)
}

/// *Encrypt(K, L, X, p)* by the sender with certificate hash `certificate`, under
/// generation `generation` of its sender key.
///
/// The caller obtains `generation` from the sender's [`SenderCounter`] for
/// `key` and `label`.
#[cfg_attr(
    hax,
    hax_lib::proverif::replace_body(
        "new nonce: bitstring; refmd_protocol__wire__types__AeadCiphertext__AeadCiphertext(refmd__content_suite, certificate, generation, nonce, crypto__aead_enc_n(crypto__kdf(key, refmd__labeled(refmd__sender_key_label, rust_primitives__hax__Tuple3__Tuple3(label, certificate, generation))), nonce, plaintext, refmd__labeled(label, context)))"
    )
)]
pub fn encrypt(
    key: &[u8],
    label: AeadLabel,
    context: &impl Encode,
    plaintext: &[u8],
    certificate: &Hash,
    generation: u32,
) -> Result<AeadCiphertext, Error> {
    let suite = ContentSuite::Aes256Gcm;
    let sender_key = sender_key(key, label, certificate, generation)?;
    let aad = labeled_input(label.as_bytes(), context);
    let encrypted = content::encrypt(suite, sender_key.as_slice(), &aad, plaintext)?;
    Ok(AeadCiphertext {
        suite,
        sender_certificate: *certificate,
        generation,
        nonce: encrypted.nonce.to_vec(),
        ciphertext: encrypted.ciphertext,
    })
}

/// Decrypts *Encrypt(K, L, X, p)* with the sender key named by the ciphertext.
#[cfg_attr(
    hax,
    hax_lib::proverif::replace_body(
        "let refmd_protocol__wire__types__AeadCiphertext__AeadCiphertext(suite, certificate, generation, nonce, sealed) = ciphertext in crypto__aead_dec_n(crypto__kdf(key, refmd__labeled(refmd__sender_key_label, rust_primitives__hax__Tuple3__Tuple3(label, certificate, generation))), nonce, sealed, refmd__labeled(label, context))"
    )
)]
pub fn decrypt(
    key: &[u8],
    label: AeadLabel,
    context: &impl Encode,
    ciphertext: &AeadCiphertext,
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let sender_key = sender_key(
        key,
        label,
        &ciphertext.sender_certificate,
        ciphertext.generation,
    )?;
    let aad = labeled_input(label.as_bytes(), context);
    Ok(content::decrypt(
        ciphertext.suite,
        sender_key.as_slice(),
        &ciphertext.nonce,
        &aad,
        &ciphertext.ciphertext,
    )?)
}

/// *SenderKeyV2(K, L, c, g)*: uses the v2 derivation label (`refmd.v2.sender-key`)
/// so v2 AEAD ciphertexts are domain-separated from legacy v1 sender keys.
#[cfg_attr(
    hax,
    hax_lib::proverif::replace_body(
        "crypto__kdf(key, refmd__labeled(refmd__sender_key_label_v2, rust_primitives__hax__Tuple3__Tuple3(label, certificate, generation)))"
    )
)]
pub fn sender_key_v2(
    key: &[u8],
    label: AeadLabel,
    certificate: &Hash,
    generation: u32,
) -> Result<Zeroizing<[u8; 32]>, Error> {
    let context = SenderKeyContext {
        purpose: label,
        certificate: *certificate,
        generation,
    };
    derive_key(key, derivation::SENDER_KEY_V2, &context)
}

/// *EncryptV2(K, L, X, p)* under `refmd.v2.sender-key`.
#[cfg_attr(
    hax,
    hax_lib::proverif::replace_body(
        "new nonce: bitstring; refmd_protocol__wire__types__AeadCiphertext__AeadCiphertext(refmd__content_suite, certificate, generation, nonce, crypto__aead_enc_n(crypto__kdf(key, refmd__labeled(refmd__sender_key_label_v2, rust_primitives__hax__Tuple3__Tuple3(label, certificate, generation))), nonce, plaintext, refmd__labeled(label, context)))"
    )
)]
pub fn encrypt_v2(
    key: &[u8],
    label: AeadLabel,
    context: &impl Encode,
    plaintext: &[u8],
    certificate: &Hash,
    generation: u32,
) -> Result<AeadCiphertext, Error> {
    let suite = ContentSuite::Aes256Gcm;
    let sender_key = sender_key_v2(key, label, certificate, generation)?;
    let aad = labeled_input(label.as_bytes(), context);
    let encrypted = content::encrypt(suite, sender_key.as_slice(), &aad, plaintext)?;
    Ok(AeadCiphertext {
        suite,
        sender_certificate: *certificate,
        generation,
        nonce: encrypted.nonce.to_vec(),
        ciphertext: encrypted.ciphertext,
    })
}

/// Decrypts *EncryptV2(K, L, X, p)* under `refmd.v2.sender-key`.
#[cfg_attr(
    hax,
    hax_lib::proverif::replace_body(
        "let refmd_protocol__wire__types__AeadCiphertext__AeadCiphertext(suite, certificate, generation, nonce, sealed) = ciphertext in crypto__aead_dec_n(crypto__kdf(key, refmd__labeled(refmd__sender_key_label_v2, rust_primitives__hax__Tuple3__Tuple3(label, certificate, generation))), nonce, sealed, refmd__labeled(label, context))"
    )
)]
pub fn decrypt_v2(
    key: &[u8],
    label: AeadLabel,
    context: &impl Encode,
    ciphertext: &AeadCiphertext,
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let sender_key = sender_key_v2(
        key,
        label,
        &ciphertext.sender_certificate,
        ciphertext.generation,
    )?;
    let aad = labeled_input(label.as_bytes(), context);
    Ok(content::decrypt(
        ciphertext.suite,
        sender_key.as_slice(),
        &ciphertext.nonce,
        &aad,
        &ciphertext.ciphertext,
    )?)
}

/// The encryption count of one sender for one base key and label.
///
/// The sender moves to the next generation before the count under the current
/// generation reaches 2<sup>31</sup> (wire format, section 3.2). The state is
/// persisted by the caller with the base key, so that a restarted client never
/// reuses a count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SenderCounter {
    pub generation: u32,
    pub count: u32,
}

impl SenderCounter {
    /// The largest count of encryptions under one generation.
    pub const LIMIT: u32 = crate::policy::SENDER_COUNTER_LIMIT;

    /// Reserves one encryption and returns the generation to use for it.
    pub fn reserve(&mut self) -> Result<u32, Error> {
        let (generation, count) =
            crate::policy::reserve_counter_batch(Some((self.generation, self.count)), 1)?;
        self.generation = generation;
        self.count = count;
        Ok(generation)
    }
}

#[cfg(not(hax))]
std::thread_local! {
    static REPLAYING: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

#[cfg(not(hax))]
fn replaying() -> bool {
    REPLAYING.with(core::cell::Cell::get)
}

#[cfg(hax)]
fn replaying() -> bool {
    false
}

/// Runs `body` with signature verification skipped on this thread, to
/// rebuild state from structures that this client verified and accepted
/// before keeping them in storage that authenticates its contents, such as
/// its encrypted database. Everything else is still checked: encodings,
/// hashes, chains, permissions, and keys. Structures from anywhere else must
/// never be evaluated inside `body`.
#[cfg(not(hax))]
pub fn replay_verified<T>(body: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            REPLAYING.with(|replaying| replaying.set(self.0));
        }
    }
    let _reset = Reset(REPLAYING.with(|replaying| replaying.replace(true)));
    body()
}
