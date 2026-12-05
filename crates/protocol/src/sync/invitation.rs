//! Invitations of email addresses to a workspace (sync, section 11.3; wire
//! format, section 8.9).
//!
//! A member who may add members signs, with a device, the address it invites
//! and the role the invitee receives. The server holds the invitation until
//! the address belongs to an account, and any device of a member who may add
//! members then adds that account with the signed role. The server can choose
//! which account an address belongs to (threat model, N8), but it cannot
//! invite anyone or choose the role.

use crate::suite::signature;
use crate::wire::label::signature as label;
use crate::wire::ops::signed;
use crate::wire::{Decode, Encode, Error, Id, Reader, Signed, Signer, Timestamp, Writer};

/// The longest email address, in bytes.
pub const MAX_EMAIL: u64 = 320;

/// `InvitationContent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvitationContent {
    pub workspace: Id,
    /// The invited address, trimmed and in lowercase.
    pub email: Vec<u8>,
    /// The role the invitee receives.
    pub role: Id,
    /// When the invitation was signed, in milliseconds since the Unix epoch.
    pub created: Timestamp,
    pub signer: Signer,
}

/// `Invitation`.
pub type Invitation = Signed<InvitationContent>;

/// An email address as invitations carry it: trimmed and in lowercase.
pub fn invitation_email(email: &str) -> Vec<u8> {
    email.trim().to_lowercase().into_bytes()
}

impl InvitationContent {
    /// Signs the invitation with the device's signing key.
    pub fn sign(self, device_key: &signature::SigningKey) -> Result<Invitation, Error> {
        signed(device_key, label::INVITATION, self)
    }
}

impl Encode for InvitationContent {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        writer.opaque(MAX_EMAIL, &self.email);
        self.role.encode(writer);
        writer.u64(self.created);
        self.signer.encode(writer);
    }
}

impl Decode for InvitationContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            email: reader.opaque(1, MAX_EMAIL)?.to_vec(),
            role: Id::decode(reader)?,
            created: reader.u64()?,
            signer: Signer::decode(reader)?,
        })
    }
}
