//! Acceptance of key records and deliveries (authorization, section 7, "Keys
//! and other signed structures"; section 8).

use std::collections::{BTreeMap, BTreeSet};

use super::AcceptError;
use super::signer::{Context, Directory, ValidSigner};
use crate::account::DeviceKind;
use crate::authorization::{Accounts, Permission, WorkspaceState};
use crate::content::{AuditEntry, Notification};
use crate::keys::{
    AuditKeyDelivery, GuestKeyDelivery, LinkKey, ResourceKey, ScopedKeysDelivery,
    WorkspaceKeyDelivery, verify_link_key, verify_resource_key,
};
use crate::wire::label::signature as label;
use crate::wire::ops::verify_signed;
use crate::wire::{Hash, Id, KemPublicKey};

/// An accepted version of a resource key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyVersion {
    pub version: u64,
    /// The sequence number of the authorization state the record refers to.
    pub authorization: u64,
    pub epoch: u64,
    pub key_check: Hash,
}

/// The accepted key versions of a resource and the links whose link key
/// records cover it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceKeys {
    pub resource: Id,
    pub versions: Vec<KeyVersion>,
    /// For each link, the key versions wrapped for it by accepted link key
    /// records.
    pub links: BTreeMap<Id, BTreeSet<u64>>,
}

impl ResourceKeys {
    /// The current version in the state with sequence number `sequence`: the
    /// highest version whose record refers to that state or an earlier one.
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

    /// Whether the resource needs a new key version in `state`: the record of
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

    /// Whether an accepted link key record of `link` wraps `version`.
    pub fn is_wrapped_for(&self, link: Id, version: u64) -> bool {
        self.links
            .get(&link)
            .is_some_and(|versions| versions.contains(&version))
    }
}

impl<D: Directory> Context<'_, D> {
    /// Evaluates a link key record: its signer is a member, and the link
    /// exists and is not revoked, in the referenced state. The wrapped key is
    /// checked by the guest that unwraps it.
    pub fn accept_link_key(&self, record: &LinkKey) -> Result<ValidSigner<'_>, AcceptError> {
        let content = &record.tbs;
        self.check_workspace(content.workspace)?;
        let signer = self.signer(&content.signer)?;
        if !signer.is_member(signer.state) {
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
        if content.wrapped.sender_certificate != content.signer.certificate {
            return Err(AcceptError::Invalid);
        }
        verify_link_key(record, signer.signing_key).map_err(|_| AcceptError::InvalidSignature)?;
        Ok(signer)
    }

    /// Evaluates the key records of a resource, in version order, and the
    /// link key records that refer to it. Rejected link key records are
    /// ignored; the first rejected resource key record ends the evaluation
    /// with its index and reason, together with the versions accepted before
    /// it.
    pub fn accept_resource_keys(
        &self,
        resource: Id,
        records: &[ResourceKey],
        link_keys: &[LinkKey],
    ) -> Result<ResourceKeys, (ResourceKeys, usize, AcceptError)> {
        let mut keys = ResourceKeys {
            resource,
            versions: Vec::new(),
            links: BTreeMap::new(),
        };
        for record in link_keys
            .iter()
            .filter(|record| record.tbs.resource == resource)
        {
            if self.accept_link_key(record).is_ok() {
                keys.links
                    .entry(record.tbs.link)
                    .or_default()
                    .insert(record.tbs.version);
            }
        }
        for (index, record) in records.iter().enumerate() {
            match self.accept_resource_key(&keys, record) {
                Ok(version) => keys.versions.push(version),
                Err(error) => return Err((keys, index, error)),
            }
        }
        Ok(keys)
    }

    /// Evaluates the next key record of a resource.
    fn accept_resource_key(
        &self,
        keys: &ResourceKeys,
        record: &ResourceKey,
    ) -> Result<KeyVersion, AcceptError> {
        let content = &record.tbs;
        self.check_workspace(content.workspace)?;
        if content.resource != keys.resource {
            return Err(AcceptError::Invalid);
        }
        let expected = keys.versions.len() as u64;
        if content.version < expected {
            return Err(AcceptError::Conflict);
        }
        if content.version > expected {
            return Err(AcceptError::Pending);
        }
        let signer = self.signer(&content.signer)?;
        let state = signer.state;
        let sequence = content.signer.authorization.sequence;
        if keys
            .versions
            .last()
            .is_some_and(|previous| sequence < previous.authorization)
        {
            return Err(AcceptError::Invalid);
        }
        if content.epoch != state.epoch() {
            return Err(AcceptError::WrongKeyVersion);
        }
        let edits = signer
            .permissions(state, Some(keys.resource))
            .contains(Permission::Edit);
        let replaces = signer.is_member(state) && keys.needs_new_version(state);
        if !(edits || replaces) {
            return Err(AcceptError::Forbidden);
        }
        verify_resource_key(record, signer.signing_key).map_err(|error| match error {
            crate::wire::Error::InvalidValue => AcceptError::Invalid,
            _ => AcceptError::InvalidSignature,
        })?;
        Ok(KeyVersion {
            version: content.version,
            authorization: sequence,
            epoch: content.epoch,
            key_check: content.key_check,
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
        if !signer.is_member(state)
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

    /// Evaluates a guest key delivery and returns the key check of the
    /// delivered version, against which the guest checks the key.
    pub fn accept_guest_key_delivery(
        &self,
        delivery: &GuestKeyDelivery,
        keys: &ResourceKeys,
    ) -> Result<Hash, AcceptError> {
        let content = &delivery.tbs;
        let context = &content.context;
        self.check_workspace(context.workspace)?;
        if context.resource != keys.resource {
            return Err(AcceptError::Invalid);
        }
        let signer = self.signer(&content.signer)?;
        let state = signer.state;
        if !signer.is_member(state)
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
        let version = keys.version(context.version).ok_or(AcceptError::Pending)?;
        verify_signed(signer.signing_key, label::GUEST_KEY, delivery)
            .map_err(|_| AcceptError::InvalidSignature)?;
        Ok(version.key_check)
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
        if !signer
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
        if !signer.is_principal(signer.state) {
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
