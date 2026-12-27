//! Per-object v2 admission validators for [`FederatedWorkspaceView`].

use super::super::dag::{ResourcePurgeTombstone, ResourceTrashEvent};
use super::super::keys::{
    AuditEntryV2, AuditKeyDeliveryV2, ContentHeaderV2, GuestKeyDeliveryV2, GuestProfileV2,
    LinkKeysV2, MemberProfileV2, NotificationV2, ResourceKeyBatchContentV2, ResourceKeyExcerptV2,
    ResourceKeyItemV2, ResourceKeysV2, WorkspaceKeyDeliveryV2,
};
use super::super::state_res::{ResolvedWorkspaceState, ResourceKeyNode};
use super::{FederatedWorkspaceView, SignerPrincipal, object_hash, resource_dag_rejection};
use crate::account::{DeviceCertificate, DeviceKind};
use crate::authorization::{Permission, ShareLevel};
use crate::keys::{GuestCertificate, guest_certificate_hash, verify_guest_certificate};
use crate::sync::{Object, Rejection};
use crate::wire::label::{SignatureLabel, signature as sig_label};
use crate::wire::ops::verify_signed;
use crate::wire::{Hash, Id, Signed};

impl FederatedWorkspaceView {
    fn was_member_removed(&self, account: &Id) -> bool {
        self.current_state.accepted_removals.iter().any(|h| {
            self.dag.node(h).is_some_and(|n| {
                matches!(
                    n.operation,
                    super::super::state_res::NormalizedOp::RemoveMember { account: a }
                        if a == *account
                )
            })
        })
    }

    pub(super) fn admit_workspace_key_delivery_v2(
        &mut self,
        delivery: &WorkspaceKeyDeliveryV2,
        replaying: bool,
    ) -> Result<(), Rejection> {
        let content = &delivery.tbs;
        if content.context.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        let state = self.resolve_state(&content.signer.authorization)?;
        let wk = state
            .workspace_keys
            .get(&content.context.workspace_key_id)
            .ok_or(Rejection::Pending)?;
        if wk.is_legacy_v1 {
            return Err(Rejection::Invalid);
        }
        let (_, sender_cert, _) = self.verify_member_signer(&content.signer, &state, true, None)?;
        if !self
            .current_state
            .members
            .contains_key(&content.context.recipient_account)
        {
            if state
                .members
                .contains_key(&content.context.recipient_account)
                || self.was_member_removed(&content.context.recipient_account)
            {
                return Err(Rejection::Forbidden);
            }
            return Err(Rejection::Pending);
        }
        self.check_recipient_encryption_generation(
            &content.context.recipient_account,
            content.context.encryption_generation,
            replaying,
        )?;
        verify_signed(
            &sender_cert.signing_key,
            sig_label::WORKSPACE_KEY_V2,
            delivery,
        )
        .map_err(|_| Rejection::Invalid)
    }

    pub(super) fn admit_audit_key_delivery_v2(
        &mut self,
        delivery: &AuditKeyDeliveryV2,
        replaying: bool,
    ) -> Result<(), Rejection> {
        let content = &delivery.tbs;
        if content.context.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        let state = self.resolve_state(&content.signer.authorization)?;
        if !state.audit_keys.contains_key(&content.context.audit_key_id) {
            return Err(Rejection::Pending);
        }
        let (_, sender_cert, sender_perms) =
            self.verify_member_signer(&content.signer, &state, true, None)?;
        if !sender_perms.contains(Permission::ViewAudit) {
            return Err(Rejection::Forbidden);
        }
        let Some(cur_recipient_perms) = self
            .current_state
            .effective_permissions(&content.context.recipient_account, &DeviceKind::Full)
        else {
            if state
                .members
                .contains_key(&content.context.recipient_account)
                || self.was_member_removed(&content.context.recipient_account)
            {
                return Err(Rejection::Forbidden);
            }
            return Err(Rejection::Pending);
        };
        if !cur_recipient_perms.contains(Permission::ViewAudit) {
            return Err(Rejection::Forbidden);
        }
        if let Some(recipient_perms) =
            state.effective_permissions(&content.context.recipient_account, &DeviceKind::Full)
            && !recipient_perms.contains(Permission::ViewAudit)
        {
            return Err(Rejection::Forbidden);
        }
        self.check_recipient_encryption_generation(
            &content.context.recipient_account,
            content.context.encryption_generation,
            replaying,
        )?;
        verify_signed(&sender_cert.signing_key, sig_label::AUDIT_KEY_V2, delivery)
            .map_err(|_| Rejection::Invalid)
    }

    fn verify_resource_key_batch_header_v2(
        &mut self,
        batch: &ResourceKeyBatchContentV2,
    ) -> Result<(ResolvedWorkspaceState, Id, DeviceCertificate), Rejection> {
        if batch.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        let state = self.resolve_state(&batch.signer.authorization)?;
        let wk = state
            .workspace_keys
            .get(&batch.workspace_key_id)
            .ok_or(Rejection::Pending)?;
        if wk.is_legacy_v1
            || !state
                .active_workspace_keys
                .contains(&batch.workspace_key_id)
        {
            return Err(Rejection::Invalid);
        }
        let (account, sender_cert, _) =
            self.verify_member_signer(&batch.signer, &state, false, None)?;
        Ok((state, account, sender_cert))
    }

    fn admit_resource_key_item_v2(
        &mut self,
        batch: &ResourceKeyBatchContentV2,
        state: &ResolvedWorkspaceState,
        account: Id,
        sender_cert: &DeviceCertificate,
        item: &ResourceKeyItemV2,
    ) -> Result<(), Rejection> {
        if !crate::policy::can_admit_after_purge(
            self.purged_resources.contains(&item.resource),
            false,
        ) {
            return Err(Rejection::Forbidden);
        }
        let hist_p = state
            .effective_permissions_for(&account, &sender_cert.kind, Some(item.resource))
            .ok_or(Rejection::Forbidden)?;
        let cur_p = self
            .current_state
            .effective_permissions_for(&account, &sender_cert.kind, Some(item.resource))
            .ok_or(Rejection::Forbidden)?;
        let perms = hist_p.intersection(cur_p);
        let is_full = matches!(sender_cert.kind, DeviceKind::Full);
        let needs_rotation = self
            .resource_dags
            .get(&item.resource)
            .is_some_and(|dag| dag.needs_new_version(&self.dag, state, item.resource));
        let allowed = perms.contains(Permission::Edit)
            || perms.contains(Permission::ManageWorkspace)
            || (is_full && needs_rotation);
        if !allowed {
            return Err(Rejection::Forbidden);
        }
        if !is_full && !item.key_parents.is_empty() {
            return Err(Rejection::Forbidden);
        }
        let dag = self.resource_dags.entry(item.resource).or_default();
        dag.insert(ResourceKeyNode {
            key_id: item.key_id,
            workspace_key_id: batch.workspace_key_id,
            authorization: batch.signer.authorization.clone(),
            key_parents: item.key_parents.clone(),
            author_certificate: batch.signer.certificate,
            is_legacy_v1: false,
        })
        .map_err(resource_dag_rejection)
    }

    pub(super) fn admit_resource_keys_v2(
        &mut self,
        keys: &ResourceKeysV2,
    ) -> Result<(), Rejection> {
        let batch = &keys.batch.tbs;
        let (state, account, sender_cert) = self.verify_resource_key_batch_header_v2(batch)?;
        keys.verify(&sender_cert.signing_key)
            .map_err(|_| Rejection::Invalid)?;
        for item in &keys.items {
            self.admit_resource_key_item_v2(batch, &state, account, &sender_cert, item)?;
        }
        Ok(())
    }

    pub(super) fn admit_resource_key_excerpt_v2(
        &mut self,
        excerpt: &ResourceKeyExcerptV2,
    ) -> Result<(), Rejection> {
        let batch = &excerpt.batch.tbs;
        let (state, account, sender_cert) = self.verify_resource_key_batch_header_v2(batch)?;
        excerpt
            .verify(&sender_cert.signing_key)
            .map_err(|_| Rejection::Invalid)?;
        self.admit_resource_key_item_v2(batch, &state, account, &sender_cert, &excerpt.item)
    }

    pub(super) fn admit_link_keys_v2(&mut self, record: &LinkKeysV2) -> Result<(), Rejection> {
        let content = &record.tbs;
        if content.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        let state = self.resolve_state(&content.signer.authorization)?;
        let link = state.links.get(&content.link).ok_or(Rejection::Pending)?;
        let cur_link = self
            .current_state
            .links
            .get(&content.link)
            .ok_or(Rejection::Pending)?;
        if link.revoked_by.is_some() || cur_link.revoked_by.is_some() {
            return Err(Rejection::Forbidden);
        }
        let (account, sender_cert, _) =
            self.verify_member_signer(&content.signer, &state, false, None)?;
        if content.items.is_empty()
            || content
                .items
                .iter()
                .any(|item| item.wrapped.sender_certificate != content.signer.certificate)
        {
            return Err(Rejection::Invalid);
        }
        verify_signed(&sender_cert.signing_key, sig_label::LINK_KEY_V2, record)
            .map_err(|_| Rejection::Invalid)?;
        let mut to_wrap = Vec::new();
        for item in &content.items {
            let hist_p = state
                .effective_permissions_for(&account, &sender_cert.kind, Some(item.resource))
                .ok_or(Rejection::Forbidden)?;
            let cur_p = self
                .current_state
                .effective_permissions_for(&account, &sender_cert.kind, Some(item.resource))
                .ok_or(Rejection::Forbidden)?;
            let perms = hist_p.intersection(cur_p);
            if !perms.contains(Permission::Share) && !perms.contains(Permission::ManageSharing) {
                return Err(Rejection::Forbidden);
            }
            match self.resource_dags.get(&item.resource) {
                Some(dag) if dag.contains_valid(&item.resource_key_id) => {
                    to_wrap.push((item.resource, item.resource_key_id));
                }
                None if self.excerpts => {}
                _ => return Err(Rejection::Pending),
            }
        }
        if to_wrap.is_empty() {
            return Err(Rejection::Pending);
        }
        for (resource, key_id) in to_wrap {
            if let Some(dag) = self.resource_dags.get_mut(&resource) {
                dag.record_link_wrap(key_id, content.link);
            }
        }
        Ok(())
    }

    pub(super) fn admit_guest_certificate_v2(
        &mut self,
        cert: &GuestCertificate,
    ) -> Result<(), Rejection> {
        if cert.tbs.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        if self.current_state.deleted {
            return Err(Rejection::Forbidden);
        }
        let link = self
            .current_state
            .links
            .get(&cert.tbs.link)
            .ok_or(Rejection::Pending)?;
        if link.revoked_by.is_some() {
            return Err(Rejection::Forbidden);
        }
        if !cert.tbs.matches_link(link.level, link.expires) {
            return Err(Rejection::Invalid);
        }
        verify_guest_certificate(cert, &link.grant_key).map_err(|_| Rejection::Invalid)?;
        let hash = guest_certificate_hash(cert);
        self.directory.guests.insert(hash, cert.clone());
        Ok(())
    }

    pub(super) fn admit_guest_profile_v2(
        &mut self,
        profile: &GuestProfileV2,
    ) -> Result<Id, Rejection> {
        let content = &profile.tbs;
        if content.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        let state = self.resolve_state(&content.signer.authorization)?;
        let guest = self
            .directory
            .guests
            .get(&content.signer.certificate)
            .ok_or(Rejection::Pending)?;
        if guest.tbs.workspace != content.workspace || content.signer.account_sequence != 0 {
            return Err(Rejection::Invalid);
        }
        let link_id = guest.tbs.link;
        let link = state.links.get(&link_id).ok_or(Rejection::Pending)?;
        let cur_link = self
            .current_state
            .links
            .get(&link_id)
            .ok_or(Rejection::Pending)?;
        if link.revoked_by.is_some() || cur_link.revoked_by.is_some() {
            return Err(Rejection::Forbidden);
        }
        let res_dag = self
            .resource_dags
            .get(&content.resource)
            .ok_or(Rejection::Pending)?;
        if res_dag.node(&content.resource_key_id).is_none() {
            return Err(Rejection::Pending);
        }
        if !res_dag
            .current_at(&self.dag, &content.signer.authorization)
            .contains(&content.resource_key_id)
        {
            return Err(Rejection::Forbidden);
        }
        if !res_dag.is_wrapped_for_link(&content.resource_key_id, &link_id) {
            return Err(Rejection::Pending);
        }
        if content.display_name.sender_certificate != content.signer.certificate {
            return Err(Rejection::Invalid);
        }
        verify_signed(&guest.tbs.signing_key, sig_label::GUEST_PROFILE_V2, profile)
            .map_err(|_| Rejection::Invalid)?;
        Ok(link_id)
    }

    pub(super) fn admit_guest_key_delivery_v2(
        &mut self,
        delivery: &GuestKeyDeliveryV2,
    ) -> Result<(), Rejection> {
        let content = &delivery.tbs;
        if content.context.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        let state = self.resolve_state(&content.signer.authorization)?;
        let link = state
            .links
            .get(&content.context.link)
            .ok_or(Rejection::Pending)?;
        let cur_link = self
            .current_state
            .links
            .get(&content.context.link)
            .ok_or(Rejection::Pending)?;
        if link.revoked_by.is_some() || cur_link.revoked_by.is_some() {
            return Err(Rejection::Forbidden);
        }
        let guest = self
            .directory
            .guests
            .get(&content.context.guest_certificate)
            .ok_or(Rejection::Pending)?;
        if guest.tbs.workspace != content.context.workspace
            || guest.tbs.link != content.context.link
        {
            return Err(Rejection::Invalid);
        }
        // Matching v1: guest key deliveries require a full device of a member
        // with `Share` or `ManageSharing`.
        let (_, sender_cert, perms) =
            self.verify_member_signer(&content.signer, &state, true, None)?;
        if !perms.contains(Permission::Share) && !perms.contains(Permission::ManageSharing) {
            return Err(Rejection::Forbidden);
        }
        verify_signed(&sender_cert.signing_key, sig_label::GUEST_KEY_V2, delivery)
            .map_err(|_| Rejection::Invalid)
    }
}

pub(super) struct ContentAdmissionV2<'a> {
    pub header: &'a ContentHeaderV2,
    pub ciphertext_sender: Option<&'a Hash>,
    pub object: &'a Object,
    pub required_member_perm: Permission,
    pub required_guest_level: ShareLevel,
    pub label: SignatureLabel,
}

impl FederatedWorkspaceView {
    pub(super) fn admit_content_v2<T: crate::wire::Encode>(
        &mut self,
        req: ContentAdmissionV2<'_>,
        signed: &Signed<T>,
    ) -> Result<bool, Rejection> {
        let ContentAdmissionV2 {
            header,
            ciphertext_sender,
            object,
            required_member_perm,
            required_guest_level,
            label,
        } = req;
        if header.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        if let Some(sender_cert) = ciphertext_sender
            && *sender_cert != header.signer.certificate
        {
            return Err(Rejection::Invalid);
        }
        if !crate::policy::can_admit_after_purge(
            self.purged_resources.contains(&header.resource),
            false,
        ) {
            return Err(Rejection::Forbidden);
        }

        let seq_key = (header.resource, header.signer.certificate, header.sequence);
        let digest = self.track_sequences.then(|| object_hash(object));
        if let (Some(stored), Some(digest)) = (self.sequences.get(&seq_key), digest) {
            return if *stored == digest {
                Ok(true)
            } else {
                Err(Rejection::Duplicate)
            };
        }

        let state = self.resolve_state(&header.signer.authorization)?;
        let res_dag = self
            .resource_dags
            .get(&header.resource)
            .ok_or(Rejection::Pending)?;
        if res_dag.node(&header.resource_key_id).is_none() {
            return Err(Rejection::Pending);
        }
        // Rule 3: content MUST be encrypted under a maximal (non-superseded,
        // non-poisoned) resource key valid at `header.signer.authorization`.
        if !res_dag
            .current_at(&self.dag, &header.signer.authorization)
            .contains(&header.resource_key_id)
        {
            return Err(Rejection::Forbidden);
        }

        let resolved = self.resolve_signer(&header.signer, &state, Some(header.resource))?;
        match resolved.principal {
            SignerPrincipal::Member { permissions } => {
                if !permissions.contains(required_member_perm) {
                    return Err(Rejection::Forbidden);
                }
            }
            SignerPrincipal::Guest { link, level } => {
                let allowed = match required_guest_level {
                    ShareLevel::View => true,
                    ShareLevel::Comment => matches!(level, ShareLevel::Comment | ShareLevel::Edit),
                    ShareLevel::Edit => matches!(level, ShareLevel::Edit),
                };
                if !allowed {
                    return Err(Rejection::Forbidden);
                }
                if !res_dag.is_wrapped_for_link(&header.resource_key_id, &link) {
                    return Err(Rejection::Pending);
                }
            }
        }

        verify_signed(&resolved.signing_key, label, signed).map_err(|_| Rejection::Invalid)?;

        if let Some(digest) = digest {
            self.sequences.insert(seq_key, digest);
        }
        Ok(false)
    }

    pub(super) fn admit_audit_entry_v2(&mut self, entry: &AuditEntryV2) -> Result<(), Rejection> {
        let content = &entry.tbs;
        if content.context.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        let state = self.resolve_state(&content.context.signer.authorization)?;
        if !state
            .active_audit_keys
            .contains(&content.context.audit_key_id)
        {
            return Err(Rejection::Invalid);
        }
        let (_, sender_cert, _) =
            self.verify_member_signer(&content.context.signer, &state, false, None)?;
        verify_signed(&sender_cert.signing_key, sig_label::AUDIT_ENTRY_V2, entry)
            .map_err(|_| Rejection::Invalid)
    }

    pub(super) fn admit_notification_v2(
        &mut self,
        notification: &NotificationV2,
        replaying: bool,
    ) -> Result<(), Rejection> {
        let content = &notification.tbs;
        if content.context.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        let state = self.resolve_state(&content.context.signer.authorization)?;
        let (_, sender_cert, _) =
            self.verify_member_signer(&content.context.signer, &state, false, None)?;
        if !self
            .current_state
            .members
            .contains_key(&content.context.recipient_account)
        {
            if state
                .members
                .contains_key(&content.context.recipient_account)
                || self.was_member_removed(&content.context.recipient_account)
            {
                return Err(Rejection::Forbidden);
            }
            return Err(Rejection::Pending);
        }
        self.check_recipient_encryption_generation(
            &content.context.recipient_account,
            content.context.encryption_generation,
            replaying,
        )?;
        verify_signed(
            &sender_cert.signing_key,
            sig_label::NOTIFICATION_V2,
            notification,
        )
        .map_err(|_| Rejection::Invalid)
    }

    pub(super) fn admit_member_profile_v2(
        &mut self,
        profile: &MemberProfileV2,
    ) -> Result<(), Rejection> {
        let content = &profile.tbs;
        if content.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        let state = self.resolve_state(&content.signer.authorization)?;
        let wk = state
            .workspace_keys
            .get(&content.name.workspace_key_id)
            .ok_or(Rejection::Pending)?;
        if wk.is_legacy_v1
            || !state
                .active_workspace_keys
                .contains(&content.name.workspace_key_id)
        {
            return Err(Rejection::Invalid);
        }
        let (account, sender_cert, _) =
            self.verify_member_signer(&content.signer, &state, true, None)?;
        if account != content.account
            || content.name.ciphertext.sender_certificate != content.signer.certificate
        {
            return Err(Rejection::Invalid);
        }
        verify_signed(
            &sender_cert.signing_key,
            sig_label::MEMBER_PROFILE_V2,
            profile,
        )
        .map_err(|_| Rejection::Invalid)
    }

    pub(super) fn admit_trash_event(
        &mut self,
        event: &ResourceTrashEvent,
    ) -> Result<(), Rejection> {
        let content = &event.tbs;
        if content.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        if !crate::policy::can_admit_after_purge(
            self.purged_resources.contains(&content.resource),
            false,
        ) {
            return Err(Rejection::Forbidden);
        }
        let known_events = self.trash_events.get(&content.resource);
        for parent in &content.parents {
            if !known_events.is_some_and(|set| set.contains(parent)) {
                return Err(Rejection::Pending);
            }
        }
        let state = self.resolve_state(&content.signer.authorization)?;
        let (_, sender_cert, perms) =
            self.verify_member_signer(&content.signer, &state, false, Some(content.resource))?;
        if !perms.contains(Permission::Delete) {
            return Err(Rejection::Forbidden);
        }
        verify_signed(&sender_cert.signing_key, sig_label::RESOURCE_TRASH, event)
            .map_err(|_| Rejection::Invalid)
    }

    pub(super) fn admit_purge_tombstone(
        &mut self,
        tombstone: &ResourcePurgeTombstone,
    ) -> Result<(), Rejection> {
        let content = &tombstone.tbs;
        if content.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        let state = self.resolve_state(&content.signer.authorization)?;
        let (_, sender_cert, perms) =
            self.verify_member_signer(&content.signer, &state, false, Some(content.resource))?;
        // `verify_member_signer` computes `perms` via `effective_permissions_for`:
        // an owner's Full device receives `Permissions::ALL` (including `Purge`),
        // whereas an owner's Restricted device is intersected with its scope.
        // Passing `is_owner = false` ensures a read-only Restricted device of an
        // owner cannot bypass its scope to purge resources.
        if !crate::policy::can_purge_resource_decision(perms, false) {
            return Err(Rejection::Forbidden);
        }
        verify_signed(
            &sender_cert.signing_key,
            sig_label::RESOURCE_PURGE,
            tombstone,
        )
        .map_err(|_| Rejection::Invalid)
    }
}
