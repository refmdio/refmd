//! Server-request, invitation, federated-invite, and base-snapshot evaluation.

use super::super::dag::{FederatedInvite, federated_invite_hash};
use super::super::keys::SnapshotV2;
use super::super::state_res::{ResolvedWorkspaceState, SnapshotCandidate, select_base_snapshot_v2};
use super::{FederatedWorkspaceView, SignerPrincipal};
use crate::acceptance::{
    AcceptError, AcceptedInvitationGrant, Context as LegacyContext, INVITATION_CLOCK_SKEW,
    INVITATION_LIFETIME, SERVER_REQUEST_WINDOW, server_operation_permission,
};
use crate::account::{AccountLog, DeviceCertificate, DeviceKind};
use crate::authorization::{Permission, ShareLevel};
use crate::content::Snapshot;
use crate::sync::{Invitation, ServerOperation, ServerRequest, invitation_email};
use crate::wire::label::signature as sig_label;
use crate::wire::ops::verify_signed;
use crate::wire::{Hash, Id, Timestamp};

impl FederatedWorkspaceView {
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
        if !crate::policy::can_admit_after_purge(self.is_resource_purged(&content.resource), false)
        {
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
    pub fn base_snapshot_v2(&self, resource: &Id, snapshots: &[SnapshotV2]) -> Option<usize> {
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
