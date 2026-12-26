//! Account scope view NIFs and checkpoint/enrollment helpers.

use std::sync::Mutex;

use refmd_protocol::sync::AccountView;
use refmd_protocol::wire::{self, Hash};

use rustler::{Binary, Encoder, Env, NifResult, Resource, ResourceArc, Term};

use crate::codec::{
    atoms, binary, err_invalid, err_invalid_submission, id, submission, submission_result,
};

/// An account view shared with Elixir, with its latest `home_server` and
/// `fingerprint` published so normal-scheduler readers never block on `DirtyCpu`.
pub struct AccountViewResource {
    view: Mutex<AccountView>,
    snapshot: Mutex<(Option<String>, Option<Hash>)>,
}

impl AccountViewResource {
    pub(crate) fn new(view: AccountView) -> Self {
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

    pub(crate) fn lock(&self) -> std::sync::MutexGuard<'_, AccountView> {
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

#[rustler::resource_impl]
impl Resource for AccountViewResource {}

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
        _ => Ok(err_invalid(env)),
    }
}

/// The kind and sequence number of an encoded account record:
/// `{kind, sequence}` with `kind` one of `:authority`, `:device_certificate`,
/// `:device_revocation`, `:account_encryption_key`, `:recovery_key`, or
/// `:home_server`, or `nil` if it does not decode.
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

/// Current binary format version for serialized scope view checkpoints.
#[rustler::nif]
fn checkpoint_format_version() -> u32 {
    refmd_protocol::checkpoint::CHECKPOINT_FORMAT_VERSION
}

/// Serializes an `AccountView` into binary checkpoint bytes.
#[rustler::nif(schedule = "DirtyCpu")]
fn account_view_to_checkpoint<'a>(
    env: Env<'a>,
    view: ResourceArc<AccountViewResource>,
) -> Term<'a> {
    let bytes = view.lock().to_checkpoint_bytes();
    binary(env, &bytes)
}

/// Restores an `AccountView` for `account` from binary checkpoint bytes.
#[rustler::nif(schedule = "DirtyCpu")]
fn account_view_from_checkpoint<'a>(
    env: Env<'a>,
    account: Binary,
    bytes: Binary,
) -> NifResult<Term<'a>> {
    let account_id = id(&account)?;
    match AccountView::from_checkpoint_bytes(account_id, bytes.as_slice()) {
        Ok(view) => Ok((
            atoms::ok(),
            ResourceArc::new(AccountViewResource::new(view)),
        )
            .encode(env)),
        Err(_) => Ok(err_invalid(env)),
    }
}
