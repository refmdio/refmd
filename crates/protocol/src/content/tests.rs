//! Tests of content structures.

use super::*;
use crate::suite::{KemSuite, SignatureSuite, kem, signature};
use crate::wire::{
    AuthorizationRef, Hash, Id, KemPublicKey, SignaturePublicKey, Signer, decode, encode,
};

fn signer() -> (signature::SigningKey, SignaturePublicKey) {
    let key = signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap();
    let public = SignaturePublicKey(key.verifying_key());
    (key, public)
}

fn header(sequence: u64) -> ContentHeader {
    ContentHeader {
        workspace: Id([1; 16]),
        resource: Id([2; 16]),
        key_version: 3,
        signer: signer_ref(),
        sequence,
    }
}

const KEY: [u8; 32] = [7; 32];

fn signer_ref() -> Signer {
    Signer {
        certificate: Hash([4; 48]),
        account_sequence: 2,
        authorization: AuthorizationRef {
            sequence: 5,
            entry: Hash([6; 48]),
        },
    }
}

#[test]
fn update_batches_bind_their_header_and_signer() {
    let (key, public) = signer();
    let batch = seal_update_batch(header(0), &KEY, b"ops", 0, &key).unwrap();
    let batch: UpdateBatch = decode(&encode(&batch)).unwrap();
    assert_eq!(
        open_update_batch(&batch, &public, &KEY).unwrap().as_slice(),
        b"ops"
    );
    assert!(open_update_batch(&batch, &signer().1, &KEY).is_err());
    assert!(open_update_batch(&batch, &public, &[8; 32]).is_err());

    let mut moved = batch.clone();
    moved.tbs.header.sequence = 1;
    assert!(open_update_batch(&moved, &public, &KEY).is_err());
    let mut foreign = batch.clone();
    foreign.tbs.ciphertext.sender_certificate = Hash([9; 48]);
    assert!(open_update_batch(&foreign, &public, &KEY).is_err());
}

#[test]
fn snapshots_list_coverage_canonically() {
    let (key, public) = signer();
    let covers = vec![
        Coverage {
            sender_certificate: Hash([9; 48]),
            last_sequence: 2,
        },
        Coverage {
            sender_certificate: Hash([1; 48]),
            last_sequence: 7,
        },
    ];
    let snapshot = seal_snapshot(header(1), covers, &KEY, b"state", 0, &key).unwrap();
    assert!(snapshot.tbs.covers[0].sender_certificate < snapshot.tbs.covers[1].sender_certificate);
    let decoded: Snapshot = decode(&encode(&snapshot)).unwrap();
    assert_eq!(
        open_snapshot(&decoded, &public, &KEY).unwrap().as_slice(),
        b"state"
    );

    let mut unsorted = snapshot.clone();
    unsorted.tbs.covers.reverse();
    assert!(decode::<Snapshot>(&encode(&unsorted)).is_err());
    let duplicate = vec![
        Coverage {
            sender_certificate: Hash([1; 48]),
            last_sequence: 1
        };
        2
    ];
    assert!(seal_snapshot(header(1), duplicate, &KEY, b"state", 0, &key).is_err());
}

#[test]
fn attachments_split_into_chunks_and_detect_tampering() {
    let (key, public) = signer();
    let data: Vec<u8> = (0..(CHUNK_SIZE * 2 + 10))
        .map(|index| index as u8)
        .collect();
    let sealed = seal_attachment(header(2), Id([5; 16]), &data, &KEY, 0, &key).unwrap();
    assert_eq!(sealed.manifest.tbs.chunk_count, 3);
    assert_eq!(
        open_attachment(&sealed, &public, &KEY).unwrap().as_slice(),
        data.as_slice()
    );

    let mut reordered = sealed.clone();
    reordered.chunks.chunks.swap(0, 1);
    assert!(open_attachment(&reordered, &public, &KEY).is_err());
    let mut truncated = sealed.clone();
    truncated.chunks.chunks.pop();
    assert!(open_attachment(&truncated, &public, &KEY).is_err());

    let empty = seal_attachment(header(3), Id([6; 16]), b"", &KEY, 0, &key).unwrap();
    assert_eq!(empty.manifest.tbs.chunk_count, 1);
    assert!(open_attachment(&empty, &public, &KEY).unwrap().is_empty());
}

#[test]
fn comment_events_carry_bodies_only_for_posts_and_edits() {
    let (key, public) = signer();
    let body = CommentBody {
        thread: Id([3; 16]),
        start: vec![1, 2],
        end: vec![3, 4],
        created: 1_700_000_000_000,
        text: b"looks good".to_vec(),
    };
    let post = seal_comment_event(
        header(4),
        CommentEventType::Post,
        Id([3; 16]),
        Some(&body),
        &KEY,
        0,
        &key,
    )
    .unwrap();
    let post: CommentEvent = decode(&encode(&post)).unwrap();
    assert_eq!(
        open_comment_event(&post, &public, &KEY).unwrap(),
        Some(body.clone())
    );

    let resolve = seal_comment_event(
        header(5),
        CommentEventType::Resolve,
        Id([3; 16]),
        None,
        &KEY,
        0,
        &key,
    )
    .unwrap();
    assert_eq!(open_comment_event(&resolve, &public, &KEY).unwrap(), None);
    assert!(
        seal_comment_event(
            header(6),
            CommentEventType::Post,
            Id([3; 16]),
            None,
            &KEY,
            0,
            &key
        )
        .is_err()
    );
    assert!(
        seal_comment_event(
            header(6),
            CommentEventType::Delete,
            Id([3; 16]),
            Some(&body),
            &KEY,
            0,
            &key
        )
        .is_err()
    );
}

#[test]
fn presence_round_trips_and_binds_its_context() {
    let context = PresenceContext {
        workspace: Id([1; 16]),
        resource: Id([2; 16]),
        key_version: 3,
    };
    let message = seal_presence(context, &KEY, b"cursor", &Hash([4; 48]), 0).unwrap();
    let message: PresenceMessage = decode(&encode(&message)).unwrap();
    assert_eq!(open_presence(&message, &KEY).unwrap().as_slice(), b"cursor");
    let mut other = message.clone();
    other.context.key_version = 4;
    assert!(open_presence(&other, &KEY).is_err());
}

fn kem_key() -> kem::DecapsulationKey {
    kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).unwrap()
}

#[test]
fn audit_entries_and_notifications_open_for_their_recipients() {
    let (key, public) = signer();
    let audit = kem_key();
    let context = AuditContext {
        workspace: Id([1; 16]),
        audit_generation: 0,
        signer: signer_ref(),
    };
    let record = AuditRecord {
        operation: AuditOperation::Trash,
        resource: Id([2; 16]),
        time: 1_700_000_000_000,
    };
    let entry = seal_audit_entry(
        context,
        &record,
        &KemPublicKey(audit.encapsulation_key()),
        &key,
    )
    .unwrap();
    let entry: AuditEntry = decode(&encode(&entry)).unwrap();
    assert_eq!(open_audit_entry(&entry, &public, &audit).unwrap(), record);
    for (value, operation) in (1u16..).zip(AuditOperation::ALL) {
        let record = AuditRecord {
            operation,
            ..record
        };
        let encoded = encode(&record);
        assert_eq!(&encoded[..2], &value.to_be_bytes());
        assert_eq!(decode::<AuditRecord>(&encoded).unwrap(), record);
    }
    assert!(decode::<AuditOperation>(&10u16.to_be_bytes()).is_err());
    assert!(open_audit_entry(&entry, &public, &kem_key()).is_err());

    let recipient = kem_key();
    let context = NotificationContext {
        workspace: Id([1; 16]),
        recipient_account: Id([5; 16]),
        encryption_generation: 2,
        signer: signer_ref(),
    };
    let body = NotificationBody {
        kind: NotificationType::Mention,
        workspace: Id([1; 16]),
        resource: Id([2; 16]),
        comment: Some(Id([3; 16])),
        excerpt: b"@ada".to_vec(),
        created: 1_796_428_800_000,
    };
    let notification = seal_notification(
        context,
        &body,
        &KemPublicKey(recipient.encapsulation_key()),
        &key,
    )
    .unwrap();
    let notification: Notification = decode(&encode(&notification)).unwrap();
    assert_eq!(
        open_notification(&notification, &public, &recipient).unwrap(),
        body
    );
    let long = NotificationBody {
        excerpt: vec![b'x'; 1025],
        ..body
    };
    assert!(
        seal_notification(
            context,
            &long,
            &KemPublicKey(recipient.encapsulation_key()),
            &key
        )
        .is_err()
    );
}
