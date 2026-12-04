//! Derived values (wire format, section 4).

use zeroize::Zeroizing;

use super::SymmetricKey;
use crate::suite::{SignatureSuite, signature};
use crate::wire::label::{DerivationLabel, derivation, hash as hash_label};
use crate::wire::ops::{derive_key, hash};
use crate::wire::{Decode, Encode, Error, Hash, Id, Reader, Writer};

/// `WorkspaceEpoch`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkspaceEpoch {
    pub workspace: Id,
    pub epoch: u64,
}

/// `ResourceVersion`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceVersion {
    pub workspace: Id,
    pub resource: Id,
    pub version: u64,
}

/// `LinkId`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkId {
    pub workspace: Id,
    pub link: Id,
}

/// The workspace metadata key of an epoch.
pub fn workspace_metadata_key(
    workspace_key: &[u8],
    epoch: &WorkspaceEpoch,
) -> Result<SymmetricKey, Error> {
    derive_key(workspace_key, derivation::WORKSPACE_METADATA_KEY, epoch)
}

/// The keys derived from a version of a resource key (key hierarchy,
/// section 5.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DerivedKey {
    Content,
    Metadata,
    Attachment,
    Comment,
    Presence,
}

impl DerivedKey {
    const fn label(self) -> DerivationLabel {
        match self {
            Self::Content => derivation::CONTENT_KEY,
            Self::Metadata => derivation::METADATA_KEY,
            Self::Attachment => derivation::ATTACHMENT_KEY,
            Self::Comment => derivation::COMMENT_KEY,
            Self::Presence => derivation::PRESENCE_KEY,
        }
    }
}

/// A key derived from a version of a resource key.
pub fn derived_key(
    resource_key: &[u8],
    kind: DerivedKey,
    version: &ResourceVersion,
) -> Result<SymmetricKey, Error> {
    derive_key(resource_key, kind.label(), version)
}

/// The values derived from a share link secret (key hierarchy, section 7).
pub struct LinkSecrets {
    pub wrapping_key: SymmetricKey,
    pub grant_key: signature::SigningKey,
    pub access_token: Zeroizing<[u8; 32]>,
}

impl LinkSecrets {
    /// Derives the link wrapping key, link grant key, and link access token.
    pub fn derive(secret: &[u8; 32], link: &LinkId) -> Result<Self, Error> {
        let wrapping_key = derive_key(secret, derivation::LINK_WRAPPING_KEY, link)?;
        let grant_seed = derive_key(secret, derivation::LINK_GRANT_KEY, link)?;
        let grant_key =
            signature::SigningKey::from_seed(SignatureSuite::MlDsa87, grant_seed.as_slice())?;
        let access_token = derive_key(secret, derivation::LINK_ACCESS_TOKEN, link)?;
        Ok(Self {
            wrapping_key,
            grant_key,
            access_token,
        })
    }

    /// The access token hash that the server stores.
    pub fn access_token_hash(&self) -> Hash {
        access_token_hash(&self.access_token)
    }
}

struct AccessToken<'a>(&'a [u8; 32]);

impl Encode for AccessToken<'_> {
    fn encode(&self, writer: &mut Writer) {
        writer.fixed(self.0);
    }
}

/// *Hash(`refmd.v1.link-access-token-hash`, `AccessToken`)*.
pub fn access_token_hash(token: &[u8; 32]) -> Hash {
    hash(hash_label::LINK_ACCESS_TOKEN_HASH, &AccessToken(token))
}

struct KeyCheck<'a, T> {
    context: &'a T,
    key: &'a [u8; 32],
}

impl<T: Encode> Encode for KeyCheck<'_, T> {
    // Encodings are not part of the protocol models, which hash structures.
    #[cfg_attr(
        hax,
        hax_lib::proverif::replace_body("rust_primitives__hax__Tuple0__Tuple0")
    )]
    fn encode(&self, writer: &mut Writer) {
        self.context.encode(writer);
        writer.fixed(self.key);
    }
}

/// The workspace key check, *Hash(`refmd.v1.workspace-key-check`,
/// `WorkspaceKeyCheck`)*.
pub fn workspace_key_check(epoch: &WorkspaceEpoch, key: &[u8; 32]) -> Hash {
    hash(
        hash_label::WORKSPACE_KEY_CHECK,
        &KeyCheck {
            context: epoch,
            key,
        },
    )
}

/// The resource key check, *Hash(`refmd.v1.resource-key-check`,
/// `ResourceKeyCheck`)*.
pub fn resource_key_check(version: &ResourceVersion, key: &[u8; 32]) -> Hash {
    hash(
        hash_label::RESOURCE_KEY_CHECK,
        &KeyCheck {
            context: version,
            key,
        },
    )
}

struct PeerContext<'a> {
    resource: Id,
    certificate: &'a Hash,
}

impl Encode for PeerContext<'_> {
    fn encode(&self, writer: &mut Writer) {
        self.resource.encode(writer);
        self.certificate.encode(writer);
    }
}

/// The CRDT peer identifier of a sender in a resource: the first 8 bytes, as
/// a big-endian integer, of *Hash(`refmd.v1.crdt-peer`, `PeerContext`)*.
pub fn crdt_peer(resource: Id, certificate: &Hash) -> u64 {
    let value = hash(
        hash_label::CRDT_PEER,
        &PeerContext {
            resource,
            certificate,
        },
    );
    u64::from_be_bytes(value.0[..8].try_into().expect("eight bytes"))
}

impl Encode for WorkspaceEpoch {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        writer.u64(self.epoch);
    }
}

impl Decode for WorkspaceEpoch {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            epoch: reader.u64()?,
        })
    }
}

impl Encode for ResourceVersion {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.resource.encode(writer);
        writer.u64(self.version);
    }
}

impl Decode for ResourceVersion {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            resource: Id::decode(reader)?,
            version: reader.u64()?,
        })
    }
}

impl Encode for LinkId {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.link.encode(writer);
    }
}

impl Decode for LinkId {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            link: Id::decode(reader)?,
        })
    }
}
