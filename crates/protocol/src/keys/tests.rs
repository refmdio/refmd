//! Tests of key distribution.

use zeroize::Zeroizing;

use super::*;
use crate::authorization::ShareLevel;
use crate::suite::{KemSuite, SignatureSuite, kem, signature};
use crate::wire::{AuthorizationRef, Hash, Id, KemPublicKey, SignaturePublicKey, decode, encode};

fn signing_key() -> signature::SigningKey {
    signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap()
}

fn kem_key() -> kem::DecapsulationKey {
    kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).unwrap()
}

fn key(byte: u8) -> [u8; 32] {
    [byte; 32]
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
    assert_ne!(
        *workspace_metadata_key(&key(4), &epoch).unwrap(),
        *workspace_metadata_key(&key(4), &WorkspaceEpoch { epoch: 5, ..epoch }).unwrap()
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
fn workspace_key_deliveries_open_only_for_the_expected_context_and_sender() {
    let sender = signing_key();
    let recipient = kem_key();
    let context = WorkspaceKeyContext {
        workspace: Id([1; 16]),
        epoch: 2,
        recipient_account: Id([5; 16]),
        encryption_generation: 1,
    };
    let delivery = deliver_workspace_key(
        context,
        &key(7),
        &KemPublicKey(recipient.encapsulation_key()),
        Hash([6; 48]),
        &sender,
    )
    .unwrap();
    let delivery: WorkspaceKeyDelivery = decode(&encode(&delivery)).unwrap();
    let sender_public = SignaturePublicKey(sender.verifying_key());
    assert_eq!(
        *open_workspace_key(&delivery, &context, &sender_public, &recipient).unwrap(),
        key(7)
    );

    let stale = WorkspaceKeyContext {
        encryption_generation: 0,
        ..context
    };
    assert!(open_workspace_key(&delivery, &stale, &sender_public, &recipient).is_err());
    let impostor = SignaturePublicKey(signing_key().verifying_key());
    assert!(open_workspace_key(&delivery, &context, &impostor, &recipient).is_err());
    assert!(open_workspace_key(&delivery, &context, &sender_public, &kem_key()).is_err());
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

fn resource_key(
    version_number: u64,
    previous: Option<&[u8; 32]>,
    sender: &signature::SigningKey,
) -> ResourceKey {
    NewResourceKey {
        version: version(Id([2; 16]), version_number),
        epoch: 1,
        workspace_key: &key(1),
        resource_key: &key(10 + version_number as u8),
        previous_key: previous,
        authorization: AuthorizationRef {
            sequence: 4,
            entry: Hash([4; 48]),
        },
        sender_certificate: Hash([6; 48]),
        wrap_generation: 0,
        chain_generation: 0,
    }
    .sign(sender)
    .unwrap()
}

#[test]
fn resource_keys_unwrap_and_chain_to_earlier_versions() {
    let sender = signing_key();
    let public = SignaturePublicKey(sender.verifying_key());
    let first = resource_key(0, None, &sender);
    let second = resource_key(1, Some(&key(10)), &sender);
    for record in [&first, &second] {
        let decoded: ResourceKey = decode(&encode(record)).unwrap();
        verify_resource_key(&decoded, &public).unwrap();
    }
    assert_eq!(*second.tbs.unwrap_key(&key(1)).unwrap(), key(11));
    assert_eq!(
        *second.tbs.previous_key(&key(11)).unwrap().unwrap(),
        key(10)
    );
    assert!(first.tbs.previous_key(&key(10)).unwrap().is_none());
    assert!(second.tbs.unwrap_key(&key(2)).is_err());
    assert!(
        verify_resource_key(&second, &SignaturePublicKey(signing_key().verifying_key())).is_err()
    );

    let mut malformed = second.clone();
    malformed.tbs.previous = None;
    assert!(verify_resource_key(&malformed, &public).is_err());
    let missing = NewResourceKey {
        version: version(Id([2; 16]), 1),
        epoch: 1,
        workspace_key: &key(1),
        resource_key: &key(11),
        previous_key: None,
        authorization: AuthorizationRef {
            sequence: 4,
            entry: Hash([4; 48]),
        },
        sender_certificate: Hash([6; 48]),
        wrap_generation: 0,
        chain_generation: 0,
    };
    assert!(missing.sign(&sender).is_err());
}

#[test]
fn guests_join_through_the_link_and_receive_keys() {
    let link = LinkId {
        workspace: Id([1; 16]),
        link: Id([2; 16]),
    };
    let secrets = LinkSecrets::derive(&key(9), &link).unwrap();
    let member = signing_key();
    let member_public = SignaturePublicKey(member.verifying_key());
    let shared = version(Id([3; 16]), 0);

    let wrapped = wrap_link_key(
        link.link,
        &shared,
        &key(20),
        &secrets.wrapping_key,
        Hash([6; 48]),
        0,
        &member,
    )
    .unwrap();
    verify_link_key(&wrapped, &member_public).unwrap();
    assert_eq!(
        *wrapped.tbs.unwrap_key(&secrets.wrapping_key).unwrap(),
        key(20)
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
    assert!(
        certificate
            .tbs
            .matches_link(ShareLevel::Comment, Some(1_000))
    );
    assert!(!certificate.tbs.matches_link(ShareLevel::Comment, Some(800)));
    assert!(!certificate.tbs.matches_link(ShareLevel::Edit, None));

    let metadata = derived_key(&key(20), DerivedKey::Metadata, &shared).unwrap();
    let profile =
        guest_profile(&certificate, &shared, &metadata, "Ada", 0, &guest_signing).unwrap();
    assert_eq!(
        open_guest_profile(&profile, &certificate, shared.resource, &metadata).unwrap(),
        "Ada"
    );

    let context = GuestKeyContext {
        workspace: link.workspace,
        link: link.link,
        guest_certificate: guest_certificate_hash(&certificate),
        resource: shared.resource,
        version: 1,
    };
    let delivery =
        deliver_guest_key(context, &key(21), &certificate, Hash([6; 48]), &member).unwrap();
    let delivery: GuestKeyDelivery = decode(&encode(&delivery)).unwrap();
    assert_eq!(
        *open_guest_key(&delivery, &member_public, &guest_encryption).unwrap(),
        key(21)
    );
    assert!(open_guest_key(&delivery, &grant_public, &guest_encryption).is_err());
}

#[test]
fn share_link_urls_round_trip() {
    let url = ShareLinkUrl {
        host: "refmd.example".into(),
        workspace: Id([1; 16]),
        link: Id([2; 16]),
        secret: Zeroizing::new(key(3)),
    };
    let text = url.to_url();
    assert!(text.starts_with("https://refmd.example/s/"));
    assert_eq!(ShareLinkUrl::parse(&text).unwrap(), url);
    assert!(ShareLinkUrl::parse("http://refmd.example/s/a/b#c").is_err());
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
        &sender,
    )
    .unwrap();
    let delivery: ScopedKeysDelivery = decode(&encode(&delivery)).unwrap();
    assert_eq!(
        open_scoped_keys(&delivery, &context, &sender_public, &device).unwrap(),
        keys
    );
    assert!(
        open_scoped_keys(
            &delivery,
            &ScopedKeysContext {
                device_certificate: Hash([9; 48]),
                ..context
            },
            &sender_public,
            &device
        )
        .is_err()
    );

    let account = kem_key();
    let audit = kem_key();
    let context = AuditKeyContext {
        workspace: Id([1; 16]),
        audit_generation: 0,
        recipient_account: Id([2; 16]),
        encryption_generation: 3,
    };
    let delivery = deliver_audit_key(
        context,
        audit.seed(),
        &KemPublicKey(account.encapsulation_key()),
        Hash([8; 48]),
        &sender,
    )
    .unwrap();
    let opened = open_audit_key(&delivery, &context, &sender_public, &account).unwrap();
    assert_eq!(opened.encapsulation_key(), audit.encapsulation_key());
}
