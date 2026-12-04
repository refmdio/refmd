//! Signed requests for the operations the server enforces (sync, section 8.4;
//! wire format, section 8.8): moving a resource to the trash, restoring it,
//! purging it, and publishing or withdrawing a publication.

use crate::suite::signature;
use crate::wire::label::signature as label;
use crate::wire::ops::signed;
use crate::wire::{
    Decode, Encode, Error, Hash, Id, Reader, Signed, Signer, Timestamp, Writer, encode,
};

/// `ServerOperation`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ServerOperation {
    Trash,
    Restore,
    Purge,
    Publish,
    Withdraw,
}

/// `ServerRequestContent`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerRequestContent {
    pub workspace: Id,
    pub resource: Id,
    pub operation: ServerOperation,
    /// When the request was signed, in milliseconds since the Unix epoch.
    pub created: Timestamp,
    /// For `publish`, the SHA-384 hash of the published Markdown text;
    /// otherwise zero.
    pub content: Hash,
    pub signer: Signer,
}

/// `ServerRequest`.
pub type ServerRequest = Signed<ServerRequestContent>;

impl ServerRequestContent {
    /// Signs the request with the device's signing key.
    pub fn sign(self, device_key: &signature::SigningKey) -> Result<ServerRequest, Error> {
        signed(device_key, label::SERVER_REQUEST, self)
    }
}

/// The SHA-384 hash of a request's content, by which the server recognizes a
/// request it has already performed. The signature is left out, so that a
/// request is recognized however its signature is encoded.
pub fn server_request_hash(request: &ServerRequest) -> Hash {
    Hash(crate::suite::hash::sha384(&[&encode(&request.tbs)]))
}

/// The SHA-384 hash of a publication's Markdown text, for `content`.
pub fn publication_hash(markdown: &[u8]) -> Hash {
    Hash(crate::suite::hash::sha384(&[markdown]))
}

impl Encode for ServerOperation {
    fn encode(&self, writer: &mut Writer) {
        writer.u16(match self {
            Self::Trash => 1,
            Self::Restore => 2,
            Self::Purge => 3,
            Self::Publish => 4,
            Self::Withdraw => 5,
        });
    }
}

impl Decode for ServerOperation {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        match reader.u16()? {
            1 => Ok(Self::Trash),
            2 => Ok(Self::Restore),
            3 => Ok(Self::Purge),
            4 => Ok(Self::Publish),
            5 => Ok(Self::Withdraw),
            other => Err(Error::InvalidEnumeration(other)),
        }
    }
}

impl Encode for ServerRequestContent {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.resource.encode(writer);
        self.operation.encode(writer);
        writer.u64(self.created);
        self.content.encode(writer);
        self.signer.encode(writer);
    }
}

impl Decode for ServerRequestContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            resource: Id::decode(reader)?,
            operation: ServerOperation::decode(reader)?,
            created: reader.u64()?,
            content: Hash::decode(reader)?,
            signer: Signer::decode(reader)?,
        })
    }
}
