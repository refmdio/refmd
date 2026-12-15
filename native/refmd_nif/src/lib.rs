//! Exposes `refmd-protocol` to the Elixir server as `Refmd.Protocol`.
//!
//! The NIF is an adapter owned by the Elixir application. It converts terms
//! and errors and contains no protocol logic of its own. Functions that verify
//! signatures or wait for a view run on dirty CPU schedulers; functions on
//! normal schedulers read only snapshots that views publish after each change,
//! so they never wait for a long evaluation. A panic is returned to Elixir as
//! an exception and never terminates the virtual machine.

use std::sync::{Arc, Mutex, OnceLock, mpsc};

use refmd_protocol::authorization::WorkspaceState;
use refmd_protocol::federation::{
    FederatedHandle, FederatedInvite, FederatedWorkspaceView, OldServerVerifyKey,
    ResolvedWorkspaceState, S2sRequestToSign, ServerKeyDocument, ServerKeyDocumentContent,
    ServerVerifyKey, federated_invite_hash, is_valid_server_name,
    s2s_body_hash as proto_s2s_body_hash, sign_s2s_request, verify_s2s_request,
};
use refmd_protocol::suite::{SignatureSuite, signature};
use refmd_protocol::sync::{AccountView, Admitted, Object, Rejection, Submission, WorkspaceView};
use refmd_protocol::wire::{self, Hash, Id, Signature, SignaturePublicKey};

use rustler::{Binary, Encoder, Env, NifResult, OwnedBinary, Resource, ResourceArc, Term};

mod atoms {
    rustler::atoms! {
        ok,
        error,
        invalid,
        resources,
        signer_certificate,
        header_sequence,
        recipient_account,
        recipient_guest,
        link,
        existing,
        accounts,
        object_type,
        sequence,
        epoch,
        deleted,
        members,
        links,
        revoked,
        expires,
        guest_limit,
        access_token,
        resource,
        level,
        view,
        comment,
        edit,
        needs_key_replacement,
        trash_retention_days,
        history_retention_days,
        entry_hash,
        is_v2,
        heads,
        server_name,
        valid_until_ts,
        verify_keys,
        old_verify_keys,
        workspace,
        inviter_account,
        invitee_account,
        invitee_fingerprint,
        invite_id,
        role,
        invite_hash,
        parents,
        auth_parents,
        operation,
        author_account,
        invitee_home_server,
    }
}

/// An account view shared with Elixir, with its latest `home_server` and
/// `fingerprint` published so normal-scheduler readers never block on `DirtyCpu`.
pub struct AccountViewResource {
    view: Mutex<AccountView>,
    snapshot: Mutex<(Option<String>, Option<Hash>)>,
}

impl AccountViewResource {
    fn new(view: AccountView) -> Self {
        let snap = Self::extract(&view);
        Self {
            view: Mutex::new(view),
            snapshot: Mutex::new(snap),
        }
    }

    fn extract(view: &AccountView) -> (Option<String>, Option<Hash>) {
        match view.log() {
            Some(log) => (
                log.home_server().map(str::to_owned),
                Some(log.fingerprint()),
            ),
            None => (None, None),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, AccountView> {
        self.view.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn publish(&self, view: &AccountView) {
        let next = Self::extract(view);
        let mut slot = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        if *slot != next {
            *slot = next;
        }
    }

    fn home_server(&self) -> Option<String> {
        self.snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .clone()
    }

    fn fingerprint(&self) -> Option<Hash> {
        self.snapshot.lock().unwrap_or_else(|e| e.into_inner()).1
    }
}

/// A workspace view shared with Elixir, with its latest authorization state
/// published for readers that must not wait for the view.
pub struct WorkspaceViewResource {
    view: Mutex<WorkspaceView>,
    state: Mutex<Arc<WorkspaceState>>,
}

impl WorkspaceViewResource {
    fn new(view: WorkspaceView) -> Self {
        let state = Mutex::new(Arc::new(view.log().current().clone()));
        Self {
            view: Mutex::new(view),
            state,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, WorkspaceView> {
        self.view.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Publishes the view's latest state if an entry changed it.
    fn publish(&self, view: &WorkspaceView) {
        let current = view.log().current();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.sequence() != current.sequence() || state.last_hash() != current.last_hash() {
            *state = Arc::new(current.clone());
        }
    }

    fn state(&self) -> Arc<WorkspaceState> {
        Arc::clone(&self.state.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

struct FederatedSnapshot {
    is_v2: bool,
    state: ResolvedWorkspaceState,
    participating_servers: Vec<String>,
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

    fn new(view: FederatedWorkspaceView) -> Self {
        let snapshot = Mutex::new(Self::make_snapshot(&view));
        Self {
            view: Mutex::new(view),
            snapshot,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FederatedWorkspaceView> {
        self.view.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn publish(&self, view: &FederatedWorkspaceView) {
        let next = Self::make_snapshot(view);
        let mut slot = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        *slot = next;
    }

    fn snapshot(&self) -> Arc<FederatedSnapshot> {
        Arc::clone(&self.snapshot.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

#[rustler::resource_impl]
impl Resource for AccountViewResource {}

#[rustler::resource_impl]
impl Resource for WorkspaceViewResource {}

#[rustler::resource_impl]
impl Resource for FederatedWorkspaceViewResource {}

fn id(binary: &Binary) -> NifResult<Id> {
    let bytes: [u8; 16] = binary
        .as_slice()
        .try_into()
        .map_err(|_| rustler::Error::BadArg)?;
    Ok(Id(bytes))
}

fn binary<'a>(env: Env<'a>, bytes: &[u8]) -> Term<'a> {
    let mut owned = OwnedBinary::new(bytes.len()).expect("allocation");
    owned.as_mut_slice().copy_from_slice(bytes);
    owned.release(env).encode(env)
}

fn optional_id<'a>(env: Env<'a>, value: Option<Id>) -> Term<'a> {
    value.map_or_else(
        || rustler::types::atom::nil().encode(env),
        |value| binary(env, &value.0),
    )
}

fn optional_hash<'a>(env: Env<'a>, value: Option<Hash>) -> Term<'a> {
    value.map_or_else(
        || rustler::types::atom::nil().encode(env),
        |value| binary(env, &value.0),
    )
}

fn admitted<'a>(env: Env<'a>, admitted: &Admitted) -> NifResult<Term<'a>> {
    let summary = &admitted.summary;
    let resources: Vec<Term<'a>> = summary
        .resources
        .iter()
        .map(|resource| binary(env, &resource.0))
        .collect();
    let accounts: Vec<Term<'a>> = summary
        .accounts
        .iter()
        .map(|account| binary(env, &account.0))
        .collect();
    let pairs = [
        (
            atoms::object_type().encode(env),
            admitted.object_type.value().encode(env),
        ),
        (atoms::resources().encode(env), resources.encode(env)),
        (
            atoms::signer_certificate().encode(env),
            optional_hash(env, summary.signer_certificate),
        ),
        (
            atoms::header_sequence().encode(env),
            summary.header_sequence.encode(env),
        ),
        (
            atoms::recipient_account().encode(env),
            optional_id(env, summary.recipient_account),
        ),
        (
            atoms::recipient_guest().encode(env),
            optional_hash(env, summary.recipient_guest),
        ),
        (atoms::link().encode(env), optional_id(env, summary.link)),
        (atoms::existing().encode(env), admitted.existing.encode(env)),
        (atoms::accounts().encode(env), accounts.encode(env)),
        (
            atoms::entry_hash().encode(env),
            optional_hash(env, summary.entry_hash),
        ),
    ];
    Term::map_from_term_arrays(
        env,
        &pairs.iter().map(|(key, _)| *key).collect::<Vec<_>>(),
        &pairs.iter().map(|(_, value)| *value).collect::<Vec<_>>(),
    )
}

/// `{:ok, [admitted]}` or `{:error, {reason, index, sequence | nil}}`.
fn submission_result<'a>(
    env: Env<'a>,
    result: Result<Vec<Admitted>, (usize, Rejection)>,
) -> NifResult<Term<'a>> {
    match result {
        Ok(objects) => {
            let terms = objects
                .iter()
                .map(|object| admitted(env, object))
                .collect::<NifResult<Vec<_>>>()?;
            Ok((atoms::ok(), terms).encode(env))
        }
        Err((index, rejection)) => {
            let sequence = match rejection {
                Rejection::Conflict { sequence } => Some(sequence),
                _ => None,
            };
            let reason = rustler::Atom::from_str(env, rejection.reason())?;
            Ok((atoms::error(), (reason, index, sequence)).encode(env))
        }
    }
}

fn submission(bytes: &Binary) -> Result<Submission, wire::Error> {
    wire::decode(bytes.as_slice())
}

fn invalid<'a>(env: Env<'a>) -> Term<'a> {
    (
        atoms::error(),
        (atoms::invalid(), 0usize, rustler::types::atom::nil()),
    )
        .encode(env)
}

/// A new account view for the account with identifier `account`.
#[rustler::nif]
fn account_view_new(account: Binary) -> NifResult<ResourceArc<AccountViewResource>> {
    Ok(ResourceArc::new(AccountViewResource::new(
        AccountView::new(id(&account)?),
    )))
}

/// Admits an encoded `Submission` to an account view and applies it.
#[rustler::nif(schedule = "DirtyCpu")]
fn account_view_apply<'a>(
    env: Env<'a>,
    view: ResourceArc<AccountViewResource>,
    bytes: Binary,
) -> NifResult<Term<'a>> {
    let Ok(submission) = submission(&bytes) else {
        return Ok(invalid(env));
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

/// Creates a workspace view from the encoded `Object` of its creation entry and
/// the account views of its principals.
#[rustler::nif(schedule = "DirtyCpu")]
fn workspace_view_create<'a>(
    env: Env<'a>,
    entry: Binary,
    accounts: Vec<ResourceArc<AccountViewResource>>,
) -> NifResult<Term<'a>> {
    let Ok(object) = wire::decode::<Object>(entry.as_slice()) else {
        return Ok(invalid(env));
    };
    let Ok(refmd_protocol::sync::AnyObject::AuthorizationEntry(entry)) = object.parse() else {
        return Ok(invalid(env));
    };
    let logs = accounts
        .iter()
        .filter_map(|view| view.lock().log().cloned())
        .map(|log| (log.account(), log))
        .collect();
    match WorkspaceView::create(&entry, logs).map(WorkspaceView::without_sequence_tracking) {
        Ok(view) => Ok((
            atoms::ok(),
            ResourceArc::new(WorkspaceViewResource::new(view)),
        )
            .encode(env)),
        Err(rejection) => {
            let reason = rustler::Atom::from_str(env, rejection.reason())?;
            Ok((
                atoms::error(),
                (reason, 0usize, rustler::types::atom::nil()),
            )
                .encode(env))
        }
    }
}

/// Admits an encoded `Submission` to a workspace view and applies it.
#[rustler::nif(schedule = "DirtyCpu")]
fn workspace_view_apply<'a>(
    env: Env<'a>,
    view: ResourceArc<WorkspaceViewResource>,
    bytes: Binary,
) -> NifResult<Term<'a>> {
    let Ok(submission) = submission(&bytes) else {
        return Ok(invalid(env));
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

/// Copies the verified log of an account view into a workspace view. It waits
/// for both views, so it runs on a dirty scheduler.
#[rustler::nif(schedule = "DirtyCpu")]
fn workspace_view_update_account(
    view: ResourceArc<WorkspaceViewResource>,
    account: ResourceArc<AccountViewResource>,
) -> bool {
    let Some(log) = account.lock().log().cloned() else {
        return false;
    };
    view.lock().update_account(log);
    true
}

/// The latest authorization state of a workspace view, for access control, as
/// last published by the view.
#[rustler::nif]
fn workspace_view_state<'a>(
    env: Env<'a>,
    view: ResourceArc<WorkspaceViewResource>,
) -> NifResult<Term<'a>> {
    let state = view.state();
    let state = &*state;
    let members: Vec<Term<'a>> = state
        .members()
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
        .links()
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
                value.revoked().encode(env),
                value.expires.encode(env),
                value.guest_limit.encode(env),
                binary(env, &value.access_token.0),
            ];
            Term::map_from_term_arrays(env, &keys, &values)
        })
        .collect::<NifResult<Vec<_>>>()?;
    let keys = [
        atoms::sequence().encode(env),
        atoms::epoch().encode(env),
        atoms::deleted().encode(env),
        atoms::needs_key_replacement().encode(env),
        atoms::members().encode(env),
        atoms::links().encode(env),
        atoms::trash_retention_days().encode(env),
        atoms::history_retention_days().encode(env),
    ];
    let values = [
        state.sequence().encode(env),
        state.epoch().encode(env),
        state.is_deleted().encode(env),
        state.needs_key_replacement().encode(env),
        members.encode(env),
        links.encode(env),
        state.settings().trash_retention_days.encode(env),
        state.settings().history_retention_days.encode(env),
    ];
    Term::map_from_term_arrays(env, &keys, &values)
}

/// Evaluates an encoded `ServerRequest` against a workspace view at the
/// server's time `now` in milliseconds: `{:ok, account, request_hash}`, or
/// `{:error, reason}` with the reason in snake case, such as `forbidden`,
/// `expired`, `invalid_signer`, `pending`, or `invalid`.
#[rustler::nif(schedule = "DirtyCpu")]
fn workspace_view_accept_server_request<'a>(
    env: Env<'a>,
    view: ResourceArc<WorkspaceViewResource>,
    bytes: Binary,
    now: u64,
) -> NifResult<Term<'a>> {
    let Ok(request) = wire::decode::<refmd_protocol::sync::ServerRequest>(bytes.as_slice()) else {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    };
    let view = view.lock();
    let context = refmd_protocol::acceptance::Context::new(view.log(), view.directory());
    match context.accept_server_request(&request, now) {
        Ok(account) => {
            let hash = refmd_protocol::sync::server_request_hash(&request);
            Ok((atoms::ok(), binary(env, &account.0), binary(env, &hash.0)).encode(env))
        }
        Err(error) => {
            let reason = rustler::Atom::from_str(env, error.reason())?;
            Ok((atoms::error(), reason).encode(env))
        }
    }
}

/// Checks an encoded `EnrollmentRequest` at the server's time `now` in
/// milliseconds: its creation time is within five minutes of `now` and its
/// description is not too long. Returns `{:ok, request_hash}` or
/// `{:error, :invalid}`.
#[rustler::nif]
fn enrollment_request_check<'a>(env: Env<'a>, request: Binary, now: u64) -> NifResult<Term<'a>> {
    match wire::decode::<refmd_protocol::account::EnrollmentRequest>(request.as_slice()) {
        Ok(request) if request.fresh_at(now) => {
            Ok((atoms::ok(), binary(env, &request.hash().0)).encode(env))
        }
        _ => Ok((atoms::error(), atoms::invalid()).encode(env)),
    }
}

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
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    };
    match refmd_protocol::acceptance::check_guest_renewal(&renewal, &certificate, now) {
        Ok(hash) => Ok((atoms::ok(), binary(env, &hash.0)).encode(env)),
        Err(error) => {
            let reason = rustler::Atom::from_str(env, error.reason())?;
            Ok((atoms::error(), reason).encode(env))
        }
    }
}

#[rustler::nif(schedule = "DirtyCpu")]
fn workspace_view_accept_invitation<'a>(
    env: Env<'a>,
    view: ResourceArc<WorkspaceViewResource>,
    bytes: Binary,
    now: u64,
) -> NifResult<Term<'a>> {
    let Ok(invitation) = wire::decode::<refmd_protocol::sync::Invitation>(bytes.as_slice()) else {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    };
    let Ok(email) = std::str::from_utf8(&invitation.tbs.email) else {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    };
    let view = view.lock();
    let context = refmd_protocol::acceptance::Context::new(view.log(), view.directory());
    match context.accept_invitation(&invitation, email, now) {
        Ok(grant) => Ok((
            atoms::ok(),
            binary(env, &grant.inviter.0),
            binary(env, &grant.role.0),
            binary(env, email.as_bytes()),
        )
            .encode(env)),
        Err(error) => {
            let reason = rustler::Atom::from_str(env, error.reason())?;
            Ok((atoms::error(), reason).encode(env))
        }
    }
}

/// The base snapshot of a resource among encoded `Snapshot`s: its index and
/// its coverage as `{sender_certificate, last_sequence}` pairs, or `nil`.
#[rustler::nif(schedule = "DirtyCpu")]
fn workspace_view_base_snapshot<'a>(
    env: Env<'a>,
    view: ResourceArc<WorkspaceViewResource>,
    resource: Binary,
    snapshots: Vec<Binary>,
) -> NifResult<Term<'a>> {
    let resource = id(&resource)?;
    let decoded: Vec<refmd_protocol::content::Snapshot> = snapshots
        .iter()
        .filter_map(|snapshot| wire::decode(snapshot.as_slice()).ok())
        .collect();
    if decoded.len() != snapshots.len() {
        return Ok(rustler::types::atom::nil().encode(env));
    }
    let view = view.lock();
    match view.base_snapshot(&resource, &decoded) {
        Some(index) => {
            let coverage: Vec<(Term<'a>, u64)> = decoded[index]
                .tbs
                .covers
                .iter()
                .map(|coverage| {
                    (
                        binary(env, &coverage.sender_certificate.0),
                        coverage.last_sequence,
                    )
                })
                .collect();
            Ok((index, coverage).encode(env))
        }
        None => Ok(rustler::types::atom::nil().encode(env)),
    }
}

/// The coverage of an encoded `Snapshot`, or `nil`.
#[rustler::nif]
fn snapshot_coverage<'a>(env: Env<'a>, snapshot: Binary) -> Term<'a> {
    match wire::decode::<refmd_protocol::content::Snapshot>(snapshot.as_slice()) {
        Ok(snapshot) => snapshot
            .tbs
            .covers
            .iter()
            .map(|coverage| {
                (
                    binary(env, &coverage.sender_certificate.0),
                    coverage.last_sequence,
                )
            })
            .collect::<Vec<_>>()
            .encode(env),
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
    use refmd_protocol::content::{AttachmentChunks, AttachmentManifest};
    use refmd_protocol::wire::AeadCiphertext;

    let Ok(manifest) = wire::decode::<AttachmentManifest>(manifest.as_slice()) else {
        return Ok(invalid(env));
    };
    let content = &manifest.tbs;
    let decoded: Result<Vec<AeadCiphertext>, _> = chunks
        .iter()
        .map(|chunk| wire::decode(chunk.as_slice()))
        .collect();
    let complete = match decoded {
        Ok(chunks) => content.matches_chunks(&AttachmentChunks { chunks }),
        Err(_) => false,
    };
    Ok((
        atoms::ok(),
        binary(env, &content.attachment.0),
        binary(env, &content.header.resource.0),
        content.chunk_count,
        complete,
    )
        .encode(env))
}

/// The kind and sequence number of an encoded account record:
/// `{kind, sequence}` with `kind` one of `:authority`, `:device_certificate`,
/// `:device_revocation`, `:account_encryption_key`, or `:recovery_key`, or
/// `nil` if it does not decode.
#[rustler::nif]
fn account_record_kind<'a>(env: Env<'a>, record: Binary) -> Term<'a> {
    use refmd_protocol::account::{AccountRecord, AccountRecordBody};

    match wire::decode::<AccountRecord>(record.as_slice()) {
        Ok(record) => {
            let kind = match record.tbs.body {
                AccountRecordBody::Authority(_) => "authority",
                AccountRecordBody::DeviceCertificate(_) => "device_certificate",
                AccountRecordBody::DeviceRevocation(_) => "device_revocation",
                AccountRecordBody::AccountEncryptionKey(_) => "account_encryption_key",
                AccountRecordBody::RecoveryKey(_) => "recovery_key",
                AccountRecordBody::HomeServer(_) => "home_server",
            };
            (
                rustler::Atom::from_str(env, kind).expect("atom"),
                record.tbs.sequence,
            )
                .encode(env)
        }
        Err(_) => rustler::types::atom::nil().encode(env),
    }
}

/// The access token hash of a share link's 32-byte access token.
#[rustler::nif]
fn access_token_hash<'a>(env: Env<'a>, token: Binary) -> NifResult<Term<'a>> {
    let token: [u8; 32] = token
        .as_slice()
        .try_into()
        .map_err(|_| rustler::Error::BadArg)?;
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
        .map(|resource| id(resource))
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

/// The verified home server domain recorded in an account view's log, or `nil`.
#[rustler::nif]
fn account_view_home_server<'a>(env: Env<'a>, view: ResourceArc<AccountViewResource>) -> Term<'a> {
    match view.home_server() {
        Some(server) => binary(env, server.as_bytes()),
        None => rustler::types::atom::nil().encode(env),
    }
}

/// The verified identity fingerprint of an account view's log, or `nil`.
#[rustler::nif]
fn account_view_fingerprint<'a>(env: Env<'a>, view: ResourceArc<AccountViewResource>) -> Term<'a> {
    match view.fingerprint() {
        Some(fp) => binary(env, &fp.0),
        None => rustler::types::atom::nil().encode(env),
    }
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
        return Ok(invalid(env));
    };
    let Ok(parsed) = object.parse() else {
        return Ok(invalid(env));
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
        _ => return Ok(invalid(env)),
    };
    match result.map(FederatedWorkspaceView::without_sequence_tracking) {
        Ok(view) => Ok((
            atoms::ok(),
            ResourceArc::new(FederatedWorkspaceViewResource::new(view)),
        )
            .encode(env)),
        Err(rejection) => {
            let reason = rustler::Atom::from_str(env, rejection.reason())?;
            Ok((
                atoms::error(),
                (reason, 0usize, rustler::types::atom::nil()),
            )
                .encode(env))
        }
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
        return Ok(invalid(env));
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
        return Ok(invalid(env));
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
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    };
    let view = view.lock();
    match view.accept_server_request(&request, now) {
        Ok(account) => {
            let hash = refmd_protocol::sync::server_request_hash(&request);
            Ok((atoms::ok(), binary(env, &account.0), binary(env, &hash.0)).encode(env))
        }
        Err(error) => {
            let reason = rustler::Atom::from_str(env, error.reason())?;
            Ok((atoms::error(), reason).encode(env))
        }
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
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    };
    let Ok(email) = std::str::from_utf8(&invitation.tbs.email) else {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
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
        Err(error) => {
            let reason = rustler::Atom::from_str(env, error.reason())?;
            Ok((atoms::error(), reason).encode(env))
        }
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
            let coverage: Vec<(Term<'a>, u64)> = v2_snaps[sub_idx]
                .tbs
                .covers
                .iter()
                .map(|c| (binary(env, &c.sender_certificate.0), c.last_sequence))
                .collect();
            return Ok((orig_idx, coverage).encode(env));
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
            let coverage: Vec<(Term<'a>, u64)> = v1_snaps[sub_idx]
                .tbs
                .covers
                .iter()
                .map(|c| (binary(env, &c.sender_certificate.0), c.last_sequence))
                .collect();
            Ok((orig_idx, coverage).encode(env))
        }
        None => Ok(rustler::types::atom::nil().encode(env)),
    }
}

/// The coverage of an encoded v2 `SnapshotV2`, or `nil`.
#[rustler::nif]
fn snapshot_coverage_v2<'a>(env: Env<'a>, snapshot: Binary) -> Term<'a> {
    match wire::decode::<refmd_protocol::federation::SnapshotV2>(snapshot.as_slice()) {
        Ok(snapshot) => snapshot
            .tbs
            .covers
            .iter()
            .map(|c| (binary(env, &c.sender_certificate.0), c.last_sequence))
            .collect::<Vec<_>>()
            .encode(env),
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
    use refmd_protocol::content::AttachmentChunks;
    use refmd_protocol::federation::AttachmentManifestV2;
    use refmd_protocol::wire::AeadCiphertext;

    let Ok(manifest) = wire::decode::<AttachmentManifestV2>(manifest.as_slice()) else {
        return Ok(invalid(env));
    };
    let content = &manifest.tbs;
    let decoded: Result<Vec<AeadCiphertext>, _> = chunks
        .iter()
        .map(|chunk| wire::decode(chunk.as_slice()))
        .collect();
    let complete = match decoded {
        Ok(chunks) => content.matches_chunks(&AttachmentChunks { chunks }),
        Err(_) => false,
    };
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
    let mut parsed_heads = Vec::with_capacity(known_heads.len().min(64));
    for h in known_heads.iter().take(64) {
        if let Ok(arr) = <[u8; 48]>::try_from(h.as_slice()) {
            parsed_heads.push(Hash(arr));
        }
    }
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
        return Ok((atoms::error(), atoms::invalid()).encode(env));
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
            binary(env, &federated_invite_hash(&accept.invite).0),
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
        return Ok((atoms::error(), atoms::invalid()).encode(env));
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
        .map(|resource| id(resource))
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

type StackJob = Box<dyn FnOnce() + Send + 'static>;

/// Pre-spawned fixed pool of 4 MiB-stack worker threads so ML-DSA-87 key
/// expansion / signing / verification never overflows BEAM's ~320 KiB dirty-CPU
/// stack AND never spawns OS threads per incoming S2S request (DoS-safe).
fn large_stack_pool() -> &'static mpsc::SyncSender<StackJob> {
    static POOL: OnceLock<mpsc::SyncSender<StackJob>> = OnceLock::new();
    POOL.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<StackJob>(256);
        let shared_rx = Arc::new(Mutex::new(rx));
        let workers = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 8))
            .unwrap_or(4);
        for idx in 0..workers {
            let rx_clone = Arc::clone(&shared_rx);
            std::thread::Builder::new()
                .name(format!("refmd-mldsa-{idx}"))
                .stack_size(4 * 1024 * 1024)
                .spawn(move || {
                    loop {
                        let job = {
                            let guard = rx_clone.lock().unwrap_or_else(|e| e.into_inner());
                            guard.recv()
                        };
                        match job {
                            Ok(task) => {
                                let _ =
                                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(task));
                            }
                            Err(_) => break,
                        }
                    }
                })
                .expect("spawn refmd-mldsa worker");
        }
        tx
    })
}

fn run_on_large_stack<T, F>(f: F) -> Result<T, ()>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    large_stack_pool()
        .send(Box::new(move || {
            let _ = reply_tx.send(f());
        }))
        .map_err(|_| ())?;
    reply_rx.recv().map_err(|_| ())
}

/// Generates an ML-DSA-87 homeserver signing key pair: `{:ok, seed, public_key}`.
#[rustler::nif(schedule = "DirtyCpu")]
fn s2s_generate_signing_key<'a>(env: Env<'a>) -> Term<'a> {
    let generated = run_on_large_stack(|| {
        signature::SigningKey::generate(SignatureSuite::MlDsa87).map(|sk| {
            let pk = wire::encode(&SignaturePublicKey(sk.verifying_key()));
            let seed = sk.seed().to_vec();
            (seed, pk)
        })
    });
    match generated {
        Ok(Ok((seed, pk))) => (atoms::ok(), binary(env, &seed), binary(env, &pk)).encode(env),
        _ => (atoms::error(), atoms::invalid()).encode(env),
    }
}

/// Computes `Hash("refmd.v1.s2s-body-hash", body)` (48 bytes).
#[rustler::nif]
fn s2s_body_hash<'a>(env: Env<'a>, body: Binary) -> Term<'a> {
    binary(env, &proto_s2s_body_hash(body.as_slice()).0)
}

/// Signs an S2S HTTP request with ML-DSA-87 (`ctx = "refmd.v1.s2s-request"`).
#[rustler::nif(schedule = "DirtyCpu")]
#[allow(clippy::too_many_arguments)]
fn s2s_sign_request<'a>(
    env: Env<'a>,
    seed: Binary,
    key_id: Binary,
    origin: Binary,
    destination: Binary,
    method: Binary,
    path_and_query: Binary,
    timestamp: u64,
    nonce: Binary,
    body: Binary,
) -> Term<'a> {
    let Ok(nonce_arr): Result<[u8; 16], _> = nonce.as_slice().try_into() else {
        return (atoms::error(), atoms::invalid()).encode(env);
    };
    let seed_vec = seed.as_slice().to_vec();
    let req = S2sRequestToSign {
        suite: SignatureSuite::MlDsa87,
        key_id: key_id.as_slice().to_vec(),
        origin: origin.as_slice().to_vec(),
        destination: destination.as_slice().to_vec(),
        method: method.as_slice().to_vec(),
        path_and_query: path_and_query.as_slice().to_vec(),
        timestamp,
        nonce: nonce_arr,
        body_sha384: proto_s2s_body_hash(body.as_slice()),
    };
    let signed = run_on_large_stack(move || {
        let sk =
            signature::SigningKey::from_seed(SignatureSuite::MlDsa87, &seed_vec).map_err(|_| ())?;
        let sig = sign_s2s_request(&req, &sk).map_err(|_| ())?;
        Ok::<Vec<u8>, ()>(wire::encode(&sig))
    });
    match signed {
        Ok(Ok(sig_bytes)) => (atoms::ok(), binary(env, &sig_bytes)).encode(env),
        _ => (atoms::error(), atoms::invalid()).encode(env),
    }
}

/// Verifies an S2S HTTP request signature with ML-DSA-87.
#[rustler::nif(schedule = "DirtyCpu")]
#[allow(clippy::too_many_arguments)]
fn s2s_verify_request<'a>(
    env: Env<'a>,
    public_key: Binary,
    key_id: Binary,
    origin: Binary,
    destination: Binary,
    method: Binary,
    path_and_query: Binary,
    timestamp: u64,
    nonce: Binary,
    body: Binary,
    sig_bytes: Binary,
) -> Term<'a> {
    let Ok(nonce_arr): Result<[u8; 16], _> = nonce.as_slice().try_into() else {
        return (atoms::error(), atoms::invalid()).encode(env);
    };
    // Validate field lengths & server names BEFORE touching the worker pool.
    let req_probe = S2sRequestToSign {
        suite: SignatureSuite::MlDsa87,
        key_id: key_id.as_slice().to_vec(),
        origin: origin.as_slice().to_vec(),
        destination: destination.as_slice().to_vec(),
        method: method.as_slice().to_vec(),
        path_and_query: path_and_query.as_slice().to_vec(),
        timestamp,
        nonce: nonce_arr,
        body_sha384: proto_s2s_body_hash(body.as_slice()),
    };
    if req_probe.validate().is_err() {
        return (atoms::error(), atoms::invalid()).encode(env);
    }
    let pk_vec = public_key.as_slice().to_vec();
    let sig_vec = sig_bytes.as_slice().to_vec();
    let verified = run_on_large_stack(move || {
        let pk = wire::decode::<SignaturePublicKey>(&pk_vec).map_err(|_| ())?;
        let sig = wire::decode::<Signature>(&sig_vec).map_err(|_| ())?;
        let mut req = req_probe;
        req.suite = pk.0.suite();
        verify_s2s_request(&req, &sig, &pk).map_err(|_| ())
    });
    match verified {
        Ok(Ok(())) => atoms::ok().encode(env),
        _ => (atoms::error(), atoms::invalid()).encode(env),
    }
}

/// Signs a `ServerKeyDocument` (for `GET /_refmd/key/v1/server`).
#[rustler::nif(schedule = "DirtyCpu")]
fn server_key_document_sign<'a>(
    env: Env<'a>,
    seed: Binary,
    server_name: Binary,
    key_id: Binary,
    valid_until_ts: u64,
    old_keys: Vec<(Binary, Binary, u64)>,
    previous_seeds: Vec<(Binary, Binary)>,
) -> Term<'a> {
    let seed_vec = seed.as_slice().to_vec();
    let server_name_vec = server_name.as_slice().to_vec();
    let key_id_vec = key_id.as_slice().to_vec();
    let old_keys_vec: Vec<(Vec<u8>, Vec<u8>, u64)> = old_keys
        .into_iter()
        .map(|(a, b, ts)| (a.as_slice().to_vec(), b.as_slice().to_vec(), ts))
        .collect();
    let prev_seeds_vec: Vec<(Vec<u8>, Vec<u8>)> = previous_seeds
        .into_iter()
        .map(|(a, b)| (a.as_slice().to_vec(), b.as_slice().to_vec()))
        .collect();

    let signed = run_on_large_stack(move || {
        let sk =
            signature::SigningKey::from_seed(SignatureSuite::MlDsa87, &seed_vec).map_err(|_| ())?;
        let pk = SignaturePublicKey(sk.verifying_key());
        let mut old_verify_keys = Vec::with_capacity(old_keys_vec.len());
        for (old_id, old_pk_bytes, expired_ts) in old_keys_vec {
            let old_pk = wire::decode::<SignaturePublicKey>(&old_pk_bytes).map_err(|_| ())?;
            old_verify_keys.push(OldServerVerifyKey {
                key_id: old_id,
                key: old_pk,
                expired_ts,
            });
        }
        let mut prev_sks = Vec::with_capacity(prev_seeds_vec.len());
        for (prev_id, prev_seed) in prev_seeds_vec {
            let prev_sk = signature::SigningKey::from_seed(SignatureSuite::MlDsa87, &prev_seed)
                .map_err(|_| ())?;
            prev_sks.push((prev_id, prev_sk));
        }
        let prev_refs: Vec<(&[u8], &signature::SigningKey)> = prev_sks
            .iter()
            .map(|(id, sk)| (id.as_slice(), sk))
            .collect();
        let content = ServerKeyDocumentContent {
            server_name: server_name_vec,
            valid_until_ts,
            verify_keys: vec![ServerVerifyKey {
                key_id: key_id_vec.clone(),
                key: pk,
            }],
            old_verify_keys,
        };
        let doc = ServerKeyDocument::sign(content, key_id_vec, &sk, &prev_refs).map_err(|_| ())?;
        Ok::<Vec<u8>, ()>(wire::encode(&doc))
    });
    match signed {
        Ok(Ok(doc_bytes)) => (atoms::ok(), binary(env, &doc_bytes)).encode(env),
        _ => (atoms::error(), atoms::invalid()).encode(env),
    }
}

/// Verifies a `ServerKeyDocument` against `expected_server_name`, `now_ts`,
/// and an optional TOFU-pinned `{key_id, public_key}` tuple.
#[rustler::nif(schedule = "DirtyCpu")]
fn server_key_document_verify<'a>(
    env: Env<'a>,
    doc_bytes: Binary,
    expected_server_name: Binary,
    now_ts: u64,
    pinned: Option<(Binary, Binary)>,
) -> NifResult<Term<'a>> {
    let doc_vec = doc_bytes.as_slice().to_vec();
    let expected_vec = expected_server_name.as_slice().to_vec();
    let pinned_vec = pinned.map(|(a, b)| (a.as_slice().to_vec(), b.as_slice().to_vec()));

    let verified = run_on_large_stack(move || {
        let doc = wire::decode::<ServerKeyDocument>(&doc_vec).map_err(|_| ())?;
        let pinned_decoded = match &pinned_vec {
            Some((pid, ppk_bytes)) => {
                let ppk = wire::decode::<SignaturePublicKey>(ppk_bytes).map_err(|_| ())?;
                Some((pid.as_slice(), ppk))
            }
            None => None,
        };
        let pinned_ref = pinned_decoded.as_ref().map(|(pid, ppk)| (*pid, ppk));
        doc.verify(&expected_vec, now_ts, pinned_ref)
            .map_err(|_| ())?;
        let content = doc.signed.tbs;
        let vks: Vec<(Vec<u8>, Vec<u8>)> = content
            .verify_keys
            .into_iter()
            .map(|vk| (vk.key_id, wire::encode(&vk.key)))
            .collect();
        let old_vks: Vec<(Vec<u8>, Vec<u8>, u64)> = content
            .old_verify_keys
            .into_iter()
            .map(|vk| (vk.key_id, wire::encode(&vk.key), vk.expired_ts))
            .collect();
        Ok::<
            (
                Vec<u8>,
                u64,
                Vec<(Vec<u8>, Vec<u8>)>,
                Vec<(Vec<u8>, Vec<u8>, u64)>,
            ),
            (),
        >((content.server_name, content.valid_until_ts, vks, old_vks))
    });

    let Ok(Ok((srv_name, valid_until, vks, old_vks))) = verified else {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    };

    let verify_keys: Vec<Term<'a>> = vks
        .iter()
        .map(|(id, key)| (binary(env, id), binary(env, key)).encode(env))
        .collect();
    let old_verify_keys: Vec<Term<'a>> = old_vks
        .iter()
        .map(|(id, key, ts)| (binary(env, id), binary(env, key), *ts).encode(env))
        .collect();
    let keys = [
        atoms::server_name().encode(env),
        atoms::valid_until_ts().encode(env),
        atoms::verify_keys().encode(env),
        atoms::old_verify_keys().encode(env),
    ];
    let values = [
        binary(env, &srv_name),
        valid_until.encode(env),
        verify_keys.encode(env),
        old_verify_keys.encode(env),
    ];
    let map = Term::map_from_term_arrays(env, &keys, &values)?;
    Ok((atoms::ok(), map).encode(env))
}

/// Validates and canonicalizes a federated handle (`@localpart:server_name`).
#[rustler::nif]
fn validate_federated_handle<'a>(env: Env<'a>, raw: Binary) -> Term<'a> {
    let Ok(text) = std::str::from_utf8(raw.as_slice()) else {
        return (atoms::error(), atoms::invalid()).encode(env);
    };
    match FederatedHandle::parse(text) {
        Some(handle) => (
            atoms::ok(),
            binary(env, handle.localpart.as_bytes()),
            binary(env, handle.server_name.as_bytes()),
        )
            .encode(env),
        None => (atoms::error(), atoms::invalid()).encode(env),
    }
}

/// Validates a canonical server name (`host` or `host:port`, rejecting IPs/uppercase).
#[rustler::nif]
fn validate_server_name(raw: Binary) -> bool {
    is_valid_server_name(raw.as_slice())
}

/// Verifies a signed `FederatedInvite` against the inviter's account view
/// (requiring an active non-revoked certificate and checking restricted device
/// scopes for `Permission::ManageMembers` on `content.workspace`).
#[rustler::nif(schedule = "DirtyCpu")]
fn federated_invite_verify<'a>(
    env: Env<'a>,
    invite_bytes: Binary,
    inviter_account: ResourceArc<AccountViewResource>,
    now_ts: u64,
) -> NifResult<Term<'a>> {
    let Ok(invite) = wire::decode::<FederatedInvite>(invite_bytes.as_slice()) else {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    };
    let content = &invite.tbs;
    const MAX_FEDERATED_INVITE_TTL_MS: u64 = 30 * 24 * 60 * 60 * 1000;
    if content.expires <= now_ts
        || content.expires.saturating_sub(now_ts) > MAX_FEDERATED_INVITE_TTL_MS
    {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    }
    let locked = inviter_account.lock();
    let Some(log) = locked.log() else {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    };
    if log.account() != content.inviter_account || content.signer.account_sequence > log.sequence()
    {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    }
    // Must be certified at `account_sequence` AND still active (not revoked).
    if log
        .certificate_at(&content.signer.certificate, content.signer.account_sequence)
        .is_none()
    {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    }
    let Some(cert) = log.valid_certificate(&content.signer.certificate) else {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    };
    if let refmd_protocol::account::DeviceKind::Restricted(scopes) = &cert.kind {
        let can_manage = scopes.iter().any(|s| {
            s.workspace == content.workspace
                && s.resource.is_none()
                && s.permissions
                    .contains(refmd_protocol::authorization::Permission::ManageMembers)
        });
        if !can_manage {
            return Ok((atoms::error(), atoms::invalid()).encode(env));
        }
    }
    if refmd_protocol::wire::ops::verify_signed(
        &cert.signing_key,
        refmd_protocol::wire::label::signature::FEDERATED_INVITE,
        &invite,
    )
    .is_err()
    {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    }
    let hash = federated_invite_hash(&invite);
    let keys = [
        atoms::workspace().encode(env),
        atoms::invite_id().encode(env),
        atoms::inviter_account().encode(env),
        atoms::invitee_account().encode(env),
        atoms::invitee_fingerprint().encode(env),
        atoms::role().encode(env),
        atoms::expires().encode(env),
        atoms::invite_hash().encode(env),
    ];
    let values = [
        binary(env, &content.workspace.0),
        binary(env, &content.invite_id.0),
        binary(env, &content.inviter_account.0),
        binary(env, &content.invitee_account.0),
        binary(env, &content.invitee_fingerprint.0),
        binary(env, &content.role.0),
        content.expires.encode(env),
        binary(env, &hash.0),
    ];
    let map = Term::map_from_term_arrays(env, &keys, &values)?;
    Ok((atoms::ok(), map).encode(env))
}

/// Verifies a signed `FederatedInvite` on the inviter's homeserver against BOTH
/// the inviter's account log AND the workspace's resolved authorization state
/// (confirming membership, `ManageMembers`, and permission to assign `role`).
#[rustler::nif(schedule = "DirtyCpu")]
fn federated_workspace_view_verify_invite<'a>(
    env: Env<'a>,
    view: ResourceArc<FederatedWorkspaceViewResource>,
    invite_bytes: Binary,
    inviter_account: ResourceArc<AccountViewResource>,
    now_ts: u64,
) -> NifResult<Term<'a>> {
    let Ok(invite) = wire::decode::<FederatedInvite>(invite_bytes.as_slice()) else {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    };
    let content = &invite.tbs;
    const MAX_FEDERATED_INVITE_TTL_MS: u64 = 30 * 24 * 60 * 60 * 1000;
    if content.expires <= now_ts
        || content.expires.saturating_sub(now_ts) > MAX_FEDERATED_INVITE_TTL_MS
    {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    }
    let snap = view.snapshot();
    let state = &snap.state;
    if state.deleted || state.workspace != content.workspace {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    }
    let locked = inviter_account.lock();
    let Some(log) = locked.log() else {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    };
    if log.account() != content.inviter_account
        || content.signer.account_sequence > log.sequence()
        || log
            .certificate_at(&content.signer.certificate, content.signer.account_sequence)
            .is_none()
    {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    }
    let Some(cert) = log.valid_certificate(&content.signer.certificate) else {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    };
    let Some(member) = state.members.get(&content.inviter_account) else {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    };
    if member.fingerprint != log.fingerprint() {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    }
    let Some(perms) = state.effective_permissions(&content.inviter_account, &cert.kind) else {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    };
    let is_owner = state.is_owner(&content.inviter_account, &cert.kind);
    if !perms.contains(refmd_protocol::authorization::Permission::ManageMembers) {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    }
    let can_assign = if content.role == Id::OWNER_ROLE {
        is_owner
    } else if let Some(&target_perms) = state.roles.get(&content.role) {
        perms.includes(target_perms)
    } else {
        false
    };
    if !can_assign {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    }
    if refmd_protocol::wire::ops::verify_signed(
        &cert.signing_key,
        refmd_protocol::wire::label::signature::FEDERATED_INVITE,
        &invite,
    )
    .is_err()
    {
        return Ok((atoms::error(), atoms::invalid()).encode(env));
    }
    let hash = federated_invite_hash(&invite);
    let keys = [
        atoms::workspace().encode(env),
        atoms::invite_id().encode(env),
        atoms::inviter_account().encode(env),
        atoms::invitee_account().encode(env),
        atoms::invitee_fingerprint().encode(env),
        atoms::role().encode(env),
        atoms::expires().encode(env),
        atoms::invite_hash().encode(env),
    ];
    let values = [
        binary(env, &content.workspace.0),
        binary(env, &content.invite_id.0),
        binary(env, &content.inviter_account.0),
        binary(env, &content.invitee_account.0),
        binary(env, &content.invitee_fingerprint.0),
        binary(env, &content.role.0),
        content.expires.encode(env),
        binary(env, &hash.0),
    ];
    let map = Term::map_from_term_arrays(env, &keys, &values)?;
    Ok((atoms::ok(), map).encode(env))
}

/// Extracts up to 64 account IDs (in encounter order) referenced by
/// authorization or key-delivery objects inside an encoded `Submission` so a
/// workspace scope server can preload existing account logs before evaluating
/// the batch.
#[rustler::nif(schedule = "DirtyCpu")]
fn submission_referenced_accounts<'a>(env: Env<'a>, bytes: Binary) -> NifResult<Vec<Term<'a>>> {
    use refmd_protocol::sync::ObjectType;

    const MAX_REFERENCED_ACCOUNTS: usize = 64;
    let Ok(sub) = submission(&bytes) else {
        return Ok(Vec::new());
    };
    let mut seen = std::collections::BTreeSet::new();
    let mut ordered = Vec::new();
    fn record_account(id: Id, seen: &mut std::collections::BTreeSet<Id>, ordered: &mut Vec<Id>) {
        if ordered.len() < MAX_REFERENCED_ACCOUNTS && seen.insert(id) {
            ordered.push(id);
        }
    }
    for object in &sub.objects {
        if ordered.len() >= MAX_REFERENCED_ACCOUNTS {
            break;
        }
        if !matches!(
            object.object_type,
            ObjectType::AuthorizationEntry
                | ObjectType::WorkspaceKeyDelivery
                | ObjectType::AuditKeyDelivery
                | ObjectType::AuthorizationEntryV2
                | ObjectType::WorkspaceKeyDeliveryV2
                | ObjectType::AuditKeyDeliveryV2
        ) {
            continue;
        }
        let Ok(parsed) = object.parse() else {
            continue;
        };
        match parsed {
            refmd_protocol::sync::AnyObject::AuthorizationEntryV2(entry) => {
                record_account(entry.tbs.author_account, &mut seen, &mut ordered);
                match &entry.tbs.operation {
                    refmd_protocol::federation::OperationV2::AddMember(op) => {
                        record_account(op.account, &mut seen, &mut ordered)
                    }
                    refmd_protocol::federation::OperationV2::AcceptInvite(op) => {
                        record_account(op.invite.tbs.inviter_account, &mut seen, &mut ordered);
                        record_account(op.acceptance.tbs.invitee_account, &mut seen, &mut ordered);
                    }
                    refmd_protocol::federation::OperationV2::ChangeMemberRole(op) => {
                        record_account(op.account, &mut seen, &mut ordered)
                    }
                    refmd_protocol::federation::OperationV2::RemoveMember(op) => {
                        record_account(op.account, &mut seen, &mut ordered)
                    }
                    _ => {}
                }
            }
            refmd_protocol::sync::AnyObject::WorkspaceKeyDeliveryV2(d) => {
                record_account(d.tbs.context.recipient_account, &mut seen, &mut ordered);
            }
            refmd_protocol::sync::AnyObject::AuditKeyDeliveryV2(d) => {
                record_account(d.tbs.context.recipient_account, &mut seen, &mut ordered);
            }
            refmd_protocol::sync::AnyObject::AuthorizationEntry(entry) => {
                record_account(entry.tbs.author_account, &mut seen, &mut ordered);
                match &entry.tbs.operation {
                    refmd_protocol::authorization::Operation::AddMember(op) => {
                        record_account(op.account, &mut seen, &mut ordered)
                    }
                    refmd_protocol::authorization::Operation::ChangeMemberRole(op) => {
                        record_account(op.account, &mut seen, &mut ordered)
                    }
                    refmd_protocol::authorization::Operation::RemoveMember(op) => {
                        record_account(op.account, &mut seen, &mut ordered)
                    }
                    _ => {}
                }
            }
            refmd_protocol::sync::AnyObject::WorkspaceKeyDelivery(d) => {
                record_account(d.tbs.context.recipient_account, &mut seen, &mut ordered);
            }
            refmd_protocol::sync::AnyObject::AuditKeyDelivery(d) => {
                record_account(d.tbs.context.recipient_account, &mut seen, &mut ordered);
            }
            _ => {}
        }
    }
    Ok(ordered.into_iter().map(|id| binary(env, &id.0)).collect())
}

rustler::init!("Elixir.Refmd.Protocol");
