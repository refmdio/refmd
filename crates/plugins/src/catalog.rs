//! Signed plugin catalog, SHA-384 integrity checking, ECDSA P-384 signature
//! verification, and semantic-version update checking.
//!
//! Works identically on Desktop and WebAssembly (`wasm32-unknown-unknown`) so
//! both clients verify third-party catalogs and plugin `.wasm` binaries before
//! offering or installing updates.

use base64ct::{Base64, Encoding as _};
use p384::ecdsa::signature::Verifier as _;
use p384::ecdsa::{Signature, VerifyingKey};
use p384::pkcs8::DecodePublicKey as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha384};

use crate::PluginError;

/// A remote plugin catalog listing available plugin releases.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalog {
    /// Catalog schema version (currently `1`).
    #[serde(default = "default_schema_version")]
    pub version: u32,
    /// Optional human-readable catalog title.
    #[serde(default)]
    pub name: String,
    /// Available plugin entries.
    #[serde(default)]
    pub plugins: Vec<CatalogEntry>,
}

fn default_schema_version() -> u32 {
    1
}

/// A single plugin release advertised in a [`Catalog`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    /// HTTPS download URL for the `.wasm` plugin bundle.
    pub download_url: String,
    /// Lowercase hex-encoded SHA-384 digest of the `.wasm` bytes.
    pub sha384: String,
    /// Optional standard base64-encoded ECDSA P-384 (ASN.1 DER or fixed 96-byte)
    /// signature over the `.wasm` bytes.
    #[serde(default)]
    pub signature_p384: Option<String>,
    /// Optional minimum RefMD host version required.
    #[serde(default)]
    pub min_host_version: Option<String>,
}

/// An available update detected by [`available_updates`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginUpdate {
    pub id: String,
    pub installed_version: String,
    pub latest_version: String,
    pub entry: CatalogEntry,
}

/// Computes the lowercase hex-encoded SHA-384 digest of `bytes`.
pub fn compute_sha384_hex(bytes: &[u8]) -> String {
    let digest = Sha384::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use core::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Verifies that `bytes` matches `expected_hex` (case-insensitive SHA-384 hex).
pub fn verify_sha384(bytes: &[u8], expected_hex: &str) -> Result<(), PluginError> {
    let expected = expected_hex.trim().to_ascii_lowercase();
    if expected.len() != 96 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(PluginError::invalid("invalid SHA-384 hex digest"));
    }
    let actual = compute_sha384_hex(bytes);
    if constant_time_eq(actual.as_bytes(), expected.as_bytes()) {
        Ok(())
    } else {
        Err(PluginError::denied(
            "plugin binary SHA-384 digest does not match catalog entry",
        ))
    }
}

/// Verifies an ECDSA P-384 + SHA-384 signature over `payload`.
///
/// `public_key_spki_b64` is a standard base64-encoded SubjectPublicKeyInfo
/// (DER) P-384 public key; `signature_b64` is standard base64-encoded ASN.1 DER
/// or fixed-size (96-byte) ECDSA P-384 signature.
pub fn verify_p384_signature(
    payload: &[u8],
    signature_b64: &str,
    public_key_spki_b64: &str,
) -> Result<(), PluginError> {
    let key_der = Base64::decode_vec(public_key_spki_b64.trim())
        .map_err(|_| PluginError::invalid("public key is not valid base64"))?;
    let verifying_key = VerifyingKey::from_public_key_der(&key_der)
        .map_err(|_| PluginError::invalid("public key is not a valid P-384 SPKI key"))?;

    let sig_bytes = Base64::decode_vec(signature_b64.trim())
        .map_err(|_| PluginError::invalid("signature is not valid base64"))?;
    let signature = Signature::from_der(&sig_bytes)
        .or_else(|_| Signature::from_slice(&sig_bytes))
        .map_err(|_| PluginError::invalid("signature is not a valid P-384 ECDSA signature"))?;

    verifying_key
        .verify(payload, &signature)
        .map_err(|_| PluginError::denied("plugin signature verification failed"))
}

/// Verifies a downloaded plugin binary against a [`CatalogEntry`] and optional
/// trusted publisher P-384 public key (SPKI DER, base64).
pub fn verify_plugin_package(
    wasm_bytes: &[u8],
    entry: &CatalogEntry,
    trusted_public_key_spki_b64: Option<&str>,
) -> Result<(), PluginError> {
    verify_sha384(wasm_bytes, &entry.sha384)?;
    if let Some(pub_key) = trusted_public_key_spki_b64 {
        let sig = entry
            .signature_p384
            .as_deref()
            .ok_or_else(|| PluginError::denied("catalog entry is missing signature_p384"))?;
        verify_p384_signature(wasm_bytes, sig, pub_key)?;
    }
    // Validate that the binary is a well-formed RefMD plugin whose manifest ID
    // and version match the catalog entry (preventing rollback/downgrade attacks).
    let manifest = crate::manifest::Manifest::from_module(wasm_bytes)?;
    if manifest.id != entry.id {
        return Err(PluginError::denied(format!(
            "plugin manifest id {:?} does not match catalog entry {:?}",
            manifest.id, entry.id
        )));
    }
    if manifest.version != entry.version {
        return Err(PluginError::denied(format!(
            "plugin manifest version {:?} does not match catalog entry {:?}",
            manifest.version, entry.version
        )));
    }
    Ok(())
}

/// Parses a JSON [`Catalog`], verifying its URLs are HTTPS-only.
pub fn parse_catalog(json: &str) -> Result<Catalog, PluginError> {
    let catalog: Catalog = serde_json::from_str(json)
        .map_err(|e| PluginError::invalid(format!("invalid catalog JSON: {e}")))?;
    for entry in &catalog.plugins {
        if !entry.download_url.starts_with("https://") {
            return Err(PluginError::invalid(format!(
                "catalog entry {:?} must use an https:// download_url",
                entry.id
            )));
        }
    }
    Ok(catalog)
}

/// Compares installed `(plugin_id, installed_version)` pairs against `catalog`
/// and returns all plugins that have a newer semantic version available.
pub fn available_updates(installed: &[(String, String)], catalog: &Catalog) -> Vec<PluginUpdate> {
    let mut updates = Vec::new();
    for (id, current) in installed {
        let Some(entry) = catalog.plugins.iter().find(|e| &e.id == id) else {
            continue;
        };
        if is_newer_version(&entry.version, current) {
            updates.push(PluginUpdate {
                id: id.clone(),
                installed_version: current.clone(),
                latest_version: entry.version.clone(),
                entry: entry.clone(),
            });
        }
    }
    updates
}

/// Returns `true` if `candidate` is strictly newer than `current` by
/// dotted-numeric semantic version comparison (`major.minor.patch`, ignoring
/// leading `v` and treating prerelease suffixes as older than release).
pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    parse_semver(candidate) > parse_semver(current)
}

fn parse_semver(raw: &str) -> (u64, u64, u64, bool, String) {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    // Strip SemVer build metadata (`+...`) before comparing version precedence.
    let without_build = trimmed.split_once('+').map_or(trimmed, |(v, _)| v);
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let major = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    // Final release (pre == None -> true) sorts higher than prerelease (false).
    (
        major,
        minor,
        patch,
        pre.is_none(),
        pre.unwrap_or("").to_owned(),
    )
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use p384::ecdsa::signature::Signer as _;
    use p384::ecdsa::{Signature, SigningKey};
    use p384::pkcs8::EncodePublicKey as _;

    use super::*;

    #[test]
    fn verifies_sha384_and_p384_signature_and_rejects_tampering() {
        let secret_bytes = [7u8; 48];
        let signing_key = SigningKey::from_bytes(&secret_bytes.into()).unwrap();
        let verifying_key = signing_key.verifying_key();
        let spki_der = verifying_key.to_public_key_der().unwrap();
        let spki_b64 = Base64::encode_string(spki_der.as_bytes());

        let payload = b"refmd-plugin-binary-bytes";
        let sig: Signature = signing_key.sign(payload);
        let sig_b64 = Base64::encode_string(sig.to_der().as_bytes());
        let digest = compute_sha384_hex(payload);

        assert!(verify_sha384(payload, &digest).is_ok());
        assert!(verify_sha384(b"tampered", &digest).is_err());
        assert!(verify_p384_signature(payload, &sig_b64, &spki_b64).is_ok());
        assert!(verify_p384_signature(b"tampered", &sig_b64, &spki_b64).is_err());
    }

    #[test]
    fn detects_semver_updates_and_rejects_non_https_catalog() {
        let json = r#"{
            "version": 1,
            "name": "Official",
            "plugins": [
                {
                    "id": "org.refmd.slides",
                    "name": "Slides",
                    "version": "1.2.0",
                    "description": "Slide deck",
                    "download_url": "https://plugins.refmd.io/slides-1.2.0.wasm",
                    "sha384": "000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000"
                }
            ]
        }"#;
        let catalog = parse_catalog(json).unwrap();
        let updates = available_updates(
            &[
                ("org.refmd.slides".into(), "1.1.9".into()),
                ("org.refmd.other".into(), "0.1.0".into()),
            ],
            &catalog,
        );
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].latest_version, "1.2.0");

        let up_to_date =
            available_updates(&[("org.refmd.slides".into(), "1.2.0".into())], &catalog);
        assert!(up_to_date.is_empty());

        assert!(is_newer_version("1.0.0", "1.0.0-beta.1"));
        assert!(!is_newer_version("1.0.0-beta.1", "1.0.0"));

        let insecure = json.replace("https://", "http://");
        assert!(parse_catalog(&insecure).is_err());
    }
}
