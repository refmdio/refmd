//! Member names (key hierarchy, section 6.9; wire format, section 8.10): the
//! address a member was added with, which the entry that adds it attests,
//! and the name a member publishes for itself, both encrypted under the
//! workspace metadata key.

use crate::authorization::EncryptedMetadata;
use crate::keys::WorkspaceEpoch;
use crate::suite::signature;
use crate::wire::label::signature as label;
use crate::wire::ops::signed;
use crate::wire::{Decode, Encode, Error, Id, Reader, Signed, Signer, Writer};

/// The longest member name, in bytes.
pub const MEMBER_NAME: usize = 128;

/// `MemberNameContext`, which binds an encrypted address or name to its
/// member and epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemberNameContext {
    pub epoch: WorkspaceEpoch,
    pub account: Id,
}

/// `MemberProfileContent`, the name a member publishes in a workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberProfileContent {
    pub workspace: Id,
    pub signer: Signer,
    /// Increases with each name the member publishes; the highest wins.
    pub revision: u64,
    /// Encrypt(workspace metadata key of `name.epoch`, `refmd.v1.member-name`,
    /// `MemberNameContext`, UTF-8 name of at most 128 bytes).
    pub name: EncryptedMetadata,
}

/// `MemberProfile`, signed by a full device of the member.
pub type MemberProfile = Signed<MemberProfileContent>;

impl MemberProfileContent {
    /// Signs the profile with the device's signing key.
    pub fn sign(self, device_key: &signature::SigningKey) -> Result<MemberProfile, Error> {
        signed(device_key, label::MEMBER_PROFILE, self)
    }
}

impl Encode for MemberNameContext {
    fn encode(&self, writer: &mut Writer) {
        self.epoch.encode(writer);
        self.account.encode(writer);
    }
}

impl Decode for MemberNameContext {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            epoch: WorkspaceEpoch::decode(reader)?,
            account: Id::decode(reader)?,
        })
    }
}

impl Encode for MemberProfileContent {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.signer.encode(writer);
        writer.u64(self.revision);
        self.name.encode(writer);
    }
}

impl Decode for MemberProfileContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            signer: Signer::decode(reader)?,
            revision: reader.u64()?,
            name: EncryptedMetadata::decode(reader)?,
        })
    }
}
