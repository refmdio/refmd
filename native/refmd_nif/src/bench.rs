//! Batch ML-DSA-87 signing NIF used by benchmarks and load/throughput harnesses.

use refmd_protocol::suite::{SignatureSuite, signature};
use refmd_protocol::wire::{self, Signature};

use rustler::{Binary, Encoder, Env, NifResult, Term};

use crate::codec::{atoms, binary, err_invalid};

/// Signs a batch of pre-encoded protocol `tbs` payloads under a defined
/// protocol `SignatureLabel` (`ctx`) using a 32-byte ML-DSA-87 `seed`.
#[rustler::nif(schedule = "DirtyCpu")]
fn mldsa87_sign_batch<'a>(
    env: Env<'a>,
    seed: Binary,
    label: Binary,
    messages: Vec<Binary>,
) -> NifResult<Term<'a>> {
    if seed.as_slice().len() != signature::SEED_LEN {
        return Ok(err_invalid(env));
    }
    let Some(&sig_label) = refmd_protocol::wire::label::signature::ALL
        .iter()
        .find(|candidate| candidate.as_bytes() == label.as_slice())
    else {
        return Ok(err_invalid(env));
    };
    if messages.is_empty() {
        return Ok((atoms::ok(), Vec::<Term<'a>>::new()).encode(env));
    }
    let seed_vec = seed.as_slice().to_vec();
    let msg_vecs: Vec<Vec<u8>> = messages.iter().map(|m| m.as_slice().to_vec()).collect();

    let workers = std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 8))
        .unwrap_or(4)
        .min(msg_vecs.len());
    let chunk_size = msg_vecs.len().div_ceil(workers);
    let mut chunks_out: Vec<Result<Vec<Vec<u8>>, ()>> = Vec::with_capacity(workers);

    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        let mut spawn_failed = false;
        for chunk in msg_vecs.chunks(chunk_size) {
            let seed_ref = &seed_vec;
            match std::thread::Builder::new()
                .stack_size(4 * 1024 * 1024)
                .spawn_scoped(scope, move || {
                    let sk = signature::SigningKey::from_seed(SignatureSuite::MlDsa87, seed_ref)
                        .map_err(|_| ())?;
                    let mut out = Vec::with_capacity(chunk.len());
                    for msg in chunk {
                        let raw_sig = sk.sign(sig_label.as_bytes(), msg).map_err(|_| ())?;
                        let encoded = wire::encode(&Signature {
                            suite: SignatureSuite::MlDsa87,
                            value: raw_sig,
                        });
                        out.push(encoded);
                    }
                    Ok(out)
                }) {
                Ok(handle) => handles.push(handle),
                Err(_) => {
                    spawn_failed = true;
                    break;
                }
            }
        }
        for h in handles {
            chunks_out.push(h.join().unwrap_or(Err(())));
        }
        if spawn_failed {
            chunks_out.push(Err(()));
        }
    });

    let mut terms = Vec::with_capacity(msg_vecs.len());
    for chunk_res in chunks_out {
        let Ok(sigs) = chunk_res else {
            return Ok(err_invalid(env));
        };
        for sig_bytes in sigs {
            terms.push(binary(env, &sig_bytes));
        }
    }
    Ok((atoms::ok(), terms).encode(env))
}
