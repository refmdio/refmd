//! Acceptance of key records and deliveries (authorization, section 7, "Keys
//! and other signed structures"; section 8).

use std::collections::{BTreeMap, BTreeSet};

use super::AcceptError;
use super::signer::{Context, Directory, Principal, SignerKind, ValidSigner};
use crate::account::DeviceKind;
use crate::authorization::{Accounts, Permission, WorkspaceState};
use crate::content::{
    AuditEntry, CommentBody, CommentEvent, CommentEventType, Notification, NotificationBody,
    NotificationType, notification_excerpt,
};
use crate::keys::{
    AuditKeyDelivery, GuestCertificate, GuestKeyDelivery, GuestProfile, LinkKeys, ResourceKeyBatch,
    ResourceKeyExcerpt, ResourceKeyItem, ResourceKeys, ScopedKeysDelivery, WorkspaceKeyDelivery,
    verify_link_keys,
};
use crate::wire::label::signature as label;
use crate::wire::ops::verify_signed;
use crate::wire::{Hash, Id, KemPublicKey};

/// An accepted version of a resource key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyVersion {
    pub version: u64,
    /// The sequence number of the authorization state the item's batch refers
    /// to.
    pub authorization: u64,
    pub epoch: u64,
    pub key_check: Hash,
}

/// The accepted key versions of a resource and the links whose link key
/// items cover it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceKeyVersions {
    pub resource: Id,
    pub versions: Vec<KeyVersion>,
    /// For each link, the key versions wrapped for it by accepted link keys.
    pub links: BTreeMap<Id, BTreeSet<u64>>,
}

/// A resource key item whose batch has been verified: its inclusion in the
/// batch and the batch's signer, epoch, and signature.
#[derive(Clone, Copy, Debug)]
pub struct VerifiedItem<'a> {
    batch: &'a ResourceKeyBatch,
    item: &'a ResourceKeyItem,
}

impl<'a> VerifiedItem<'a> {
    /// An item from a batch that was verified when it was admitted.
    pub(crate) fn trusted(batch: &'a ResourceKeyBatch, item: &'a ResourceKeyItem) -> Self {
        Self { batch, item }
    }

    pub fn batch(&self) -> &'a ResourceKeyBatch {
        self.batch
    }

    pub fn item(&self) -> &'a ResourceKeyItem {
        self.item
    }
}

impl ResourceKeyVersions {
    /// The current version in the state with sequence number `sequence`: the
    /// highest version whose item refers to that state or an earlier one.
    pub fn current_at(&self, sequence: u64) -> Option<&KeyVersion> {
        self.versions
            .iter()
            .rev()
            .find(|version| version.authorization <= sequence)
    }

    /// The accepted version `version`.
    pub fn version(&self, version: u64) -> Option<&KeyVersion> {
        self.versions.get(usize::try_from(version).ok()?)
    }

    /// Whether the resource needs a new key version in `state`: the item of
    /// its current version refers to a state earlier than the latest member
    /// removal, the latest workspace key replacement with the reason
    /// `device_revoked`, or the latest revocation of a link that covers it
    /// (authorization, section 8).
    pub fn needs_new_version(&self, state: &WorkspaceState) -> bool {
        let Some(current) = self.current_at(state.sequence()) else {
            return false;
        };
        let earlier = |sequence: Option<u64>| {
            sequence.is_some_and(|sequence| current.authorization < sequence)
        };
        earlier(state.last_removal())
            || earlier(state.last_device_revoked_replacement())
            || self
                .links
                .keys()
                .any(|link| earlier(state.links().get(link).and_then(|link| link.revoked_at)))
    }

    /// Whether accepted link keys of `link` wrap `version`.
    pub fn is_wrapped_for(&self, link: Id, version: u64) -> bool {
        self.links
            .get(&link)
            .is_some_and(|versions| versions.contains(&version))
    }
}

impl<D: Directory> Context<'_, D> {
    /// Evaluates the signer and epoch of a batch header in the referenced
    /// state.
    fn batch_signer(&self, batch: &ResourceKeyBatch) -> Result<ValidSigner<'_>, AcceptError> {
        let content = &batch.tbs;
        self.check_workspace(content.workspace)?;
        let signer = self.signer(&content.signer)?;
        if content.epoch != signer.state.epoch() {
            return Err(AcceptError::WrongKeyVersion);
        }
        Ok(signer)
    }

    /// Verifies a resource key batch with all its items: its signer and epoch
    /// in the referenced state, its structure, and its signature. The items
    /// are then evaluated per resource with [`Context::accept_resource_keys`].
    pub fn accept_resource_key_batch<'k>(
        &self,
        keys: &'k ResourceKeys,
    ) -> Result<Vec<VerifiedItem<'k>>, AcceptError> {
        let signer = self.batch_signer(&keys.batch)?;
        keys.check_structure().map_err(|_| AcceptError::Invalid)?;
        verify_signed(signer.signing_key, label::RESOURCE_KEY, &keys.batch)
            .map_err(|_| AcceptError::InvalidSignature)?;
        Ok(keys
            .items
            .iter()
            .map(|item| VerifiedItem {
                batch: &keys.batch,
                item,
            })
            .collect())
    }

    /// Verifies one item of a resource key batch through its inclusion proof.
    pub fn accept_resource_key_excerpt<'k>(
        &self,
        excerpt: &'k ResourceKeyExcerpt,
    ) -> Result<VerifiedItem<'k>, AcceptError> {
        let signer = self.batch_signer(&excerpt.batch)?;
        excerpt
            .check_structure()
            .map_err(|_| AcceptError::Invalid)?;
        verify_signed(signer.signing_key, label::RESOURCE_KEY, &excerpt.batch)
            .map_err(|_| AcceptError::InvalidSignature)?;
        Ok(VerifiedItem {
            batch: &excerpt.batch,
            item: &excerpt.item,
        })
    }

    /// Evaluates link keys: their signer is a member, and the link exists and
    /// is not revoked, in the referenced state; a restricted device wraps only
    /// keys of resources for which its scope grants `edit`. The wrapped keys
    /// are checked by the guests that unwrap them.
    pub fn accept_link_keys(&self, record: &LinkKeys) -> Result<ValidSigner<'_>, AcceptError> {
        let content = &record.tbs;
        self.check_workspace(content.workspace)?;
        let signer = self.signer(&content.signer)?;
        let state = signer.state;
        let allowed = match signer.kind {
            SignerKind::FullDevice => signer.is_member(state),
            SignerKind::RestrictedDevice(_) => {
                signer.is_member(state)
                    && content.items.iter().all(|item| {
                        signer
                            .permissions(state, Some(item.resource))
                            .contains(Permission::Edit)
                    })
            }
            SignerKind::Guest => false,
        };
        if !allowed {
            return Err(AcceptError::Forbidden);
        }
        if !signer
            .state
            .links()
            .get(&content.link)
            .is_some_and(|link| !link.revoked())
        {
            return Err(AcceptError::Forbidden);
        }
        verify_link_keys(record, signer.signing_key).map_err(|error| match error {
            crate::wire::Error::InvalidValue => AcceptError::Invalid,
            _ => AcceptError::InvalidSignature,
        })?;
        Ok(signer)
    }

    /// Evaluates the verified key items of a resource, in version order, and
    /// the link keys that cover it. Rejected link keys are ignored; the first
    /// rejected item ends the evaluation with its index and reason, together
    /// with the versions accepted before it.
    #[cfg(test)]
    pub fn accept_resource_keys(
        &self,
        resource: Id,
        items: &[VerifiedItem<'_>],
        link_keys: &[LinkKeys],
    ) -> Result<ResourceKeyVersions, (ResourceKeyVersions, usize, AcceptError)> {
        let mut links: BTreeMap<Id, BTreeSet<u64>> = BTreeMap::new();
        for record in link_keys {
            if record
                .tbs
                .items
                .iter()
                .any(|item| item.resource == resource)
                && self.accept_link_keys(record).is_ok()
            {
                let versions = record
                    .tbs
                    .items
                    .iter()
                    .filter(|item| item.resource == resource)
                    .map(|item| item.version);
                links.entry(record.tbs.link).or_default().extend(versions);
            }
        }
        self.accept_resource_key_items(resource, items, links)
    }

    /// Evaluates the verified key items of a resource, in version order, given
    /// the key versions that accepted link keys wrap for each link. A holder
    /// that accepts each link key record once, when it is admitted, uses this
    /// instead of [`Context::accept_resource_keys`].
    pub fn accept_resource_key_items(
        &self,
        resource: Id,
        items: &[VerifiedItem<'_>],
        links: BTreeMap<Id, BTreeSet<u64>>,
    ) -> Result<ResourceKeyVersions, (ResourceKeyVersions, usize, AcceptError)> {
        let mut keys = ResourceKeyVersions {
            resource,
            versions: Vec::new(),
            links,
        };
        for (index, item) in items.iter().enumerate() {
            match self.accept_resource_key(&keys, item) {
                Ok(version) => keys.versions.push(version),
                Err(error) => return Err((keys, index, error)),
            }
        }
        Ok(keys)
    }

    /// Evaluates the next verified item of a resource.
    fn accept_resource_key(
        &self,
        keys: &ResourceKeyVersions,
        verified: &VerifiedItem<'_>,
    ) -> Result<KeyVersion, AcceptError> {
        let (batch, item) = (&verified.batch.tbs, verified.item);
        if item.resource != keys.resource {
            return Err(AcceptError::Invalid);
        }
        let expected = keys.versions.len() as u64;
        if item.version < expected {
            return Err(AcceptError::Conflict);
        }
        if item.version > expected {
            return Err(AcceptError::Pending);
        }
        let signer = self.signer(&batch.signer)?;
        let state = signer.state;
        let sequence = batch.signer.authorization.sequence;
        if keys
            .versions
            .last()
            .is_some_and(|previous| sequence < previous.authorization)
        {
            return Err(AcceptError::Invalid);
        }
        // Resource keys are wrapped under the workspace key, which guests
        // never hold: only members create versions. A full device creates
        // any version with `edit`, and the next version of a resource that
        // needs one (section 8) as any member; a restricted device creates
        // only the first version of a resource within its scope, because it
        // cannot replace keys (authorization, section 6).
        let edits = signer
            .permissions(state, Some(keys.resource))
            .contains(Permission::Edit);
        let allowed = signer.is_member(state)
            && match signer.kind {
                SignerKind::FullDevice => edits || keys.needs_new_version(state),
                SignerKind::RestrictedDevice(_) => item.version == 0 && edits,
                SignerKind::Guest => false,
            };
        if !allowed {
            return Err(AcceptError::Forbidden);
        }
        Ok(KeyVersion {
            version: item.version,
            authorization: sequence,
            epoch: batch.epoch,
            key_check: item.key_check,
        })
    }

    /// Evaluates a workspace key delivery and returns the key check of its
    /// epoch, against which the recipient checks the delivered key.
    pub fn accept_workspace_key_delivery(
        &self,
        delivery: &WorkspaceKeyDelivery,
    ) -> Result<Hash, AcceptError> {
        let content = &delivery.tbs;
        self.check_workspace(content.context.workspace)?;
        let signer = self.signer(&content.signer)?;
        let state = signer.state;
        if !signer.is_member_full_device(state)
            || !state
                .members()
                .contains_key(&content.context.recipient_account)
        {
            return Err(AcceptError::Forbidden);
        }
        let check = *state
            .epoch_key_check(content.context.epoch)
            .ok_or(AcceptError::WrongKeyVersion)?;
        verify_signed(signer.signing_key, label::WORKSPACE_KEY, delivery)
            .map_err(|_| AcceptError::InvalidSignature)?;
        Ok(check)
    }

    /// Evaluates a guest key delivery: its sender is a member, the link is
    /// not revoked, and the guest certificate belongs to the link. The guest
    /// checks each delivered key with [`crate::keys::open_guest_keys`].
    pub fn accept_guest_key_delivery(
        &self,
        delivery: &GuestKeyDelivery,
    ) -> Result<ValidSigner<'_>, AcceptError> {
        let content = &delivery.tbs;
        let context = &content.context;
        self.check_workspace(context.workspace)?;
        let signer = self.signer(&content.signer)?;
        let state = signer.state;
        if !signer.is_member_full_device(state)
            || !state
                .links()
                .get(&context.link)
                .is_some_and(|link| !link.revoked())
        {
            return Err(AcceptError::Forbidden);
        }
        let guest = self
            .directory
            .guest_certificate(&context.guest_certificate)
            .ok_or(AcceptError::Pending)?;
        if guest.tbs.link != context.link || guest.tbs.workspace != context.workspace {
            return Err(AcceptError::Invalid);
        }
        verify_signed(signer.signing_key, label::GUEST_KEY, delivery)
            .map_err(|_| AcceptError::InvalidSignature)?;
        Ok(signer)
    }

    /// Evaluates an audit key delivery and returns the audit key recorded
    /// for its generation, which the delivered seed must generate.
    pub fn accept_audit_key_delivery(
        &self,
        delivery: &AuditKeyDelivery,
    ) -> Result<&KemPublicKey, AcceptError> {
        let content = &delivery.tbs;
        self.check_workspace(content.context.workspace)?;
        let signer = self.signer(&content.signer)?;
        let state = signer.state;
        let recipient_holds = state
            .member_permissions(&content.context.recipient_account)
            .is_some_and(|permissions| permissions.contains(Permission::ViewAudit));
        if !signer.is_member_full_device(state)
            || !signer
                .permissions(state, None)
                .contains(Permission::ViewAudit)
            || !recipient_holds
        {
            return Err(AcceptError::Forbidden);
        }
        let recorded = state
            .audit_key_of(content.context.audit_generation)
            .ok_or(AcceptError::WrongKeyVersion)?;
        verify_signed(signer.signing_key, label::AUDIT_KEY, delivery)
            .map_err(|_| AcceptError::InvalidSignature)?;
        Ok(recorded)
    }

    /// Evaluates an audit entry: its signer is a member or a guest, and its
    /// generation is the current one, in the referenced state.
    pub fn accept_audit_entry(&self, entry: &AuditEntry) -> Result<ValidSigner<'_>, AcceptError> {
        let context = &entry.tbs.context;
        self.check_workspace(context.workspace)?;
        let signer = self.signer(&context.signer)?;
        if !signer.is_principal(signer.state) || !signer.in_scope(signer.state) {
            return Err(AcceptError::Forbidden);
        }
        if signer.state.audit_key().map(|(generation, _)| generation)
            != Some(context.audit_generation)
        {
            return Err(AcceptError::WrongKeyVersion);
        }
        verify_signed(signer.signing_key, label::AUDIT_ENTRY, entry)
            .map_err(|_| AcceptError::InvalidSignature)?;
        Ok(signer)
    }

    /// Evaluates a notification: its sender's principal and its recipient
    /// are principals of the workspace in the referenced state.
    pub fn accept_notification(
        &self,
        notification: &Notification,
    ) -> Result<ValidSigner<'_>, AcceptError> {
        let context = &notification.tbs.context;
        self.check_workspace(context.workspace)?;
        let signer = self.signer(&context.signer)?;
        if !signer.is_principal(signer.state)
            || !signer.in_scope(signer.state)
            || !signer
                .state
                .members()
                .contains_key(&context.recipient_account)
        {
            return Err(AcceptError::Forbidden);
        }
        verify_signed(signer.signing_key, label::NOTIFICATION, notification)
            .map_err(|_| AcceptError::InvalidSignature)?;
        Ok(signer)
    }
}

/// The `post` event of the comment a mention or reply names, as its
/// recipient accepted and opened it.
#[derive(Clone, Copy, Debug)]
pub struct OpenedComment<'a> {
    pub event: &'a CommentEvent,
    pub body: &'a CommentBody,
}

impl<D: Directory> Context<'_, D> {
    /// Evaluates the body of an accepted notification once its recipient has
    /// opened it (key hierarchy, section 6.7). The body names the
    /// notification's workspace. A mention or a reply names a comment, and its
    /// sender holds `comment` for the resource in the referenced state; a
    /// guest's resource is one its link's key items cover, which `keys`, the
    /// resource's accepted versions, tell. `comment` is the `post` event of
    /// the named comment, which the recipient has accepted and opened: it is
    /// in the same resource, its signer's principal is the notification's
    /// sender, and the body's excerpt is [`notification_excerpt`] of its text.
    /// Without it the notification is `Pending`. A share names the workspace
    /// itself as its resource and no comment, and its sender is a member
    /// holding `manage_members`.
    pub fn accept_notification_body(
        &self,
        notification: &Notification,
        body: &NotificationBody,
        keys: Option<&ResourceKeyVersions>,
        comment: Option<OpenedComment<'_>>,
    ) -> Result<(), AcceptError> {
        let context = &notification.tbs.context;
        if body.workspace != context.workspace {
            return Err(AcceptError::Invalid);
        }
        let signer = self.signer(&context.signer)?;
        let state = signer.state;
        match body.kind {
            NotificationType::Share => {
                if body.resource != context.workspace || body.comment.is_some() {
                    return Err(AcceptError::Invalid);
                }
                if !signer.is_member(state)
                    || !signer
                        .permissions(state, None)
                        .contains(Permission::ManageMembers)
                {
                    return Err(AcceptError::Forbidden);
                }
            }
            NotificationType::Mention | NotificationType::Reply => {
                if body.comment.is_none() {
                    return Err(AcceptError::Invalid);
                }
                if !signer
                    .permissions(state, Some(body.resource))
                    .contains(Permission::Comment)
                {
                    return Err(AcceptError::Forbidden);
                }
                if let Principal::Guest { link, .. } = signer.principal {
                    let keys = keys.ok_or(AcceptError::Pending)?;
                    if keys.resource != body.resource || !keys.links.contains_key(&link) {
                        return Err(AcceptError::Forbidden);
                    }
                }
                let opened = comment.ok_or(AcceptError::Pending)?;
                let event = &opened.event.tbs;
                if event.kind != CommentEventType::Post
                    || body.comment != Some(event.comment)
                    || event.header.workspace != body.workspace
                    || event.header.resource != body.resource
                {
                    return Err(AcceptError::Invalid);
                }
                if self.signer(&event.header.signer)?.principal != signer.principal {
                    return Err(AcceptError::Forbidden);
                }
                if body.excerpt != notification_excerpt(&opened.body.text) {
                    return Err(AcceptError::Invalid);
                }
            }
        }
        Ok(())
    }

    /// Evaluates a guest profile: it is signed by the guest of a known guest
    /// certificate of the same link, and the link is not revoked in the latest
    /// verified state. Returns the guest's certificate.
    pub fn accept_guest_profile(
        &self,
        profile: &GuestProfile,
    ) -> Result<&GuestCertificate, AcceptError> {
        let content = &profile.tbs;
        self.check_workspace(content.workspace)?;
        let certificate = self
            .directory
            .guest_certificate(&content.guest_certificate)
            .ok_or(AcceptError::Pending)?;
        if certificate.tbs.link != content.link || certificate.tbs.workspace != content.workspace {
            return Err(AcceptError::Invalid);
        }
        if !self
            .latest()
            .links()
            .get(&content.link)
            .is_some_and(|link| !link.revoked())
        {
            return Err(AcceptError::Forbidden);
        }
        verify_signed(&certificate.tbs.signing_key, label::GUEST_PROFILE, profile)
            .map_err(|_| AcceptError::InvalidSignature)?;
        Ok(certificate)
    }
}

/// Evaluates a delivery to a restricted device: it is signed by a full device
/// of the same account, valid at the referenced account log state, and is
/// addressed to the device's valid certificate.
pub fn accept_scoped_keys_delivery(
    accounts: &impl Accounts,
    delivery: &ScopedKeysDelivery,
) -> Result<(), AcceptError> {
    let content = &delivery.tbs;
    let log = accounts
        .account_log(&content.context.account)
        .ok_or(AcceptError::Pending)?;
    if content.sender_account_sequence > log.sequence() {
        return Err(AcceptError::Pending);
    }
    let sender = log
        .certificate_at(&content.sender_certificate, content.sender_account_sequence)
        .ok_or(AcceptError::InvalidSigner)?;
    if !matches!(sender.kind, DeviceKind::Full) {
        return Err(AcceptError::Forbidden);
    }
    let recipient = log
        .valid_certificate(&content.context.device_certificate)
        .ok_or(AcceptError::InvalidSigner)?;
    if recipient.device != content.context.device {
        return Err(AcceptError::Invalid);
    }
    verify_signed(&sender.signing_key, label::SCOPED_KEYS, delivery)
        .map_err(|_| AcceptError::InvalidSignature)
}

impl<D: Directory> Context<'_, D> {
    /// Evaluates a member profile (key hierarchy, section 6.9): it is signed
    /// by a full device of a member of the referenced state, for this
    /// workspace. Its name opens only for holders of the workspace key.
    pub fn accept_member_profile(
        &self,
        profile: &crate::content::MemberProfile,
    ) -> Result<ValidSigner<'_>, AcceptError> {
        let content = &profile.tbs;
        self.check_workspace(content.workspace)?;
        let signer = self.signer(&content.signer)?;
        if !signer.is_member_full_device(signer.state) {
            return Err(AcceptError::Forbidden);
        }
        if content.name.ciphertext.sender_certificate != content.signer.certificate {
            return Err(AcceptError::Invalid);
        }
        verify_signed(signer.signing_key, label::MEMBER_PROFILE, profile)
            .map_err(|_| AcceptError::InvalidSignature)?;
        Ok(signer)
    }
}
