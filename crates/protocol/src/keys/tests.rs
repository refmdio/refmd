//! Tests of key distribution.

use zeroize::Zeroizing;

use super::*;
use crate::authorization::ShareLevel;
use crate::suite::{KemSuite, SignatureSuite, kem, signature};
use crate::wire::{
    AuthorizationRef, Hash, Id, KemPublicKey, SignaturePublicKey, Signer, decode, encode,
};

fn signing_key() -> signature::SigningKey {
    signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap()
}

fn kem_key() -> kem::DecapsulationKey {
    kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).unwrap()
}

fn key(byte: u8) -> [u8; 32] {
    [byte; 32]
}

fn signer_ref() -> Signer {
    Signer {
        certificate: Hash([6; 48]),
        account_sequence: 3,
        authorization: AuthorizationRef {
            sequence: 4,
            entry: Hash([4; 48]),
        },
    }
}

fn version(resource: Id, version: u64) -> ResourceVersion {
    ResourceVersion {
        workspace: Id([1; 16]),
        resource,
        version,
    }
}

#[test]
fn derived_keys_are_independent_by_kind_and_version() {
    let resource = key(3);
    let first = version(Id([2; 16]), 0);
    let kinds = [
        DerivedKey::Content,
        DerivedKey::Metadata,
        DerivedKey::Attachment,
        DerivedKey::Comment,
        DerivedKey::Presence,
    ];
    let keys: Vec<[u8; 32]> = kinds
        .iter()
        .map(|kind| *derived_key(&resource, *kind, &first).unwrap())
        .collect();
    for (index, left) in keys.iter().enumerate() {
        for right in &keys[index + 1..] {
            assert_ne!(left, right);
        }
    }
    assert_ne!(
        *derived_key(&resource, DerivedKey::Content, &version(Id([2; 16]), 1)).unwrap(),
        keys[0]
    );
    let epoch = WorkspaceEpoch {
        workspace: Id([1; 16]),
        epoch: 4,
    };
    let next = WorkspaceEpoch { epoch: 5, ..epoch };
    assert_ne!(
        *workspace_metadata_key(&key(4), &epoch).unwrap(),
        *workspace_metadata_key(&key(4), &next).unwrap()
    );
    assert_ne!(
        workspace_key_check(&epoch, &key(4)),
        workspace_key_check(&next, &key(4))
    );
    assert_ne!(
        resource_key_check(&first, &key(4)),
        resource_key_check(&first, &key(5))
    );
}

#[test]
fn link_secrets_are_derived_deterministically_and_independently() {
    let link = LinkId {
        workspace: Id([1; 16]),
        link: Id([2; 16]),
    };
    let first = LinkSecrets::derive(&key(9), &link).unwrap();
    let again = LinkSecrets::derive(&key(9), &link).unwrap();
    assert_eq!(*first.wrapping_key, *again.wrapping_key);
    assert_eq!(
        first.grant_key.verifying_key(),
        again.grant_key.verifying_key()
    );
    assert_ne!(*first.wrapping_key, *first.access_token);
    assert_eq!(
        first.access_token_hash(),
        access_token_hash(&first.access_token)
    );
    let other = LinkSecrets::derive(
        &key(9),
        &LinkId {
            link: Id([3; 16]),
            ..link
        },
    )
    .unwrap();
    assert_ne!(*first.wrapping_key, *other.wrapping_key);
}

#[test]
fn crdt_peers_differ_by_resource_and_certificate() {
    let peer = crdt_peer(Id([1; 16]), &Hash([2; 48]));
    assert_eq!(peer, crdt_peer(Id([1; 16]), &Hash([2; 48])));
    assert_ne!(peer, crdt_peer(Id([3; 16]), &Hash([2; 48])));
    assert_ne!(peer, crdt_peer(Id([1; 16]), &Hash([4; 48])));
}

#[test]
fn workspace_key_deliveries_open_only_for_the_expected_context_sender_and_key() {
    let sender = signing_key();
    let recipient = kem_key();
    let recipient_public = KemPublicKey(recipient.encapsulation_key());
    let context = WorkspaceKeyContext {
        workspace: Id([1; 16]),
        epoch: 2,
        recipient_account: Id([5; 16]),
        encryption_generation: 1,
    };
    let check = workspace_key_check(
        &WorkspaceEpoch {
            workspace: Id([1; 16]),
            epoch: 2,
        },
        &key(7),
    );
    let delivery =
        deliver_workspace_key(context, &key(7), &recipient_public, signer_ref(), &sender).unwrap();
    let delivery: WorkspaceKeyDelivery = decode(&encode(&delivery)).unwrap();
    let sender_public = SignaturePublicKey(sender.verifying_key());
    assert_eq!(
        *open_workspace_key(&delivery, &context, &check, &sender_public, &recipient).unwrap(),
        key(7)
    );

    let stale = WorkspaceKeyContext {
        encryption_generation: 0,
        ..context
    };
    assert!(open_workspace_key(&delivery, &stale, &check, &sender_public, &recipient).is_err());
    let impostor = SignaturePublicKey(signing_key().verifying_key());
    assert!(open_workspace_key(&delivery, &context, &check, &impostor, &recipient).is_err());
    assert!(open_workspace_key(&delivery, &context, &check, &sender_public, &kem_key()).is_err());

    // A former member can still sign a delivery of a key of its own choosing;
    // the key check rejects it.
    let forged =
        deliver_workspace_key(context, &key(8), &recipient_public, signer_ref(), &sender).unwrap();
    assert!(open_workspace_key(&forged, &context, &check, &sender_public, &recipient).is_err());
}

#[test]
fn workspace_keys_chain_to_their_previous_epoch() {
    let epoch = WorkspaceEpoch {
        workspace: Id([1; 16]),
        epoch: 3,
    };
    let chained = chain_workspace_key(&key(2), &epoch, &key(1), &Hash([7; 48]), 0).unwrap();
    assert_eq!(
        *unchain_workspace_key(&key(2), &epoch, &chained).unwrap(),
        key(1)
    );
    assert!(
        unchain_workspace_key(&key(2), &WorkspaceEpoch { epoch: 4, ..epoch }, &chained).is_err()
    );
}

fn batch(entries: &[(u8, u64)], sender: &signature::SigningKey) -> ResourceKeys {
    let keys: Vec<([u8; 32], Option<[u8; 32]>)> = entries
        .iter()
        .map(|(_, version)| {
            (
                key(10 + *version as u8),
                version.checked_sub(1).map(|v| key(10 + v as u8)),
            )
        })
        .collect();
    NewResourceKeys {
        workspace: Id([1; 16]),
        epoch: 1,
        workspace_key: &[1; 32],
        signer: signer_ref(),
        keys: entries
            .iter()
            .zip(&keys)
            .map(|((resource, version), (key, previous))| NewResourceKey {
                resource: Id([*resource; 16]),
                version: *version,
                key,
                previous: previous.as_ref(),
            })
            .collect(),
        wrap_generation: 0,
        chain_generation: 0,
    }
    .sign(sender)
    .unwrap()
}

#[test]
fn resource_key_batches_unwrap_check_and_chain_to_earlier_versions() {
    let sender = signing_key();
    let public = SignaturePublicKey(sender.verifying_key());
    let keys = batch(&[(2, 0), (3, 1), (4, 0)], &sender);
    let decoded: ResourceKeys = decode(&encode(&keys)).unwrap();
    decoded.verify(&public).unwrap();
    let workspace = Id([1; 16]);
    let second = &keys.items[1];
    assert_eq!(*second.unwrap_key(workspace, &key(1)).unwrap(), key(11));
    assert_eq!(
        *second.previous_key(workspace, &key(11)).unwrap().unwrap(),
        key(10)
    );
    assert!(
        keys.items[0]
            .previous_key(workspace, &key(10))
            .unwrap()
            .is_none()
    );
    assert!(second.unwrap_key(workspace, &key(2)).is_err());
    assert!(second.matches(workspace, &key(11)));
    assert!(!second.matches(workspace, &key(12)));
    assert!(
        keys.verify(&SignaturePublicKey(signing_key().verifying_key()))
            .is_err()
    );

    let mut reordered = keys.clone();
    reordered.items.swap(0, 2);
    assert!(
        reordered.verify(&public).is_err(),
        "the Merkle tree hash binds the order"
    );
    let mut dropped = keys.clone();
    dropped.items.pop();
    assert!(dropped.verify(&public).is_err());
    let mut malformed = keys.clone();
    malformed.items[1].previous = None;
    assert!(malformed.verify(&public).is_err());

    let missing = NewResourceKeys {
        workspace,
        epoch: 1,
        workspace_key: &[1; 32],
        signer: signer_ref(),
        keys: vec![NewResourceKey {
            resource: Id([2; 16]),
            version: 1,
            key: &[11; 32],
            previous: None,
        }],
        wrap_generation: 0,
        chain_generation: 0,
    };
    assert!(missing.sign(&sender).is_err());
    let twice = NewResourceKeys {
        keys: vec![
            NewResourceKey {
                resource: Id([2; 16]),
                version: 0,
                key: &[10; 32],
                previous: None,
            },
            NewResourceKey {
                resource: Id([2; 16]),
                version: 0,
                key: &[10; 32],
                previous: None,
            },
        ],
        ..missing
    };
    assert!(
        twice.sign(&sender).is_err(),
        "a batch names each resource once"
    );
}

#[test]
fn excerpts_prove_single_items_of_a_batch() {
    let sender = signing_key();
    let public = SignaturePublicKey(sender.verifying_key());
    let entries: Vec<(u8, u64)> = (0..7).map(|resource| (resource, 0)).collect();
    let keys = batch(&entries, &sender);
    for index in 0..entries.len() {
        let excerpt = keys.excerpt(index).unwrap();
        let decoded: ResourceKeyExcerpt = decode(&encode(&excerpt)).unwrap();
        decoded.verify(&public).unwrap();
        let mut moved = decoded.clone();
        moved.index = (moved.index + 1) % entries.len() as u32;
        assert!(moved.verify(&public).is_err());
        let mut altered = decoded;
        altered.item.key_check = Hash([9; 48]);
        assert!(altered.verify(&public).is_err());
    }
    assert!(keys.excerpt(entries.len()).is_none());
    // Excerpts of several items match the excerpts made one by one.
    let several = keys.excerpts([6, 0, 3, 99]);
    assert_eq!(several.len(), 3);
    for (excerpt, index) in several.iter().zip([6, 0, 3]) {
        assert_eq!(*excerpt, keys.excerpt(index).unwrap());
    }
}

#[test]
fn merkle_proofs_verify_for_every_size_and_index() {
    let tree = RESOURCE_KEY_TREE;
    for size in 1..=33u8 {
        let leaves: Vec<Hash> = (0..size).map(|value| Hash([value; 48])).collect();
        let root = tree.root(&leaves);
        let hashed = tree.tree(&leaves);
        assert_eq!(hashed.root(), root);
        for (index, leaf) in leaves.iter().enumerate() {
            let path = tree.path(&leaves, index);
            assert_eq!(hashed.path(index), path);
            assert!(path.len() <= 6);
            assert!(tree.verify(leaf, index as u64, size as u64, &path, &root));
            assert!(!tree.verify(&Hash([0xff; 48]), index as u64, size as u64, &path, &root));
            if !path.is_empty() {
                assert!(!tree.verify(
                    leaf,
                    index as u64,
                    size as u64,
                    &path[..path.len() - 1],
                    &root
                ));
            }
        }
        assert!(!tree.verify(&leaves[0], size as u64, size as u64, &[], &root));
    }
}

#[test]
fn guests_join_through_the_link_and_receive_checked_keys() {
    let link = LinkId {
        workspace: Id([1; 16]),
        link: Id([2; 16]),
    };
    let secrets = LinkSecrets::derive(&key(9), &link).unwrap();
    let member = signing_key();
    let member_public = SignaturePublicKey(member.verifying_key());
    let shared = version(Id([3; 16]), 0);
    let shared_check = resource_key_check(&shared, &key(20));

    let input = [LinkKeyInput {
        resource: shared.resource,
        version: 0,
        key: &key(20),
    }];
    let wrapped = wrap_link_keys(
        link.workspace,
        link.link,
        &input,
        &secrets.wrapping_key,
        signer_ref(),
        0,
        &member,
    )
    .unwrap();
    let wrapped: LinkKeys = decode(&encode(&wrapped)).unwrap();
    verify_link_keys(&wrapped, &member_public).unwrap();
    assert_eq!(
        *wrapped.tbs.items[0]
            .unwrap_key(link.workspace, &secrets.wrapping_key, &shared_check)
            .unwrap(),
        key(20)
    );
    let forged = [LinkKeyInput {
        resource: shared.resource,
        version: 0,
        key: &key(21),
    }];
    let forged = wrap_link_keys(
        link.workspace,
        link.link,
        &forged,
        &secrets.wrapping_key,
        signer_ref(),
        0,
        &member,
    )
    .unwrap();
    assert!(
        forged.tbs.items[0]
            .unwrap_key(link.workspace, &secrets.wrapping_key, &shared_check)
            .is_err()
    );
    let twice = [
        LinkKeyInput {
            resource: shared.resource,
            version: 0,
            key: &key(20),
        },
        LinkKeyInput {
            resource: shared.resource,
            version: 0,
            key: &key(20),
        },
    ];
    assert!(
        wrap_link_keys(
            link.workspace,
            link.link,
            &twice,
            &secrets.wrapping_key,
            signer_ref(),
            0,
            &member
        )
        .is_err()
    );

    let guest_signing = signing_key();
    let guest_encryption = kem_key();
    let certificate = GuestCertificateContent {
        workspace: link.workspace,
        link: link.link,
        guest: Id([4; 16]),
        signing_key: SignaturePublicKey(guest_signing.verifying_key()),
        encryption_key: KemPublicKey(guest_encryption.encapsulation_key()),
        level: ShareLevel::Comment,
        expires: Some(900),
    }
    .sign(&secrets.grant_key)
    .unwrap();
    let grant_public = SignaturePublicKey(secrets.grant_key.verifying_key());
    verify_guest_certificate(&certificate, &grant_public).unwrap();

    let metadata = derived_key(&key(20), DerivedKey::Metadata, &shared).unwrap();
    let profile =
        guest_profile(&certificate, &shared, &metadata, "Ada", 0, &guest_signing).unwrap();
    assert_eq!(
        open_guest_profile(&profile, &certificate, shared.resource, &metadata).unwrap(),
        "Ada"
    );

    let next = version(shared.resource, 1);
    let next_check = resource_key_check(&next, &key(21));
    let checks = |resource: Id, version: u64| {
        (resource == shared.resource && version == 1).then_some(next_check)
    };
    let context = GuestKeyContext {
        workspace: link.workspace,
        link: link.link,
        guest_certificate: guest_certificate_hash(&certificate),
    };
    let keys = GuestKeys {
        items: vec![GuestKeyItem {
            resource: shared.resource,
            version: 1,
            key: Zeroizing::new(key(21)),
        }],
    };
    let delivery = deliver_guest_keys(context, &keys, &certificate, signer_ref(), &member).unwrap();
    let delivery: GuestKeyDelivery = decode(&encode(&delivery)).unwrap();
    assert_eq!(
        open_guest_keys(&delivery, &member_public, &guest_encryption, checks).unwrap(),
        keys
    );
    assert!(open_guest_keys(&delivery, &grant_public, &guest_encryption, checks).is_err());
    assert!(
        open_guest_keys(&delivery, &member_public, &guest_encryption, |_, _| Some(
            shared_check
        ))
        .is_err()
    );
    assert!(open_guest_keys(&delivery, &member_public, &guest_encryption, |_, _| None).is_err());
}

#[test]
fn share_link_urls_round_trip() {
    let url = ShareLinkUrl {
        loopback_http: false,
        host: "refmd.example".into(),
        workspace: Id([1; 16]),
        link: Id([2; 16]),
        secret: Zeroizing::new(key(3)),
    };
    let text = url.to_url();
    assert!(text.starts_with("https://refmd.example/s/"));
    assert_eq!(ShareLinkUrl::parse(&text).unwrap(), url);
    assert!(ShareLinkUrl::parse("http://refmd.example/s/a/b#c").is_err());
    // Development servers on the loopback interface use plain HTTP.
    let local = ShareLinkUrl {
        host: "localhost:4000".into(),
        loopback_http: true,
        ..url.clone()
    };
    let local_text = local.to_url();
    assert!(local_text.starts_with("http://localhost:4000/s/"));
    assert_eq!(ShareLinkUrl::parse(&local_text).unwrap(), local);
    for host in ["127.0.0.1:4000", "[::1]:4000", "localhost"] {
        let text = local_text.replace("localhost:4000", host);
        assert!(ShareLinkUrl::parse(&text).unwrap().loopback_http, "{host}");
    }
    assert!(
        ShareLinkUrl::parse(&local_text.replace("localhost:4000", "localhost.evil.example"))
            .is_err()
    );
    assert!(ShareLinkUrl::parse(&text.replace('#', "")).is_err());
    let short = format!("https://refmd.example/s/AQ/AQ#{}", "A".repeat(43));
    assert!(ShareLinkUrl::parse(&short).is_err());
}

#[test]
fn restricted_devices_and_audit_holders_receive_sealed_keys() {
    let sender = signing_key();
    let sender_public = SignaturePublicKey(sender.verifying_key());
    let device = kem_key();
    let context = ScopedKeysContext {
        account: Id([1; 16]),
        device: Id([2; 16]),
        device_certificate: Hash([3; 48]),
    };
    let keys = ScopedKeys {
        items: vec![
            KeyItem {
                kind: KeyItemType::WorkspaceKey,
                id: Id([4; 16]),
                version: 1,
                key: Zeroizing::new(key(5)),
            },
            KeyItem {
                kind: KeyItemType::ResourceKey,
                id: Id([6; 16]),
                version: 0,
                key: Zeroizing::new(key(7)),
            },
        ],
    };
    let delivery = deliver_scoped_keys(
        context,
        &keys,
        &KemPublicKey(device.encapsulation_key()),
        Hash([8; 48]),
        2,
        &sender,
    )
    .unwrap();
    let delivery: ScopedKeysDelivery = decode(&encode(&delivery)).unwrap();
    assert_eq!(delivery.tbs.sender_account_sequence, 2);
    assert_eq!(
        open_scoped_keys(&delivery, &context, &sender_public, &device).unwrap(),
        keys
    );
    let other = ScopedKeysContext {
        device_certificate: Hash([9; 48]),
        ..context
    };
    assert!(open_scoped_keys(&delivery, &other, &sender_public, &device).is_err());

    let account = kem_key();
    let audit = kem_key();
    let recorded = KemPublicKey(audit.encapsulation_key());
    let context = AuditKeyContext {
        workspace: Id([1; 16]),
        audit_generation: 0,
        recipient_account: Id([2; 16]),
        encryption_generation: 3,
    };
    let account_public = KemPublicKey(account.encapsulation_key());
    let delivery = deliver_audit_key(
        context,
        audit.seed(),
        &account_public,
        signer_ref(),
        &sender,
    )
    .unwrap();
    let opened = open_audit_key(&delivery, &context, &recorded, &sender_public, &account).unwrap();
    assert_eq!(opened.encapsulation_key(), audit.encapsulation_key());

    let forged = deliver_audit_key(
        context,
        kem_key().seed(),
        &account_public,
        signer_ref(),
        &sender,
    )
    .unwrap();
    assert!(open_audit_key(&forged, &context, &recorded, &sender_public, &account).is_err());
}

/// Excerpts of every item of a 10,000-item batch, as the server makes for a
/// guest whose link covers them all. Run with
/// `cargo test --release -p refmd-protocol -- --ignored excerpts_of_a_large_batch`.
#[test]
#[ignore = "benchmark"]
fn excerpts_of_a_large_batch() {
    let sender = signing_key();
    let resources: Vec<Id> = (0..10_000).map(|_| Id::random().unwrap()).collect();
    let key = key(7);
    let keys = NewResourceKeys {
        workspace: Id([1; 16]),
        epoch: 0,
        workspace_key: &key,
        signer: signer_ref(),
        keys: resources
            .iter()
            .map(|resource| NewResourceKey {
                resource: *resource,
                version: 0,
                key: &key,
                previous: None,
            })
            .collect(),
        wrap_generation: 0,
        chain_generation: 0,
    }
    .sign(&sender)
    .unwrap();
    let started = std::time::Instant::now();
    let excerpts = keys.excerpts(0..resources.len());
    let elapsed = started.elapsed();
    assert_eq!(excerpts.len(), resources.len());
    let public = SignaturePublicKey(sender.verifying_key());
    excerpts[9_999].check_structure().unwrap();
    excerpts[0].verify(&public).unwrap();
    eprintln!("10,000 excerpts of a 10,000-item batch: {elapsed:?}");
    let started = std::time::Instant::now();
    for index in 0..20 {
        keys.excerpt(index).unwrap();
    }
    eprintln!("20 excerpts made one at a time: {:?}", started.elapsed());
}
