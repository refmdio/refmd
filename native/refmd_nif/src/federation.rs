//! Federation S2S signing/verification, ServerKeyDocument, handle/server-name
//! validation, and FederatedInvite verification NIFs.

use std::sync::{Arc, Mutex, OnceLock, mpsc};

use refmd_protocol::federation::{
    FederatedHandle, FederatedInvite, OldServerVerifyKey, S2sRequestToSign, ServerKeyDocument,
    ServerKeyDocumentContent, ServerVerifyKey, is_valid_server_name,
    s2s_body_hash as proto_s2s_body_hash, sign_s2s_request, verify_federated_invite,
    verify_federated_invite_against_state, verify_s2s_request,
};
use refmd_protocol::suite::{SignatureSuite, signature};
use refmd_protocol::wire::{self, Hash, Signature, SignaturePublicKey};

use rustler::{Binary, Encoder, Env, NifResult, ResourceArc, Term};

use crate::account::AccountViewResource;
use crate::codec::{atoms, binary, err_invalid, fixed_bytes};
use crate::workspace::FederatedWorkspaceViewResource;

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
        _ => err_invalid(env),
    }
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
    let Ok(nonce_arr) = fixed_bytes::<16>(&nonce) else {
        return err_invalid(env);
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
        _ => err_invalid(env),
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
    let Ok(nonce_arr) = fixed_bytes::<16>(&nonce) else {
        return err_invalid(env);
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
        return err_invalid(env);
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
        _ => err_invalid(env),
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
        _ => err_invalid(env),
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
        return Ok(err_invalid(env));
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
        return err_invalid(env);
    };
    match FederatedHandle::parse(text) {
        Some(handle) => (
            atoms::ok(),
            binary(env, handle.localpart.as_bytes()),
            binary(env, handle.server_name.as_bytes()),
        )
            .encode(env),
        None => err_invalid(env),
    }
}

/// Validates a canonical server name (`host` or `host:port`, rejecting IPs/uppercase).
#[rustler::nif]
fn validate_server_name(raw: Binary) -> bool {
    is_valid_server_name(raw.as_slice())
}

fn encode_federated_invite_map<'a>(
    env: Env<'a>,
    invite: &FederatedInvite,
    hash: Hash,
) -> NifResult<Term<'a>> {
    let content = &invite.tbs;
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

/// Verifies a signed `FederatedInvite` against the inviter's account view.
#[rustler::nif(schedule = "DirtyCpu")]
fn federated_invite_verify<'a>(
    env: Env<'a>,
    invite_bytes: Binary,
    inviter_account: ResourceArc<AccountViewResource>,
    now_ts: u64,
) -> NifResult<Term<'a>> {
    let Ok(invite) = wire::decode::<FederatedInvite>(invite_bytes.as_slice()) else {
        return Ok(err_invalid(env));
    };
    let locked = inviter_account.lock();
    let Some(log) = locked.log() else {
        return Ok(err_invalid(env));
    };
    match verify_federated_invite(&invite, log, now_ts) {
        Ok(hash) => encode_federated_invite_map(env, &invite, hash),
        Err(_) => Ok(err_invalid(env)),
    }
}

/// Verifies a signed `FederatedInvite` on the inviter's homeserver against BOTH
/// the inviter's account log AND the workspace's resolved authorization state.
#[rustler::nif(schedule = "DirtyCpu")]
fn federated_workspace_view_verify_invite<'a>(
    env: Env<'a>,
    view: ResourceArc<FederatedWorkspaceViewResource>,
    invite_bytes: Binary,
    inviter_account: ResourceArc<AccountViewResource>,
    now_ts: u64,
) -> NifResult<Term<'a>> {
    let Ok(invite) = wire::decode::<FederatedInvite>(invite_bytes.as_slice()) else {
        return Ok(err_invalid(env));
    };
    let snap = view.snapshot();
    let locked = inviter_account.lock();
    let Some(log) = locked.log() else {
        return Ok(err_invalid(env));
    };
    match verify_federated_invite_against_state(&invite, &snap.state, log, now_ts) {
        Ok(hash) => encode_federated_invite_map(env, &invite, hash),
        Err(_) => Ok(err_invalid(env)),
    }
}
