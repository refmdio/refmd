//! Shared Elixir/Rustler term conversion, atom definitions, fixed-size byte
//! helpers, and error formatting for `Refmd.Protocol`.

use refmd_protocol::content::{AttachmentChunks, Coverage};
use refmd_protocol::sync::{Admitted, Rejection, Submission};
use refmd_protocol::wire::{self, AeadCiphertext, Hash, Id};

use rustler::{Binary, Encoder, Env, NifResult, OwnedBinary, Term};

pub(crate) mod atoms {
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

pub(crate) fn fixed_bytes<const N: usize>(binary: &Binary) -> Result<[u8; N], rustler::Error> {
    binary
        .as_slice()
        .try_into()
        .map_err(|_| rustler::Error::BadArg)
}

pub(crate) fn id(binary: &Binary) -> NifResult<Id> {
    Ok(Id(fixed_bytes::<16>(binary)?))
}

pub(crate) fn hash_opt(binary: &Binary) -> Option<Hash> {
    fixed_bytes::<48>(binary).ok().map(Hash)
}

pub(crate) fn binary<'a>(env: Env<'a>, bytes: &[u8]) -> Term<'a> {
    let mut owned = OwnedBinary::new(bytes.len()).expect("allocation");
    owned.as_mut_slice().copy_from_slice(bytes);
    owned.release(env).encode(env)
}

pub(crate) fn optional_id<'a>(env: Env<'a>, value: Option<Id>) -> Term<'a> {
    value.map_or_else(
        || rustler::types::atom::nil().encode(env),
        |value| binary(env, &value.0),
    )
}

pub(crate) fn optional_hash<'a>(env: Env<'a>, value: Option<Hash>) -> Term<'a> {
    value.map_or_else(
        || rustler::types::atom::nil().encode(env),
        |value| binary(env, &value.0),
    )
}

pub(crate) fn err_invalid<'a>(env: Env<'a>) -> Term<'a> {
    (atoms::error(), atoms::invalid()).encode(env)
}

pub(crate) fn err_reason<'a>(env: Env<'a>, reason: &str) -> NifResult<Term<'a>> {
    let atom = rustler::Atom::from_str(env, reason)?;
    Ok((atoms::error(), atom).encode(env))
}

pub(crate) fn err_invalid_submission<'a>(env: Env<'a>) -> Term<'a> {
    err_invalid_at(env, 0)
}

pub(crate) fn err_invalid_at<'a>(env: Env<'a>, index: usize) -> Term<'a> {
    (
        atoms::error(),
        (atoms::invalid(), index, rustler::types::atom::nil()),
    )
        .encode(env)
}

pub(crate) fn err_rejection_at<'a>(
    env: Env<'a>,
    index: usize,
    rejection: Rejection,
) -> NifResult<Term<'a>> {
    let sequence = match rejection {
        Rejection::Conflict { sequence } => Some(sequence),
        _ => None,
    };
    let reason = rustler::Atom::from_str(env, rejection.reason())?;
    Ok((atoms::error(), (reason, index, sequence)).encode(env))
}

pub(crate) fn admitted<'a>(env: Env<'a>, admitted: &Admitted) -> NifResult<Term<'a>> {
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
pub(crate) fn submission_result<'a>(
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
        Err((index, rejection)) => err_rejection_at(env, index, rejection),
    }
}

pub(crate) fn submission(bytes: &Binary) -> Result<Submission, wire::Error> {
    wire::decode(bytes.as_slice())
}

pub(crate) fn encode_coverage<'a>(env: Env<'a>, covers: &[Coverage]) -> Vec<(Term<'a>, u64)> {
    covers
        .iter()
        .map(|c| (binary(env, &c.sender_certificate.0), c.last_sequence))
        .collect()
}

pub(crate) fn check_attachment_chunks(
    chunks: &[Binary],
    matches: impl FnOnce(&AttachmentChunks) -> bool,
) -> bool {
    let decoded: Result<Vec<AeadCiphertext>, _> = chunks
        .iter()
        .map(|chunk| wire::decode(chunk.as_slice()))
        .collect();
    decoded
        .map(|chunks| matches(&AttachmentChunks { chunks }))
        .unwrap_or(false)
}
