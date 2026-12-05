//! Tests of attachments.

use crate::document::KIND_MARKDOWN;
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;
use crate::{Engine, Error};

fn engine() -> Engine {
    Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap()
}

#[test]
fn attachments_upload_in_chunks_before_their_manifest_and_download_on_demand() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let created = alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    server.sync(&mut alice).unwrap();

    let data: Vec<u8> = (0..2_500_000u32).map(|value| (value % 251) as u8).collect();
    let attachment = alice.add_attachment(workspace, plan, &data, 4).unwrap();
    assert_eq!(
        alice
            .attachment_data(workspace, attachment)
            .unwrap()
            .unwrap()
            .as_slice(),
        data.as_slice()
    );
    // The manifest waits for the chunks.
    let chunks = alice.pending_chunks().unwrap();
    assert_eq!(chunks.len(), 3);
    assert!(
        !alice
            .has_outbox(crate::Scope::Workspace(workspace))
            .unwrap()
    );
    let mut uploaded = Vec::new();
    for chunk in &chunks {
        uploaded.push((chunk.index, chunk.bytes.clone()));
        alice
            .chunk_uploaded(workspace, attachment, chunk.index, 5)
            .unwrap();
    }
    assert!(alice.pending_chunks().unwrap().is_empty());
    assert!(
        alice
            .has_outbox(crate::Scope::Workspace(workspace))
            .unwrap()
    );
    server.sync(&mut alice).unwrap();

    // Another device of the account downloads the chunks it lacks.
    let mut laptop = engine();
    laptop.prepare_device(created.account).unwrap();
    server.sync(&mut laptop).unwrap();
    laptop
        .restore_with_recovery_key(&created.recovery_key, 6)
        .unwrap();
    server.sync(&mut laptop).unwrap();
    server.sync(&mut laptop).unwrap();
    assert_eq!(
        laptop.missing_chunks(workspace, attachment).unwrap(),
        vec![0, 1, 2]
    );
    assert!(
        laptop
            .attachment_data(workspace, attachment)
            .unwrap()
            .is_none()
    );
    for (index, bytes) in &uploaded {
        laptop
            .store_downloaded_chunk(workspace, attachment, *index, bytes, 7)
            .unwrap();
    }
    assert!(
        laptop
            .missing_chunks(workspace, attachment)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        laptop
            .attachment_data(workspace, attachment)
            .unwrap()
            .unwrap()
            .as_slice(),
        data.as_slice()
    );
    // A tampered chunk is refused.
    let mut other = engine();
    other.prepare_device(created.account).unwrap();
    server.sync(&mut other).unwrap();
    other
        .restore_with_recovery_key(&created.recovery_key, 8)
        .unwrap();
    server.sync(&mut other).unwrap();
    server.sync(&mut other).unwrap();
    for (index, bytes) in &uploaded {
        let bytes = if *index == 1 { &uploaded[0].1 } else { bytes };
        other
            .store_downloaded_chunk(workspace, attachment, *index, bytes, 9)
            .unwrap();
    }
    assert!(matches!(
        other.attachment_data(workspace, attachment),
        Err(Error::Protocol(_))
    ));
}

#[test]
fn a_manifest_naming_too_many_chunks_is_refused() {
    use refmd_protocol::content::AttachmentManifest;
    use refmd_protocol::wire::{decode, encode};
    use rusqlite::params;

    let mut server = LocalServer::default();
    let mut alice = engine();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    let attachment = alice.add_attachment(workspace, plan, b"tiny", 4).unwrap();

    // A manifest that claims a million chunks of an attachment.
    let connection = alice.store().connection();
    let stored: Vec<u8> = connection
        .query_row(
            "SELECT manifest FROM attachment_uploads WHERE attachment = ?1",
            params![attachment.0.to_vec()],
            |row| row.get(0),
        )
        .unwrap();
    let mut manifest: AttachmentManifest = decode(&stored).unwrap();
    manifest.tbs.chunk_count = 1_000_000;
    connection
        .execute(
            "UPDATE attachment_uploads SET manifest = ?1 WHERE attachment = ?2",
            params![encode(&manifest), attachment.0.to_vec()],
        )
        .unwrap();
    assert!(matches!(
        alice.missing_chunks(workspace, attachment),
        Err(Error::Refused(_))
    ));
    assert!(matches!(
        alice.attachment_data(workspace, attachment),
        Err(Error::Refused(_))
    ));
}
