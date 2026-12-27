//! Submission application, legacy v1 bridging, and v2 signer resolution.

use std::collections::BTreeSet;

use super::super::dag::{
    AuthorizationRefV2, KeyReplacementReasonV2, OperationV2, ReplaceWorkspaceKeyV2, SignerV2,
    authorization_entry_hash_v2,
};
use super::super::state_res::{ResolvedWorkspaceState, ResourceKeyNode};
use super::{
    FederatedWorkspaceView, ResolvedSigner, SignerPrincipal, content_summary_v2, dag_rejection,
    object_hash,
};
use crate::account::{AccountLog, DeviceCertificate, DeviceKind};
use crate::authorization::{Permission, Permissions, ShareLevel};
use crate::keys::guest_certificate_hash;
use crate::sync::{Admitted, AnyObject, Object, Rejection, Submission, Summary};
use crate::wire::label::signature as sig_label;
use crate::wire::{Hash, Id};

impl FederatedWorkspaceView {
    /// Replays a single previously accepted object onto the view without
    /// allocating a [`Submission`] wrapper.
    ///
    /// Pure v2 non-view-changing objects (`self.is_v2() && !changes_view() &&
    /// is_v2()`) skip cloning the view because [`Self::admit`] never mutates
    /// `self.sequences` (or any authoritative state) before returning `Err`.
    /// All `changes_view()` and legacy-v1 objects snapshot and restore `self`
    /// on `Err` so a rejected DAG entry (such as a concurrently-removed
    /// member's `AuthorizationEntryV2`) can never pollute `self.dag`.
    pub fn replay_object(&mut self, object: &Object) -> Result<Admitted, Rejection> {
        if self.is_v2() && !object.object_type.changes_view() && object.object_type.is_v2() {
            return self.admit_inner(object, true);
        }
        let saved = self.clone();
        match self.admit_inner(object, true) {
            Ok(admitted) => Ok(admitted),
            Err(rejection) => {
                *self = saved;
                Err(rejection)
            }
        }
    }

    /// Replays a slice of previously accepted stored objects onto the view in
    /// linear `O(N)` time, snapshotting the view once up front so any rejection
    /// rolls back the entire slice without per-object deep cloning.
    pub fn replay_stored_objects(&mut self, objects: &[Object]) -> Result<(), (usize, Rejection)> {
        if objects.is_empty() {
            return Ok(());
        }
        let saved = self.clone();
        for (index, object) in objects.iter().enumerate() {
            if let Err(rejection) = self.admit_inner(object, true) {
                *self = saved;
                return Err((index, rejection));
            }
        }
        Ok(())
    }

    /// Evaluates and atomically applies a submission. On any rejection the view
    /// is completely rolled back. Non-mutating submissions (or pure v2 content
    /// submissions that only insert into `self.sequences`) skip deep-cloning
    /// the view.
    pub fn apply(&mut self, submission: &Submission) -> Result<Vec<Admitted>, (usize, Rejection)> {
        let v2_content_only = self.is_v2()
            && !submission.changes_view()
            && submission
                .objects
                .iter()
                .all(|object| object.object_type.is_v2());
        if v2_content_only {
            let mut admitted = Vec::with_capacity(submission.objects.len());
            let mut inserted_sequences: Vec<(Id, Hash, u64)> = Vec::new();
            for (index, object) in submission.objects.iter().enumerate() {
                match self.admit(object) {
                    Ok(item) => {
                        if self.track_sequences
                            && !item.existing
                            && let (Some(&resource), Some(cert), Some(seq)) = (
                                item.summary.resources.first(),
                                item.summary.signer_certificate,
                                item.summary.header_sequence,
                            )
                        {
                            inserted_sequences.push((resource, cert, seq));
                        }
                        admitted.push(item);
                    }
                    Err(rejection) => {
                        for key in inserted_sequences {
                            self.sequences.remove(&key);
                        }
                        return Err((index, rejection));
                    }
                }
            }
            return Ok(admitted);
        }

        let needs_snapshot =
            submission.changes_view() || self.track_sequences || (self.excerpts && !self.is_v2());
        let saved = needs_snapshot.then(|| self.clone());
        let mut admitted = Vec::with_capacity(submission.objects.len());
        for (index, object) in submission.objects.iter().enumerate() {
            match self.admit(object) {
                Ok(item) => admitted.push(item),
                Err(rejection) => {
                    if let Some(prev) = saved {
                        *self = prev;
                    }
                    return Err((index, rejection));
                }
            }
        }
        Ok(admitted)
    }

    /// Evaluates and atomically applies a submission while temporarily making
    /// `extra_accounts` available for verification (such as newly added or
    /// invited members). On any rejection the entire view — including
    /// `directory.accounts` — is rolled back untouched; on success only
    /// accounts referenced by the admitted objects (or active members) are
    /// retained.
    pub fn apply_with_accounts(
        &mut self,
        submission: &Submission,
        extra_accounts: &[AccountLog],
    ) -> Result<Vec<Admitted>, (usize, Rejection)> {
        if extra_accounts.is_empty() {
            return self.apply(submission);
        }
        let saved = self.clone();
        let mut newly_inserted = Vec::new();
        for log in extra_accounts {
            let acct = log.account();
            if !self.directory.accounts.contains_key(&acct) {
                newly_inserted.push(acct);
            }
            if let Some(legacy) = self.legacy_v1.as_mut() {
                legacy.update_account(log.clone());
            }
            self.directory.accounts.insert(acct, log.clone());
        }
        if newly_inserted.len() < extra_accounts.len() {
            self.dag.clear_cache();
            if let Ok(resolved) = self.dag.resolve_current(&self.directory.accounts) {
                self.current_state = resolved;
            }
        }
        let mut admitted = Vec::with_capacity(submission.objects.len());
        for (index, object) in submission.objects.iter().enumerate() {
            match self.admit(object) {
                Ok(item) => admitted.push(item),
                Err(rejection) => {
                    *self = saved;
                    return Err((index, rejection));
                }
            }
        }
        let mut kept: BTreeSet<Id> = self.current_state.members.keys().copied().collect();
        for item in &admitted {
            kept.extend(item.summary.accounts.iter().copied());
            if let Some(recipient) = item.summary.recipient_account {
                kept.insert(recipient);
            }
        }
        for acct in newly_inserted {
            if !kept.contains(&acct) {
                self.directory.accounts.remove(&acct);
            }
        }
        Ok(admitted)
    }

    fn admit(&mut self, object: &Object) -> Result<Admitted, Rejection> {
        self.admit_inner(object, false)
    }

    fn admit_inner(&mut self, object: &Object, replaying: bool) -> Result<Admitted, Rejection> {
        let parsed = object.parse().map_err(|_| Rejection::Invalid)?;

        // While still in legacy v1 mode:
        // - v1 objects are validated through the frozen v1 shim and mirrored into the DAG.
        // - ONLY `AuthorizationEntryV2(ReplaceWorkspaceKeyV2 { reason: ProtocolUpgrade })`
        //   or `AuthorizationEntryV2(DeleteWorkspace)` may cross the one-way
        //   ratchet; all other v2 objects are rejected.
        if !self.is_v2() {
            if !object.object_type.is_v2() {
                return self.admit_legacy_v1(object, &parsed);
            }
            let is_legacy_bridge = matches!(
                &parsed,
                AnyObject::AuthorizationEntryV2(entry)
                    if matches!(
                        &entry.tbs.operation,
                        OperationV2::ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2 {
                            reason: KeyReplacementReasonV2::ProtocolUpgrade,
                            ..
                        }) | OperationV2::DeleteWorkspace
                    )
            );
            if !is_legacy_bridge {
                return Err(Rejection::Invalid);
            }
        }

        // Once upgraded (or native v2), reject all legacy v1 workspace writes
        // except `GuestCertificate` (type 22), which is shared by v1 and v2.
        if self.is_v2()
            && !object.object_type.is_v2()
            && !matches!(&parsed, AnyObject::GuestCertificate(_))
        {
            return Err(Rejection::Invalid);
        }

        let mut summary = Summary::default();
        let mut existing = false;

        match &parsed {
            AnyObject::AuthorizationEntryV2(entry) => {
                let hash = authorization_entry_hash_v2(entry);
                if self.dag.node(&hash).is_some() {
                    existing = true;
                } else {
                    self.dag
                        .insert_v2(entry, &self.directory.accounts)
                        .map_err(dag_rejection)?;
                    let resolved = self
                        .dag
                        .resolve_current(&self.directory.accounts)
                        .map_err(dag_rejection)?;
                    // Reject unauthorized / no-op entries so unaccepted leaves
                    // cannot pollute the DAG or exhaust head slots.
                    if !resolved.accepted_entries.contains(&hash) {
                        return Err(Rejection::Forbidden);
                    }
                    self.current_state = resolved;
                    // `legacy_v1` stays frozen read-only for pre-upgrade history
                    // verification; new v1 writes are blocked by `self.is_v2()`.
                }
                summary.entry_hash = Some(hash);
                summary.signer_certificate = Some(entry.tbs.author_certificate);
                summary.accounts.push(entry.tbs.author_account);
                match &entry.tbs.operation {
                    OperationV2::AddMember(op) => summary.accounts.push(op.account),
                    OperationV2::AcceptInvite(op) => {
                        summary.accounts.push(op.invite.tbs.inviter_account);
                        summary.accounts.push(op.acceptance.tbs.invitee_account);
                    }
                    OperationV2::ChangeMemberRole(op) => summary.accounts.push(op.account),
                    OperationV2::RemoveMember(op) => summary.accounts.push(op.account),
                    _ => {}
                }
                summary.accounts.sort();
                summary.accounts.dedup();
            }

            AnyObject::WorkspaceKeyDeliveryV2(delivery) => {
                self.admit_workspace_key_delivery_v2(delivery, replaying)?;
                summary.recipient_account = Some(delivery.tbs.context.recipient_account);
                summary.signer_certificate = Some(delivery.tbs.signer.certificate);
            }

            AnyObject::AuditKeyDeliveryV2(delivery) => {
                self.admit_audit_key_delivery_v2(delivery, replaying)?;
                summary.recipient_account = Some(delivery.tbs.context.recipient_account);
                summary.signer_certificate = Some(delivery.tbs.signer.certificate);
            }

            AnyObject::ResourceKeysV2(keys) => {
                self.admit_resource_keys_v2(keys)?;
                summary.resources = keys.items.iter().map(|i| i.resource).collect();
                summary.signer_certificate = Some(keys.batch.tbs.signer.certificate);
            }

            AnyObject::ResourceKeyExcerptV2(excerpt) if self.excerpts => {
                self.admit_resource_key_excerpt_v2(excerpt)?;
                summary.resources = vec![excerpt.item.resource];
                summary.signer_certificate = Some(excerpt.batch.tbs.signer.certificate);
            }

            AnyObject::LinkKeysV2(record) => {
                self.admit_link_keys_v2(record)?;
                let mut resources: Vec<Id> = record.tbs.items.iter().map(|i| i.resource).collect();
                resources.sort();
                resources.dedup();
                summary.resources = resources;
                summary.link = Some(record.tbs.link);
                summary.signer_certificate = Some(record.tbs.signer.certificate);
            }

            AnyObject::GuestCertificate(cert) => {
                self.admit_guest_certificate_v2(cert)?;
                let hash = guest_certificate_hash(cert);
                summary.link = Some(cert.tbs.link);
                summary.recipient_guest = Some(hash);
            }

            AnyObject::GuestProfileV2(profile) => {
                let link = self.admit_guest_profile_v2(profile)?;
                summary.link = Some(link);
                summary.resources = vec![profile.tbs.resource];
                summary.signer_certificate = Some(profile.tbs.signer.certificate);
            }

            AnyObject::GuestKeyDeliveryV2(delivery) => {
                self.admit_guest_key_delivery_v2(delivery)?;
                summary.recipient_guest = Some(delivery.tbs.context.guest_certificate);
                summary.link = Some(delivery.tbs.context.link);
                summary.signer_certificate = Some(delivery.tbs.signer.certificate);
            }

            AnyObject::UpdateBatchV2(batch) => {
                existing = self.admit_content_v2(
                    super::admit_v2::ContentAdmissionV2 {
                        header: &batch.tbs.header,
                        ciphertext_sender: Some(&batch.tbs.ciphertext.sender_certificate),
                        object,
                        required_member_perm: Permission::Edit,
                        required_guest_level: ShareLevel::Edit,
                        label: sig_label::UPDATE_BATCH_V2,
                    },
                    batch,
                )?;
                content_summary_v2(&mut summary, &batch.tbs.header);
            }

            AnyObject::SnapshotV2(snapshot) => {
                existing = self.admit_content_v2(
                    super::admit_v2::ContentAdmissionV2 {
                        header: &snapshot.tbs.header,
                        ciphertext_sender: Some(&snapshot.tbs.ciphertext.sender_certificate),
                        object,
                        required_member_perm: Permission::Edit,
                        required_guest_level: ShareLevel::Edit,
                        label: sig_label::SNAPSHOT_V2,
                    },
                    snapshot,
                )?;
                content_summary_v2(&mut summary, &snapshot.tbs.header);
            }

            AnyObject::AttachmentManifestV2(manifest) => {
                existing = self.admit_content_v2(
                    super::admit_v2::ContentAdmissionV2 {
                        header: &manifest.tbs.header,
                        ciphertext_sender: None,
                        object,
                        required_member_perm: Permission::Edit,
                        required_guest_level: ShareLevel::Edit,
                        label: sig_label::ATTACHMENT_V2,
                    },
                    manifest,
                )?;
                content_summary_v2(&mut summary, &manifest.tbs.header);
            }

            AnyObject::CommentEventV2(event) => {
                existing = self.admit_content_v2(
                    super::admit_v2::ContentAdmissionV2 {
                        header: &event.tbs.header,
                        ciphertext_sender: Some(&event.tbs.ciphertext.sender_certificate),
                        object,
                        required_member_perm: Permission::Comment,
                        required_guest_level: ShareLevel::Comment,
                        label: sig_label::COMMENT_EVENT_V2,
                    },
                    event,
                )?;
                content_summary_v2(&mut summary, &event.tbs.header);
            }

            AnyObject::AuditEntryV2(entry) => {
                self.admit_audit_entry_v2(entry)?;
                summary.signer_certificate = Some(entry.tbs.context.signer.certificate);
            }

            AnyObject::NotificationV2(notification) => {
                self.admit_notification_v2(notification, replaying)?;
                summary.recipient_account = Some(notification.tbs.context.recipient_account);
                summary.signer_certificate = Some(notification.tbs.context.signer.certificate);
            }

            AnyObject::MemberProfileV2(profile) => {
                self.admit_member_profile_v2(profile)?;
                summary.signer_certificate = Some(profile.tbs.signer.certificate);
            }

            AnyObject::ResourceTrashEvent(event) => {
                self.admit_trash_event(event)?;
                let event_hash = object_hash(object);
                self.trash_events
                    .entry(event.tbs.resource)
                    .or_default()
                    .insert(event_hash);
                let heads = self
                    .trash_event_heads
                    .entry(event.tbs.resource)
                    .or_default();
                for parent in &event.tbs.parents {
                    heads.remove(parent);
                }
                heads.insert(event_hash);
                summary.entry_hash = Some(event_hash);
                summary.resources = vec![event.tbs.resource];
                summary.signer_certificate = Some(event.tbs.signer.certificate);
            }

            AnyObject::ResourcePurgeTombstone(tombstone) => {
                self.admit_purge_tombstone(tombstone)?;
                self.purged_resources.insert(tombstone.tbs.resource);
                summary.resources = vec![tombstone.tbs.resource];
                summary.signer_certificate = Some(tombstone.tbs.signer.certificate);
            }

            _ => return Err(Rejection::Invalid),
        }

        Ok(Admitted {
            object_type: object.object_type,
            summary,
            existing,
        })
    }

    fn admit_legacy_v1(
        &mut self,
        object: &Object,
        parsed: &AnyObject,
    ) -> Result<Admitted, Rejection> {
        let legacy = self.legacy_v1.as_mut().ok_or(Rejection::Invalid)?;
        let single = Submission {
            objects: vec![object.clone()],
        };
        let mut results = legacy.apply(&single).map_err(|(_, rejection)| rejection)?;
        let mut admitted = results.pop().ok_or(Rejection::Invalid)?;

        // Mirror legacy v1 AuthorizationEntry, GuestCertificate, ResourceKeys,
        // and LinkKeys into the unified DAG so a subsequent `ProtocolUpgrade`
        // can seamlessly chain v2 resource keys onto legacy v1 keys.
        match parsed {
            AnyObject::AuthorizationEntry(entry) => {
                let hash = self
                    .dag
                    .insert_legacy_v1(entry, &self.directory.accounts)
                    .map_err(dag_rejection)?;
                admitted.summary.entry_hash = Some(hash);
                self.current_state = self
                    .dag
                    .resolve_current(&self.directory.accounts)
                    .map_err(dag_rejection)?;
            }
            AnyObject::GuestCertificate(cert) => {
                let hash = guest_certificate_hash(cert);
                self.directory.guests.insert(hash, cert.clone());
            }
            AnyObject::ResourceKeys(keys) => {
                let auth_heads = self.dag.current_heads();
                let wk_id = self
                    .current_state
                    .active_workspace_keys
                    .iter()
                    .next()
                    .copied()
                    .unwrap_or(Hash::ZERO);
                for item in &keys.items {
                    self.mirror_legacy_resource_key_item(
                        item.resource,
                        item.version,
                        item.key_check,
                        wk_id,
                        &auth_heads,
                        keys.batch.tbs.signer.certificate,
                    );
                }
            }
            AnyObject::ResourceKeyExcerpt(excerpt) => {
                let auth_heads = self.dag.current_heads();
                let wk_id = self
                    .current_state
                    .active_workspace_keys
                    .iter()
                    .next()
                    .copied()
                    .unwrap_or(Hash::ZERO);
                let item = &excerpt.item;
                self.mirror_legacy_resource_key_item(
                    item.resource,
                    item.version,
                    item.key_check,
                    wk_id,
                    &auth_heads,
                    excerpt.batch.tbs.signer.certificate,
                );
            }
            AnyObject::LinkKeys(record) => {
                for item in &record.tbs.items {
                    if let Some(&key_check) = self
                        .legacy_resource_key_checks
                        .get(&(item.resource, item.version))
                    {
                        self.resource_dags
                            .entry(item.resource)
                            .or_default()
                            .record_link_wrap(key_check, record.tbs.link);
                    }
                }
            }
            _ => {}
        }
        Ok(admitted)
    }

    fn mirror_legacy_resource_key_item(
        &mut self,
        resource: Id,
        version: u64,
        key_check: Hash,
        workspace_key_id: Hash,
        authorization: &AuthorizationRefV2,
        author_certificate: Hash,
    ) {
        let prev_parent = version
            .checked_sub(1)
            .and_then(|v| self.legacy_resource_key_checks.get(&(resource, v)))
            .copied()
            .into_iter()
            .collect();
        let dag = self.resource_dags.entry(resource).or_default();
        let _ = dag.insert(ResourceKeyNode {
            key_id: key_check,
            workspace_key_id,
            authorization: authorization.clone(),
            key_parents: prev_parent,
            author_certificate,
            is_legacy_v1: true,
        });
        self.legacy_resource_key_checks
            .insert((resource, version), key_check);
    }

    pub(super) fn check_recipient_encryption_generation(
        &self,
        recipient_account: &Id,
        expected_generation: u32,
        replaying: bool,
    ) -> Result<(), Rejection> {
        let recipient_log = self
            .directory
            .accounts
            .get(recipient_account)
            .ok_or(Rejection::Pending)?;
        let current_enc = recipient_log.encryption_key().ok_or(Rejection::Pending)?;
        if expected_generation > current_enc.generation {
            return Err(Rejection::Pending);
        }
        if replaying {
            // `AccountLog` enforces consecutive generations `0..=current_enc.generation`,
            // so any generation `<= current_enc.generation` was valid historically.
            return Ok(());
        }
        // Must use `usable_encryption_key()` so keys are NEVER delivered to a
        // compromised encryption generation after a full-device revocation.
        let enc_key = recipient_log
            .usable_encryption_key()
            .ok_or(Rejection::Forbidden)?;
        if enc_key.generation != expected_generation {
            return Err(Rejection::Invalid);
        }
        Ok(())
    }

    pub(super) fn resolve_state(
        &mut self,
        auth_ref: &AuthorizationRefV2,
    ) -> Result<ResolvedWorkspaceState, Rejection> {
        if self.current_state.deleted {
            return Err(Rejection::Forbidden);
        }
        let state = self
            .dag
            .resolve(auth_ref, &self.directory.accounts)
            .map_err(dag_rejection)?;
        if state.deleted {
            return Err(Rejection::Forbidden);
        }
        Ok(state)
    }

    /// Verifies a member signer at both `state` (its cited frontier) and
    /// `self.current_state` (Rule 4 / active membership & non-revoked device),
    /// checking identity fingerprint, causal `account_sequence` monotonicity,
    /// active certificate validity, and resource-scoped permissions.
    pub(super) fn verify_member_signer(
        &self,
        signer: &SignerV2,
        state: &ResolvedWorkspaceState,
        require_full_device: bool,
        resource: Option<Id>,
    ) -> Result<(Id, DeviceCertificate, Permissions), Rejection> {
        if self.current_state.deleted {
            return Err(Rejection::Forbidden);
        }
        let mut matched: Option<(Id, DeviceCertificate)> = None;
        let mut any_account_behind = false;
        for (member_id, member) in &state.members {
            let Some(log) = self.directory.accounts.get(member_id) else {
                any_account_behind = true;
                continue;
            };
            if log.contains_certificate(&signer.certificate) {
                if member.fingerprint != log.fingerprint() {
                    return Err(Rejection::Forbidden);
                }
                if signer.account_sequence > log.sequence() {
                    return Err(Rejection::Pending);
                }
                // Enforce causal `account_sequence` monotonicity against past.
                let min_seq = self
                    .dag
                    .max_account_sequence_in_past(
                        member_id,
                        &signer.authorization,
                        &self.directory.accounts,
                    )
                    .map_err(dag_rejection)?;
                if signer.account_sequence < min_seq {
                    return Err(Rejection::Forbidden);
                }
                // Device MUST have been valid at `signer.account_sequence`.
                // Historical objects authored before a device was later
                // re-certified (certification key rotation) or revoked remain
                // admissible when replaying history, while post-revocation
                // entries are blocked by causal `account_sequence` monotonicity
                // (`min_seq`) and rotated keys.
                let cert = log
                    .certificate_at(&signer.certificate, signer.account_sequence)
                    .ok_or(Rejection::Forbidden)?;
                matched = Some((*member_id, cert.clone()));
                break;
            }
            if member.fingerprint == log.fingerprint() && signer.account_sequence > log.sequence() {
                any_account_behind = true;
            }
        }
        let (account, cert) = matched.ok_or(if any_account_behind {
            Rejection::Pending
        } else {
            Rejection::Forbidden
        })?;
        if require_full_device && !matches!(cert.kind, DeviceKind::Full) {
            return Err(Rejection::Forbidden);
        }
        // Check membership & fingerprint in `self.current_state` as well so a
        // removed or demoted member cannot use a stale `auth_ref`.
        let cur_member = self
            .current_state
            .members
            .get(&account)
            .ok_or(Rejection::Forbidden)?;
        let log = self
            .directory
            .accounts
            .get(&account)
            .ok_or(Rejection::Pending)?;
        if cur_member.fingerprint != log.fingerprint() {
            return Err(Rejection::Forbidden);
        }
        let hist_perms = state
            .effective_permissions_for(&account, &cert.kind, resource)
            .ok_or(Rejection::Forbidden)?;
        let cur_perms = self
            .current_state
            .effective_permissions_for(&account, &cert.kind, resource)
            .ok_or(Rejection::Forbidden)?;
        Ok((account, cert, hist_perms.intersection(cur_perms)))
    }

    pub(super) fn resolve_signer(
        &self,
        signer: &SignerV2,
        state: &ResolvedWorkspaceState,
        resource: Option<Id>,
    ) -> Result<ResolvedSigner, Rejection> {
        if let Some(guest) = self.directory.guests.get(&signer.certificate) {
            if guest.tbs.workspace != state.workspace || signer.account_sequence != 0 {
                return Err(Rejection::Invalid);
            }
            let hist_link = state.links.get(&guest.tbs.link).ok_or(Rejection::Pending)?;
            let cur_link = self
                .current_state
                .links
                .get(&guest.tbs.link)
                .ok_or(Rejection::Pending)?;
            if hist_link.revoked_by.is_some() || cur_link.revoked_by.is_some() {
                return Err(Rejection::Forbidden);
            }
            if !guest.tbs.matches_link(cur_link.level, cur_link.expires) {
                return Err(Rejection::Invalid);
            }
            return Ok(ResolvedSigner {
                signing_key: guest.tbs.signing_key.clone(),
                principal: SignerPrincipal::Guest {
                    link: guest.tbs.link,
                    level: guest.tbs.level,
                },
            });
        }
        let (_account, cert, permissions) =
            self.verify_member_signer(signer, state, false, resource)?;
        Ok(ResolvedSigner {
            signing_key: cert.signing_key,
            principal: SignerPrincipal::Member { permissions },
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::account::DeviceKind;
    use crate::federation::{
        AuthorizationEntryContentV2, AuthorizationRefV2, ContentHeaderV2, CreateWorkspaceV2,
        EncryptedMetadataV2, ResourceKeysV2, SignerV2, WorkspaceKeyContextId,
        WorkspaceKeyIdContext, WorkspaceSettingsV2, build_resource_key_item_v2,
        seal_update_batch_v2, workspace_key_id, workspace_metadata_key_v2,
    };
    use crate::testing::{CloneKey, TestAccount};
    use crate::wire::label::aead;
    use crate::wire::ops::{encrypt_v2, signed};

    #[test]
    fn replay_object_and_v2_content_apply_preserve_sequence_tracking_and_atomic_rollback() {
        let mut acct = TestAccount::new();
        let dev = acct.device(DeviceKind::Full);
        let log = acct.log();
        let ws = Id([0x91; 16]);
        let res = Id([0x92; 16]);
        let wk = [0x41; 32];
        let rk = [0x52; 32];

        let wk_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace: ws,
                auth_parents: vec![],
                key_parents: vec![],
                author_certificate: dev.certificate,
            },
            &wk,
        );
        let meta_ctx = WorkspaceKeyContextId {
            workspace: ws,
            workspace_key_id: wk_id,
        };
        let meta_key = workspace_metadata_key_v2(&wk, &meta_ctx).unwrap();
        let private_settings = EncryptedMetadataV2 {
            workspace_key_id: wk_id,
            ciphertext: encrypt_v2(
                meta_key.as_slice(),
                aead::WORKSPACE_METADATA_V2,
                &meta_ctx,
                b"test",
                &dev.certificate,
                0,
            )
            .unwrap(),
        };
        let create = signed(
            &dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![],
                auth_parents: vec![],
                author_account: acct.account,
                author_account_sequence: log.sequence(),
                author_certificate: dev.certificate,
                created: 1,
                operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                    owner_fingerprint: log.fingerprint(),
                    roles: vec![],
                    settings: WorkspaceSettingsV2 {
                        trash_retention_days: 30,
                        history_retention_days: 30,
                        private_settings,
                    },
                    key_id: wk_id,
                }),
            },
        )
        .unwrap();
        let h0 = authorization_entry_hash_v2(&create);
        let mut view = FederatedWorkspaceView::create_v2(
            &create,
            BTreeMap::from([(acct.account, log.clone())]),
        )
        .unwrap();

        let signer = SignerV2 {
            authorization: AuthorizationRefV2 { heads: vec![h0] },
            account_sequence: log.sequence(),
            certificate: dev.certificate,
        };
        let rk_item =
            build_resource_key_item_v2(ws, res, wk_id, &wk, &rk, &[], &dev.certificate, 0, 0)
                .unwrap();
        let rk_id = rk_item.key_id;
        let rk_obj = AnyObject::ResourceKeysV2(
            ResourceKeysV2::sign(ws, wk_id, signer.clone(), vec![rk_item], &dev.key).unwrap(),
        )
        .to_object();
        view.replay_object(&rk_obj).unwrap();

        let mk_update = |sequence: u64, body: &[u8], generation: u32| {
            let batch = seal_update_batch_v2(
                ContentHeaderV2 {
                    workspace: ws,
                    resource: res,
                    resource_key_id: rk_id,
                    signer: signer.clone(),
                    sequence,
                },
                body,
                &rk,
                &dev.key,
                generation,
            )
            .unwrap();
            AnyObject::UpdateBatchV2(batch).to_object()
        };

        let u1_a = mk_update(1, b"first", 0);
        let u1_b = mk_update(1, b"equivocated", 1);
        let u2_a = mk_update(2, b"second", 2);
        let u2_b = mk_update(2, b"second-conflict", 3);

        // 1. replay_object records sequence=1 and rejects equivocated sequence=1.
        let admitted_u1 = view.replay_object(&u1_a).unwrap();
        assert!(!admitted_u1.existing);
        assert!(view.replay_object(&u1_a).unwrap().existing);
        assert_eq!(view.replay_object(&u1_b), Err(Rejection::Duplicate));

        // 2. Multi-object content apply rolls back newly inserted sequence=2 when
        //    a later object in the same submission fails, while preserving sequence=1.
        let failed = view.apply(&Submission {
            objects: vec![u2_a.clone(), u2_b.clone()],
        });
        assert_eq!(failed, Err((1, Rejection::Duplicate)));
        // Sequence 1 is still tracked:
        assert_eq!(view.replay_object(&u1_b), Err(Rejection::Duplicate));
        // Sequence 2 was rolled back cleanly so u2_b can now be admitted fresh:
        let admitted_u2 = view
            .apply(&Submission {
                objects: vec![u2_b],
            })
            .unwrap();
        assert!(!admitted_u2[0].existing);
        assert_eq!(
            view.apply(&Submission {
                objects: vec![u2_a],
            }),
            Err((0, Rejection::Duplicate))
        );
    }

    #[test]
    fn replay_object_rolls_back_dag_heads_when_concurrently_removed_member_entry_is_forbidden() {
        use crate::authorization::RemoveMember;
        use crate::federation::{AddMemberV2, RoleDefinitionV2, derive_role_id};

        let mut owner_acct = TestAccount::new();
        let owner_dev = owner_acct.device(DeviceKind::Full);
        let owner_log = owner_acct.log();

        let mut bob_acct = TestAccount::new();
        let bob_dev = bob_acct.device(DeviceKind::Full);
        let bob_log = bob_acct.log();

        let ws = Id([0xA7; 16]);
        let wk = [0x61; 32];
        let wk_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace: ws,
                auth_parents: vec![],
                key_parents: vec![],
                author_certificate: owner_dev.certificate,
            },
            &wk,
        );
        let meta_ctx = WorkspaceKeyContextId {
            workspace: ws,
            workspace_key_id: wk_id,
        };
        let meta_key = workspace_metadata_key_v2(&wk, &meta_ctx).unwrap();
        let enc_meta = |plaintext: &[u8], generation: u32| EncryptedMetadataV2 {
            workspace_key_id: wk_id,
            ciphertext: encrypt_v2(
                meta_key.as_slice(),
                aead::WORKSPACE_METADATA_V2,
                &meta_ctx,
                plaintext,
                &owner_dev.certificate,
                generation,
            )
            .unwrap(),
        };

        let admin_salt = [0x11; 16];
        let admin_role = derive_role_id(ws, owner_acct.account, owner_dev.certificate, admin_salt);
        let create = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![],
                auth_parents: vec![],
                author_account: owner_acct.account,
                author_account_sequence: owner_log.sequence(),
                author_certificate: owner_dev.certificate,
                created: 1,
                operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                    owner_fingerprint: owner_log.fingerprint(),
                    roles: vec![RoleDefinitionV2 {
                        role: admin_role,
                        salt: admin_salt,
                        name: enc_meta(b"Admin", 0),
                        permissions: Permissions::ALL,
                    }],
                    settings: WorkspaceSettingsV2 {
                        trash_retention_days: 30,
                        history_retention_days: 30,
                        private_settings: enc_meta(b"ws", 1),
                    },
                    key_id: wk_id,
                }),
            },
        )
        .unwrap();
        let h0 = authorization_entry_hash_v2(&create);

        let mut view = FederatedWorkspaceView::create_v2(
            &create,
            BTreeMap::from([
                (owner_acct.account, owner_log.clone()),
                (bob_acct.account, bob_log.clone()),
            ]),
        )
        .unwrap();

        // Owner adds Bob with `admin_role` (`Permissions::ALL`).
        let add_bob = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![h0],
                auth_parents: vec![h0],
                author_account: owner_acct.account,
                author_account_sequence: owner_log.sequence(),
                author_certificate: owner_dev.certificate,
                created: 2,
                operation: OperationV2::AddMember(AddMemberV2 {
                    account: bob_acct.account,
                    identity_fingerprint: bob_log.fingerprint(),
                    role: admin_role,
                    home_server: None,
                    address: None,
                }),
            },
        )
        .unwrap();
        let h_add = authorization_entry_hash_v2(&add_bob);
        view.replay_object(&AnyObject::AuthorizationEntryV2(add_bob).to_object())
            .unwrap();

        // Owner removes Bob at `h_remove` (referencing `h_add`).
        let remove_bob = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![h_add],
                auth_parents: vec![h_add],
                author_account: owner_acct.account,
                author_account_sequence: owner_log.sequence(),
                author_certificate: owner_dev.certificate,
                created: 3,
                operation: OperationV2::RemoveMember(RemoveMember {
                    account: bob_acct.account,
                }),
            },
        )
        .unwrap();
        let h_remove = authorization_entry_hash_v2(&remove_bob);
        view.replay_object(&AnyObject::AuthorizationEntryV2(remove_bob).to_object())
            .unwrap();

        let heads_before = view.dag().all_heads();
        let current_heads_before = view.dag().current_heads();
        assert_eq!(heads_before, vec![h_remove]);

        // Concurrently (referencing `h_add`), Bob signed a valid `DefineRole`
        // entry `bob_entry`, which passes `dag.insert_v2` signature/parent checks
        // and is then rejected as `Rejection::Forbidden` by state resolution.
        let bob_role_salt = [0x22; 16];
        let bob_role = derive_role_id(ws, bob_acct.account, bob_dev.certificate, bob_role_salt);
        let bob_role_name = EncryptedMetadataV2 {
            workspace_key_id: wk_id,
            ciphertext: encrypt_v2(
                meta_key.as_slice(),
                aead::WORKSPACE_METADATA_V2,
                &meta_ctx,
                b"BobRole",
                &bob_dev.certificate,
                0,
            )
            .unwrap(),
        };
        let bob_entry = signed(
            &bob_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![h_add],
                auth_parents: vec![h_add],
                author_account: bob_acct.account,
                author_account_sequence: bob_log.sequence(),
                author_certificate: bob_dev.certificate,
                created: 4,
                operation: OperationV2::DefineRole(RoleDefinitionV2 {
                    role: bob_role,
                    salt: bob_role_salt,
                    name: bob_role_name,
                    permissions: Permissions::NONE,
                }),
            },
        )
        .unwrap();
        let h_bob = authorization_entry_hash_v2(&bob_entry);
        let bob_obj = AnyObject::AuthorizationEntryV2(bob_entry).to_object();

        assert_eq!(view.replay_object(&bob_obj), Err(Rejection::Forbidden));
        assert!(
            view.dag().node(&h_bob).is_none(),
            "rejected DAG node must be rolled back on replay_object Err"
        );
        assert_eq!(view.dag().all_heads(), heads_before);
        assert_eq!(view.dag().current_heads(), current_heads_before);
    }

    #[test]
    fn verify_member_signer_returns_pending_when_account_log_is_behind_new_device() {
        let mut acct = TestAccount::new();
        let dev1 = acct.device(DeviceKind::Full);
        let stale_log = acct.log();
        let ws = Id([0xB1; 16]);
        let res = Id([0xB2; 16]);
        let wk = [0x31; 32];
        let rk = [0x32; 32];

        let wk_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace: ws,
                auth_parents: vec![],
                key_parents: vec![],
                author_certificate: dev1.certificate,
            },
            &wk,
        );
        let meta_ctx = WorkspaceKeyContextId {
            workspace: ws,
            workspace_key_id: wk_id,
        };
        let meta_key = workspace_metadata_key_v2(&wk, &meta_ctx).unwrap();
        let private_settings = EncryptedMetadataV2 {
            workspace_key_id: wk_id,
            ciphertext: encrypt_v2(
                meta_key.as_slice(),
                aead::WORKSPACE_METADATA_V2,
                &meta_ctx,
                b"ws",
                &dev1.certificate,
                0,
            )
            .unwrap(),
        };
        let create = signed(
            &dev1.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![],
                auth_parents: vec![],
                author_account: acct.account,
                author_account_sequence: stale_log.sequence(),
                author_certificate: dev1.certificate,
                created: 1,
                operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                    owner_fingerprint: stale_log.fingerprint(),
                    roles: vec![],
                    settings: WorkspaceSettingsV2 {
                        trash_retention_days: 30,
                        history_retention_days: 30,
                        private_settings,
                    },
                    key_id: wk_id,
                }),
            },
        )
        .unwrap();
        let h0 = authorization_entry_hash_v2(&create);
        let mut view = FederatedWorkspaceView::create_v2(
            &create,
            BTreeMap::from([(acct.account, stale_log.clone())]),
        )
        .unwrap();

        let rk_item =
            build_resource_key_item_v2(ws, res, wk_id, &wk, &rk, &[], &dev1.certificate, 0, 0)
                .unwrap();
        let rk_id = rk_item.key_id;
        let rk_obj = AnyObject::ResourceKeysV2(
            ResourceKeysV2::sign(
                ws,
                wk_id,
                SignerV2 {
                    authorization: AuthorizationRefV2 { heads: vec![h0] },
                    account_sequence: stale_log.sequence(),
                    certificate: dev1.certificate,
                },
                vec![rk_item],
                &dev1.key,
            )
            .unwrap(),
        )
        .to_object();
        view.replay_object(&rk_obj).unwrap();

        // Enroll a second device on `acct`, advancing `account_sequence`, without
        // updating `view`'s AccountLog yet.
        let dev2 = acct.device(DeviceKind::Full);
        let fresh_log = acct.log();
        assert!(fresh_log.sequence() > stale_log.sequence());

        let batch = seal_update_batch_v2(
            ContentHeaderV2 {
                workspace: ws,
                resource: res,
                resource_key_id: rk_id,
                signer: SignerV2 {
                    authorization: AuthorizationRefV2 { heads: vec![h0] },
                    account_sequence: fresh_log.sequence(),
                    certificate: dev2.certificate,
                },
                sequence: 1,
            },
            b"from new device",
            &rk,
            &dev2.key,
            0,
        )
        .unwrap();
        let sub = Submission {
            objects: vec![AnyObject::UpdateBatchV2(batch).to_object()],
        };

        // Before `fresh_log` arrives, the view must park this as Pending, NOT Forbidden.
        assert_eq!(view.apply(&sub), Err((0, Rejection::Pending)));

        // Once `fresh_log` arrives, admission succeeds.
        view.update_account(fresh_log);
        assert!(view.apply(&sub).is_ok());
    }

    #[test]
    fn recipient_encryption_generation_pending_when_ahead_and_ok_on_historical_replay() {
        use crate::federation::{AddMemberV2, WorkspaceKeyContextV2, deliver_workspace_key_v2};

        let mut alice = TestAccount::new();
        let alice_dev = alice.device(DeviceKind::Full);
        let alice_log = alice.log();

        let mut bob = TestAccount::new();
        let bob_dev1 = bob.device(DeviceKind::Full);
        let bob_dev2 = bob.device(DeviceKind::Full);
        let cert_key = bob.certification.clone_key();
        bob.push(
            &cert_key,
            sig_label::ACCOUNT_ENCRYPTION_KEY,
            crate::account::AccountRecordBody::AccountEncryptionKey(crate::account::KeyRecord {
                generation: 0,
                key: crate::testing::kem_public(),
            }),
        );
        let bob_log_gen0 = bob.log();
        let bob_enc0 = bob_log_gen0.usable_encryption_key().unwrap().clone();
        assert_eq!(bob_enc0.generation, 0);

        let ws = Id([0xC1; 16]);
        let wk = [0x71; 32];
        let wk_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace: ws,
                auth_parents: vec![],
                key_parents: vec![],
                author_certificate: alice_dev.certificate,
            },
            &wk,
        );
        let meta_ctx = WorkspaceKeyContextId {
            workspace: ws,
            workspace_key_id: wk_id,
        };
        let meta_key = workspace_metadata_key_v2(&wk, &meta_ctx).unwrap();
        let private_settings = EncryptedMetadataV2 {
            workspace_key_id: wk_id,
            ciphertext: encrypt_v2(
                meta_key.as_slice(),
                aead::WORKSPACE_METADATA_V2,
                &meta_ctx,
                b"ws",
                &alice_dev.certificate,
                0,
            )
            .unwrap(),
        };
        let create = signed(
            &alice_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![],
                auth_parents: vec![],
                author_account: alice.account,
                author_account_sequence: alice_log.sequence(),
                author_certificate: alice_dev.certificate,
                created: 1,
                operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                    owner_fingerprint: alice_log.fingerprint(),
                    roles: vec![],
                    settings: WorkspaceSettingsV2 {
                        trash_retention_days: 30,
                        history_retention_days: 30,
                        private_settings,
                    },
                    key_id: wk_id,
                }),
            },
        )
        .unwrap();
        let h0 = authorization_entry_hash_v2(&create);

        let mut view = FederatedWorkspaceView::create_v2(
            &create,
            BTreeMap::from([
                (alice.account, alice_log.clone()),
                (bob.account, bob_log_gen0.clone()),
            ]),
        )
        .unwrap();

        let add_bob = signed(
            &alice_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![h0],
                auth_parents: vec![h0],
                author_account: alice.account,
                author_account_sequence: alice_log.sequence(),
                author_certificate: alice_dev.certificate,
                created: 2,
                operation: OperationV2::AddMember(AddMemberV2 {
                    account: bob.account,
                    identity_fingerprint: bob_log_gen0.fingerprint(),
                    role: Id::OWNER_ROLE,
                    home_server: None,
                    address: None,
                }),
            },
        )
        .unwrap();
        let h_add = authorization_entry_hash_v2(&add_bob);
        view.replay_object(&AnyObject::AuthorizationEntryV2(add_bob).to_object())
            .unwrap();

        let signer = SignerV2 {
            authorization: AuthorizationRefV2 { heads: vec![h_add] },
            account_sequence: alice_log.sequence(),
            certificate: alice_dev.certificate,
        };
        let delivery_gen0 = AnyObject::WorkspaceKeyDeliveryV2(
            deliver_workspace_key_v2(
                WorkspaceKeyContextV2 {
                    workspace: ws,
                    workspace_key_id: wk_id,
                    recipient_account: bob.account,
                    encryption_generation: 0,
                },
                &wk,
                &bob_enc0.key,
                signer.clone(),
                &alice_dev.key,
            )
            .unwrap(),
        )
        .to_object();

        // Bob revokes dev2 and rotates encryption key to generation 1.
        let _ = bob_dev1;
        bob.revoke(&bob_dev2);
        let cert_key = bob.certification.clone_key();
        bob.push(
            &cert_key,
            sig_label::ACCOUNT_ENCRYPTION_KEY,
            crate::account::AccountRecordBody::AccountEncryptionKey(crate::account::KeyRecord {
                generation: 1,
                key: crate::testing::kem_public(),
            }),
        );
        let bob_log_gen1 = bob.log();
        let bob_enc1 = bob_log_gen1.usable_encryption_key().unwrap().clone();
        assert_eq!(bob_enc1.generation, 1);

        let delivery_gen1 = AnyObject::WorkspaceKeyDeliveryV2(
            deliver_workspace_key_v2(
                WorkspaceKeyContextV2 {
                    workspace: ws,
                    workspace_key_id: wk_id,
                    recipient_account: bob.account,
                    encryption_generation: 1,
                },
                &wk,
                &bob_enc1.key,
                signer,
                &alice_dev.key,
            )
            .unwrap(),
        )
        .to_object();

        // 1. View still has bob_log_gen0 -> delivery_gen1 must be Pending (not Invalid).
        assert_eq!(
            view.apply(&Submission {
                objects: vec![delivery_gen1.clone()],
            }),
            Err((0, Rejection::Pending))
        );

        // 2. Update view to bob_log_gen1 -> delivery_gen1 succeeds.
        view.update_account(bob_log_gen1);
        assert!(
            view.apply(&Submission {
                objects: vec![delivery_gen1],
            })
            .is_ok()
        );

        // 3. Live admission of stale delivery_gen0 is still Invalid,
        //    but historical replay via `replay_object` succeeds!
        assert_eq!(
            view.apply(&Submission {
                objects: vec![delivery_gen0.clone()],
            }),
            Err((0, Rejection::Invalid))
        );
        assert!(view.replay_object(&delivery_gen0).is_ok());
    }

    #[test]
    fn delivery_before_add_member_returns_pending_and_after_removal_returns_forbidden() {
        use crate::authorization::RemoveMember;
        use crate::federation::{AddMemberV2, WorkspaceKeyContextV2, deliver_workspace_key_v2};

        let mut alice = TestAccount::new();
        let alice_dev = alice.device(DeviceKind::Full);
        let alice_log = alice.log();

        let mut bob = TestAccount::new();
        let _bob_dev = bob.device(DeviceKind::Full);
        let cert_key = bob.certification.clone_key();
        bob.push(
            &cert_key,
            sig_label::ACCOUNT_ENCRYPTION_KEY,
            crate::account::AccountRecordBody::AccountEncryptionKey(crate::account::KeyRecord {
                generation: 0,
                key: crate::testing::kem_public(),
            }),
        );
        let bob_log = bob.log();
        let bob_enc = bob_log.usable_encryption_key().unwrap().clone();

        let ws = Id([0xD1; 16]);
        let wk = [0x81; 32];
        let wk_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace: ws,
                auth_parents: vec![],
                key_parents: vec![],
                author_certificate: alice_dev.certificate,
            },
            &wk,
        );
        let meta_ctx = WorkspaceKeyContextId {
            workspace: ws,
            workspace_key_id: wk_id,
        };
        let meta_key = workspace_metadata_key_v2(&wk, &meta_ctx).unwrap();
        let private_settings = EncryptedMetadataV2 {
            workspace_key_id: wk_id,
            ciphertext: encrypt_v2(
                meta_key.as_slice(),
                aead::WORKSPACE_METADATA_V2,
                &meta_ctx,
                b"ws",
                &alice_dev.certificate,
                0,
            )
            .unwrap(),
        };
        let create = signed(
            &alice_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![],
                auth_parents: vec![],
                author_account: alice.account,
                author_account_sequence: alice_log.sequence(),
                author_certificate: alice_dev.certificate,
                created: 1,
                operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                    owner_fingerprint: alice_log.fingerprint(),
                    roles: vec![],
                    settings: WorkspaceSettingsV2 {
                        trash_retention_days: 30,
                        history_retention_days: 30,
                        private_settings,
                    },
                    key_id: wk_id,
                }),
            },
        )
        .unwrap();
        let h0 = authorization_entry_hash_v2(&create);

        let mut view = FederatedWorkspaceView::create_v2(
            &create,
            BTreeMap::from([
                (alice.account, alice_log.clone()),
                (bob.account, bob_log.clone()),
            ]),
        )
        .unwrap();

        // Delivery citing h0 (before AddMember / AcceptInvite arrives) must be Pending.
        let delivery = AnyObject::WorkspaceKeyDeliveryV2(
            deliver_workspace_key_v2(
                WorkspaceKeyContextV2 {
                    workspace: ws,
                    workspace_key_id: wk_id,
                    recipient_account: bob.account,
                    encryption_generation: bob_enc.generation,
                },
                &wk,
                &bob_enc.key,
                SignerV2 {
                    authorization: AuthorizationRefV2 { heads: vec![h0] },
                    account_sequence: alice_log.sequence(),
                    certificate: alice_dev.certificate,
                },
                &alice_dev.key,
            )
            .unwrap(),
        )
        .to_object();

        assert_eq!(
            view.apply(&Submission {
                objects: vec![delivery.clone()],
            }),
            Err((0, Rejection::Pending))
        );

        // Once AddMember(bob) arrives, retrying delivery succeeds.
        let add_bob = signed(
            &alice_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![h0],
                auth_parents: vec![h0],
                author_account: alice.account,
                author_account_sequence: alice_log.sequence(),
                author_certificate: alice_dev.certificate,
                created: 2,
                operation: OperationV2::AddMember(AddMemberV2 {
                    account: bob.account,
                    identity_fingerprint: bob_log.fingerprint(),
                    role: Id::OWNER_ROLE,
                    home_server: None,
                    address: None,
                }),
            },
        )
        .unwrap();
        let h_add = authorization_entry_hash_v2(&add_bob);
        view.replay_object(&AnyObject::AuthorizationEntryV2(add_bob).to_object())
            .unwrap();
        assert!(
            view.apply(&Submission {
                objects: vec![delivery.clone()],
            })
            .is_ok()
        );

        // Once bob is removed, delivery to bob must be Forbidden (not Pending).
        let remove_bob = signed(
            &alice_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![h_add],
                auth_parents: vec![h_add],
                author_account: alice.account,
                author_account_sequence: alice_log.sequence(),
                author_certificate: alice_dev.certificate,
                created: 3,
                operation: OperationV2::RemoveMember(RemoveMember {
                    account: bob.account,
                }),
            },
        )
        .unwrap();
        view.replay_object(&AnyObject::AuthorizationEntryV2(remove_bob).to_object())
            .unwrap();
        assert_eq!(
            view.apply(&Submission {
                objects: vec![delivery],
            }),
            Err((0, Rejection::Forbidden))
        );
    }

    #[test]
    fn admit_content_v2_returns_pending_for_unseen_rotated_resource_key() {
        let mut acct = TestAccount::new();
        let dev = acct.device(DeviceKind::Full);
        let log = acct.log();
        let ws = Id([0xE1; 16]);
        let res = Id([0xE2; 16]);
        let wk = [0x91; 32];
        let rk1 = [0x92; 32];
        let rk2 = [0x93; 32];

        let wk_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace: ws,
                auth_parents: vec![],
                key_parents: vec![],
                author_certificate: dev.certificate,
            },
            &wk,
        );
        let meta_ctx = WorkspaceKeyContextId {
            workspace: ws,
            workspace_key_id: wk_id,
        };
        let meta_key = workspace_metadata_key_v2(&wk, &meta_ctx).unwrap();
        let private_settings = EncryptedMetadataV2 {
            workspace_key_id: wk_id,
            ciphertext: encrypt_v2(
                meta_key.as_slice(),
                aead::WORKSPACE_METADATA_V2,
                &meta_ctx,
                b"ws",
                &dev.certificate,
                0,
            )
            .unwrap(),
        };
        let create = signed(
            &dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![],
                auth_parents: vec![],
                author_account: acct.account,
                author_account_sequence: log.sequence(),
                author_certificate: dev.certificate,
                created: 1,
                operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                    owner_fingerprint: log.fingerprint(),
                    roles: vec![],
                    settings: WorkspaceSettingsV2 {
                        trash_retention_days: 30,
                        history_retention_days: 30,
                        private_settings,
                    },
                    key_id: wk_id,
                }),
            },
        )
        .unwrap();
        let h0 = authorization_entry_hash_v2(&create);
        let mut view = FederatedWorkspaceView::create_v2(
            &create,
            BTreeMap::from([(acct.account, log.clone())]),
        )
        .unwrap();

        let signer = SignerV2 {
            authorization: AuthorizationRefV2 { heads: vec![h0] },
            account_sequence: log.sequence(),
            certificate: dev.certificate,
        };
        let rk1_item =
            build_resource_key_item_v2(ws, res, wk_id, &wk, &rk1, &[], &dev.certificate, 0, 0)
                .unwrap();
        let rk1_id = rk1_item.key_id;
        let rk1_obj = AnyObject::ResourceKeysV2(
            ResourceKeysV2::sign(ws, wk_id, signer.clone(), vec![rk1_item], &dev.key).unwrap(),
        )
        .to_object();
        view.replay_object(&rk1_obj).unwrap();

        // Build rotated rk2 (chained onto rk1) and an UpdateBatchV2 under rk2.
        let rk2_item = build_resource_key_item_v2(
            ws,
            res,
            wk_id,
            &wk,
            &rk2,
            &[(rk1_id, &rk1)],
            &dev.certificate,
            1,
            1,
        )
        .unwrap();
        let rk2_id = rk2_item.key_id;
        let rk2_obj = AnyObject::ResourceKeysV2(
            ResourceKeysV2::sign(ws, wk_id, signer.clone(), vec![rk2_item], &dev.key).unwrap(),
        )
        .to_object();

        let update_rk2 = AnyObject::UpdateBatchV2(
            seal_update_batch_v2(
                ContentHeaderV2 {
                    workspace: ws,
                    resource: res,
                    resource_key_id: rk2_id,
                    signer: signer.clone(),
                    sequence: 1,
                },
                b"encrypted under rk2",
                &rk2,
                &dev.key,
                0,
            )
            .unwrap(),
        )
        .to_object();

        // Before rk2_obj arrives, update_rk2 must be Pending (not Forbidden).
        assert_eq!(
            view.apply(&Submission {
                objects: vec![update_rk2.clone()],
            }),
            Err((0, Rejection::Pending))
        );

        // Once rk2_obj arrives, update_rk2 succeeds, while superseded rk1 is Forbidden.
        view.replay_object(&rk2_obj).unwrap();
        assert!(
            view.apply(&Submission {
                objects: vec![update_rk2],
            })
            .is_ok()
        );
        let stale_rk1_update = AnyObject::UpdateBatchV2(
            seal_update_batch_v2(
                ContentHeaderV2 {
                    workspace: ws,
                    resource: res,
                    resource_key_id: rk1_id,
                    signer,
                    sequence: 2,
                },
                b"stale rk1",
                &rk1,
                &dev.key,
                1,
            )
            .unwrap(),
        )
        .to_object();
        assert_eq!(
            view.apply(&Submission {
                objects: vec![stale_rk1_update],
            }),
            Err((0, Rejection::Forbidden))
        );
    }
}
