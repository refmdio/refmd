//! Share links and guests (key hierarchy, section 7; wire format, section 7.3).

use std::collections::BTreeSet;

use base64ct::{Base64UrlUnpadded, Encoding};
use zeroize::Zeroizing;

use super::derived::{ResourceVersion, resource_key_check};
#[cfg(any(test, feature = "fuzzing", hax))]
use super::first_error;
use super::{SymmetricKey, to_key};
use crate::authorization::ShareLevel;
use crate::suite::{kem, signature};
#[cfg(any(test, feature = "fuzzing", hax))]
use crate::wire::encode;
use crate::wire::label::{aead, hash as hash_label, hpke as hpke_label, signature as label};
use crate::wire::ops::{decrypt, hash, open, signed, verify_signed};
#[cfg(any(test, feature = "fuzzing", hax))]
use crate::wire::ops::{encrypt, seal};
use crate::wire::{
    AeadCiphertext, Decode, Encode, Error, Hash, HpkeCiphertext, Id, KemPublicKey, Reader,
    SignaturePublicKey, Signed, Signer, Timestamp, Writer, decode,
};

/// `LinkKeyItem`: a resource key version wrapped under a link wrapping key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkKeyItem {
    pub resource: Id,
    pub version: u64,
    pub wrapped: AeadCiphertext,
}

/// `LinkKeysContent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkKeysContent {
    pub workspace: Id,
    pub link: Id,
    pub signer: Signer,
    pub items: Vec<LinkKeyItem>,
}

/// `LinkKeys`.
pub type LinkKeys = Signed<LinkKeysContent>;

/// `GuestCertificateContent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestCertificateContent {
    pub workspace: Id,
    pub link: Id,
    pub guest: Id,
    pub signing_key: SignaturePublicKey,
    pub encryption_key: KemPublicKey,
    pub level: ShareLevel,
    pub expires: Option<Timestamp>,
}

/// `GuestCertificate`, signed by the link grant key.
pub type GuestCertificate = Signed<GuestCertificateContent>;

/// `GuestProfileContent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestProfileContent {
    pub workspace: Id,
    pub link: Id,
    pub guest_certificate: Hash,
    pub key_version: u64,
    pub display_name: AeadCiphertext,
}

/// `GuestProfile`, signed by the guest.
pub type GuestProfile = Signed<GuestProfileContent>;

/// `GuestKeyContext`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestKeyContext {
    pub workspace: Id,
    pub link: Id,
    pub guest_certificate: Hash,
}

/// `GuestKeyItem`.
#[derive(Clone, PartialEq, Eq)]
pub struct GuestKeyItem {
    pub resource: Id,
    pub version: u64,
    pub key: Zeroizing<[u8; 32]>,
}

impl core::fmt::Debug for GuestKeyItem {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("GuestKeyItem")
            .field("resource", &self.resource)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

/// `GuestKeys`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestKeys {
    pub items: Vec<GuestKeyItem>,
}

/// `GuestKeyDeliveryContent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestKeyDeliveryContent {
    pub context: GuestKeyContext,
    pub signer: Signer,
    pub sealed: HpkeCiphertext,
}

/// `GuestKeyDelivery`.
pub type GuestKeyDelivery = Signed<GuestKeyDeliveryContent>;

/// The guest certificate hash, *Hash(`refmd.v1.guest-certificate-hash`,
/// `GuestCertificate`)*.
pub fn guest_certificate_hash(certificate: &GuestCertificate) -> Hash {
    hash(hash_label::GUEST_CERTIFICATE_HASH, certificate)
}

/// A resource key version to wrap for a link.
#[cfg(any(test, feature = "fuzzing", hax))]
pub struct LinkKeyInput<'a> {
    pub resource: Id,
    pub version: u64,
    pub key: &'a [u8; 32],
}

/// Wraps resource keys under a link wrapping key and signs them together.
/// `generation` is the sender's counter generation for the wrapping key, with
/// room for one encryption per key.
// In the protocol models an error ends the trace, so the error recorded in the
// loop is never observed there.
#[cfg(any(test, feature = "fuzzing", hax))]
#[cfg_attr(hax, hax_lib::pv_unchecked_results)]
pub fn wrap_link_keys(
    workspace: Id,
    link: Id,
    keys: &[LinkKeyInput<'_>],
    wrapping_key: &[u8; 32],
    signer: Signer,
    generation: u32,
    sender_key: &signature::SigningKey,
) -> Result<LinkKeys, Error> {
    // The loop has no early exit, which the protocol models require; the
    // first error is returned after it.
    let mut items = Vec::with_capacity(keys.len());
    let mut error = None;
    for key in keys {
        match link_key_item(
            workspace,
            key,
            wrapping_key,
            &signer.certificate,
            generation,
        ) {
            Ok(item) => items.push(item),
            Err(failure) => error = first_error(error, failure),
        }
    }
    if let Some(error) = error {
        return Err(error);
    }
    let content = LinkKeysContent {
        workspace,
        link,
        signer,
        items,
    };
    content.check_structure()?;
    signed(sender_key, label::LINK_KEY, content)
}

/// Wraps one resource key under a link wrapping key.
#[cfg(any(test, feature = "fuzzing", hax))]
fn link_key_item(
    workspace: Id,
    key: &LinkKeyInput<'_>,
    wrapping_key: &[u8; 32],
    certificate: &Hash,
    generation: u32,
) -> Result<LinkKeyItem, Error> {
    let version = ResourceVersion {
        workspace,
        resource: key.resource,
        version: key.version,
    };
    let wrapped = encrypt(
        wrapping_key,
        aead::LINK_KEY,
        &version,
        key.key,
        certificate,
        generation,
    )?;
    Ok(LinkKeyItem {
        resource: key.resource,
        version: key.version,
        wrapped,
    })
}

impl LinkKeysContent {
    /// Checks that there is at least one item, that each resource version
    /// appears at most once, and that the signer is the sender of every
    /// ciphertext.
    pub fn check_structure(&self) -> Result<(), Error> {
        let mut versions = BTreeSet::new();
        let mut valid = !self.items.is_empty();
        for item in &self.items {
            let unique = versions.insert((item.resource, item.version));
            valid = valid && unique && item.wrapped.sender_certificate == self.signer.certificate;
        }
        if valid {
            Ok(())
        } else {
            Err(Error::InvalidValue)
        }
    }
}

impl LinkKeyItem {
    /// The `ResourceVersion` of the wrapped key in `workspace`.
    pub fn resource_version(&self, workspace: Id) -> ResourceVersion {
        ResourceVersion {
            workspace,
            resource: self.resource,
            version: self.version,
        }
    }

    /// Unwraps the resource key with the link wrapping key and checks it
    /// against the `key_check` of the resource key item of its version.
    pub fn unwrap_key(
        &self,
        workspace: Id,
        wrapping_key: &[u8; 32],
        key_check: &Hash,
    ) -> Result<SymmetricKey, Error> {
        let version = self.resource_version(workspace);
        let key = to_key(&decrypt(
            wrapping_key,
            aead::LINK_KEY,
            &version,
            &self.wrapped,
        )?)?;
        if resource_key_check(&version, &key) == *key_check {
            Ok(key)
        } else {
            Err(Error::InvalidValue)
        }
    }
}

/// Verifies the structure and signature of link keys under their signer's
/// device signing key.
pub fn verify_link_keys(record: &LinkKeys, signing_key: &SignaturePublicKey) -> Result<(), Error> {
    record.tbs.check_structure()?;
    verify_signed(signing_key, label::LINK_KEY, record)
}

impl GuestCertificateContent {
    /// Signs the certificate with the link grant key.
    pub fn sign(self, grant_key: &signature::SigningKey) -> Result<GuestCertificate, Error> {
        signed(grant_key, label::GUEST_CERTIFICATE, self)
    }

    /// Whether the certificate matches its link: the link's level, and an
    /// expiry present if the link has one and not later than it (wire format,
    /// section 7.3).
    pub fn matches_link(&self, level: ShareLevel, link_expires: Option<Timestamp>) -> bool {
        let expiry = match (link_expires, self.expires) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(link), Some(guest)) => guest <= link,
        };
        self.level == level && expiry
    }
}

/// Verifies a guest certificate under the link grant key recorded in the
/// authorization log.
pub fn verify_guest_certificate(
    certificate: &GuestCertificate,
    grant_key: &SignaturePublicKey,
) -> Result<(), Error> {
    verify_signed(grant_key, label::GUEST_CERTIFICATE, certificate)
}

/// Builds and signs a guest profile with an encrypted display name.
#[cfg(any(test, feature = "fuzzing", hax))]
pub fn guest_profile(
    certificate: &GuestCertificate,
    version: &ResourceVersion,
    metadata_key: &[u8; 32],
    display_name: &str,
    generation: u32,
    guest_key: &signature::SigningKey,
) -> Result<GuestProfile, Error> {
    let guest_certificate = guest_certificate_hash(certificate);
    let display_name = encrypt(
        metadata_key,
        aead::GUEST_DISPLAY_NAME,
        version,
        display_name.as_bytes(),
        &guest_certificate,
        generation,
    )?;
    let content = GuestProfileContent {
        workspace: certificate.tbs.workspace,
        link: certificate.tbs.link,
        guest_certificate,
        key_version: version.version,
        display_name,
    };
    signed(guest_key, label::GUEST_PROFILE, content)
}

/// Verifies a guest profile under the guest's certificate and decrypts the
/// display name with the metadata key of the shared resource.
pub fn open_guest_profile(
    profile: &GuestProfile,
    certificate: &GuestCertificate,
    shared_resource: Id,
    metadata_key: &[u8; 32],
) -> Result<String, Error> {
    let content = &profile.tbs;
    if content.guest_certificate != guest_certificate_hash(certificate)
        || content.display_name.sender_certificate != content.guest_certificate
        || content.workspace != certificate.tbs.workspace
        || content.link != certificate.tbs.link
    {
        return Err(Error::InvalidValue);
    }
    verify_signed(&certificate.tbs.signing_key, label::GUEST_PROFILE, profile)?;
    let version = ResourceVersion {
        workspace: content.workspace,
        resource: shared_resource,
        version: content.key_version,
    };
    let name = decrypt(
        metadata_key,
        aead::GUEST_DISPLAY_NAME,
        &version,
        &content.display_name,
    )?;
    String::from_utf8(name.to_vec()).map_err(|_| Error::InvalidValue)
}

/// Seals resource keys to a guest's encryption key and signs the delivery.
#[cfg(any(test, feature = "fuzzing", hax))]
pub fn deliver_guest_keys(
    context: GuestKeyContext,
    keys: &GuestKeys,
    guest: &GuestCertificate,
    signer: Signer,
    sender_key: &signature::SigningKey,
) -> Result<GuestKeyDelivery, Error> {
    if context.guest_certificate != guest_certificate_hash(guest) || keys.items.is_empty() {
        return Err(Error::InvalidValue);
    }
    let plaintext = Zeroizing::new(encode(keys));
    let sealed = seal(
        &guest.tbs.encryption_key.0,
        hpke_label::GUEST_KEY,
        &context,
        &plaintext,
    )?;
    signed(
        sender_key,
        label::GUEST_KEY,
        GuestKeyDeliveryContent {
            context,
            signer,
            sealed,
        },
    )
}

/// Verifies a guest key delivery under its sender's device signing key and
/// opens it with the guest's encryption key. The keys are not checked yet;
/// [`open_guest_keys`] checks each against its resource key item.
pub fn open_guest_delivery(
    delivery: &GuestKeyDelivery,
    sender_signing_key: &SignaturePublicKey,
    guest_encryption_key: &kem::DecapsulationKey,
) -> Result<GuestKeys, Error> {
    verify_signed(sender_signing_key, label::GUEST_KEY, delivery)?;
    decode(&open(
        guest_encryption_key,
        hpke_label::GUEST_KEY,
        &delivery.tbs.context,
        &delivery.tbs.sealed,
    )?)
}

impl GuestKeyItem {
    /// Whether the key matches `key_check`, the key check of the resource key
    /// item of its version in `workspace`.
    pub fn matches(&self, workspace: Id, key_check: &Hash) -> bool {
        let version = ResourceVersion {
            workspace,
            resource: self.resource,
            version: self.version,
        };
        resource_key_check(&version, &self.key) == *key_check
    }
}

/// Verifies a guest key delivery under its sender's device signing key, opens
/// it with the guest's encryption key, and checks every key against the
/// `key_check` that `key_check` returns for its resource version. A delivery
/// with a key that does not match, or whose version is unknown, is rejected.
pub fn open_guest_keys(
    delivery: &GuestKeyDelivery,
    sender_signing_key: &SignaturePublicKey,
    guest_encryption_key: &kem::DecapsulationKey,
    key_check: impl Fn(Id, u64) -> Option<Hash>,
) -> Result<GuestKeys, Error> {
    let keys = open_guest_delivery(delivery, sender_signing_key, guest_encryption_key)?;
    let workspace = delivery.tbs.context.workspace;
    for item in &keys.items {
        let expected = key_check(item.resource, item.version).ok_or(Error::InvalidValue)?;
        if !item.matches(workspace, &expected) {
            return Err(Error::InvalidValue);
        }
    }
    Ok(keys)
}

/// A share link: `https://{host}/s/{workspace}/{link}#{secret}`, or
/// `http://` for a development server on the loopback interface.
#[derive(Clone, PartialEq, Eq)]
pub struct ShareLinkUrl {
    pub host: String,
    /// Plain HTTP, allowed only for loopback hosts such as `localhost:4000`.
    pub loopback_http: bool,
    pub workspace: Id,
    pub link: Id,
    pub secret: zeroize::Zeroizing<[u8; 32]>,
}

const PASSWORD_FRAGMENT_PREFIX: &str = "p.";
const PASSWORD_PBKDF2_ITERATIONS: u32 = 600_000;
const PASSWORD_SALT_LEN: usize = 16;
const PASSWORD_NONCE_LEN: usize = 12;
const PASSWORD_CIPHERTEXT_LEN: usize = 32 + 16;
const PASSWORD_PAYLOAD_LEN: usize =
    PASSWORD_SALT_LEN + PASSWORD_NONCE_LEN + PASSWORD_CIPHERTEXT_LEN;
const PASSWORD_AAD_DOMAIN: &[u8] = b"refmd:share-link-password:v1";

/// Password-wrapped share-link secret (`salt || nonce || ciphertext`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasswordWrappedSecret {
    pub salt: [u8; PASSWORD_SALT_LEN],
    pub nonce: [u8; PASSWORD_NONCE_LEN],
    pub ciphertext: Vec<u8>,
}

/// Encrypts a share-link secret under a key derived from `password` via
/// PBKDF2-HMAC-SHA256 and AES-256-GCM bound to `(PASSWORD_AAD_DOMAIN, workspace, link)`.
#[cfg_attr(
    hax,
    hax_lib::proverif::replace_body(
        "new salt: bitstring; new nonce: bitstring; refmd_protocol__keys__link__PasswordWrappedSecret__PasswordWrappedSecret(salt, nonce, crypto__aead_enc_n(crypto__kdf(password, refmd__labeled(refmd__password_pbkdf2_label, salt)), nonce, link_secret, refmd__labeled(refmd__password_aad_domain, rust_primitives__hax__Tuple2__Tuple2(workspace, link))))"
    )
)]
pub fn seal_password_link_secret(
    workspace: Id,
    link: Id,
    link_secret: &[u8; 32],
    password: &[u8],
) -> Result<PasswordWrappedSecret, Error> {
    let salt: [u8; PASSWORD_SALT_LEN] =
        crate::suite::random::bytes().map_err(|_| Error::InvalidValue)?;
    let key = crate::suite::hash::pbkdf2_hmac_sha256(password, &salt, PASSWORD_PBKDF2_ITERATIONS);
    let aad = password_aad(workspace, link);
    let encrypted = crate::suite::content::encrypt(
        crate::suite::ContentSuite::Aes256Gcm,
        key.as_slice(),
        &aad,
        link_secret.as_slice(),
    )
    .map_err(|_| Error::InvalidValue)?;
    if encrypted.ciphertext.len() != PASSWORD_CIPHERTEXT_LEN {
        return Err(Error::InvalidLength);
    }
    Ok(PasswordWrappedSecret {
        salt,
        nonce: encrypted.nonce,
        ciphertext: encrypted.ciphertext,
    })
}

/// Decrypts a password-wrapped share-link secret bound to
/// `(PASSWORD_AAD_DOMAIN, workspace, link)`.
#[cfg_attr(
    hax,
    hax_lib::proverif::replace_body(
        "let refmd_protocol__keys__link__PasswordWrappedSecret__PasswordWrappedSecret(salt, nonce, ciphertext) = wrapped in crypto__aead_dec_n(crypto__kdf(password, refmd__labeled(refmd__password_pbkdf2_label, salt)), nonce, ciphertext, refmd__labeled(refmd__password_aad_domain, rust_primitives__hax__Tuple2__Tuple2(workspace, link)))"
    )
)]
pub fn open_password_link_secret(
    workspace: Id,
    link: Id,
    wrapped: &PasswordWrappedSecret,
    password: &[u8],
) -> Result<zeroize::Zeroizing<[u8; 32]>, Error> {
    let key =
        crate::suite::hash::pbkdf2_hmac_sha256(password, &wrapped.salt, PASSWORD_PBKDF2_ITERATIONS);
    let aad = password_aad(workspace, link);
    let plaintext = crate::suite::content::decrypt(
        crate::suite::ContentSuite::Aes256Gcm,
        key.as_slice(),
        &wrapped.nonce,
        &aad,
        &wrapped.ciphertext,
    )
    .map_err(|_| Error::InvalidValue)?;
    let secret: [u8; 32] = plaintext
        .as_slice()
        .try_into()
        .map_err(|_| Error::InvalidLength)?;
    Ok(zeroize::Zeroizing::new(secret))
}

impl ShareLinkUrl {
    /// The URL text.
    pub fn to_url(&self) -> zeroize::Zeroizing<String> {
        zeroize::Zeroizing::new(format!(
            "{}://{}/s/{}/{}#{}",
            if self.loopback_http { "http" } else { "https" },
            self.host,
            Base64UrlUnpadded::encode_string(&self.workspace.0),
            Base64UrlUnpadded::encode_string(&self.link.0),
            Base64UrlUnpadded::encode_string(self.secret.as_slice()),
        ))
    }

    /// The URL text with the fragment secret encrypted under a key derived
    /// from `password` (PBKDF2-HMAC-SHA256 + AES-256-GCM), bound to this
    /// workspace and link.
    pub fn to_password_url(&self, password: &str) -> Result<zeroize::Zeroizing<String>, Error> {
        let wrapped = seal_password_link_secret(
            self.workspace,
            self.link,
            &self.secret,
            password.as_bytes(),
        )?;
        let mut payload = [0u8; PASSWORD_PAYLOAD_LEN];
        payload[..PASSWORD_SALT_LEN].copy_from_slice(&wrapped.salt);
        payload[PASSWORD_SALT_LEN..PASSWORD_SALT_LEN + PASSWORD_NONCE_LEN]
            .copy_from_slice(&wrapped.nonce);
        payload[PASSWORD_SALT_LEN + PASSWORD_NONCE_LEN..].copy_from_slice(&wrapped.ciphertext);
        Ok(zeroize::Zeroizing::new(format!(
            "{}://{}/s/{}/{}#{PASSWORD_FRAGMENT_PREFIX}{}",
            if self.loopback_http { "http" } else { "https" },
            self.host,
            Base64UrlUnpadded::encode_string(&self.workspace.0),
            Base64UrlUnpadded::encode_string(&self.link.0),
            Base64UrlUnpadded::encode_string(&payload),
        )))
    }

    /// Whether `url` is a share link whose fragment is password-wrapped (`#p.…`).
    pub fn is_password_protected(url: &str) -> bool {
        let Ok((_, _, _, _, fragment)) = split_share_url(url) else {
            return false;
        };
        fragment
            .strip_prefix(PASSWORD_FRAGMENT_PREFIX)
            .is_some_and(|encoded| decode_fixed::<PASSWORD_PAYLOAD_LEN>(encoded).is_ok())
    }

    /// Parses a share link URL.
    pub fn parse(url: &str) -> Result<Self, Error> {
        let (host, loopback_http, workspace, link, fragment) = split_share_url(url)?;
        Ok(Self {
            host: host.to_owned(),
            loopback_http,
            workspace,
            link,
            secret: zeroize::Zeroizing::new(decode_fixed(fragment)?),
        })
    }

    /// Parses a password-protected share link URL (`#p.…`) using `password`.
    pub fn parse_with_password(url: &str, password: &str) -> Result<Self, Error> {
        let (host, loopback_http, workspace, link, fragment) = split_share_url(url)?;
        let encoded = fragment
            .strip_prefix(PASSWORD_FRAGMENT_PREFIX)
            .ok_or(Error::InvalidValue)?;
        let payload = decode_fixed::<PASSWORD_PAYLOAD_LEN>(encoded)?;
        let mut salt = [0u8; PASSWORD_SALT_LEN];
        salt.copy_from_slice(&payload[..PASSWORD_SALT_LEN]);
        let mut nonce = [0u8; PASSWORD_NONCE_LEN];
        nonce.copy_from_slice(&payload[PASSWORD_SALT_LEN..PASSWORD_SALT_LEN + PASSWORD_NONCE_LEN]);
        let wrapped = PasswordWrappedSecret {
            salt,
            nonce,
            ciphertext: payload[PASSWORD_SALT_LEN + PASSWORD_NONCE_LEN..].to_vec(),
        };
        let secret = open_password_link_secret(workspace, link, &wrapped, password.as_bytes())?;
        Ok(Self {
            host: host.to_owned(),
            loopback_http,
            workspace,
            link,
            secret,
        })
    }
}

fn split_share_url(url: &str) -> Result<(&str, bool, Id, Id, &str), Error> {
    let (loopback_http, rest) = match url.strip_prefix("https://") {
        Some(rest) => (false, rest),
        None => (
            true,
            url.strip_prefix("http://").ok_or(Error::InvalidValue)?,
        ),
    };
    let (host, rest) = rest.split_once("/s/").ok_or(Error::InvalidValue)?;
    if loopback_http && !is_loopback(host) {
        return Err(Error::InvalidValue);
    }
    let (path, fragment) = rest.split_once('#').ok_or(Error::InvalidValue)?;
    let (workspace, link) = path.split_once('/').ok_or(Error::InvalidValue)?;
    if host.is_empty() || host.contains('/') {
        return Err(Error::InvalidValue);
    }
    Ok((
        host,
        loopback_http,
        Id(decode_fixed(workspace)?),
        Id(decode_fixed(link)?),
        fragment,
    ))
}

fn password_aad(workspace: Id, link: Id) -> Vec<u8> {
    let mut aad = Vec::with_capacity(PASSWORD_AAD_DOMAIN.len() + 32);
    aad.extend_from_slice(PASSWORD_AAD_DOMAIN);
    aad.extend_from_slice(&workspace.0);
    aad.extend_from_slice(&link.0);
    aad
}

impl core::fmt::Debug for ShareLinkUrl {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ShareLinkUrl")
            .field("host", &self.host)
            .field("workspace", &self.workspace)
            .field("link", &self.link)
            .finish_non_exhaustive()
    }
}

/// Whether `host`, with an optional port, names the loopback interface.
pub fn is_loopback(host: &str) -> bool {
    crate::policy::is_loopback_host_bytes(host.as_bytes())
}

fn decode_fixed<const N: usize>(text: &str) -> Result<[u8; N], Error> {
    let mut buffer = [0; N];
    let decoded = Base64UrlUnpadded::decode(text, &mut buffer).map_err(|_| Error::InvalidValue)?;
    if decoded.len() != N {
        return Err(Error::InvalidLength);
    }
    Ok(buffer)
}

macro_rules! codec {
    ($type:ident { $($field:ident: $kind:tt),+ $(,)? }) => {
        impl Encode for $type {
            fn encode(&self, writer: &mut Writer) {
                $(codec!(@encode writer, self.$field, $kind);)+
            }
        }

        impl Decode for $type {
            fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
                Ok(Self { $($field: codec!(@decode reader, $kind),)+ })
            }
        }
    };
    (@encode $writer:ident, $value:expr, u64) => { $writer.u64($value) };
    (@encode $writer:ident, $value:expr, optional) => { $writer.optional($value.as_ref()) };
    (@encode $writer:ident, $value:expr, value) => { $value.encode($writer) };
    (@decode $reader:ident, u64) => { $reader.u64()? };
    (@decode $reader:ident, optional) => { $reader.optional()? };
    (@decode $reader:ident, value) => { Decode::decode($reader)? };
}

codec!(LinkKeyItem {
    resource: value,
    version: u64,
    wrapped: value
});
codec!(GuestCertificateContent {
    workspace: value,
    link: value,
    guest: value,
    signing_key: value,
    encryption_key: value,
    level: value,
    expires: optional,
});
codec!(GuestProfileContent {
    workspace: value,
    link: value,
    guest_certificate: value,
    key_version: u64,
    display_name: value
});
codec!(GuestKeyContext {
    workspace: value,
    link: value,
    guest_certificate: value
});
codec!(GuestKeyDeliveryContent {
    context: value,
    signer: value,
    sealed: value
});

impl Encode for LinkKeysContent {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.link.encode(writer);
        self.signer.encode(writer);
        writer.vector(0xffff_ffff, &self.items);
    }
}

impl Decode for LinkKeysContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            link: Id::decode(reader)?,
            signer: Signer::decode(reader)?,
            items: reader.vector(1, 0xffff_ffff)?,
        })
    }
}

impl Encode for GuestKeyItem {
    fn encode(&self, writer: &mut Writer) {
        self.resource.encode(writer);
        writer.u64(self.version);
        writer.fixed(self.key.as_slice());
    }
}

impl Decode for GuestKeyItem {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            resource: Id::decode(reader)?,
            version: reader.u64()?,
            key: Zeroizing::new(reader.fixed()?),
        })
    }
}

impl Encode for GuestKeys {
    fn encode(&self, writer: &mut Writer) {
        writer.vector(0xffff_ffff, &self.items);
    }
}

impl Decode for GuestKeys {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            items: reader.vector(1, 0xffff_ffff)?,
        })
    }
}

// Guest renewals are defined last so that the order of the impls before them,
// by which the protocol models name the translated functions, stays the same.

/// `GuestRenewalContent`: a registered guest's request for a new guest
/// token (sync, section 9.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestRenewalContent {
    pub workspace: Id,
    pub link: Id,
    pub guest_certificate: Hash,
    /// When the guest signed it, in milliseconds since the Unix epoch.
    pub created: crate::wire::Timestamp,
}

/// `GuestRenewal`, signed by the guest.
pub type GuestRenewal = Signed<GuestRenewalContent>;

impl GuestRenewalContent {
    /// Signs the renewal with the guest's signing key.
    pub fn sign(self, guest_key: &signature::SigningKey) -> Result<GuestRenewal, Error> {
        signed(guest_key, label::GUEST_RENEWAL, self)
    }
}

/// The SHA-384 hash of a renewal's content, by which the server accepts each
/// renewal once.
pub fn guest_renewal_hash(renewal: &GuestRenewal) -> Hash {
    Hash(crate::suite::hash::sha384(&[&crate::wire::encode(
        &renewal.tbs,
    )]))
}

impl Encode for GuestRenewalContent {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.link.encode(writer);
        self.guest_certificate.encode(writer);
        writer.u64(self.created);
    }
}

impl Decode for GuestRenewalContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            link: Id::decode(reader)?,
            guest_certificate: Hash::decode(reader)?,
            created: reader.u64()?,
        })
    }
}

#[cfg(test)]
mod password_url_tests {
    use super::*;

    #[test]
    fn password_wrapped_share_link_round_trips_and_rejects_wrong_password() {
        let original = ShareLinkUrl {
            host: "refmd.example".to_owned(),
            loopback_http: false,
            workspace: Id([3; 16]),
            link: Id([4; 16]),
            secret: zeroize::Zeroizing::new([9; 32]),
        };
        let plain = original.to_url();
        assert!(!ShareLinkUrl::is_password_protected(&plain));

        let protected = original.to_password_url("s3cr3t-pass").unwrap();
        assert!(ShareLinkUrl::is_password_protected(&protected));
        assert!(ShareLinkUrl::parse(&protected).is_err());

        let unwrapped = ShareLinkUrl::parse_with_password(&protected, "s3cr3t-pass").unwrap();
        assert_eq!(unwrapped, original);
        assert!(ShareLinkUrl::parse_with_password(&protected, "wrong-pass").is_err());
    }
}
