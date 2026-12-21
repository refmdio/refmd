//! Unified federated workspace view (single runtime engine).
//!
//! Supports:
//! - Native v2 Content-Addressed Key DAG workspaces (`create_v2`).
//! - Legacy v1 workspaces (`create_legacy_v1`) that admit legacy v1 objects
//!   (mirroring v1 auth entries, resource keys, and link wraps into the unified
//!   DAG) until a one-way `ReplaceWorkspaceKeyV2(ProtocolUpgrade)` entry is
//!   accepted, after which v1 writes are permanently rejected and the workspace
//!   operates purely in v2 DAG mode.

mod admit_v2;
mod apply;
mod grants;

use std::collections::{BTreeMap, BTreeSet};

use super::dag::{AuthorizationEntryV2, AuthorizationRefV2, SignerV2};
use super::keys::ContentHeaderV2;
use super::state_res::{
    AuthorizationDag, DagError, ResolvedWorkspaceState, ResourceKeyDag, ResourceKeyDagError,
};
use crate::acceptance::Verified;
use crate::account::AccountLog;
use crate::authorization::{AuthorizationEntry, Permissions, ShareLevel};
use crate::sync::{Object, Rejection, Summary, WorkspaceView as LegacyV1View};
use crate::wire::{Hash, Id, SignaturePublicKey, encode};

pub use grants::{verify_federated_invite, verify_federated_invite_against_state};

/// Unified workspace view backed by [`AuthorizationDag`] and [`ResourceKeyDag`],
/// with a frozen legacy v1 view shim for pre-upgrade v1 workspaces.
#[derive(Clone, Debug)]
pub struct FederatedWorkspaceView {
    pub(super) dag: AuthorizationDag,
    pub(super) current_state: ResolvedWorkspaceState,
    pub(super) directory: Verified,
    /// Present only for workspaces created as legacy v1 while they have not yet
    /// crossed the one-way `ProtocolUpgrade` ratchet.
    pub(super) legacy_v1: Option<LegacyV1View>,
    pub(super) resource_dags: BTreeMap<Id, ResourceKeyDag>,
    /// Legacy v1 resource key_check lookup: `(resource, version) -> key_check`.
    pub(super) legacy_resource_key_checks: BTreeMap<(Id, u64), Hash>,
    /// Content deduplication table: `(resource, signer_certificate, sequence) -> sha384(object)`.
    pub(super) sequences: BTreeMap<(Id, Hash, u64), Hash>,
    pub(super) track_sequences: bool,
    pub(super) excerpts: bool,
    /// Resources permanently purged by a signed `ResourcePurgeTombstone`.
    pub(super) purged_resources: BTreeSet<Id>,
    /// Accepted trash event hashes per resource for causal parent validation.
    pub(super) trash_events: BTreeMap<Id, BTreeSet<Hash>>,
    /// Maximal (frontier) trash event hashes per resource.
    pub(super) trash_event_heads: BTreeMap<Id, BTreeSet<Hash>>,
}

/// Resolved signer details for a v2 object.
pub(super) struct ResolvedSigner {
    pub(super) signing_key: SignaturePublicKey,
    pub(super) principal: SignerPrincipal,
}

pub(super) enum SignerPrincipal {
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
}

pub(super) fn content_summary_v2(summary: &mut Summary, header: &ContentHeaderV2) {
    summary.resources = vec![header.resource];
    summary.signer_certificate = Some(header.signer.certificate);
    summary.header_sequence = Some(header.sequence);
}

pub(super) fn object_hash(object: &Object) -> Hash {
    Hash(crate::suite::hash::sha384(&[&encode(object)]))
}

pub(super) fn dag_rejection(error: DagError) -> Rejection {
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

pub(super) fn resource_dag_rejection(error: ResourceKeyDagError) -> Rejection {
    match error {
        ResourceKeyDagError::UnknownParent => Rejection::Pending,
        ResourceKeyDagError::DuplicateKeyId
        | ResourceKeyDagError::DuplicateRoot
        | ResourceKeyDagError::PoisonedParent => Rejection::Invalid,
    }
}
