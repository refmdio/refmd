//! Workspace scope view, guest, snapshot, attachment, and key-excerpt NIFs.

use std::sync::{Arc, Mutex};

use refmd_protocol::federation::{FederatedWorkspaceView, ResolvedWorkspaceState};
use refmd_protocol::sync::Object;
use refmd_protocol::wire::{self, Id};

use rustler::{Binary, Encoder, Env, NifResult, Resource, ResourceArc, Term};

use crate::account::AccountViewResource;
use crate::codec::{
    atoms, binary, check_attachment_chunks, encode_coverage, err_invalid, err_invalid_at,
    err_invalid_submission, err_reason, err_rejection_at, fixed_bytes, hash_opt, id, submission,
    submission_result,
};

pub(crate) struct FederatedSnapshot {
    pub(crate) is_v2: bool,
    pub(crate) state: ResolvedWorkspaceState,
    pub(crate) participating_servers: Vec<String>,
}

/// A unified federated workspace view (supports both v2 Content-Addressed Key
/// DAG workspaces and legacy v1 workspaces upgrading via `ProtocolUpgrade`).
/// Publishes an atomic immutable snapshot so normal-scheduler readers never
/// block on `DirtyCpu` operations.
pub struct FederatedWorkspaceViewResource {
    view: Mutex<FederatedWorkspaceView>,
    snapshot: Mutex<Arc<FederatedSnapshot>>,
}

impl FederatedWorkspaceViewResource {
    fn make_snapshot(view: &FederatedWorkspaceView) -> Arc<FederatedSnapshot> {
        Arc::new(FederatedSnapshot {
            is_v2: view.is_v2(),
            state: view.current_state().clone(),
            participating_servers: view.participating_servers().into_iter().collect(),
        })
    }

    pub(crate) fn new(view: FederatedWorkspaceView) -> Self {
        let snapshot = Mutex::new(Self::make_snapshot(&view));
        Self {
            view: Mutex::new(view),
            snapshot,
        }
    }

    pub(crate) fn lock(&self) -> std::sync::MutexGuard<'_, FederatedWorkspaceView> {
        self.view.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn publish(&self, view: &FederatedWorkspaceView) {
        let next = Self::make_snapshot(view);
        let mut slot = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        *slot = next;
    }

    pub(crate) fn snapshot(&self) -> Arc<FederatedSnapshot> {
        Arc::clone(&self.snapshot.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

#[rustler::resource_impl]
impl Resource for FederatedWorkspaceViewResource {}

/// Verifies an encoded `GuestRenewal` against the encoded certificate of a
/// registered guest at the server's time `now` in milliseconds:
/// `{:ok, renewal_hash}`, or `{:error, reason}` with `invalid`, `expired`, or
/// `invalid_signature`.
#[rustler::nif(schedule = "DirtyCpu")]
fn guest_renewal_check<'a>(
    env: Env<'a>,
    renewal: Binary,
    certificate: Binary,
    now: u64,
) -> NifResult<Term<'a>> {
    let (Ok(renewal), Ok(certificate)) = (
        wire::decode::<refmd_protocol::keys::GuestRenewal>(renewal.as_slice()),
        wire::decode::<refmd_protocol::keys::GuestCertificate>(certificate.as_slice()),
    ) else {
        return Ok(err_invalid(env));
    };
    match refmd_protocol::acceptance::check_guest_renewal(&renewal, &certificate, now) {
        Ok(hash) => Ok((atoms::ok(), binary(env, &hash.0)).encode(env)),
        Err(error) => err_reason(env, error.reason()),
    }
}

/// The coverage of an encoded `Snapshot`, or `nil`.
#[rustler::nif]
fn snapshot_coverage<'a>(env: Env<'a>, snapshot: Binary) -> Term<'a> {
    match wire::decode::<refmd_protocol::content::Snapshot>(snapshot.as_slice()) {
        Ok(snapshot) => encode_coverage(env, &snapshot.tbs.covers).encode(env),
        Err(_) => rustler::types::atom::nil().encode(env),
    }
}

/// The guest certificate hash of an encoded `GuestCertificate`, or `nil` if it
/// does not decode.
#[rustler::nif]
fn guest_certificate_hash<'a>(env: Env<'a>, certificate: Binary) -> Term<'a> {
    match wire::decode::<refmd_protocol::keys::GuestCertificate>(certificate.as_slice()) {
        Ok(certificate) => binary(
            env,
            &refmd_protocol::keys::guest_certificate_hash(&certificate).0,
        ),
        Err(_) => rustler::types::atom::nil().encode(env),
    }
}

/// The attachment, resource, and chunk count of an encoded attachment
/// manifest, and whether `chunks`, the encoded chunk ciphertexts in order,
/// are the chunks it names.
#[rustler::nif(schedule = "DirtyCpu")]
fn attachment_manifest_check<'a>(
    env: Env<'a>,
    manifest: Binary,
    chunks: Vec<Binary>,
) -> NifResult<Term<'a>> {
    use refmd_protocol::content::AttachmentManifest;

    let Ok(manifest) = wire::decode::<AttachmentManifest>(manifest.as_slice()) else {
        return Ok(err_invalid_submission(env));
    };
    let content = &manifest.tbs;
    let complete = check_attachment_chunks(&chunks, |c| content.matches_chunks(c));
    Ok((
        atoms::ok(),
        binary(env, &content.attachment.0),
        binary(env, &content.header.resource.0),
        content.chunk_count,
        complete,
    )
        .encode(env))
}

/// The access token hash of a share link's 32-byte access token.
#[rustler::nif]
fn access_token_hash<'a>(env: Env<'a>, token: Binary) -> NifResult<Term<'a>> {
    let token = fixed_bytes::<32>(&token)?;
    Ok(binary(
        env,
        &refmd_protocol::keys::access_token_hash(&token).0,
    ))
}

/// The encoded `Object`s of the excerpts of a stored `resource_keys` object
/// for the resources in `resources`, in item order.
#[rustler::nif(schedule = "DirtyCpu")]
fn resource_key_excerpts<'a>(
    env: Env<'a>,
    keys: Binary,
    resources: Vec<Binary>,
) -> NifResult<Term<'a>> {
    let wanted = resources
        .iter()
        .map(id)
        .collect::<NifResult<std::collections::HashSet<Id>>>()?;
    let Ok(keys) = wire::decode::<refmd_protocol::keys::ResourceKeys>(keys.as_slice()) else {
        return Ok(Vec::<Term<'a>>::new().encode(env));
    };
    let indices = keys
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| wanted.contains(&item.resource))
        .map(|(index, _)| index);
    // The batch's tree is hashed once for all excerpts.
    let excerpts: Vec<Term<'a>> = keys
        .excerpts(indices)
        .into_iter()
        .map(|excerpt| {
            let object = refmd_protocol::sync::AnyObject::ResourceKeyExcerpt(excerpt).to_object();
            binary(env, &object.bytes)
        })
        .collect();
    Ok(excerpts.encode(env))
}

/// Creates a unified federated workspace view from either a v2
/// `AuthorizationEntryV2` or a legacy v1 `AuthorizationEntry` encoded `Object`.
#[rustler::nif(schedule = "DirtyCpu")]
fn federated_workspace_view_create<'a>(
    env: Env<'a>,
    entry: Binary,
    accounts: Vec<ResourceArc<AccountViewResource>>,
) -> NifResult<Term<'a>> {
    let Ok(object) = wire::decode::<Object>(entry.as_slice()) else {
        return Ok(err_invalid_submission(env));
    };
    let Ok(parsed) = object.parse() else {
        return Ok(err_invalid_submission(env));
    };
    let logs = accounts
        .iter()
        .filter_map(|view| view.lock().log().cloned())
        .map(|log| (log.account(), log))
        .collect();
    let result = match parsed {
        refmd_protocol::sync::AnyObject::AuthorizationEntryV2(entry) => {
            FederatedWorkspaceView::create_v2(&entry, logs)
        }
        refmd_protocol::sync::AnyObject::AuthorizationEntry(entry) => {
            FederatedWorkspaceView::create_legacy_v1(&entry, logs)
        }
        _ => return Ok(err_invalid_submission(env)),
    };
    match result.map(FederatedWorkspaceView::without_sequence_tracking) {
        Ok(view) => Ok((
            atoms::ok(),
            ResourceArc::new(FederatedWorkspaceViewResource::new(view)),
        )
            .encode(env)),
        Err(rejection) => err_rejection_at(env, 0, rejection),
    }
}

/// Admits an encoded `Submission` to a federated workspace view and applies it.
#[rustler::nif(schedule = "DirtyCpu")]
fn federated_workspace_view_apply<'a>(
    env: Env<'a>,
    view: ResourceArc<FederatedWorkspaceViewResource>,
    bytes: Binary,
) -> NifResult<Term<'a>> {
    let Ok(submission) = submission(&bytes) else {
        return Ok(err_invalid_submission(env));
    };
    let result = {
        let mut locked = view.lock();
        let result = locked.apply(&submission);
        if result.is_ok() {
            view.publish(&locked);
        }
        result
    };
    submission_result(env, result)
}

/// Admits an encoded `Submission` to a federated workspace view with temporary
/// extra account logs available during verification. On rejection the view is
/// rolled back untouched.
#[rustler::nif(schedule = "DirtyCpu")]
fn federated_workspace_view_apply_with_accounts<'a>(
    env: Env<'a>,
    view: ResourceArc<FederatedWorkspaceViewResource>,
    bytes: Binary,
    extra_accounts: Vec<ResourceArc<AccountViewResource>>,
) -> NifResult<Term<'a>> {
    let Ok(submission) = submission(&bytes) else {
        return Ok(err_invalid_submission(env));
    };
    let extra_logs: Vec<_> = extra_accounts
        .iter()
        .filter_map(|acct| acct.lock().log().cloned())
        .collect();
    let result = {
        let mut locked = view.lock();
        let result = locked.apply_with_accounts(&submission, &extra_logs);
        if result.is_ok() {
            view.publish(&locked);
        }
        result
    };
    submission_result(env, result)
}

/// Copies the verified log of an account view into a federated workspace view.
#[rustler::nif(schedule = "DirtyCpu")]
fn federated_workspace_view_update_account(
    view: ResourceArc<FederatedWorkspaceViewResource>,
    account: ResourceArc<AccountViewResource>,
) -> bool {
    let Some(log) = account.lock().log().cloned() else {
        return false;
    };
    let mut locked = view.lock();
    locked.update_account(log);
    view.publish(&locked);
    true
}

/// Returns the resolved state snapshot of a federated workspace view.
#[rustler::nif]
fn federated_workspace_view_state<'a>(
    env: Env<'a>,
    view: ResourceArc<FederatedWorkspaceViewResource>,
) -> NifResult<Term<'a>> {
    let snap = view.snapshot();
    let is_v2 = snap.is_v2;
    let state = &snap.state;
    let members: Vec<Term<'a>> = state
        .members
        .iter()
        .map(|(account, member)| {
            let permissions = state.role_permissions(member.role).bits();
            (
                binary(env, &account.0),
                binary(env, &member.role.0),
                permissions,
            )
                .encode(env)
        })
        .collect();
    let links: Vec<Term<'a>> = state
        .links
        .iter()
        .map(|(link, value)| {
            let level = match value.level {
                refmd_protocol::authorization::ShareLevel::View => atoms::view(),
                refmd_protocol::authorization::ShareLevel::Comment => atoms::comment(),
                refmd_protocol::authorization::ShareLevel::Edit => atoms::edit(),
            };
            let keys = [
                atoms::link().encode(env),
                atoms::resource().encode(env),
                atoms::level().encode(env),
                atoms::revoked().encode(env),
                atoms::expires().encode(env),
                atoms::guest_limit().encode(env),
                atoms::access_token().encode(env),
            ];
            let values = [
                binary(env, &link.0),
                binary(env, &value.resource.0),
                level.encode(env),
                value.revoked_by.is_some().encode(env),
                value.expires.encode(env),
                value.guest_limit.encode(env),
                binary(env, &value.access_token.0),
            ];
            Term::map_from_term_arrays(env, &keys, &values)
        })
        .collect::<NifResult<Vec<_>>>()?;
    let heads: Vec<Term<'a>> = state
        .frontier
        .heads
        .iter()
        .map(|h| binary(env, &h.0))
        .collect();
    let keys = [
        atoms::is_v2().encode(env),
        atoms::heads().encode(env),
        atoms::deleted().encode(env),
        atoms::needs_key_replacement().encode(env),
        atoms::trash_retention_days().encode(env),
        atoms::history_retention_days().encode(env),
        atoms::members().encode(env),
        atoms::links().encode(env),
    ];
    let values = [
        is_v2.encode(env),
        heads.encode(env),
        state.deleted.encode(env),
        state.needs_key_replacement.encode(env),
        state.trash_retention_days.encode(env),
        state.history_retention_days.encode(env),
        members.encode(env),
        links.encode(env),
    ];
    Term::map_from_term_arrays(env, &keys, &values)
}

/// Returns the distinct participating homeserver domains of a federated workspace.
#[rustler::nif]
fn federated_workspace_view_participating_servers<'a>(
    env: Env<'a>,
    view: ResourceArc<FederatedWorkspaceViewResource>,
) -> Vec<Term<'a>> {
    view.snapshot()
        .participating_servers
        .iter()
        .map(|server| binary(env, server.as_bytes()))
        .collect()
}

/// Evaluates an encoded `ServerRequest` against a federated workspace view at `now`.
#[rustler::nif(schedule = "DirtyCpu")]
fn federated_workspace_view_accept_server_request<'a>(
    env: Env<'a>,
    view: ResourceArc<FederatedWorkspaceViewResource>,
    bytes: Binary,
    now: u64,
) -> NifResult<Term<'a>> {
    let Ok(request) = wire::decode::<refmd_protocol::sync::ServerRequest>(bytes.as_slice()) else {
        return Ok(err_invalid(env));
    };
    let view = view.lock();
    match view.accept_server_request(&request, now) {
        Ok(account) => {
            let hash = refmd_protocol::sync::server_request_hash(&request);
            Ok((atoms::ok(), binary(env, &account.0), binary(env, &hash.0)).encode(env))
        }
        Err(error) => err_reason(env, error.reason()),
    }
}

/// Evaluates an encoded email `Invitation` against a federated workspace view at `now`.
#[rustler::nif(schedule = "DirtyCpu")]
fn federated_workspace_view_accept_invitation<'a>(
    env: Env<'a>,
    view: ResourceArc<FederatedWorkspaceViewResource>,
    bytes: Binary,
    now: u64,
) -> NifResult<Term<'a>> {
    let Ok(invitation) = wire::decode::<refmd_protocol::sync::Invitation>(bytes.as_slice()) else {
        return Ok(err_invalid(env));
    };
    let Ok(email) = std::str::from_utf8(&invitation.tbs.email) else {
        return Ok(err_invalid(env));
    };
    let view = view.lock();
    match view.accept_invitation(&invitation, email, now) {
        Ok(grant) => Ok((
            atoms::ok(),
            binary(env, &grant.inviter.0),
            binary(env, &grant.role.0),
            binary(env, email.as_bytes()),
        )
            .encode(env)),
        Err(error) => err_reason(env, error.reason()),
    }
}

/// Selects the base snapshot of a resource among encoded `(object_type, bytes)`
/// snapshots (supporting both v1 `Snapshot` and v2 `SnapshotV2`).
#[rustler::nif(schedule = "DirtyCpu")]
fn federated_workspace_view_base_snapshot<'a>(
    env: Env<'a>,
    view: ResourceArc<FederatedWorkspaceViewResource>,
    resource: Binary,
    snapshots: Vec<(u16, Binary)>,
) -> NifResult<Term<'a>> {
    let resource = id(&resource)?;
    let view = view.lock();
    if view.is_v2() {
        let mut v2_indices = Vec::new();
        let mut v2_snaps = Vec::new();
        for (idx, (obj_type, bytes)) in snapshots.iter().enumerate() {
            if *obj_type == refmd_protocol::sync::ObjectType::SnapshotV2.value()
                && let Ok(snap) =
                    wire::decode::<refmd_protocol::federation::SnapshotV2>(bytes.as_slice())
            {
                v2_indices.push(idx);
                v2_snaps.push(snap);
            }
        }
        if let Some(sub_idx) = view.base_snapshot_v2(&resource, &v2_snaps) {
            let orig_idx = v2_indices[sub_idx];
            return Ok((
                orig_idx,
                encode_coverage(env, &v2_snaps[sub_idx].tbs.covers),
            )
                .encode(env));
        }
        // Fall through to legacy v1 snapshots if this resource has not yet been
        // edited in v2 after a workspace protocol upgrade.
    }

    let mut v1_indices = Vec::new();
    let mut v1_snaps = Vec::new();
    for (idx, (obj_type, bytes)) in snapshots.iter().enumerate() {
        if *obj_type == refmd_protocol::sync::ObjectType::Snapshot.value()
            && let Ok(snap) = wire::decode::<refmd_protocol::content::Snapshot>(bytes.as_slice())
        {
            v1_indices.push(idx);
            v1_snaps.push(snap);
        }
    }
    match view.base_snapshot_v1(&resource, &v1_snaps) {
        Some(sub_idx) => {
            let orig_idx = v1_indices[sub_idx];
            Ok((
                orig_idx,
                encode_coverage(env, &v1_snaps[sub_idx].tbs.covers),
            )
                .encode(env))
        }
        None => Ok(rustler::types::atom::nil().encode(env)),
    }
}

/// The coverage of an encoded v2 `SnapshotV2`, or `nil`.
#[rustler::nif]
fn snapshot_coverage_v2<'a>(env: Env<'a>, snapshot: Binary) -> Term<'a> {
    match wire::decode::<refmd_protocol::federation::SnapshotV2>(snapshot.as_slice()) {
        Ok(snapshot) => encode_coverage(env, &snapshot.tbs.covers).encode(env),
        Err(_) => rustler::types::atom::nil().encode(env),
    }
}

/// Validates an encoded v2 `AttachmentManifestV2` against chunk ciphertexts.
#[rustler::nif(schedule = "DirtyCpu")]
fn attachment_manifest_v2_check<'a>(
    env: Env<'a>,
    manifest: Binary,
    chunks: Vec<Binary>,
) -> NifResult<Term<'a>> {
    use refmd_protocol::federation::AttachmentManifestV2;

    let Ok(manifest) = wire::decode::<AttachmentManifestV2>(manifest.as_slice()) else {
        return Ok(err_invalid_submission(env));
    };
    let content = &manifest.tbs;
    let complete = check_attachment_chunks(&chunks, |c| content.matches_chunks(c));
    Ok((
        atoms::ok(),
        binary(env, &content.attachment.0),
        binary(env, &content.header.resource.0),
        content.chunk_count,
        complete,
    )
        .encode(env))
}

/// Returns up to `limit` DAG entry hashes in topological order missing from `known_heads`.
#[rustler::nif(schedule = "DirtyCpu")]
fn federated_workspace_view_missing_entries<'a>(
    env: Env<'a>,
    view: ResourceArc<FederatedWorkspaceViewResource>,
    known_heads: Vec<Binary>,
    limit: usize,
) -> NifResult<Vec<Term<'a>>> {
    let capped = limit.min(500);
    let parsed_heads: Vec<_> = known_heads.iter().take(64).filter_map(hash_opt).collect();
    let view = view.lock();
    Ok(view
        .missing_entries(&parsed_heads, capped)
        .into_iter()
        .map(|h| binary(env, &h.0))
        .collect())
}

/// Inspects an encoded `AuthorizationEntryV2`, returning its workspace, author,
/// hash, parents, auth_parents, operation tag name, and (for `AcceptInvite`)
/// invitee account/fingerprint/home_server/invite_hash.
#[rustler::nif]
fn authorization_entry_v2_info<'a>(env: Env<'a>, bytes: Binary) -> NifResult<Term<'a>> {
    let Ok(entry) =
        wire::decode::<refmd_protocol::federation::AuthorizationEntryV2>(bytes.as_slice())
    else {
        return Ok(err_invalid(env));
    };
    let entry_hash = refmd_protocol::federation::authorization_entry_hash_v2(&entry);
    let op_name = match &entry.tbs.operation {
        refmd_protocol::federation::OperationV2::CreateWorkspace(_) => "create_workspace",
        refmd_protocol::federation::OperationV2::DefineRole(_) => "define_role",
        refmd_protocol::federation::OperationV2::ChangeRole(_) => "change_role",
        refmd_protocol::federation::OperationV2::DeleteRole(_) => "delete_role",
        refmd_protocol::federation::OperationV2::AddMember(_) => "add_member",
        refmd_protocol::federation::OperationV2::AcceptInvite(_) => "accept_invite",
        refmd_protocol::federation::OperationV2::ChangeMemberRole(_) => "change_member_role",
        refmd_protocol::federation::OperationV2::RemoveMember(_) => "remove_member",
        refmd_protocol::federation::OperationV2::CreateShareLink(_) => "create_share_link",
        refmd_protocol::federation::OperationV2::ChangeShareLink(_) => "change_share_link",
        refmd_protocol::federation::OperationV2::RevokeShareLink(_) => "revoke_share_link",
        refmd_protocol::federation::OperationV2::ReplaceWorkspaceKey(_) => "replace_workspace_key",
        refmd_protocol::federation::OperationV2::SetAuditKey(_) => "set_audit_key",
        refmd_protocol::federation::OperationV2::ChangeSettings(_) => "change_settings",
        refmd_protocol::federation::OperationV2::DeleteWorkspace => "delete_workspace",
    };
    let parents: Vec<Term<'a>> = entry
        .tbs
        .parents
        .iter()
        .map(|h| binary(env, &h.0))
        .collect();
    let auth_parents: Vec<Term<'a>> = entry
        .tbs
        .auth_parents
        .iter()
        .map(|h| binary(env, &h.0))
        .collect();
    let (invitee_account, invitee_home_server, invite_hash) = match &entry.tbs.operation {
        refmd_protocol::federation::OperationV2::AcceptInvite(accept) => (
            binary(env, &accept.invite.tbs.invitee_account.0),
            match &accept.invite.tbs.invitee_home_server {
                Some(hs) => binary(env, hs),
                None => rustler::types::atom::nil().encode(env),
            },
            binary(
                env,
                &refmd_protocol::federation::federated_invite_hash(&accept.invite).0,
            ),
        ),
        _ => (
            rustler::types::atom::nil().encode(env),
            rustler::types::atom::nil().encode(env),
            rustler::types::atom::nil().encode(env),
        ),
    };
    let keys = [
        atoms::workspace().encode(env),
        atoms::author_account().encode(env),
        atoms::entry_hash().encode(env),
        atoms::parents().encode(env),
        atoms::auth_parents().encode(env),
        atoms::operation().encode(env),
        atoms::invitee_account().encode(env),
        atoms::invitee_home_server().encode(env),
        atoms::invite_hash().encode(env),
    ];
    let values = [
        binary(env, &entry.tbs.workspace.0),
        binary(env, &entry.tbs.author_account.0),
        binary(env, &entry_hash.0),
        parents.encode(env),
        auth_parents.encode(env),
        op_name.encode(env),
        invitee_account,
        invitee_home_server,
        invite_hash,
    ];
    let map = Term::map_from_term_arrays(env, &keys, &values)?;
    Ok((atoms::ok(), map).encode(env))
}

/// Inspects a legacy v1 `AuthorizationEntry`, returning its workspace, author,
/// and entry hash without mutating any view.
#[rustler::nif]
fn authorization_entry_v1_info<'a>(env: Env<'a>, bytes: Binary) -> NifResult<Term<'a>> {
    let Ok(entry) =
        wire::decode::<refmd_protocol::authorization::AuthorizationEntry>(bytes.as_slice())
    else {
        return Ok(err_invalid(env));
    };
    let entry_hash = refmd_protocol::authorization::authorization_entry_hash(&entry);
    let keys = [
        atoms::workspace().encode(env),
        atoms::author_account().encode(env),
        atoms::entry_hash().encode(env),
    ];
    let values = [
        binary(env, &entry.tbs.workspace.0),
        binary(env, &entry.tbs.author_account.0),
        binary(env, &entry_hash.0),
    ];
    let map = Term::map_from_term_arrays(env, &keys, &values)?;
    Ok((atoms::ok(), map).encode(env))
}

/// Extracts Merkle excerpts from an encoded v2 `ResourceKeysV2` for `resources`
/// (building the Merkle tree once in O(N)).
#[rustler::nif(schedule = "DirtyCpu")]
fn resource_key_excerpts_v2<'a>(
    env: Env<'a>,
    keys: Binary,
    resources: Vec<Binary>,
) -> NifResult<Term<'a>> {
    let wanted = resources
        .iter()
        .map(id)
        .collect::<NifResult<std::collections::HashSet<Id>>>()?;
    let Ok(keys) = wire::decode::<refmd_protocol::federation::ResourceKeysV2>(keys.as_slice())
    else {
        return Ok(Vec::<Term<'a>>::new().encode(env));
    };
    let indices: Vec<usize> = keys
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| wanted.contains(&item.resource))
        .map(|(index, _)| index)
        .collect();
    if indices.is_empty() {
        return Ok(Vec::<Term<'a>>::new().encode(env));
    }
    let excerpts: Vec<Term<'a>> = keys
        .excerpts(indices)
        .unwrap_or_default()
        .into_iter()
        .map(|excerpt| {
            let obj = refmd_protocol::sync::AnyObject::ResourceKeyExcerptV2(excerpt).to_object();
            binary(env, &obj.bytes)
        })
        .collect();
    Ok(excerpts.encode(env))
}

/// Extracts up to 64 account IDs (in encounter order) referenced by
/// authorization or key-delivery objects inside an encoded `Submission` so a
/// workspace scope server can preload existing account logs before evaluating
/// the batch.
#[rustler::nif(schedule = "DirtyCpu")]
fn submission_referenced_accounts<'a>(env: Env<'a>, bytes: Binary) -> NifResult<Vec<Term<'a>>> {
    const MAX_REFERENCED_ACCOUNTS: usize = 64;
    let Ok(sub) = submission(&bytes) else {
        return Ok(Vec::new());
    };
    Ok(sub
        .referenced_accounts(MAX_REFERENCED_ACCOUNTS)
        .into_iter()
        .map(|id| binary(env, &id.0))
        .collect())
}

/// Serializes a `FederatedWorkspaceView` into binary checkpoint bytes.
#[rustler::nif(schedule = "DirtyCpu")]
fn federated_workspace_view_to_checkpoint<'a>(
    env: Env<'a>,
    view: ResourceArc<FederatedWorkspaceViewResource>,
) -> Term<'a> {
    let bytes = view.lock().to_checkpoint_bytes();
    binary(env, &bytes)
}

/// Restores a `FederatedWorkspaceView` for `workspace` from binary checkpoint
/// bytes, overlaying any newer `AccountLog`s from `accounts`.
#[rustler::nif(schedule = "DirtyCpu")]
fn federated_workspace_view_from_checkpoint<'a>(
    env: Env<'a>,
    workspace: Binary,
    bytes: Binary,
    accounts: Vec<ResourceArc<AccountViewResource>>,
) -> NifResult<Term<'a>> {
    let workspace_id = id(&workspace)?;
    let fresh_logs: Vec<_> = accounts
        .iter()
        .filter_map(|acct| acct.lock().log().cloned())
        .collect();
    match FederatedWorkspaceView::from_checkpoint_bytes(workspace_id, bytes.as_slice(), &fresh_logs)
    {
        Ok(view) => Ok((
            atoms::ok(),
            ResourceArc::new(FederatedWorkspaceViewResource::new(view)),
        )
            .encode(env)),
        Err(_) => Ok(err_invalid(env)),
    }
}

/// Replays stored `{object_type, raw_bytes}` objects onto a federated workspace
/// view in linear `O(N)` time, publishing the updated snapshot once at the end.
#[rustler::nif(schedule = "DirtyCpu")]
fn federated_workspace_view_replay_stored<'a>(
    env: Env<'a>,
    view: ResourceArc<FederatedWorkspaceViewResource>,
    stored: Vec<(u16, Binary)>,
) -> NifResult<Term<'a>> {
    let mut objects = Vec::with_capacity(stored.len());
    for (index, (raw_type, bytes)) in stored.iter().enumerate() {
        let Ok(object_type) = refmd_protocol::sync::ObjectType::from_value(*raw_type) else {
            return Ok(err_invalid_at(env, index));
        };
        objects.push(Object {
            object_type,
            bytes: bytes.as_slice().to_vec(),
        });
    }
    let result = {
        let mut locked = view.lock();
        let res = locked.replay_stored_objects(&objects);
        if res.is_ok() {
            view.publish(&locked);
        }
        res
    };
    match result {
        Ok(()) => Ok(atoms::ok().encode(env)),
        Err((index, rejection)) => err_rejection_at(env, index, rejection),
    }
}
