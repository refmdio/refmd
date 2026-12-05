//! Acceptance of invitations (sync, section 11.3; authorization, section 7).

use super::AcceptError;
use super::signer::{Context, Directory, Principal};
use crate::authorization::Permission;
use crate::sync::{Invitation, invitation_email};
use crate::wire::label::signature as label;
use crate::wire::ops::verify_signed;
use crate::wire::{Id, Timestamp};

/// How long, in milliseconds, an invitation can be acted on after it was
/// signed: thirty days.
pub const INVITATION_LIFETIME: u64 = 30 * 24 * 60 * 60 * 1000;

/// How far, in milliseconds, an invitation's creation time may be ahead of the
/// evaluator's clock.
pub const INVITATION_CLOCK_SKEW: u64 = 5 * 60 * 1000;

/// An accepted invitation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcceptedInvitationGrant {
    /// The account of the member who invited.
    pub inviter: Id,
    /// The role the invitee receives.
    pub role: Id,
}

impl<D: Directory> Context<'_, D> {
    /// Evaluates an invitation of `email` at time `now`. The signer is a
    /// device whose certificate is valid in the referenced state and still
    /// valid in the latest verified state of its account log; in the latest
    /// authorization state its account holds `manage_members`, within the
    /// scope of a restricted device, and may assign the role; the workspace is
    /// not deleted; the invitation names `email`; and it was signed no more
    /// than [`INVITATION_LIFETIME`] before `now` and no more than
    /// [`INVITATION_CLOCK_SKEW`] after it.
    pub fn accept_invitation(
        &self,
        invitation: &Invitation,
        email: &str,
        now: Timestamp,
    ) -> Result<AcceptedInvitationGrant, AcceptError> {
        let content = &invitation.tbs;
        self.check_workspace(content.workspace)?;
        if content.email != invitation_email(email) {
            return Err(AcceptError::Invalid);
        }
        if content.created > now.saturating_add(INVITATION_CLOCK_SKEW)
            || now.saturating_sub(content.created) > INVITATION_LIFETIME
        {
            return Err(AcceptError::Expired);
        }
        let signer = self.signer(&content.signer)?;
        let Principal::Account(account) = signer.principal else {
            return Err(AcceptError::Forbidden);
        };
        if !self.still_valid(&signer) {
            return Err(AcceptError::InvalidSigner);
        }
        let latest = self.latest();
        if latest.is_deleted() {
            return Err(AcceptError::Deleted);
        }
        let permissions = signer.permissions(latest, None);
        let owner = signer.is_full_device()
            && latest
                .members()
                .get(&account)
                .is_some_and(|member| member.role == Id::OWNER_ROLE);
        if !permissions.contains(Permission::ManageMembers)
            || !latest.assignable(content.role, permissions, owner)
        {
            return Err(AcceptError::Forbidden);
        }
        verify_signed(signer.signing_key, label::INVITATION, invitation)
            .map_err(|_| AcceptError::InvalidSignature)?;
        Ok(AcceptedInvitationGrant {
            inviter: account,
            role: content.role,
        })
    }
}
