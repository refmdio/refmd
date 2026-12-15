//! Unified federated workspace view (Plan Y single runtime engine).
//!
//! Supports:
//! - Native v2 Content-Addressed Key DAG workspaces (`create_v2`).
//! - Legacy v1 workspaces (`create_legacy_v1`) that admit legacy v1 objects
//!   until a one-way `ReplaceWorkspaceKeyV2(ProtocolUpgrade)` entry is
//!   inserted, after which v1 writes are permanently rejected and the workspace
//!   operates purely in v2 DAG mode.

use std::collections::{BTreeMap, BTreeSet};

use super::dag::{
    AuthorizationEntryV2, AuthorizationRefV2, OperationV2, ResourcePurgeTombstone,
    ResourceTrashEvent, SignerV2, authorization_entry_hash_v2,
};
use super::keys::{
    AuditEntryV2, AuditKeyDeliveryV2, ContentHeaderV2, GuestKeyDeliveryV2, GuestProfileV2,
    LinkKeysV2, MemberProfileV2, NotificationV2, ResourceKeyExcerptV2, ResourceKeysV2,
    WorkspaceKeyDeliveryV2,
};
use super::state_res::{
    AuthorizationDag, DagError, ResolvedWorkspaceState, ResourceKeyDag, ResourceKeyDagError,
    ResourceKeyNode,
};
use crate::acceptance::Verified;
use crate::account::{AccountLog, DeviceCertificate, DeviceKind};
use crate::authorization::{AuthorizationEntry, Permission, Permissions, ShareLevel};
use crate::keys::{GuestCertificate, guest_certificate_hash, verify_guest_certificate};
use crate::sync::{
    Admitted, AnyObject, Object, Rejection, Submission, Summary, WorkspaceView as LegacyV1View,
};
use crate::wire::label::{SignatureLabel, signature as sig_label};
use crate::wire::ops::verify_signed;
use crate::wire::{Hash, Id, SignaturePublicKey, Signed, encode};

/// Unified workspace view backed by [`AuthorizationDag`] and [`ResourceKeyDag`],
/// with a frozen legacy v1 view shim for pre-upgrade v1 workspaces.
#[derive(Clone, Debug)]
pub struct FederatedWorkspaceView {
    dag: AuthorizationDag,
    current_state: ResolvedWorkspaceState,
    directory: Verified,
    /// Present only for workspaces created as legacy v1 while they have not yet
    /// crossed the one-way `ProtocolUpgrade` ratchet.
    legacy_v1: Option<LegacyV1View>,
    resource_dags: BTreeMap<Id, ResourceKeyDag>,
    /// Content deduplication table: `(resource, signer_certificate, sequence) -> sha384(object)`.
    sequences: BTreeMap<(Id, Hash, u64), Hash>,
    track_sequences: bool,
    excerpts: bool,
    /// Resources permanently purged by a signed `ResourcePurgeTombstone`.
    purged_resources: BTreeSet<Id>,
}

/// Resolved signer details for a v2 object.
struct ResolvedSigner {
    signing_key: SignaturePublicKey,
    principal: SignerPrincipal,
}

enum SignerPrincipal {
    Member {
        permissions: Permissions,
    },
    Guest {
        link: Id,
        level: ShareLevel,
    },
}

impl FederatedWorkspaceView {
    /// Creates a native v2 workspace view from its root `CreateWorkspace` entry.
    pub fn create_v2(
        entry: &AuthorizationEntryV2,
        accounts: BTreeMap<Id, AccountLog>,
    ) -> Result<Self, Rejection> {
        let directory = Verified {
            accounts,
            guests: BTreeMap::new(),
        };
        let mut dag =
            AuthorizationDag::create_v2(entry, &directory.accounts).map_err(dag_rejection)?;
        let current_state = dag
            .resolve_current(&directory.accounts)
            .map_err(dag_rejection)?;
        Ok(Self {
            dag,
            current_state,
            directory,
            legacy_v1: None,
            resource_dags: BTreeMap::new(),
            sequences: BTreeMap::new(),
            track_sequences: true,
            excerpts: false,
            purged_resources: BTreeSet::new(),
        })
    }

    /// Creates a workspace view from a legacy v1 creation entry. The view
    /// admits v1 objects until a one-way `ProtocolUpgrade` v2 entry is applied.
    pub fn create_legacy_v1(
        entry: &AuthorizationEntry,
        accounts: BTreeMap<Id, AccountLog>,
    ) -> Result<Self, Rejection> {
        let legacy = LegacyV1View::create(entry, accounts.clone())?;
        let directory = Verified {
            accounts,
            guests: BTreeMap::new(),
        };
        let mut dag =
            AuthorizationDag::create_legacy_v1(entry, &directory.accounts).map_err(dag_rejection)?;
        let current_state = dag
            .resolve_current(&directory.accounts)
            .map_err(dag_rejection)?;
        Ok(Self {
            dag,
            current_state,
            directory,
            legacy_v1: Some(legacy),
            resource_dags: BTreeMap::new(),
            sequences: BTreeMap::new(),
            track_sequences: true,
            excerpts: false,
            purged_resources: BTreeSet::new(),
        })
    }

    /// Admits resource key excerpts (for guest views).
    pub fn for_guest(mut self) -> Self {
        self.excerpts = true;
        if let Some(legacy) = self.legacy_v1.take() {
            self.legacy_v1 = Some(legacy.for_guest());
        }
        self
    }

    /// Disables in-memory sequence deduplication (for DB-backed servers).
    pub fn without_sequence_tracking(mut self) -> Self {
        self.track_sequences = false;
        self.sequences.clear();
        if let Some(legacy) = self.legacy_v1.take() {
            self.legacy_v1 = Some(legacy.without_sequence_tracking());
        }
        self
    }

    /// Whether this workspace has entered v2 DAG mode (either native v2 or
    /// upgraded via `ProtocolUpgrade`).
    pub fn is_v2(&self) -> bool {
        self.dag.has_v2_entries()
    }

    /// The underlying authorization DAG.
    pub fn dag(&self) -> &AuthorizationDag {
        &self.dag
    }

    /// The latest resolved workspace state at `dag().current_heads()`.
    pub fn current_state(&self) -> &ResolvedWorkspaceState {
        &self.current_state
    }

    /// The verified account logs and guest certificates.
    pub fn directory(&self) -> &Verified {
        &self.directory
    }

    /// The resource key DAG for a resource, if any v2 keys have been admitted.
    pub fn resource_keys_v2(&self, resource: &Id) -> Option<&ResourceKeyDag> {
        self.resource_dags.get(resource)
    }

    /// Whether `resource` has been permanently purged by a verified tombstone.
    pub fn is_resource_purged(&self, resource: &Id) -> bool {
        self.purged_resources.contains(resource)
    }

    /// The distinct homeserver domains currently participating in this workspace.
    pub fn participating_servers(&self) -> BTreeSet<String> {
        self.current_state
            .participating_servers(&self.directory.accounts)
    }

    /// Eclipse-attack warning helper: detects whether an incoming frontier fails
    /// to causally include a locally accepted removal or device-revocation key
    /// rotation.
    pub fn is_stale_branch_change(
        &mut self,
        incoming_frontier: &AuthorizationRefV2,
    ) -> Result<bool, Rejection> {
        self.dag
            .is_stale_branch_change(incoming_frontier, &self.directory.accounts)
            .map_err(dag_rejection)
    }

    /// Updates an account's verified log and re-resolves the current DAG state
    /// (so newly learned device revocations immediately reflect in state).
    pub fn update_account(&mut self, log: AccountLog) {
        if let Some(legacy) = self.legacy_v1.as_mut() {
            legacy.update_account(log.clone());
        }
        self.directory.accounts.insert(log.account(), log);
        if let Ok(resolved) = self.dag.resolve_current(&self.directory.accounts) {
            self.current_state = resolved;
        }
    }

    /// Evaluates a submission without mutating the view.
    pub fn evaluate(
        &mut self,
        submission: &Submission,
    ) -> Result<Vec<Admitted>, (usize, Rejection)> {
        let mut clone = self.clone();
        clone.apply(submission)
    }

    /// Evaluates and atomically applies a submission. On any rejection the view
    /// is completely rolled back.
    pub fn apply(&mut self, submission: &Submission) -> Result<Vec<Admitted>, (usize, Rejection)> {
        let saved = self.clone();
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
        Ok(admitted)
    }

    fn admit(&mut self, object: &Object) -> Result<Admitted, Rejection> {
        let parsed = object.parse().map_err(|_| Rejection::Invalid)?;

        // If still in legacy v1 mode, handle v1 objects via the frozen shim
        // while keeping the DAG mirrored, and allow the one-way upgrade entry.
        if !self.is_v2() && !object.object_type.is_v2() {
            return self.admit_legacy_v1(object, &parsed);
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
                    self.current_state = self
                        .dag
                        .resolve_current(&self.directory.accounts)
                        .map_err(dag_rejection)?;
                    // One-way ratchet: drop the legacy v1 shim once upgraded.
                    self.legacy_v1 = None;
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
                self.admit_workspace_key_delivery_v2(delivery)?;
                summary.recipient_account = Some(delivery.tbs.context.recipient_account);
                summary.signer_certificate = Some(delivery.tbs.signer.certificate);
            }

            AnyObject::AuditKeyDeliveryV2(delivery) => {
                self.admit_audit_key_delivery_v2(delivery)?;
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
                    &batch.tbs.header,
                    Some(&batch.tbs.ciphertext.sender_certificate),
                    object,
                    Permission::Edit,
                    ShareLevel::Edit,
                    sig_label::UPDATE_BATCH_V2,
                    batch,
                )?;
                content_summary_v2(&mut summary, &batch.tbs.header);
            }

            AnyObject::SnapshotV2(snapshot) => {
                existing = self.admit_content_v2(
                    &snapshot.tbs.header,
                    Some(&snapshot.tbs.ciphertext.sender_certificate),
                    object,
                    Permission::Edit,
                    ShareLevel::Edit,
                    sig_label::SNAPSHOT_V2,
                    snapshot,
                )?;
                content_summary_v2(&mut summary, &snapshot.tbs.header);
            }

            AnyObject::AttachmentManifestV2(manifest) => {
                existing = self.admit_content_v2(
                    &manifest.tbs.header,
                    None,
                    object,
                    Permission::Edit,
                    ShareLevel::Edit,
                    sig_label::ATTACHMENT_V2,
                    manifest,
                )?;
                content_summary_v2(&mut summary, &manifest.tbs.header);
            }

            AnyObject::CommentEventV2(event) => {
                existing = self.admit_content_v2(
                    &event.tbs.header,
                    Some(&event.tbs.ciphertext.sender_certificate),
                    object,
                    Permission::Comment,
                    ShareLevel::Comment,
                    sig_label::COMMENT_EVENT_V2,
                    event,
                )?;
                content_summary_v2(&mut summary, &event.tbs.header);
            }

            AnyObject::AuditEntryV2(entry) => {
                self.admit_audit_entry_v2(entry)?;
                summary.signer_certificate = Some(entry.tbs.context.signer.certificate);
            }

            AnyObject::NotificationV2(notification) => {
                self.admit_notification_v2(notification)?;
                summary.recipient_account = Some(notification.tbs.context.recipient_account);
                summary.signer_certificate = Some(notification.tbs.context.signer.certificate);
            }

            AnyObject::MemberProfileV2(profile) => {
                self.admit_member_profile_v2(profile)?;
                summary.signer_certificate = Some(profile.tbs.signer.certificate);
            }

            AnyObject::ResourceTrashEvent(event) => {
                self.admit_trash_event(event)?;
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
        let mut results = legacy
            .apply(&single)
            .map_err(|(_, rejection)| rejection)?;
        let admitted = results.pop().ok_or(Rejection::Invalid)?;

        // Mirror legacy AuthorizationEntry & GuestCertificate into DAG/directory.
        match parsed {
            AnyObject::AuthorizationEntry(entry) => {
                self.dag
                    .insert_legacy_v1(entry, &self.directory.accounts)
                    .map_err(dag_rejection)?;
                self.current_state = self
                    .dag
                    .resolve_current(&self.directory.accounts)
                    .map_err(dag_rejection)?;
            }
            AnyObject::GuestCertificate(cert) => {
                let hash = guest_certificate_hash(cert);
                self.directory.guests.insert(hash, cert.clone());
            }
            _ => {}
        }
        Ok(admitted)
    }

    fn resolve_state(
        &mut self,
        auth_ref: &AuthorizationRefV2,
    ) -> Result<ResolvedWorkspaceState, Rejection> {
        let state = self
            .dag
            .resolve(auth_ref, &self.directory.accounts)
            .map_err(dag_rejection)?;
        if state.deleted {
            return Err(Rejection::Forbidden);
        }
        Ok(state)
    }

    fn verify_member_signer(
        &self,
        signer: &SignerV2,
        state: &ResolvedWorkspaceState,
        require_full_device: bool,
    ) -> Result<(Id, DeviceCertificate, Permissions), Rejection> {
        let mut matched: Option<(Id, DeviceCertificate)> = None;
        for member_id in state.members.keys() {
            let Some(log) = self.directory.accounts.get(member_id) else {
                continue;
            };
            if log.contains_certificate(&signer.certificate) {
                if signer.account_sequence > log.sequence() {
                    return Err(Rejection::Pending);
                }
                let cert = log
                    .certificate_at(&signer.certificate, signer.account_sequence)
                    .ok_or(Rejection::Forbidden)?;
                matched = Some((*member_id, cert.clone()));
                break;
            }
        }
        let (account, cert) = matched.ok_or(Rejection::Forbidden)?;
        if require_full_device && !matches!(cert.kind, DeviceKind::Full) {
            return Err(Rejection::Forbidden);
        }
        let perms = state
            .effective_permissions(&account, &cert.kind)
            .ok_or(Rejection::Forbidden)?;
        Ok((account, cert, perms))
    }

    fn resolve_signer(
        &self,
        signer: &SignerV2,
        state: &ResolvedWorkspaceState,
    ) -> Result<ResolvedSigner, Rejection> {
        if let Some(guest) = self.directory.guests.get(&signer.certificate) {
            if guest.tbs.workspace != state.workspace {
                return Err(Rejection::Invalid);
            }
            let link = state
                .links
                .get(&guest.tbs.link)
                .ok_or(Rejection::Pending)?;
            if link.revoked_by.is_some() {
                return Err(Rejection::Forbidden);
            }
            return Ok(ResolvedSigner {
                signing_key: guest.tbs.signing_key.clone(),
                principal: SignerPrincipal::Guest {
                    link: guest.tbs.link,
                    level: guest.tbs.level,
                },
            });
        }
        let (_account, cert, permissions) = self.verify_member_signer(signer, state, false)?;
        Ok(ResolvedSigner {
            signing_key: cert.signing_key,
            principal: SignerPrincipal::Member { permissions },
        })
    }

    fn admit_workspace_key_delivery_v2(
        &mut self,
        delivery: &WorkspaceKeyDeliveryV2,
    ) -> Result<(), Rejection> {
        let content = &delivery.tbs;
        if content.context.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        let state = self.resolve_state(&content.signer.authorization)?;
        if !state
            .workspace_keys
            .contains_key(&content.context.workspace_key_id)
        {
            return Err(Rejection::Pending);
        }
        let (_, sender_cert, _) = self.verify_member_signer(&content.signer, &state, true)?;
        if !state.members.contains_key(&content.context.recipient_account) {
            return Err(Rejection::Forbidden);
        }
        let recipient_log = self
            .directory
            .accounts
            .get(&content.context.recipient_account)
            .ok_or(Rejection::Pending)?;
        let enc_key = recipient_log.encryption_key().ok_or(Rejection::Pending)?;
        if enc_key.generation != content.context.encryption_generation {
            return Err(Rejection::Invalid);
        }
        verify_signed(
            &sender_cert.signing_key,
            sig_label::WORKSPACE_KEY_V2,
            delivery,
        )
        .map_err(|_| Rejection::Invalid)
    }

    fn admit_audit_key_delivery_v2(
        &mut self,
        delivery: &AuditKeyDeliveryV2,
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
            self.verify_member_signer(&content.signer, &state, true)?;
        if !sender_perms.contains(Permission::ViewAudit) {
            return Err(Rejection::Forbidden);
        }
        let recipient_perms = state
            .effective_permissions(&content.context.recipient_account, &DeviceKind::Full)
            .ok_or(Rejection::Forbidden)?;
        if !recipient_perms.contains(Permission::ViewAudit) {
            return Err(Rejection::Forbidden);
        }
        let recipient_log = self
            .directory
            .accounts
            .get(&content.context.recipient_account)
            .ok_or(Rejection::Pending)?;
        let enc_key = recipient_log.encryption_key().ok_or(Rejection::Pending)?;
        if enc_key.generation != content.context.encryption_generation {
            return Err(Rejection::Invalid);
        }
        verify_signed(
            &sender_cert.signing_key,
            sig_label::AUDIT_KEY_V2,
            delivery,
        )
        .map_err(|_| Rejection::Invalid)
    }

    fn admit_resource_keys_v2(&mut self, keys: &ResourceKeysV2) -> Result<(), Rejection> {
        let batch = &keys.batch.tbs;
        if batch.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        let state = self.resolve_state(&batch.signer.authorization)?;
        if !state.workspace_keys.contains_key(&batch.workspace_key_id) {
            return Err(Rejection::Pending);
        }
        let (_, sender_cert, perms) = self.verify_member_signer(&batch.signer, &state, false)?;
        if !perms.contains(Permission::Edit) && !perms.contains(Permission::ManageWorkspace) {
            return Err(Rejection::Forbidden);
        }
        keys.verify(&sender_cert.signing_key)
            .map_err(|_| Rejection::Invalid)?;

        for item in &keys.items {
            if matches!(sender_cert.kind, DeviceKind::Restricted { .. })
                && !item.key_parents.is_empty()
            {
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
            .map_err(resource_dag_rejection)?;
        }
        Ok(())
    }

    fn admit_resource_key_excerpt_v2(
        &mut self,
        excerpt: &ResourceKeyExcerptV2,
    ) -> Result<(), Rejection> {
        let batch = &excerpt.batch.tbs;
        if batch.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        let state = self.resolve_state(&batch.signer.authorization)?;
        if !state.workspace_keys.contains_key(&batch.workspace_key_id) {
            return Err(Rejection::Pending);
        }
        let (_, sender_cert, perms) = self.verify_member_signer(&batch.signer, &state, false)?;
        if !perms.contains(Permission::Edit) && !perms.contains(Permission::ManageWorkspace) {
            return Err(Rejection::Forbidden);
        }
        excerpt
            .verify(&sender_cert.signing_key)
            .map_err(|_| Rejection::Invalid)?;
        let item = &excerpt.item;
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

    fn admit_link_keys_v2(&mut self, record: &LinkKeysV2) -> Result<(), Rejection> {
        let content = &record.tbs;
        if content.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        let state = self.resolve_state(&content.signer.authorization)?;
        let link = state.links.get(&content.link).ok_or(Rejection::Pending)?;
        if link.revoked_by.is_some() {
            return Err(Rejection::Forbidden);
        }
        let (_, sender_cert, perms) = self.verify_member_signer(&content.signer, &state, false)?;
        if !perms.contains(Permission::Share) && !perms.contains(Permission::ManageSharing) {
            return Err(Rejection::Forbidden);
        }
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
        for item in &content.items {
            let dag = self.resource_dags.entry(item.resource).or_default();
            if !dag.contains_valid(&item.resource_key_id) {
                return Err(Rejection::Pending);
            }
            dag.record_link_wrap(item.resource_key_id, content.link);
        }
        Ok(())
    }

    fn admit_guest_certificate_v2(&mut self, cert: &GuestCertificate) -> Result<(), Rejection> {
        if cert.tbs.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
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

    fn admit_guest_profile_v2(&mut self, profile: &GuestProfileV2) -> Result<Id, Rejection> {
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
        if guest.tbs.workspace != content.workspace {
            return Err(Rejection::Invalid);
        }
        let link_id = guest.tbs.link;
        let link = state.links.get(&link_id).ok_or(Rejection::Pending)?;
        if link.revoked_by.is_some() {
            return Err(Rejection::Forbidden);
        }
        let res_dag = self
            .resource_dags
            .get(&content.resource)
            .ok_or(Rejection::Pending)?;
        if !res_dag.contains_valid(&content.resource_key_id)
            || !res_dag.is_wrapped_for_link(&content.resource_key_id, &link_id)
        {
            return Err(Rejection::Forbidden);
        }
        if content.display_name.sender_certificate != content.signer.certificate {
            return Err(Rejection::Invalid);
        }
        verify_signed(&guest.tbs.signing_key, sig_label::GUEST_PROFILE_V2, profile)
            .map_err(|_| Rejection::Invalid)?;
        Ok(link_id)
    }

    fn admit_guest_key_delivery_v2(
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
        if link.revoked_by.is_some() {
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
        let (_, sender_cert, perms) = self.verify_member_signer(&content.signer, &state, false)?;
        if !perms.contains(Permission::Share) && !perms.contains(Permission::ManageSharing) {
            return Err(Rejection::Forbidden);
        }
        verify_signed(
            &sender_cert.signing_key,
            sig_label::GUEST_KEY_V2,
            delivery,
        )
        .map_err(|_| Rejection::Invalid)
    }

    #[allow(clippy::too_many_arguments)]
    fn admit_content_v2<T: crate::wire::Encode>(
        &mut self,
        header: &ContentHeaderV2,
        ciphertext_sender: Option<&Hash>,
        object: &Object,
        required_member_perm: Permission,
        required_guest_level: ShareLevel,
        label: SignatureLabel,
        signed: &Signed<T>,
    ) -> Result<bool, Rejection> {
        if header.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        if let Some(sender_cert) = ciphertext_sender
            && *sender_cert != header.signer.certificate
        {
            return Err(Rejection::Invalid);
        }
        if self.purged_resources.contains(&header.resource) {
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
        if !res_dag.contains_valid(&header.resource_key_id) {
            return Err(Rejection::Pending);
        }

        let resolved = self.resolve_signer(&header.signer, &state)?;
        match resolved.principal {
            SignerPrincipal::Member { permissions, .. } => {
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
                    return Err(Rejection::Forbidden);
                }
            }
        }

        verify_signed(&resolved.signing_key, label, signed).map_err(|_| Rejection::Invalid)?;

        if let Some(digest) = digest {
            self.sequences.insert(seq_key, digest);
        }
        Ok(false)
    }

    fn admit_audit_entry_v2(&mut self, entry: &AuditEntryV2) -> Result<(), Rejection> {
        let content = &entry.tbs;
        if content.context.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        let state = self.resolve_state(&content.context.signer.authorization)?;
        if !state
            .audit_keys
            .contains_key(&content.context.audit_key_id)
        {
            return Err(Rejection::Pending);
        }
        let (_, sender_cert, _) =
            self.verify_member_signer(&content.context.signer, &state, false)?;
        verify_signed(&sender_cert.signing_key, sig_label::AUDIT_ENTRY_V2, entry)
            .map_err(|_| Rejection::Invalid)
    }

    fn admit_notification_v2(&mut self, notification: &NotificationV2) -> Result<(), Rejection> {
        let content = &notification.tbs;
        if content.context.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        let state = self.resolve_state(&content.context.signer.authorization)?;
        let (_, sender_cert, _) =
            self.verify_member_signer(&content.context.signer, &state, false)?;
        if !state
            .members
            .contains_key(&content.context.recipient_account)
        {
            return Err(Rejection::Forbidden);
        }
        let recipient_log = self
            .directory
            .accounts
            .get(&content.context.recipient_account)
            .ok_or(Rejection::Pending)?;
        let enc_key = recipient_log.encryption_key().ok_or(Rejection::Pending)?;
        if enc_key.generation != content.context.encryption_generation {
            return Err(Rejection::Invalid);
        }
        verify_signed(
            &sender_cert.signing_key,
            sig_label::NOTIFICATION_V2,
            notification,
        )
        .map_err(|_| Rejection::Invalid)
    }

    fn admit_member_profile_v2(&mut self, profile: &MemberProfileV2) -> Result<(), Rejection> {
        let content = &profile.tbs;
        if content.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        let state = self.resolve_state(&content.signer.authorization)?;
        if !state
            .workspace_keys
            .contains_key(&content.name.workspace_key_id)
        {
            return Err(Rejection::Pending);
        }
        let (account, sender_cert, _) = self.verify_member_signer(&content.signer, &state, true)?;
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

    fn admit_trash_event(&mut self, event: &ResourceTrashEvent) -> Result<(), Rejection> {
        let content = &event.tbs;
        if content.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        if self.purged_resources.contains(&content.resource) {
            return Err(Rejection::Forbidden);
        }
        let state = self.resolve_state(&content.signer.authorization)?;
        let (_, sender_cert, perms) = self.verify_member_signer(&content.signer, &state, false)?;
        if !perms.contains(Permission::Delete) && !perms.contains(Permission::ManageWorkspace) {
            return Err(Rejection::Forbidden);
        }
        verify_signed(
            &sender_cert.signing_key,
            sig_label::RESOURCE_TRASH,
            event,
        )
        .map_err(|_| Rejection::Invalid)
    }

    fn admit_purge_tombstone(
        &mut self,
        tombstone: &ResourcePurgeTombstone,
    ) -> Result<(), Rejection> {
        let content = &tombstone.tbs;
        if content.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        let state = self.resolve_state(&content.signer.authorization)?;
        let (_, sender_cert, perms) = self.verify_member_signer(&content.signer, &state, false)?;
        if !perms.contains(Permission::Delete) && !perms.contains(Permission::ManageWorkspace) {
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

fn content_summary_v2(summary: &mut Summary, header: &ContentHeaderV2) {
    summary.resources = vec![header.resource];
    summary.signer_certificate = Some(header.signer.certificate);
    summary.header_sequence = Some(header.sequence);
}

fn object_hash(object: &Object) -> Hash {
    Hash(crate::suite::hash::sha384(&[&encode(object)]))
}

fn dag_rejection(error: DagError) -> Rejection {
    match error {
        DagError::MissingParent(_)
        | DagError::UnknownAccount(_)
        | DagError::AccountAhead
        | DagError::UnknownFrontierHead(_) => Rejection::Pending,
        DagError::InvalidSignature | DagError::InvalidCertificate => Rejection::Forbidden,
        DagError::WrongWorkspace
        | DagError::InvalidCreation
        | DagError::DuplicateEntry(_)
        | DagError::LegacyFork { .. }
        | DagError::DowngradeRejected
        | DagError::InvalidMetadataSender
        | DagError::InvalidRoleId
        | DagError::InvalidInvite
        | DagError::TooManyParents => Rejection::Invalid,
    }
}

fn resource_dag_rejection(error: ResourceKeyDagError) -> Rejection {
    match error {
        ResourceKeyDagError::UnknownParent => Rejection::Pending,
        ResourceKeyDagError::DuplicateKeyId
        | ResourceKeyDagError::DuplicateRoot
        | ResourceKeyDagError::PoisonedParent => Rejection::Invalid,
    }
}
