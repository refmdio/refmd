//! Acceptance of requests for operations the server enforces (authorization,
//! section 2; sync, section 8.4).

use super::AcceptError;
use super::signer::{Context, Directory, Principal};
use crate::authorization::Permission;
use crate::sync::{ServerOperation, ServerRequest};
use crate::wire::label::signature as label;
use crate::wire::ops::verify_signed;
use crate::wire::{Id, Timestamp};

/// How far, in milliseconds, a request's creation time may be from the
/// server's clock.
pub const SERVER_REQUEST_WINDOW: u64 = 5 * 60 * 1000;

/// The permission an operation requires.
pub fn server_operation_permission(operation: ServerOperation) -> Permission {
    match operation {
        ServerOperation::Trash | ServerOperation::Restore => Permission::Delete,
        ServerOperation::Purge => Permission::Purge,
        ServerOperation::Publish | ServerOperation::Withdraw => Permission::Publish,
    }
}

impl<D: Directory> Context<'_, D> {
    /// Evaluates a request at the server's time `now`, and returns the account
    /// it acts for. The signer is a device whose certificate is valid in the
    /// referenced state and still valid in the latest verified state of its
    /// account log; its account holds the operation's permission for the
    /// resource in the latest authorization state, within the scope of a
    /// restricted device; the request was created within
    /// [`SERVER_REQUEST_WINDOW`] of `now`; and `content` is the publication's
    /// hash for `publish` and zero otherwise. The server keeps the hashes of
    /// performed requests for the window to refuse replays.
    pub fn accept_server_request(
        &self,
        request: &ServerRequest,
        now: Timestamp,
    ) -> Result<Id, AcceptError> {
        let content = &request.tbs;
        self.check_workspace(content.workspace)?;
        if (content.operation == ServerOperation::Publish) == content.content.is_zero() {
            return Err(AcceptError::Invalid);
        }
        if now.abs_diff(content.created) > SERVER_REQUEST_WINDOW {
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
        let permission = server_operation_permission(content.operation);
        if !signer
            .permissions(latest, Some(content.resource))
            .contains(permission)
        {
            return Err(AcceptError::Forbidden);
        }
        verify_signed(signer.signing_key, label::SERVER_REQUEST, request)
            .map_err(|_| AcceptError::InvalidSignature)?;
        Ok(account)
    }
}
