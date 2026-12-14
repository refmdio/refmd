//! RFC 9449 Demonstrating Proof of Possession (DPoP) key management and proof
//! construction for native OAuth clients.
//!
//! Primary algorithm: RFC 9964 `ML-DSA-87` (`kty: "AKP"`, FIPS 204 pure ML-DSA
//! with empty context). Fallback for development/CI servers running OpenSSL 3.0
//! without ML-DSA support: `ES384` (NIST P-384). 256-bit elliptic curves
//! (`ES256`, `Ed25519`) are never used.

use std::time::{SystemTime, UNIX_EPOCH};

use base64ct::{Base64UrlUnpadded, Encoding};
use ml_dsa::{MlDsa87, Seed};
use p384::ecdsa::signature::Signer as _;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::auth::AuthError;

const TAG_ML_DSA_87: u8 = 1;
const TAG_ES384: u8 = 2;

/// Asymmetric signing algorithm for DPoP proofs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DpopAlg {
    /// RFC 9964 `ML-DSA-87` (post-quantum primary).
    MlDsa87,
    /// RFC 7518 `ES384` (NIST P-384 fallback when server lacks OpenSSL 3.5+ ML-DSA).
    Es384,
}

impl DpopAlg {
    /// The JOSE `alg` identifier.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MlDsa87 => "ML-DSA-87",
            Self::Es384 => "ES384",
        }
    }

    /// Chooses the strongest permitted algorithm from a server's advertised
    /// `dpop_signing_alg_values_supported` list.
    ///
    /// Prefers `ML-DSA-87` whenever advertised (or when discovery is absent);
    /// falls back only to `ES384` when the server does not advertise `ML-DSA-87`.
    pub fn select(supported: &[String]) -> Self {
        if supported.is_empty() || supported.iter().any(|alg| alg == "ML-DSA-87") {
            Self::MlDsa87
        } else if supported.iter().any(|alg| alg == "ES384") {
            Self::Es384
        } else {
            Self::MlDsa87
        }
    }
}

/// A device-local DPoP private signing key.
pub enum DpopKey {
    MlDsa87(Box<ml_dsa::SigningKey<MlDsa87>>),
    Es384(p384::ecdsa::SigningKey),
}

impl core::fmt::Debug for DpopKey {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("DpopKey")
            .field("alg", &self.alg())
            .finish_non_exhaustive()
    }
}

impl DpopKey {
    /// Generates a fresh DPoP signing key for `alg`.
    pub fn generate(alg: DpopAlg) -> Result<Self, AuthError> {
        match alg {
            DpopAlg::MlDsa87 => {
                let mut raw = Zeroizing::new([0u8; 32]);
                getrandom::fill(raw.as_mut())
                    .map_err(|error| AuthError::Denied(error.to_string()))?;
                let seed = Seed::from(*raw);
                Ok(Self::MlDsa87(Box::new(ml_dsa::SigningKey::from_seed(
                    &seed,
                ))))
            }
            DpopAlg::Es384 => {
                let mut raw = Zeroizing::new([0u8; 48]);
                loop {
                    getrandom::fill(raw.as_mut())
                        .map_err(|error| AuthError::Denied(error.to_string()))?;
                    if let Ok(key) = p384::ecdsa::SigningKey::from_slice(raw.as_slice()) {
                        return Ok(Self::Es384(key));
                    }
                }
            }
        }
    }

    /// The JOSE signing algorithm of this key.
    pub fn alg(&self) -> DpopAlg {
        match self {
            Self::MlDsa87(_) => DpopAlg::MlDsa87,
            Self::Es384(_) => DpopAlg::Es384,
        }
    }

    /// Encodes this key's private seed for encrypted local storage.
    pub fn encode_secret(&self) -> Zeroizing<Vec<u8>> {
        match self {
            Self::MlDsa87(key) => {
                let seed: [u8; 32] = key.to_seed().into();
                let mut out = Zeroizing::new(Vec::with_capacity(33));
                out.push(TAG_ML_DSA_87);
                out.extend_from_slice(&seed);
                out
            }
            Self::Es384(key) => {
                let scalar = key.to_bytes();
                let mut out = Zeroizing::new(Vec::with_capacity(1 + scalar.len()));
                out.push(TAG_ES384);
                out.extend_from_slice(scalar.as_slice());
                out
            }
        }
    }

    /// Decodes a key previously produced by [`Self::encode_secret`].
    pub fn decode_secret(bytes: &[u8]) -> Option<Self> {
        let (&tag, payload) = bytes.split_first()?;
        match tag {
            TAG_ML_DSA_87 => {
                let seed = Seed::try_from(payload).ok()?;
                Some(Self::MlDsa87(Box::new(ml_dsa::SigningKey::from_seed(
                    &seed,
                ))))
            }
            TAG_ES384 => {
                let key = p384::ecdsa::SigningKey::from_slice(payload).ok()?;
                Some(Self::Es384(key))
            }
            _ => None,
        }
    }

    /// Public JWK map embedded in the DPoP proof protected header.
    pub fn public_jwk(&self) -> serde_json::Value {
        match self {
            Self::MlDsa87(key) => {
                let vk = key.expanded_key().verifying_key();
                let encoded = vk.encode();
                let pub_b64 = Base64UrlUnpadded::encode_string(encoded.as_slice());
                serde_json::json!({
                    "kty": "AKP",
                    "alg": "ML-DSA-87",
                    "pub": pub_b64,
                })
            }
            Self::Es384(key) => {
                let (x, y) = es384_coordinates(key);
                serde_json::json!({
                    "kty": "EC",
                    "crv": "P-384",
                    "x": x,
                    "y": y,
                })
            }
        }
    }

    /// RFC 7638 / RFC 9964 SHA-256 JWK thumbprint (`jkt`).
    pub fn jkt(&self) -> String {
        let canonical = match self {
            Self::MlDsa87(key) => {
                let vk = key.expanded_key().verifying_key();
                let encoded = vk.encode();
                let pub_b64 = Base64UrlUnpadded::encode_string(encoded.as_slice());
                format!(r#"{{"alg":"ML-DSA-87","kty":"AKP","pub":"{pub_b64}"}}"#)
            }
            Self::Es384(key) => {
                let (x, y) = es384_coordinates(key);
                format!(r#"{{"crv":"P-384","kty":"EC","x":"{x}","y":"{y}"}}"#)
            }
        };
        Base64UrlUnpadded::encode_string(&Sha256::digest(canonical.as_bytes()))
    }

    /// Builds a signed RFC 9449 DPoP proof JWT for `method` and `htu`.
    ///
    /// Query and fragment parts of `htu` are stripped per RFC 9449 §4.2.
    pub fn proof(
        &self,
        method: &str,
        htu: &str,
        access_token: Option<&str>,
        nonce: Option<&str>,
    ) -> Result<String, AuthError> {
        let clean_htu = strip_query_and_fragment(htu);
        let mut jti_bytes = [0u8; 16];
        getrandom::fill(&mut jti_bytes).map_err(|error| AuthError::Denied(error.to_string()))?;
        let jti = Base64UrlUnpadded::encode_string(&jti_bytes);
        let iat = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0);

        let header = serde_json::json!({
            "typ": "dpop+jwt",
            "alg": self.alg().as_str(),
            "jwk": self.public_jwk(),
        });

        let mut payload = serde_json::Map::new();
        payload.insert("jti".into(), serde_json::Value::String(jti));
        payload.insert(
            "htm".into(),
            serde_json::Value::String(method.to_ascii_uppercase()),
        );
        payload.insert("htu".into(), serde_json::Value::String(clean_htu));
        payload.insert("iat".into(), serde_json::Value::Number(iat.into()));
        if let Some(token) = access_token {
            let ath = Base64UrlUnpadded::encode_string(&Sha256::digest(token.as_bytes()));
            payload.insert("ath".into(), serde_json::Value::String(ath));
        }
        if let Some(nonce) = nonce {
            payload.insert("nonce".into(), serde_json::Value::String(nonce.to_owned()));
        }

        let header_json =
            serde_json::to_vec(&header).map_err(|error| AuthError::Denied(error.to_string()))?;
        let payload_json =
            serde_json::to_vec(&payload).map_err(|error| AuthError::Denied(error.to_string()))?;
        let signing_input = format!(
            "{}.{}",
            Base64UrlUnpadded::encode_string(&header_json),
            Base64UrlUnpadded::encode_string(&payload_json)
        );

        let sig_bytes = self.sign_raw(signing_input.as_bytes())?;
        let sig_b64 = Base64UrlUnpadded::encode_string(&sig_bytes);
        Ok(format!("{signing_input}.{sig_b64}"))
    }

    fn sign_raw(&self, message: &[u8]) -> Result<Vec<u8>, AuthError> {
        match self {
            Self::MlDsa87(key) => {
                // RFC 9964 uses pure FIPS 204 ML-DSA with empty context "".
                let signature = key
                    .expanded_key()
                    .sign_deterministic(message, &[])
                    .map_err(|_| AuthError::Denied("ML-DSA-87 signing failed".into()))?;
                Ok(signature.encode().as_slice().to_vec())
            }
            Self::Es384(key) => {
                let signature: p384::ecdsa::Signature = key.sign(message);
                Ok(signature.to_bytes().as_slice().to_vec())
            }
        }
    }
}

fn es384_coordinates(key: &p384::ecdsa::SigningKey) -> (String, String) {
    let encoded = key.verifying_key().to_sec1_point(false);
    let x = Base64UrlUnpadded::encode_string(encoded.x().expect("uncompressed P-384 x"));
    let y = Base64UrlUnpadded::encode_string(encoded.y().expect("uncompressed P-384 y"));
    (x, y)
}

fn strip_query_and_fragment(htu: &str) -> String {
    let without_fragment = htu.split('#').next().unwrap_or(htu);
    without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment)
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use p384::ecdsa::signature::Verifier as _;

    #[test]
    fn selects_ml_dsa_87_first_and_never_256_bit_curves() {
        assert_eq!(
            DpopAlg::select(&["ES256".into(), "ES384".into(), "ML-DSA-87".into()]),
            DpopAlg::MlDsa87
        );
        assert_eq!(
            DpopAlg::select(&["ES256".into(), "ES384".into()]),
            DpopAlg::Es384
        );
        assert_eq!(DpopAlg::select(&[]), DpopAlg::MlDsa87);
    }

    #[test]
    fn ml_dsa_87_key_roundtrips_and_signs_verifiable_dpop_proof() {
        let key = DpopKey::generate(DpopAlg::MlDsa87).unwrap();
        let encoded = key.encode_secret();
        let restored = DpopKey::decode_secret(&encoded).unwrap();
        assert_eq!(key.jkt(), restored.jkt());

        let proof = restored
            .proof(
                "POST",
                "https://refmd.example/api/socket-token?foo=bar#frag",
                Some("access-token-1"),
                Some("nonce-1"),
            )
            .unwrap();
        let parts: Vec<&str> = proof.split('.').collect();
        assert_eq!(parts.len(), 3);

        let header: serde_json::Value =
            serde_json::from_slice(&Base64UrlUnpadded::decode_vec(parts[0]).unwrap()).unwrap();
        let payload: serde_json::Value =
            serde_json::from_slice(&Base64UrlUnpadded::decode_vec(parts[1]).unwrap()).unwrap();
        assert_eq!(header["typ"], "dpop+jwt");
        assert_eq!(header["alg"], "ML-DSA-87");
        assert_eq!(header["jwk"]["kty"], "AKP");
        assert_eq!(header["jwk"]["alg"], "ML-DSA-87");
        assert!(header["jwk"].get("priv").is_none());
        assert_eq!(payload["htm"], "POST");
        assert_eq!(payload["htu"], "https://refmd.example/api/socket-token");
        assert_eq!(payload["nonce"], "nonce-1");
        assert_eq!(
            payload["ath"],
            Base64UrlUnpadded::encode_string(&Sha256::digest(b"access-token-1"))
        );

        let pub_bytes =
            Base64UrlUnpadded::decode_vec(header["jwk"]["pub"].as_str().unwrap()).unwrap();
        let encoded_vk = ml_dsa::EncodedVerifyingKey::<MlDsa87>::try_from(pub_bytes.as_slice())
            .expect("2592-byte ML-DSA-87 verifying key");
        let vk = ml_dsa::VerifyingKey::<MlDsa87>::decode(&encoded_vk);
        let sig_bytes = Base64UrlUnpadded::decode_vec(parts[2]).unwrap();
        let encoded_sig = ml_dsa::EncodedSignature::<MlDsa87>::try_from(sig_bytes.as_slice())
            .expect("4627-byte ML-DSA-87 signature");
        let sig = ml_dsa::Signature::<MlDsa87>::decode(&encoded_sig).expect("valid signature");
        let signing_input = format!("{}.{}", parts[0], parts[1]);
        assert!(vk.verify_with_context(signing_input.as_bytes(), &[], &sig));
    }

    #[test]
    fn es384_key_roundtrips_and_signs_verifiable_dpop_proof() {
        let key = DpopKey::generate(DpopAlg::Es384).unwrap();
        let encoded = key.encode_secret();
        let restored = DpopKey::decode_secret(&encoded).unwrap();
        assert_eq!(key.jkt(), restored.jkt());

        let proof = restored
            .proof(
                "GET",
                "https://refmd.example/api/accounts?email=a",
                None,
                None,
            )
            .unwrap();
        let parts: Vec<&str> = proof.split('.').collect();
        assert_eq!(parts.len(), 3);

        let header: serde_json::Value =
            serde_json::from_slice(&Base64UrlUnpadded::decode_vec(parts[0]).unwrap()).unwrap();
        let payload: serde_json::Value =
            serde_json::from_slice(&Base64UrlUnpadded::decode_vec(parts[1]).unwrap()).unwrap();
        assert_eq!(header["alg"], "ES384");
        assert_eq!(header["jwk"]["kty"], "EC");
        assert_eq!(header["jwk"]["crv"], "P-384");
        assert_eq!(payload["htu"], "https://refmd.example/api/accounts");

        let DpopKey::Es384(ref sk) = restored else {
            panic!("expected ES384 key");
        };
        let sig_bytes = Base64UrlUnpadded::decode_vec(parts[2]).unwrap();
        let sig = p384::ecdsa::Signature::from_slice(&sig_bytes).unwrap();
        let signing_input = format!("{}.{}", parts[0], parts[1]);
        assert!(
            sk.verifying_key()
                .verify(signing_input.as_bytes(), &sig)
                .is_ok()
        );
    }
}
