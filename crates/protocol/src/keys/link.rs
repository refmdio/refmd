//! Share links and guests (key hierarchy, section 7; wire format, section 7.3).

use base64ct::{Base64UrlUnpadded, Encoding};

use super::derived::{ResourceVersion, resource_key_check};
use super::{SymmetricKey, to_key};
use crate::authorization::ShareLevel;
use crate::suite::{kem, signature};
use crate::wire::label::{aead, hash as hash_label, hpke as hpke_label, signature as label};
use crate::wire::ops::{decrypt, encrypt, hash, open, seal, signed, verify_signed};
use crate::wire::{
    AeadCiphertext, Decode, Encode, Error, Hash, HpkeCiphertext, Id, KemPublicKey, Reader,
    SignaturePublicKey, Signed, Signer, Timestamp, Writer,
};

/// `LinkKeyContent`: a resource key wrapped under a link wrapping key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkKeyContent {
    pub workspace: Id,
    pub link: Id,
    pub resource: Id,
    pub version: u64,
    pub signer: Signer,
    pub wrapped: AeadCiphertext,
}

/// `LinkKey`.
pub type LinkKey = Signed<LinkKeyContent>;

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
    pub resource: Id,
    pub version: u64,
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

/// Wraps a resource key under a link wrapping key and signs the record.
pub fn wrap_link_key(
    link: Id,
    version: &ResourceVersion,
    resource_key: &[u8; 32],
    wrapping_key: &[u8; 32],
    signer: Signer,
    generation: u32,
    sender_key: &signature::SigningKey,
) -> Result<LinkKey, Error> {
    let wrapped = encrypt(
        wrapping_key,
        aead::LINK_KEY,
        version,
        resource_key,
        &signer.certificate,
        generation,
    )?;
    let content = LinkKeyContent {
        workspace: version.workspace,
        link,
        resource: version.resource,
        version: version.version,
        signer,
        wrapped,
    };
    signed(sender_key, label::LINK_KEY, content)
}

impl LinkKeyContent {
    /// The `ResourceVersion` of the wrapped key.
    pub fn resource_version(&self) -> ResourceVersion {
        ResourceVersion {
            workspace: self.workspace,
            resource: self.resource,
            version: self.version,
        }
    }

    /// Unwraps the resource key with the link wrapping key and checks it
    /// against the `key_check` of the resource key record of its version.
    pub fn unwrap_key(
        &self,
        wrapping_key: &[u8; 32],
        key_check: &Hash,
    ) -> Result<SymmetricKey, Error> {
        if self.wrapped.sender_certificate != self.signer.certificate {
            return Err(Error::InvalidValue);
        }
        let key = to_key(&decrypt(
            wrapping_key,
            aead::LINK_KEY,
            &self.resource_version(),
            &self.wrapped,
        )?)?;
        if resource_key_check(&self.resource_version(), &key) == *key_check {
            Ok(key)
        } else {
            Err(Error::InvalidValue)
        }
    }
}

/// Verifies a link key record under its signer's device signing key.
pub fn verify_link_key(record: &LinkKey, signing_key: &SignaturePublicKey) -> Result<(), Error> {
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

/// Seals a resource key to a guest's encryption key and signs the delivery.
pub fn deliver_guest_key(
    context: GuestKeyContext,
    resource_key: &[u8; 32],
    guest: &GuestCertificate,
    signer: Signer,
    sender_key: &signature::SigningKey,
) -> Result<GuestKeyDelivery, Error> {
    if context.guest_certificate != guest_certificate_hash(guest) {
        return Err(Error::InvalidValue);
    }
    let sealed = seal(
        &guest.tbs.encryption_key.0,
        hpke_label::GUEST_KEY,
        &context,
        resource_key,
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

/// Verifies a guest key delivery under its sender's device signing key, opens
/// it with the guest's encryption key, and checks the key against the
/// `key_check` of the resource key record of its version.
pub fn open_guest_key(
    delivery: &GuestKeyDelivery,
    key_check: &Hash,
    sender_signing_key: &SignaturePublicKey,
    guest_encryption_key: &kem::DecapsulationKey,
) -> Result<SymmetricKey, Error> {
    verify_signed(sender_signing_key, label::GUEST_KEY, delivery)?;
    let context = &delivery.tbs.context;
    let key = to_key(&open(
        guest_encryption_key,
        hpke_label::GUEST_KEY,
        context,
        &delivery.tbs.sealed,
    )?)?;
    let version = ResourceVersion {
        workspace: context.workspace,
        resource: context.resource,
        version: context.version,
    };
    if resource_key_check(&version, &key) == *key_check {
        Ok(key)
    } else {
        Err(Error::InvalidValue)
    }
}

/// A share link: `https://{host}/s/{workspace}/{link}#{secret}`.
#[derive(Clone, PartialEq, Eq)]
pub struct ShareLinkUrl {
    pub host: String,
    pub workspace: Id,
    pub link: Id,
    pub secret: zeroize::Zeroizing<[u8; 32]>,
}

impl ShareLinkUrl {
    /// The URL text.
    pub fn to_url(&self) -> zeroize::Zeroizing<String> {
        zeroize::Zeroizing::new(format!(
            "https://{}/s/{}/{}#{}",
            self.host,
            Base64UrlUnpadded::encode_string(&self.workspace.0),
            Base64UrlUnpadded::encode_string(&self.link.0),
            Base64UrlUnpadded::encode_string(self.secret.as_slice()),
        ))
    }

    /// Parses a share link URL.
    pub fn parse(url: &str) -> Result<Self, Error> {
        let rest = url.strip_prefix("https://").ok_or(Error::InvalidValue)?;
        let (host, rest) = rest.split_once("/s/").ok_or(Error::InvalidValue)?;
        let (path, fragment) = rest.split_once('#').ok_or(Error::InvalidValue)?;
        let (workspace, link) = path.split_once('/').ok_or(Error::InvalidValue)?;
        if host.is_empty() || host.contains('/') {
            return Err(Error::InvalidValue);
        }
        Ok(Self {
            host: host.to_owned(),
            workspace: Id(decode_fixed(workspace)?),
            link: Id(decode_fixed(link)?),
            secret: zeroize::Zeroizing::new(decode_fixed(fragment)?),
        })
    }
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

codec!(LinkKeyContent {
    workspace: value,
    link: value,
    resource: value,
    version: u64,
    signer: value,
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
    guest_certificate: value,
    resource: value,
    version: u64
});
codec!(GuestKeyDeliveryContent {
    context: value,
    signer: value,
    sealed: value
});
