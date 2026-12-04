//! The content header (wire format, section 8.1).

use crate::keys::ResourceVersion;
use crate::wire::{Decode, Encode, Error, Id, Reader, Signer, Writer};

/// `ContentHeader`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContentHeader {
    pub workspace: Id,
    pub resource: Id,
    pub key_version: u64,
    pub signer: Signer,
    /// Per sender and resource, starting at 0, shared by all structures with a
    /// content header.
    pub sequence: u64,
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
        self.signer.encode(writer);
        writer.u64(self.sequence);
    }
}

impl Decode for ContentHeader {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            resource: Id::decode(reader)?,
            key_version: reader.u64()?,
            signer: Signer::decode(reader)?,
            sequence: reader.u64()?,
        })
    }
}
