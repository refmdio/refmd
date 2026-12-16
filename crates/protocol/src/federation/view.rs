//! Unified federated workspace view (single runtime engine).
//!
//! Supports:
//! - Native v2 Content-Addressed Key DAG workspaces (`create_v2`).
//! - Legacy v1 workspaces (`create_legacy_v1`) that admit legacy v1 objects
//!   (mirroring v1 auth entries, resource keys, and link wraps into the unified
//!   DAG) until a one-way `ReplaceWorkspaceKeyV2(ProtocolUpgrade)` entry is
//!   accepted, after which v1 writes are permanently rejected and the workspace
//!   operates purely in v2 DAG mode.

use std::collections::{BTreeMap, BTreeSet};

use super::dag::{
    AuthorizationEntryV2, AuthorizationRefV2, FederatedInvite, KeyReplacementReasonV2, OperationV2,
    ReplaceWorkspaceKeyV2, ResourcePurgeTombstone, ResourceTrashEvent, SignerV2,
    authorization_entry_hash_v2, federated_invite_hash,
};
use super::keys::{
    AuditEntryV2, AuditKeyDeliveryV2, ContentHeaderV2, GuestKeyDeliveryV2, GuestProfileV2,
    LinkKeysV2, MemberProfileV2, NotificationV2, ResourceKeyBatchContentV2, ResourceKeyExcerptV2,
    ResourceKeyItemV2, ResourceKeysV2, WorkspaceKeyDeliveryV2,
};
use super::state_res::{
    AuthorizationDag, DagError, ResolvedWorkspaceState, ResourceKeyDag, ResourceKeyDagError,
    ResourceKeyNode, SnapshotCandidate, select_base_snapshot_v2,
};
use crate::acceptance::{
    AcceptError, AcceptedInvitationGrant, Context as LegacyContext, INVITATION_CLOCK_SKEW,
    INVITATION_LIFETIME, SERVER_REQUEST_WINDOW, Verified, server_operation_permission,
};
use crate::account::{AccountLog, DeviceCertificate, DeviceKind};
use crate::authorization::{AuthorizationEntry, Permission, Permissions, ShareLevel};
use crate::content::Snapshot;
use crate::keys::{GuestCertificate, guest_certificate_hash, verify_guest_certificate};
use crate::sync::{
    Admitted, AnyObject, Invitation, Object, Rejection, ServerOperation, ServerRequest, Submission,
    Summary, WorkspaceView as LegacyV1View, invitation_email,
};
use crate::wire::label::{SignatureLabel, signature as sig_label};
use crate::wire::ops::verify_signed;
use crate::wire::{Hash, Id, SignaturePublicKey, Signed, Timestamp, encode};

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
    /// Legacy v1 resource key_check lookup: `(resource, version) -> key_check`.
    legacy_resource_key_checks: BTreeMap<(Id, u64), Hash>,
    /// Content deduplication table: `(resource, signer_certificate, sequence) -> sha384(object)`.
    sequences: BTreeMap<(Id, Hash, u64), Hash>,
    track_sequences: bool,
    excerpts: bool,
    /// Resources permanently purged by a signed `ResourcePurgeTombstone`.
    purged_resources: BTreeSet<Id>,
    /// Accepted trash event hashes per resource for causal parent validation.
    trash_events: BTreeMap<Id, BTreeSet<Hash>>,
    /// Maximal (frontier) trash event hashes per resource.
    trash_event_heads: BTreeMap<Id, BTreeSet<Hash>>,
}

/// Resolved signer details for a v2 object.
struct ResolvedSigner {
    signing_key: SignaturePublicKey,
    principal: SignerPrincipal,
}

enum SignerPrincipal {
    Member { permissions: Permissions },
    Guest { link: Id, level: ShareLevel },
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
            legacy_resource_key_checks: BTreeMap::new(),
            sequences: BTreeMap::new(),
            track_sequences: true,
            excerpts: false,
            purged_resources: BTreeSet::new(),
            trash_events: BTreeMap::new(),
            trash_event_heads: BTreeMap::new(),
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
        let mut dag = AuthorizationDag::create_legacy_v1(entry, &directory.accounts)
            .map_err(dag_rejection)?;
        let current_state = dag
            .resolve_current(&directory.accounts)
            .map_err(dag_rejection)?;
        Ok(Self {
            dag,
            current_state,
            directory,
            legacy_v1: Some(legacy),
            resource_dags: BTreeMap::new(),
            legacy_resource_key_checks: BTreeMap::new(),
            sequences: BTreeMap::new(),
            track_sequences: true,
            excerpts: false,
            purged_resources: BTreeSet::new(),
            trash_events: BTreeMap::new(),
            trash_event_heads: BTreeMap::new(),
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

    /// The workspace identifier.
    pub fn workspace(&self) -> Id {
        self.dag.workspace()
    }

    /// Whether this workspace has entered v2 DAG mode (either native v2 or
    /// upgraded via `ProtocolUpgrade`).
    pub fn is_v2(&self) -> bool {
        self.dag.has_v2_entries()
    }

    /// Whether this workspace still contains any legacy v1 authorization
    /// entries (either pure legacy v1 or upgraded-in-place v1+v2).
    pub fn has_legacy_v1_entries(&self) -> bool {
        self.dag.has_legacy_v1_entries()
    }

    /// Read-only access to the frozen legacy v1 view (if this workspace began
    /// in v1). Remains available after `ProtocolUpgrade` strictly for verifying
    /// and reading historical pre-upgrade v1 objects; new v1 writes are always
    /// rejected once `is_v2()` is `true`.
    pub fn frozen_legacy_v1(&self) -> Option<&LegacyV1View> {
        self.legacy_v1.as_ref()
    }

    /// The active legacy v1 view, present only while `!self.is_v2()`.
    pub fn legacy_v1_active(&self) -> Option<&LegacyV1View> {
        (!self.is_v2()).then_some(self.legacy_v1.as_ref()).flatten()
    }

    /// The highest legacy v1 `(version, key_check)` admitted for `resource`.
    pub fn latest_legacy_resource_key_check(&self, resource: &Id) -> Option<(u64, Hash)> {
        self.legacy_resource_key_checks
            .range((*resource, 0)..=(*resource, u64::MAX))
            .next_back()
            .map(|(&(_, version), &check)| (version, check))
    }

    /// Maximal (non-superseded, non-poisoned) v2 resource `key_id`s valid for
    /// `resource` at the current frontier.
    pub fn active_resource_key_ids(&self, resource: &Id) -> BTreeSet<Hash> {
        self.resource_dags
            .get(resource)
            .map(|dag| dag.current_at(&self.dag, &self.current_state.frontier))
            .unwrap_or_default()
    }

    /// Quarantines a poisoned resource key in the in-memory resource key DAG so
    /// it is excluded from active keys.
    pub fn mark_resource_key_poisoned(&mut self, resource: &Id, key_id: Hash) {
        if let Some(dag) = self.resource_dags.get_mut(resource) {
            dag.mark_poisoned(key_id);
        }
    }

    /// Resolves the signing public key of a member device or guest certificate
    /// referenced by a v2 `SignerV2`.
    pub fn signer_public_key_v2(&self, signer: &SignerV2) -> Option<SignaturePublicKey> {
        self.signer_principal_v2(signer).map(|(key, _)| key)
    }

    /// Resolves the signing public key and optional member account ID (`None`
    /// for a guest certificate) referenced by a v2 `SignerV2`.
    pub fn signer_principal_v2(
        &self,
        signer: &SignerV2,
    ) -> Option<(SignaturePublicKey, Option<Id>)> {
        if let Some(guest) = self.directory.guests.get(&signer.certificate) {
            return Some((guest.tbs.signing_key.clone(), None));
        }
        self.directory.accounts.iter().find_map(|(&account, log)| {
            log.certificate_at(&signer.certificate, signer.account_sequence)
                .map(|cert| (cert.signing_key.clone(), Some(account)))
        })
    }

    /// The underlying authorization DAG.
    pub fn dag(&self) -> &AuthorizationDag {
        &self.dag
    }

    /// The latest resolved workspace state across all current DAG heads.
    pub fn current_state(&self) -> &ResolvedWorkspaceState {
        &self.current_state
    }

    /// The verified account logs and guest certificates.
    pub fn directory(&self) -> &Verified {
        &self.directory
    }

    /// The resource key DAG for a resource, if any keys have been admitted.
    pub fn resource_keys_v2(&self, resource: &Id) -> Option<&ResourceKeyDag> {
        self.resource_dags.get(resource)
    }

    /// Whether `resource` has been permanently purged by a verified tombstone.
    pub fn is_resource_purged(&self, resource: &Id) -> bool {
        self.purged_resources.contains(resource)
    }

    /// Current causal frontier (maximal accepted hashes, capped at
    /// `MAX_DAG_PARENTS`) of persistent `ResourceTrashEvent`s for `resource`.
    pub fn trash_event_heads(&self, resource: &Id) -> Vec<Hash> {
        self.trash_event_heads
            .get(resource)
            .map(|heads| {
                heads
                    .iter()
                    .copied()
                    .take(super::dag::MAX_DAG_PARENTS)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The distinct homeserver domains currently participating in this workspace.
    pub fn participating_servers(&self) -> BTreeSet<String> {
        self.current_state
            .participating_servers(&self.directory.accounts)
    }

    /// Returns up to `limit` DAG entry hashes in causal order missing from
    /// `known_heads`.
    pub fn missing_entries(&self, known_heads: &[Hash], limit: usize) -> Vec<Hash> {
        self.dag.missing_from_known(known_heads, limit)
    }

    /// Evaluates a `ServerRequest` against this workspace view (works for both
    /// legacy v1 and upgraded/native v2 workspaces).
    pub fn accept_server_request(
        &self,
        request: &ServerRequest,
        now: Timestamp,
    ) -> Result<Id, AcceptError> {
        if !self.is_v2()
            && let Some(legacy) = &self.legacy_v1
        {
            return LegacyContext::new(legacy.log(), legacy.directory())
                .accept_server_request(request, now);
        }
        let content = &request.tbs;
        if content.workspace != self.dag.workspace() {
            return Err(AcceptError::Invalid);
        }
        if (content.operation == ServerOperation::Publish) == content.content.is_zero() {
            return Err(AcceptError::Invalid);
        }
        if now.abs_diff(content.created) > SERVER_REQUEST_WINDOW {
            return Err(AcceptError::Expired);
        }
        if self.current_state.deleted {
            return Err(AcceptError::Deleted);
        }
        if self.is_resource_purged(&content.resource) {
            return Err(AcceptError::Forbidden);
        }
        let (account, cert) = self.find_active_member_cert(
            &content.signer.certificate,
            content.signer.account_sequence,
        )?;
        let perms = self.current_state.effective_permissions_for(
            &account,
            &cert.kind,
            Some(content.resource),
        );
        let required = server_operation_permission(content.operation);
        if !perms.is_some_and(|p| p.contains(required)) {
            return Err(AcceptError::Forbidden);
        }
        verify_signed(&cert.signing_key, sig_label::SERVER_REQUEST, request)
            .map_err(|_| AcceptError::InvalidSignature)?;
        Ok(account)
    }

    /// Evaluates an email `Invitation` grant against this workspace view (works
    /// for both legacy v1 and upgraded/native v2 workspaces).
    pub fn accept_invitation(
        &self,
        invitation: &Invitation,
        email: &str,
        now: Timestamp,
    ) -> Result<AcceptedInvitationGrant, AcceptError> {
        if !self.is_v2()
            && let Some(legacy) = &self.legacy_v1
        {
            return LegacyContext::new(legacy.log(), legacy.directory())
                .accept_invitation(invitation, email, now);
        }
        let content = &invitation.tbs;
        if content.workspace != self.dag.workspace() {
            return Err(AcceptError::Invalid);
        }
        if content.email != invitation_email(email) {
            return Err(AcceptError::Invalid);
        }
        if content.created > now.saturating_add(INVITATION_CLOCK_SKEW)
            || now.saturating_sub(content.created) > INVITATION_LIFETIME
        {
            return Err(AcceptError::Expired);
        }
        if self.current_state.deleted {
            return Err(AcceptError::Deleted);
        }
        let (account, cert) = self.find_active_member_cert(
            &content.signer.certificate,
            content.signer.account_sequence,
        )?;
        let Some(perms) = self
            .current_state
            .effective_permissions(&account, &cert.kind)
        else {
            return Err(AcceptError::Forbidden);
        };
        let is_owner = self.current_state.is_owner(&account, &cert.kind);
        if !perms.contains(Permission::ManageMembers) {
            return Err(AcceptError::Forbidden);
        }
        let assignable = crate::policy::can_assign_role_decision(
            is_owner,
            perms,
            content.role == Id::OWNER_ROLE,
            self.current_state.roles.get(&content.role).copied(),
        );
        if !assignable {
            return Err(AcceptError::Forbidden);
        }
        verify_signed(&cert.signing_key, sig_label::INVITATION, invitation)
            .map_err(|_| AcceptError::InvalidSignature)?;
        Ok(AcceptedInvitationGrant {
            inviter: account,
            role: content.role,
        })
    }

    /// Verifies a signed `FederatedInvite` against both the inviter's verified
    /// account log and this workspace's current resolved authorization state.
    pub fn verify_federated_invite(
        &self,
        invite: &FederatedInvite,
        inviter_log: &AccountLog,
        now_ts: Timestamp,
    ) -> Result<Hash, AcceptError> {
        verify_federated_invite_against_state(invite, &self.current_state, inviter_log, now_ts)
    }

    /// Selects the base snapshot index among legacy v1 `Snapshot`s.
    pub fn base_snapshot_v1(&self, resource: &Id, snapshots: &[Snapshot]) -> Option<usize> {
        self.legacy_v1
            .as_ref()
            .and_then(|legacy| legacy.base_snapshot(resource, snapshots))
    }

    /// Selects the base snapshot index among v2 `SnapshotV2`s using the
    /// Condorcet-free lexicographic partial order (`select_base_snapshot_v2`),
    /// after verifying each candidate's signature and Rule 4 eligibility
    /// (active non-revoked signer still holding `Edit` in the current state).
    pub fn base_snapshot_v2(
        &self,
        resource: &Id,
        snapshots: &[super::keys::SnapshotV2],
    ) -> Option<usize> {
        let res_dag = self.resource_dags.get(resource)?;
        let current_keys = res_dag.current_at(&self.dag, &self.current_state.frontier);
        let mut candidates = Vec::new();
        for (index, snap) in snapshots.iter().enumerate() {
            let h = &snap.tbs.header;
            if h.workspace != self.dag.workspace()
                || h.resource != *resource
                || snap.tbs.ciphertext.sender_certificate != h.signer.certificate
            {
                continue;
            }
            if !current_keys.contains(&h.resource_key_id) {
                continue;
            }
            let Ok(state) = self
                .dag
                .resolve_readonly(&h.signer.authorization, &self.directory.accounts)
            else {
                continue;
            };
            let Ok(resolved) = self.resolve_signer(&h.signer, &state, Some(*resource)) else {
                continue;
            };
            let authorized = match resolved.principal {
                SignerPrincipal::Member { permissions } => permissions.contains(Permission::Edit),
                SignerPrincipal::Guest { link, level } => {
                    matches!(level, ShareLevel::Edit)
                        && res_dag.is_wrapped_for_link(&h.resource_key_id, &link)
                }
            };
            if !authorized {
                continue;
            }
            if verify_signed(&resolved.signing_key, sig_label::SNAPSHOT_V2, snap).is_err() {
                continue;
            }
            candidates.push(SnapshotCandidate {
                index,
                authorization: h.signer.authorization.clone(),
                covers: snap.tbs.covers.clone(),
                sender_certificate: h.signer.certificate,
                header_sequence: h.sequence,
            });
        }
        select_base_snapshot_v2(&self.dag, &candidates)
    }

    fn find_active_member_cert(
        &self,
        cert_hash: &Hash,
        account_sequence: u64,
    ) -> Result<(Id, DeviceCertificate), AcceptError> {
        let mut any_account_behind = false;
        for (&account, member) in &self.current_state.members {
            let Some(log) = self.directory.accounts.get(&account) else {
                any_account_behind = true;
                continue;
            };
            if member.fingerprint != log.fingerprint() {
                continue;
            }
            if account_sequence > log.sequence() {
                any_account_behind = true;
                continue;
            }
            if log.certificate_at(cert_hash, account_sequence).is_some() {
                let Some(cert) = log.valid_certificate(cert_hash) else {
                    return Err(AcceptError::InvalidSigner);
                };
                // Enforce causal account_sequence monotonicity against the current frontier.
                if let Ok(min_seq) = self.dag.max_account_sequence_in_past(
                    &account,
                    &self.current_state.frontier,
                    &self.directory.accounts,
                ) && account_sequence < min_seq
                {
                    return Err(AcceptError::StaleAccountState);
                }
                return Ok((account, cert.clone()));
            }
        }
        if any_account_behind {
            Err(AcceptError::Pending)
        } else {
            Err(AcceptError::InvalidSigner)
        }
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

    /// Updates an account's verified log, clears the DAG resolution cache, and
    /// immediately re-resolves the current DAG state when the account is an
    /// active member or previously known principal so newly learned device
    /// revocations and home-server updates take effect right away.
    pub fn update_account(&mut self, log: AccountLog) {
        let account = log.account();
        let relevant = self.current_state.members.contains_key(&account)
            || self.directory.accounts.contains_key(&account);
        if let Some(legacy) = self.legacy_v1.as_mut() {
            legacy.update_account(log.clone());
        }
        self.directory.accounts.insert(account, log);
        if relevant {
            self.dag.clear_cache();
            if let Ok(resolved) = self.dag.resolve_current(&self.directory.accounts) {
                self.current_state = resolved;
            }
        }
    }

    /// Evaluates and atomically applies a submission. On any rejection the view
    /// is completely rolled back. Non-mutating submissions (with sequence
    /// tracking disabled) skip deep-cloning the view.
    pub fn apply(&mut self, submission: &Submission) -> Result<Vec<Admitted>, (usize, Rejection)> {
        let needs_snapshot = submission.changes_view() || self.track_sequences;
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

    fn check_recipient_encryption_generation(
        &self,
        recipient_account: &Id,
        expected_generation: u32,
    ) -> Result<(), Rejection> {
        let recipient_log = self
            .directory
            .accounts
            .get(recipient_account)
            .ok_or(Rejection::Pending)?;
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

    fn resolve_state(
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
    fn verify_member_signer(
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
        for (member_id, member) in &state.members {
            let Some(log) = self.directory.accounts.get(member_id) else {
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
        }
        let (account, cert) = matched.ok_or(Rejection::Forbidden)?;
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

    fn resolve_signer(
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

    fn admit_workspace_key_delivery_v2(
        &mut self,
        delivery: &WorkspaceKeyDeliveryV2,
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
        if !state
            .members
            .contains_key(&content.context.recipient_account)
            || !self
                .current_state
                .members
                .contains_key(&content.context.recipient_account)
        {
            return Err(Rejection::Forbidden);
        }
        self.check_recipient_encryption_generation(
            &content.context.recipient_account,
            content.context.encryption_generation,
        )?;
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
            self.verify_member_signer(&content.signer, &state, true, None)?;
        if !sender_perms.contains(Permission::ViewAudit) {
            return Err(Rejection::Forbidden);
        }
        let recipient_perms = state
            .effective_permissions(&content.context.recipient_account, &DeviceKind::Full)
            .ok_or(Rejection::Forbidden)?;
        let cur_recipient_perms = self
            .current_state
            .effective_permissions(&content.context.recipient_account, &DeviceKind::Full)
            .ok_or(Rejection::Forbidden)?;
        if !recipient_perms.contains(Permission::ViewAudit)
            || !cur_recipient_perms.contains(Permission::ViewAudit)
        {
            return Err(Rejection::Forbidden);
        }
        self.check_recipient_encryption_generation(
            &content.context.recipient_account,
            content.context.encryption_generation,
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
        if self.purged_resources.contains(&item.resource) {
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

    fn admit_resource_keys_v2(&mut self, keys: &ResourceKeysV2) -> Result<(), Rejection> {
        let batch = &keys.batch.tbs;
        let (state, account, sender_cert) = self.verify_resource_key_batch_header_v2(batch)?;
        keys.verify(&sender_cert.signing_key)
            .map_err(|_| Rejection::Invalid)?;
        for item in &keys.items {
            self.admit_resource_key_item_v2(batch, &state, account, &sender_cert, item)?;
        }
        Ok(())
    }

    fn admit_resource_key_excerpt_v2(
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

    fn admit_link_keys_v2(&mut self, record: &LinkKeysV2) -> Result<(), Rejection> {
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

    fn admit_guest_certificate_v2(&mut self, cert: &GuestCertificate) -> Result<(), Rejection> {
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
        if !res_dag
            .current_at(&self.dag, &content.signer.authorization)
            .contains(&content.resource_key_id)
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

    fn admit_notification_v2(&mut self, notification: &NotificationV2) -> Result<(), Rejection> {
        let content = &notification.tbs;
        if content.context.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        let state = self.resolve_state(&content.context.signer.authorization)?;
        let (_, sender_cert, _) =
            self.verify_member_signer(&content.context.signer, &state, false, None)?;
        if !state
            .members
            .contains_key(&content.context.recipient_account)
            || !self
                .current_state
                .members
                .contains_key(&content.context.recipient_account)
        {
            return Err(Rejection::Forbidden);
        }
        self.check_recipient_encryption_generation(
            &content.context.recipient_account,
            content.context.encryption_generation,
        )?;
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

    fn admit_trash_event(&mut self, event: &ResourceTrashEvent) -> Result<(), Rejection> {
        let content = &event.tbs;
        if content.workspace != self.dag.workspace() {
            return Err(Rejection::Invalid);
        }
        if self.purged_resources.contains(&content.resource) {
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

    fn admit_purge_tombstone(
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
        if !perms.contains(Permission::Purge) {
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

/// Verifies a signed `FederatedInvite` against the inviter's verified
/// [`AccountLog`] (requiring an active non-revoked certificate, a valid
/// expiry window within [`INVITATION_LIFETIME`], restricted-device scope
/// authorization for `ManageMembers`, and a valid signature). Returns the
/// canonical `federated_invite_hash` on success.
pub fn verify_federated_invite(
    invite: &FederatedInvite,
    inviter_log: &AccountLog,
    now_ts: Timestamp,
) -> Result<Hash, AcceptError> {
    let content = &invite.tbs;
    if content.expires <= now_ts || content.expires.saturating_sub(now_ts) > INVITATION_LIFETIME {
        return Err(AcceptError::Expired);
    }
    if inviter_log.account() != content.inviter_account
        || content.signer.account_sequence > inviter_log.sequence()
    {
        return Err(AcceptError::InvalidSigner);
    }
    // Must be certified at `account_sequence` AND still active (not revoked).
    if inviter_log
        .certificate_at(&content.signer.certificate, content.signer.account_sequence)
        .is_none()
    {
        return Err(AcceptError::InvalidSigner);
    }
    let cert = inviter_log
        .valid_certificate(&content.signer.certificate)
        .ok_or(AcceptError::InvalidSigner)?;
    if let DeviceKind::Restricted(scopes) = &cert.kind {
        let can_manage = scopes.iter().any(|s| {
            s.workspace == content.workspace
                && s.resource.is_none()
                && s.permissions.contains(Permission::ManageMembers)
        });
        if !can_manage {
            return Err(AcceptError::Forbidden);
        }
    }
    verify_signed(&cert.signing_key, sig_label::FEDERATED_INVITE, invite)
        .map_err(|_| AcceptError::InvalidSignature)?;
    Ok(federated_invite_hash(invite))
}

/// Verifies a signed `FederatedInvite` against BOTH the inviter's verified
/// [`AccountLog`] and a resolved workspace authorization state (confirming
/// active membership, matching identity fingerprint, `ManageMembers`, and
/// role-assignment authority via `can_assign_role_decision`). Returns the
/// canonical `federated_invite_hash` on success.
pub fn verify_federated_invite_against_state(
    invite: &FederatedInvite,
    state: &ResolvedWorkspaceState,
    inviter_log: &AccountLog,
    now_ts: Timestamp,
) -> Result<Hash, AcceptError> {
    let content = &invite.tbs;
    if state.deleted {
        return Err(AcceptError::Deleted);
    }
    if state.workspace != content.workspace {
        return Err(AcceptError::Invalid);
    }
    let hash = verify_federated_invite(invite, inviter_log, now_ts)?;
    let cert = inviter_log
        .valid_certificate(&content.signer.certificate)
        .ok_or(AcceptError::InvalidSigner)?;
    let member = state
        .members
        .get(&content.inviter_account)
        .ok_or(AcceptError::Forbidden)?;
    if member.fingerprint != inviter_log.fingerprint() {
        return Err(AcceptError::InvalidSigner);
    }
    let perms = state
        .effective_permissions(&content.inviter_account, &cert.kind)
        .ok_or(AcceptError::Forbidden)?;
    let is_owner = state.is_owner(&content.inviter_account, &cert.kind);
    if !perms.contains(Permission::ManageMembers) {
        return Err(AcceptError::Forbidden);
    }
    let can_assign = crate::policy::can_assign_role_decision(
        is_owner,
        perms,
        content.role == Id::OWNER_ROLE,
        state.roles.get(&content.role).copied(),
    );
    if !can_assign {
        return Err(AcceptError::Forbidden);
    }
    Ok(hash)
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
