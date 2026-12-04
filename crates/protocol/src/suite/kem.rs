//! Key encapsulation suites (algorithms, section 2.1).

use hpke::aead::AesGcm256;
use hpke::kdf::HkdfSha384;
use hpke::kem::MlKem1024;
use hpke::{Deserializable, Kem as _, OpModeR, OpModeS, Serializable};
use zeroize::Zeroizing;

use super::{Error, KemSuite, random};

/// The length of an ML-KEM-1024 decapsulation key seed *d* ‖ *z*.
pub const SEED_LEN: usize = 64;
/// The length of an encoded ML-KEM-1024 encapsulation key.
pub const PUBLIC_KEY_LEN: usize = 1568;
/// The length of an ML-KEM-1024 ciphertext, which is the HPKE `enc` value.
pub const ENC_LEN: usize = 1568;
/// The number of random bytes that one ML-KEM-1024 encapsulation consumes.
const ENCAPSULATION_RANDOMNESS_LEN: usize = 32;

type PrivateKey = <MlKem1024 as hpke::Kem>::PrivateKey;
type PublicKey = <MlKem1024 as hpke::Kem>::PublicKey;
type EncappedKey = <MlKem1024 as hpke::Kem>::EncappedKey;

/// An HPKE ciphertext: the encapsulated key and the sealed plaintext.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sealed {
    /// The encapsulated key.
    pub enc: Vec<u8>,
    /// The AEAD ciphertext, including the authentication tag.
    pub ciphertext: Vec<u8>,
}

/// A private decapsulation key, held as its seed and the key derived from it.
#[cfg_attr(hax, hax_lib::opaque)]
pub struct DecapsulationKey {
    suite: KemSuite,
    seed: Zeroizing<[u8; SEED_LEN]>,
    inner: PrivateKey,
}

impl DecapsulationKey {
    /// Generates a key from a fresh random seed.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("new seed: bitstring; seed"))]
    pub fn generate(suite: KemSuite) -> Result<Self, Error> {
        let seed = Zeroizing::new(random::bytes::<SEED_LEN>()?);
        Self::from_seed(suite, seed.as_slice())
    }

    /// Generates the key of a 64-byte seed by ML-KEM.KeyGen_internal.
    ///
    /// Expanded decapsulation key encodings are never accepted.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("seed"))]
    pub fn from_seed(suite: KemSuite, seed: &[u8]) -> Result<Self, Error> {
        match suite {
            KemSuite::MlKem1024HkdfSha384Aes256Gcm => {
                let seed: [u8; SEED_LEN] = seed.try_into().map_err(|_| Error::InvalidLength)?;
                let inner = PrivateKey::from_bytes(&seed).map_err(|_| Error::InvalidLength)?;
                Ok(Self {
                    suite,
                    seed: Zeroizing::new(seed),
                    inner,
                })
            }
        }
    }

    /// The suite of this key.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("refmd__kem_suite"))]
    pub fn suite(&self) -> KemSuite {
        self.suite
    }

    /// The seed, which is the only stored form of the key.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("self"))]
    pub fn seed(&self) -> &[u8; SEED_LEN] {
        &self.seed
    }

    /// The public key.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("crypto__kem_pk(self)"))]
    pub fn encapsulation_key(&self) -> EncapsulationKey {
        let inner = MlKem1024::sk_to_pk(&self.inner);
        EncapsulationKey {
            suite: self.suite,
            encoded: inner.to_bytes().to_vec(),
            inner: Box::new(inner),
        }
    }

    /// Opens an HPKE base mode ciphertext (RFC 9180, Section 6.1).
    pub fn open(
        &self,
        enc: &[u8],
        info: &[u8],
        aad: &[u8],
        ciphertext: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, Error> {
        match self.suite {
            KemSuite::MlKem1024HkdfSha384Aes256Gcm => {
                let enc = EncappedKey::from_bytes(enc).map_err(|_| Error::Decryption)?;
                hpke::single_shot_open::<AesGcm256, HkdfSha384, MlKem1024>(
                    &OpModeR::Base,
                    &self.inner,
                    &enc,
                    info,
                    ciphertext,
                    aad,
                )
                .map(Zeroizing::new)
                .map_err(|_| Error::Decryption)
            }
        }
    }
}

/// A public encapsulation key.
#[derive(Clone)]
#[cfg_attr(hax, hax_lib::opaque)]
pub struct EncapsulationKey {
    suite: KemSuite,
    inner: Box<PublicKey>,
    encoded: Vec<u8>,
}

impl EncapsulationKey {
    /// Decodes a public key, rejecting encodings that fail the FIPS 203 input
    /// checks.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("bytes"))]
    pub fn from_bytes(suite: KemSuite, bytes: &[u8]) -> Result<Self, Error> {
        match suite {
            KemSuite::MlKem1024HkdfSha384Aes256Gcm => {
                if bytes.len() != PUBLIC_KEY_LEN {
                    return Err(Error::InvalidLength);
                }
                let inner = PublicKey::from_bytes(bytes).map_err(|_| Error::InvalidKey)?;
                Ok(Self {
                    suite,
                    inner: Box::new(inner),
                    encoded: bytes.to_vec(),
                })
            }
        }
    }

    /// The suite of this key.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("refmd__kem_suite"))]
    pub fn suite(&self) -> KemSuite {
        self.suite
    }

    /// The encoding of this key.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("self"))]
    pub fn as_bytes(&self) -> &[u8] {
        &self.encoded
    }

    /// Seals `plaintext` in HPKE base mode (RFC 9180, Section 6.1).
    pub fn seal(&self, info: &[u8], aad: &[u8], plaintext: &[u8]) -> Result<Sealed, Error> {
        let mut randomness = random::Prefilled::<ENCAPSULATION_RANDOMNESS_LEN>::draw()?;
        self.seal_with_rng(info, aad, plaintext, &mut randomness)
    }

    /// Seals with the given encapsulation randomness, as known-answer tests
    /// require.
    pub(crate) fn seal_with_rng(
        &self,
        info: &[u8],
        aad: &[u8],
        plaintext: &[u8],
        randomness: &mut random::Prefilled<ENCAPSULATION_RANDOMNESS_LEN>,
    ) -> Result<Sealed, Error> {
        match self.suite {
            KemSuite::MlKem1024HkdfSha384Aes256Gcm => {
                let (enc, ciphertext) =
                    hpke::single_shot_seal_with_rng::<AesGcm256, HkdfSha384, MlKem1024>(
                        &OpModeS::Base,
                        &self.inner,
                        info,
                        plaintext,
                        aad,
                        randomness,
                    )
                    .map_err(|_| Error::InvalidLength)?;
                if !randomness.finished() {
                    return Err(Error::Randomness);
                }
                Ok(Sealed {
                    enc: enc.to_bytes().to_vec(),
                    ciphertext,
                })
            }
        }
    }
}

impl PartialEq for EncapsulationKey {
    #[cfg_attr(
        hax,
        hax_lib::proverif::replace_body("let (=self) = other in True() else False()")
    )]
    fn eq(&self, other: &Self) -> bool {
        self.suite == other.suite && self.encoded == other.encoded
    }
}

impl Eq for EncapsulationKey {}

impl core::fmt::Debug for EncapsulationKey {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("EncapsulationKey")
            .field("suite", &self.suite)
            .finish_non_exhaustive()
    }
}
