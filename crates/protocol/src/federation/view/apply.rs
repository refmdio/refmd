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
#[path = "tests.rs"]
mod tests;
