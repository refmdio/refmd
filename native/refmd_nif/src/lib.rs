//! Exposes `refmd-protocol` to the Elixir server as `Refmd.Protocol`.
//!
//! The NIF is an adapter owned by the Elixir application. It converts terms
//! and errors and contains no protocol logic of its own. Functions that verify
//! signatures or wait for a view run on dirty CPU schedulers; functions on
//! normal schedulers read only snapshots that views publish after each change,
//! so they never wait for a long evaluation. A panic is returned to Elixir as
//! an exception and never terminates the virtual machine.

use std::sync::{Arc, Mutex};

use refmd_protocol::authorization::WorkspaceState;
use refmd_protocol::sync::{AccountView, Admitted, Object, Rejection, Submission, WorkspaceView};
use refmd_protocol::wire::{self, Hash, Id};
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
        role,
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
    }
}

/// An account view shared with Elixir.
pub struct AccountViewResource {
    view: Mutex<AccountView>,
}

impl AccountViewResource {
    fn new(view: AccountView) -> Self {
        Self {
            view: Mutex::new(view),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, AccountView> {
        self.view.lock().expect("account view")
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
        self.view.lock().expect("workspace view")
    }

    /// Publishes the view's latest state if an entry changed it.
    fn publish(&self, view: &WorkspaceView) {
        let current = view.log().current();
        let mut state = self.state.lock().expect("workspace state");
        if state.sequence() != current.sequence() || state.last_hash() != current.last_hash() {
            *state = Arc::new(current.clone());
        }
    }

    fn state(&self) -> Arc<WorkspaceState> {
        Arc::clone(&self.state.lock().expect("workspace state"))
    }
}

#[rustler::resource_impl]
impl Resource for AccountViewResource {}

#[rustler::resource_impl]
impl Resource for WorkspaceViewResource {}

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
    let result = view.lock().apply(&submission);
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
        view.publish(&locked);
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
            let reason = rustler::Atom::from_str(env, accept_error_reason(error))?;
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
            let reason = rustler::Atom::from_str(env, accept_error_reason(error))?;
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
            let reason = rustler::Atom::from_str(env, accept_error_reason(error))?;
            Ok((atoms::error(), reason).encode(env))
        }
    }
}

fn accept_error_reason(error: refmd_protocol::acceptance::AcceptError) -> &'static str {
    use refmd_protocol::acceptance::AcceptError;
    match error {
        AcceptError::Pending => "pending",
        AcceptError::Conflict => "conflict",
        AcceptError::InvalidSigner => "invalid_signer",
        AcceptError::StaleAccountState => "stale_account_state",
        AcceptError::InvalidSignature => "invalid_signature",
        AcceptError::Forbidden => "forbidden",
        AcceptError::WrongKeyVersion => "wrong_key_version",
        AcceptError::Invalid => "invalid",
        AcceptError::Deleted => "deleted",
        AcceptError::Discarded => "discarded",
        AcceptError::Expired => "expired",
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
        Ok(chunks) => {
            chunks.len() == content.chunk_count as usize
                && refmd_protocol::wire::ops::hash(
                    refmd_protocol::wire::label::hash::ATTACHMENT_CHUNKS,
                    &AttachmentChunks { chunks },
                ) == content.chunks
        }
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

/// Renders published Markdown along with its extracted description and TOC
/// entries (`{html, description, [{level, id, text}]}`).
#[rustler::nif(schedule = "DirtyCpu")]
fn render_publication(markdown: String) -> (String, Option<String>, Vec<(u8, String, String)>) {
    let rendered = refmd_markdown::render_publication(&markdown);
    let toc = rendered
        .toc
        .into_iter()
        .map(|entry| (entry.level, entry.id, entry.text))
        .collect();
    (rendered.html, rendered.description, toc)
}

fn load_fonts_from_dir(db: &mut usvg::fontdb::Database, dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            load_fonts_from_dir(db, &path);
        } else if let Some(ext) = path.extension().and_then(|e| e.to_str())
            && (ext.eq_ignore_ascii_case("ttf") || ext.eq_ignore_ascii_case("otf"))
            && let Ok(bytes) = std::fs::read(&path)
        {
            db.load_font_data(bytes);
        }
    }
}

fn og_font_resolver(fonts_dir: &str) -> &'static usvg::FontdbResolver {
    static FONTS: std::sync::OnceLock<usvg::FontdbResolver> = std::sync::OnceLock::new();
    FONTS.get_or_init(|| {
        let dir = fonts_dir.to_owned();
        usvg::FontdbResolver::new(move || {
            let mut db = usvg::fontdb::Database::new();
            if !dir.is_empty() {
                load_fonts_from_dir(&mut db, std::path::Path::new(&dir));
            }
            db.set_sans_serif_family("IBM Plex Sans");
            db
        })
    })
}

/// Renders an SVG document (such as an Open Graph card) to PNG bytes using the
/// bundled fonts in `fonts_dir` plus system fonts.
#[rustler::nif(schedule = "DirtyCpu")]
fn render_svg_to_png<'a>(env: Env<'a>, svg: String, fonts_dir: String) -> Term<'a> {
    let options = usvg::Options {
        font_family: "IBM Plex Sans".to_owned(),
        ..Default::default()
    };
    let resolvers = usvg::Resolvers {
        font: og_font_resolver(&fonts_dir),
        ..Default::default()
    };
    let tree = match usvg::Tree::from_data(svg.as_bytes(), &options, &resolvers) {
        Ok(tree) => tree,
        Err(error) => return (atoms::error(), error.to_string()).encode(env),
    };
    let size = tree.size();
    let width = size.width().ceil().clamp(1.0, 2400.0) as u32;
    let height = size.height().ceil().clamp(1.0, 2400.0) as u32;
    let Some(mut pixmap) = resvg::tiny_skia::Pixmap::new(width, height) else {
        return (atoms::error(), "invalid dimensions").encode(env);
    };
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::identity(),
        &mut pixmap.as_mut(),
    );
    match pixmap.encode_png() {
        Ok(png) => (atoms::ok(), binary(env, &png)).encode(env),
        Err(error) => (atoms::error(), error.to_string()).encode(env),
    }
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

rustler::init!("Elixir.Refmd.Protocol");
