//! The content header (wire format, section 8.1).

use crate::keys::ResourceVersion;
use crate::wire::{AuthorizationRef, Decode, Encode, Error, Hash, Id, Reader, Writer};

/// `ContentHeader`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContentHeader {
    pub workspace: Id,
    pub resource: Id,
    pub key_version: u64,
    pub sender_certificate: Hash,
    /// Per sender and resource, starting at 0, shared by all structures with a
    /// content header.
    pub sequence: u64,
    pub authorization: AuthorizationRef,
}

impl ContentHeader {
    /// The `ResourceVersion` whose derived keys encrypt the content.
    pub fn resource_version(&self) -> ResourceVersion {
        ResourceVersion {
            workspace: self.workspace,
            resource: self.resource,
            version: self.key_version,
        }
    }
}

impl Encode for ContentHeader {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.resource.encode(writer);
        writer.u64(self.key_version);
        self.sender_certificate.encode(writer);
        writer.u64(self.sequence);
        self.authorization.encode(writer);
    }
}

impl Decode for ContentHeader {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            resource: Id::decode(reader)?,
            key_version: reader.u64()?,
            sender_certificate: Hash::decode(reader)?,
            sequence: reader.u64()?,
            authorization: AuthorizationRef::decode(reader)?,
        })
    }
}
