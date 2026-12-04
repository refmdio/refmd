//! Exposes `refmd-protocol` to the Elixir server as `Refmd.Protocol`.
//!
//! The NIF is an adapter owned by the Elixir application. It converts terms
//! and errors and contains no protocol logic of its own. Functions that verify
//! signatures run on dirty CPU schedulers. A panic is returned to Elixir as an
//! exception and never terminates the virtual machine.

use std::sync::Mutex;

use refmd_protocol::sync::{
    AccountView, Admitted, Object, ObjectType, Rejection, Submission, WorkspaceView,
};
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
pub struct AccountViewResource(Mutex<AccountView>);

/// A workspace view shared with Elixir.
pub struct WorkspaceViewResource(Mutex<WorkspaceView>);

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
    Ok(ResourceArc::new(AccountViewResource(Mutex::new(
        AccountView::new(id(&account)?),
    ))))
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
    let result = view.0.lock().expect("account view").apply(&submission);
    submission_result(env, result)
}

/// Evaluates an encoded `Submission` against an account view.
#[rustler::nif(schedule = "DirtyCpu")]
fn account_view_evaluate<'a>(
    env: Env<'a>,
    view: ResourceArc<AccountViewResource>,
    bytes: Binary,
) -> NifResult<Term<'a>> {
    let Ok(submission) = submission(&bytes) else {
        return Ok(invalid(env));
    };
    let result = view.0.lock().expect("account view").evaluate(&submission);
    submission_result(env, result)
}

/// The sequence number of the account's latest record, or `nil`.
#[rustler::nif]
fn account_view_sequence(view: ResourceArc<AccountViewResource>) -> Option<u64> {
    view.0
        .lock()
        .expect("account view")
        .log()
        .map(|log| log.sequence())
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
        .filter_map(|view| view.0.lock().expect("account view").log().cloned())
        .map(|log| (log.account(), log))
        .collect();
    match WorkspaceView::create(&entry, logs) {
        Ok(view) => Ok((
            atoms::ok(),
            ResourceArc::new(WorkspaceViewResource(Mutex::new(view))),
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
    let result = view.0.lock().expect("workspace view").apply(&submission);
    submission_result(env, result)
}

/// Evaluates an encoded `Submission` against a workspace view.
#[rustler::nif(schedule = "DirtyCpu")]
fn workspace_view_evaluate<'a>(
    env: Env<'a>,
    view: ResourceArc<WorkspaceViewResource>,
    bytes: Binary,
) -> NifResult<Term<'a>> {
    let Ok(submission) = submission(&bytes) else {
        return Ok(invalid(env));
    };
    let result = view.0.lock().expect("workspace view").evaluate(&submission);
    submission_result(env, result)
}

/// Copies the verified log of an account view into a workspace view.
#[rustler::nif]
fn workspace_view_update_account(
    view: ResourceArc<WorkspaceViewResource>,
    account: ResourceArc<AccountViewResource>,
) -> bool {
    let Some(log) = account.0.lock().expect("account view").log().cloned() else {
        return false;
    };
    view.0.lock().expect("workspace view").update_account(log);
    true
}

/// The latest authorization state of a workspace view, for access control.
#[rustler::nif]
fn workspace_view_state<'a>(
    env: Env<'a>,
    view: ResourceArc<WorkspaceViewResource>,
) -> NifResult<Term<'a>> {
    let view = view.0.lock().expect("workspace view");
    let state = view.log().current();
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

/// The encoded value of every object type with its scope.
#[rustler::nif]
fn object_types() -> Vec<(u16, bool)> {
    ObjectType::ALL
        .iter()
        .map(|object_type| {
            (
                object_type.value(),
                object_type.scope() == refmd_protocol::sync::ScopeKind::Account,
            )
        })
        .collect()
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
    let view = view.0.lock().expect("workspace view");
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

/// Renders published Markdown to HTML without raw HTML (sync, section 8.4).
#[rustler::nif(schedule = "DirtyCpu")]
fn render_markdown(markdown: String) -> String {
    refmd_markdown::to_html(&markdown)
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
