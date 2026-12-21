#![no_main]

use libfuzzer_sys::fuzz_target;
use refmd_protocol::content::{AttachmentChunks, PresenceMessage};
use refmd_protocol::federation::{
    AuthorizationRefV2, KeyRotationAttestation, PresenceMessageV2, S2sRequestToSign,
    ServerKeyDocument, ServerKeyDocumentContent, SignerV2, verify_s2s_request,
    verify_server_key_rotation,
};
use refmd_protocol::keys::{GuestRenewal, RESOURCE_KEY_TREE};
use refmd_protocol::sync::{
    Invitation, Object, ObjectBatch, ResourceObjectsRequest, ServerRequest, StoredObject,
    Submission,
};
use refmd_protocol::wire::{
    AeadCiphertext, AuthorizationRef, Decode, Encode, Hash, HpkeCiphertext, KemPublicKey, Reader,
    Signature, SignaturePublicKey, Signer, decode, encode,
};

fn check_canonical<T: Decode + Encode>(bytes: &[u8]) {
    if let Ok(value) = decode::<T>(bytes) {
        let reencoded = encode(&value);
        assert_eq!(
            reencoded,
            bytes,
            "non-canonical decode accepted for {}",
            std::any::type_name::<T>()
        );
    }
}

fn fuzz_merkle_verify(payload: &[u8]) {
    if payload.len() < 48 + 48 + 8 + 8 {
        return;
    }
    let mut leaf = [0u8; 48];
    leaf.copy_from_slice(&payload[..48]);
    let mut root = [0u8; 48];
    root.copy_from_slice(&payload[48..96]);
    let index = u64::from_le_bytes(payload[96..104].try_into().expect("8 bytes"));
    let size = u64::from_le_bytes(payload[104..112].try_into().expect("8 bytes"));
    let path: Vec<Hash> = payload[112..]
        .as_chunks::<48>()
        .0
        .iter()
        .take(64)
        .map(|&h| Hash(h))
        .collect();
    let _ = RESOURCE_KEY_TREE.verify(&Hash(leaf), index, size, &path, &Hash(root));
}

fuzz_target!(|data: &[u8]| {
    let Some((&selector, payload)) = data.split_first() else {
        return;
    };

    match selector % 27 {
        0 => check_canonical::<Submission>(payload),
        1 => check_canonical::<Object>(payload),
        2 => check_canonical::<StoredObject>(payload),
        3 => {
            check_canonical::<ObjectBatch>(payload);
            let _ = ObjectBatch::decode_lossy(payload);
        }
        4 => check_canonical::<ResourceObjectsRequest>(payload),
        5 => check_canonical::<ServerRequest>(payload),
        6 => check_canonical::<Invitation>(payload),
        7 => check_canonical::<GuestRenewal>(payload),
        8 => check_canonical::<PresenceMessage>(payload),
        9 => check_canonical::<PresenceMessageV2>(payload),
        10 => check_canonical::<AttachmentChunks>(payload),
        11 => {
            check_canonical::<ServerKeyDocument>(payload);
            if let Ok(doc) = decode::<ServerKeyDocument>(payload) {
                let _ = doc.verify(&doc.signed.tbs.server_name, 1_700_000_000, None);
                if let (Some(vk), Some(att)) = (
                    doc.signed.tbs.verify_keys.first(),
                    doc.rotation_attestations.first(),
                ) {
                    let pinned = doc
                        .signed
                        .tbs
                        .old_verify_keys
                        .first()
                        .map_or(&vk.key, |old| &old.key);
                    let _ = doc.verify(
                        &doc.signed.tbs.server_name,
                        1_700_000_000,
                        Some((att.previous_key_id.as_slice(), pinned)),
                    );
                    let _ = verify_server_key_rotation(
                        &doc.signed.tbs,
                        &vk.key,
                        &doc.signed.signature,
                        pinned,
                        &att.signature,
                    );
                }
            }
        }
        12 => {
            check_canonical::<S2sRequestToSign>(payload);
            if let Ok(req) = decode::<S2sRequestToSign>(payload) {
                let _ = req.validate();
            }
        }
        13 => check_canonical::<KeyRotationAttestation>(payload),
        14 => check_canonical::<SignaturePublicKey>(payload),
        15 => check_canonical::<KemPublicKey>(payload),
        16 => check_canonical::<Signature>(payload),
        17 => check_canonical::<HpkeCiphertext>(payload),
        18 => check_canonical::<AeadCiphertext>(payload),
        19 => check_canonical::<AuthorizationRef>(payload),
        20 => check_canonical::<AuthorizationRefV2>(payload),
        21 => check_canonical::<Signer>(payload),
        22 => check_canonical::<SignerV2>(payload),
        23 => {
            let _ = ObjectBatch::decode_lossy(payload);
        }
        24 => fuzz_merkle_verify(payload),
        25 => {
            let mut reader = Reader::new(payload);
            if let (Ok(req), Ok(sig), Ok(pk)) = (
                S2sRequestToSign::decode(&mut reader),
                Signature::decode(&mut reader),
                SignaturePublicKey::decode(&mut reader),
            ) {
                let _ = req.validate();
                let _ = verify_s2s_request(&req, &sig, &pk);
            }
        }
        _ => {
            let mut reader = Reader::new(payload);
            if let (Ok(content), Ok(new_pk), Ok(doc_sig), Ok(pinned_pk), Ok(rot_sig)) = (
                ServerKeyDocumentContent::decode(&mut reader),
                SignaturePublicKey::decode(&mut reader),
                Signature::decode(&mut reader),
                SignaturePublicKey::decode(&mut reader),
                Signature::decode(&mut reader),
            ) {
                let _ =
                    verify_server_key_rotation(&content, &new_pk, &doc_sig, &pinned_pk, &rot_sig);
            }
        }
    }
});
