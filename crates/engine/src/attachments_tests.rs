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
