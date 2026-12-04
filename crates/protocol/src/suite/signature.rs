//! Signature suites (algorithms, section 2.2).

use ml_dsa::{EncodedSignature, EncodedVerifyingKey, MlDsa87, Seed};
use zeroize::Zeroizing;

use super::{Error, SignatureSuite, random};

/// The length of an ML-DSA-87 private key seed ξ.
pub const SEED_LEN: usize = 32;
/// The length of an encoded ML-DSA-87 public key.
pub const PUBLIC_KEY_LEN: usize = 2592;
/// The length of an encoded ML-DSA-87 signature.
pub const SIGNATURE_LEN: usize = 4627;

/// A private signing key, held as its seed and the key expanded from it.
#[cfg_attr(hax, hax_lib::opaque)]
pub struct SigningKey {
    suite: SignatureSuite,
    // Boxed: the expanded key is tens of kilobytes.
    pub(crate) inner: Box<ml_dsa::SigningKey<MlDsa87>>,
}

impl SigningKey {
    /// Generates a key from a fresh random seed.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("new seed: bitstring; seed"))]
    pub fn generate(suite: SignatureSuite) -> Result<Self, Error> {
        let seed = Zeroizing::new(random::bytes::<SEED_LEN>()?);
        Self::from_seed(suite, seed.as_slice())
    }

    /// Generates the key of a 32-byte seed by ML-DSA.KeyGen_internal.
    ///
    /// Expanded private key encodings are never accepted.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("seed"))]
    pub fn from_seed(suite: SignatureSuite, seed: &[u8]) -> Result<Self, Error> {
        match suite {
            SignatureSuite::MlDsa87 => {
                let seed = Seed::try_from(seed).map_err(|_| Error::InvalidLength)?;
                Ok(Self {
                    suite,
                    inner: Box::new(ml_dsa::SigningKey::from_seed(&seed)),
                })
            }
        }
    }

    /// The suite of this key.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("refmd__signature_suite"))]
    pub fn suite(&self) -> SignatureSuite {
        self.suite
    }

    /// The seed, which is the only stored form of the key.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("self"))]
    pub fn seed(&self) -> Zeroizing<[u8; SEED_LEN]> {
        Zeroizing::new(self.inner.to_seed().into())
    }

    /// The public key.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("crypto__vk_of(self)"))]
    pub fn verifying_key(&self) -> VerifyingKey {
        let inner = self.inner.expanded_key().verifying_key();
        VerifyingKey {
            suite: self.suite,
            encoded: Box::new(inner.encode()),
            inner: Box::new(inner),
        }
    }

    /// Signs `message` with the non-empty `context` string (FIPS 204,
    /// Algorithm 2), with fresh randomness for hedged signing.
    pub fn sign(&self, context: &[u8], message: &[u8]) -> Result<Vec<u8>, Error> {
        let randomness = Zeroizing::new(random::bytes::<32>()?);
        self.sign_with_randomness(context, message, &randomness)
    }

    /// Signs with the given 32 bytes of signing randomness, as known-answer
    /// tests require.
    pub(crate) fn sign_with_randomness(
        &self,
        context: &[u8],
        message: &[u8],
        randomness: &[u8; 32],
    ) -> Result<Vec<u8>, Error> {
        check_context(context)?;
        sign_expanded(self.inner.expanded_key(), context, message, randomness)
    }
}

/// A public verification key.
#[derive(Clone)]
#[cfg_attr(hax, hax_lib::opaque)]
pub struct VerifyingKey {
    suite: SignatureSuite,
    pub(crate) inner: Box<ml_dsa::VerifyingKey<MlDsa87>>,
    encoded: Box<EncodedVerifyingKey<MlDsa87>>,
}

impl VerifyingKey {
    /// Decodes a public key of the given suite.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("bytes"))]
    pub fn from_bytes(suite: SignatureSuite, bytes: &[u8]) -> Result<Self, Error> {
        match suite {
            SignatureSuite::MlDsa87 => {
                let encoded = EncodedVerifyingKey::<MlDsa87>::try_from(bytes)
                    .map_err(|_| Error::InvalidLength)?;
                Ok(Self {
                    suite,
                    inner: Box::new(ml_dsa::VerifyingKey::decode(&encoded)),
                    encoded: Box::new(encoded),
                })
            }
        }
    }

    /// The suite of this key.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("refmd__signature_suite"))]
    pub fn suite(&self) -> SignatureSuite {
        self.suite
    }

    /// The encoding of this key.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("self"))]
    pub fn as_bytes(&self) -> &[u8] {
        &self.encoded
    }

    /// Verifies `signature` on `message` with the `context` string (FIPS 204,
    /// Algorithm 3).
    pub fn verify(&self, context: &[u8], message: &[u8], signature: &[u8]) -> Result<(), Error> {
        check_context(context)?;
        verify_decoded(&self.inner, context, message, signature)
    }
}

impl PartialEq for VerifyingKey {
    #[cfg_attr(
        hax,
        hax_lib::proverif::replace_body("let (=self) = other in True() else False()")
    )]
    fn eq(&self, other: &Self) -> bool {
        self.suite == other.suite && self.encoded == other.encoded
    }
}

impl Eq for VerifyingKey {}

impl core::fmt::Debug for VerifyingKey {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("VerifyingKey")
            .field("suite", &self.suite)
            .finish_non_exhaustive()
    }
}

/// ML-DSA.Sign with the given randomness and any context string of at most
/// 255 bytes, including the empty one that the protocol never uses.
pub(crate) fn sign_expanded(
    key: &ml_dsa::ExpandedSigningKey<MlDsa87>,
    context: &[u8],
    message: &[u8],
    randomness: &[u8; 32],
) -> Result<Vec<u8>, Error> {
    if context.len() > 255 {
        return Err(Error::InvalidContext);
    }
    let mut randomness = random::Prefilled::from_bytes(*randomness);
    let signature = key
        .sign_randomized(message, context, &mut randomness)
        .map_err(|_| Error::SigningFailed)?;
    if !randomness.finished() {
        return Err(Error::Randomness);
    }
    Ok(signature.encode().to_vec())
}

/// ML-DSA.Verify with any context string, including the empty one.
pub(crate) fn verify_decoded(
    key: &ml_dsa::VerifyingKey<MlDsa87>,
    context: &[u8],
    message: &[u8],
    signature: &[u8],
) -> Result<(), Error> {
    if context.len() > 255 {
        return Err(Error::InvalidContext);
    }
    let encoded =
        EncodedSignature::<MlDsa87>::try_from(signature).map_err(|_| Error::InvalidSignature)?;
    let signature =
        ml_dsa::Signature::<MlDsa87>::decode(&encoded).ok_or(Error::InvalidSignature)?;
    if key.verify_with_context(message, context, &signature) {
        Ok(())
    } else {
        Err(Error::InvalidSignature)
    }
}

fn check_context(context: &[u8]) -> Result<(), Error> {
    if context.is_empty() || context.len() > 255 {
        Err(Error::InvalidContext)
    } else {
        Ok(())
    }
}
