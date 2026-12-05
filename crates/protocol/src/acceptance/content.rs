//! Acceptance of content changes (authorization, section 7, "Content
//! changes").

use super::AcceptError;
use super::keys::ResourceKeyVersions;
use super::signer::{Context, Directory, Principal, ValidSigner};
use crate::authorization::{Permission, WorkspaceState};
use crate::content::{
    AttachmentManifest, CommentEvent, CommentEventType, ContentHeader, PresenceMessage, Snapshot,
    UpdateBatch,
};
use crate::wire::label::{SignatureLabel, signature as label};
use crate::wire::ops::verify_signed;
use crate::wire::{Encode, Signed};

/// Whether `snapshot` covers the change with `header`.
pub fn covers(snapshot: &Snapshot, header: &ContentHeader) -> bool {
    snapshot.tbs.covers.iter().any(|coverage| {
        coverage.sender_certificate == header.signer.certificate
            && coverage.last_sequence >= header.sequence
    })
}

impl<D: Directory> Context<'_, D> {
    /// Evaluates rules 1 to 4 for a content change of the resource of `keys`
    /// that requires `permission`. `base` is the resource's base snapshot.
    fn accept_change<T: Encode>(
        &self,
        header: &ContentHeader,
        permission: Permission,
        keys: &ResourceKeyVersions,
        base: Option<&Snapshot>,
        signed: &Signed<T>,
        label: SignatureLabel,
    ) -> Result<ValidSigner<'_>, AcceptError> {
        self.check_workspace(header.workspace)?;
        if header.resource != keys.resource {
            return Err(AcceptError::Invalid);
        }
        // Rule 1.
        let signer = self.signer(&header.signer)?;
        // Rule 2.
        if !signer
            .permissions(signer.state, Some(header.resource))
            .contains(permission)
        {
            return Err(AcceptError::Forbidden);
        }
        // Rule 3, and for guests the scope of their link.
        let current = keys
            .current_at(header.signer.authorization.sequence)
            .ok_or(AcceptError::Pending)?;
        if current.version != header.key_version {
            return Err(AcceptError::WrongKeyVersion);
        }
        if let Principal::Guest { link, .. } = signer.principal
            && !keys.is_wrapped_for(link, header.key_version)
        {
            return Err(AcceptError::Forbidden);
        }
        verify_signed(signer.signing_key, label, signed)
            .map_err(|_| AcceptError::InvalidSignature)?;
        // Rule 4.
        let covered = base.is_some_and(|base| covers(base, header));
        if !covered
            && !(signer
                .permissions(self.latest(), Some(header.resource))
                .contains(permission)
                && self.device_still_active(&signer))
        {
            return Err(AcceptError::Discarded);
        }
        Ok(signer)
    }

    /// Evaluates an update batch.
    pub fn accept_update_batch(
        &self,
        batch: &UpdateBatch,
        keys: &ResourceKeyVersions,
        base: Option<&Snapshot>,
    ) -> Result<ValidSigner<'_>, AcceptError> {
        check_sender(&batch.tbs.header, &batch.tbs.ciphertext.sender_certificate)?;
        self.accept_change(
            &batch.tbs.header,
            Permission::Edit,
            keys,
            base,
            batch,
            label::UPDATE_BATCH,
        )
    }

    /// Evaluates an attachment manifest.
    pub fn accept_attachment(
        &self,
        manifest: &AttachmentManifest,
        keys: &ResourceKeyVersions,
        base: Option<&Snapshot>,
    ) -> Result<ValidSigner<'_>, AcceptError> {
        self.accept_change(
            &manifest.tbs.header,
            Permission::Edit,
            keys,
            base,
            manifest,
            label::ATTACHMENT,
        )
    }

    /// Evaluates a comment event. `author` is the principal that posted the
    /// comment the event acts on, for every type but `post`.
    pub fn accept_comment_event(
        &self,
        event: &CommentEvent,
        author: Option<Principal>,
        keys: &ResourceKeyVersions,
        base: Option<&Snapshot>,
    ) -> Result<ValidSigner<'_>, AcceptError> {
        let content = &event.tbs;
        check_sender(&content.header, &content.body.sender_certificate)?;
        let signer = self.accept_change(
            &content.header,
            Permission::Comment,
            keys,
            base,
            event,
            label::COMMENT_EVENT,
        )?;
        match content.kind {
            CommentEventType::Post => Ok(signer),
            CommentEventType::Resolve | CommentEventType::Reopen => {
                author.ok_or(AcceptError::Pending)?;
                Ok(signer)
            }
            CommentEventType::Edit | CommentEventType::Delete => {
                let author = author.ok_or(AcceptError::Pending)?;
                let own = author == signer.principal;
                let manages = content.kind == CommentEventType::Delete
                    && signer
                        .permissions(signer.state, Some(content.header.resource))
                        .contains(Permission::ManageComments);
                if own || manages {
                    Ok(signer)
                } else {
                    Err(AcceptError::Forbidden)
                }
            }
        }
    }

    /// Evaluates a snapshot as a content change other than the base.
    pub fn accept_snapshot(
        &self,
        snapshot: &Snapshot,
        keys: &ResourceKeyVersions,
        base: Option<&Snapshot>,
    ) -> Result<ValidSigner<'_>, AcceptError> {
        check_sender(
            &snapshot.tbs.header,
            &snapshot.tbs.ciphertext.sender_certificate,
        )?;
        self.accept_change(
            &snapshot.tbs.header,
            Permission::Edit,
            keys,
            base,
            snapshot,
            label::SNAPSHOT,
        )
    }

    /// Chooses the base snapshot of a resource: among snapshots that satisfy
    /// rules 1 to 4 without being covered, the one with the greatest
    /// referenced sequence, then the smaller signer certificate hash, then the
    /// greater header sequence.
    pub fn base_snapshot<'s>(
        &self,
        snapshots: &'s [Snapshot],
        keys: &ResourceKeyVersions,
    ) -> Option<&'s Snapshot> {
        snapshots
            .iter()
            .filter(|snapshot| self.accept_snapshot(snapshot, keys, None).is_ok())
            .max_by(|left, right| {
                let (left, right) = (&left.tbs.header, &right.tbs.header);
                left.signer
                    .authorization
                    .sequence
                    .cmp(&right.signer.authorization.sequence)
                    .then_with(|| right.signer.certificate.cmp(&left.signer.certificate))
                    .then_with(|| left.sequence.cmp(&right.sequence))
            })
    }
}

/// Evaluates a presence message: it is accepted only under the resource's
/// current key version in the latest verified state. Its claimed sender is not
/// authenticated (threat model, N14).
pub fn accept_presence(
    message: &PresenceMessage,
    keys: &ResourceKeyVersions,
    latest: &WorkspaceState,
) -> Result<(), AcceptError> {
    if message.context.resource != keys.resource || message.context.workspace != latest.workspace()
    {
        return Err(AcceptError::Invalid);
    }
    match keys.current_at(latest.sequence()) {
        Some(current) if current.version == message.context.key_version => Ok(()),
        Some(_) => Err(AcceptError::WrongKeyVersion),
        None => Err(AcceptError::Pending),
    }
}

/// The sender of the ciphertext inside a signed structure is its signer.
fn check_sender(header: &ContentHeader, sender: &crate::wire::Hash) -> Result<(), AcceptError> {
    if *sender == header.signer.certificate {
        Ok(())
    } else {
        Err(AcceptError::Invalid)
    }
}
