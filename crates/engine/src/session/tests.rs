//! Tests of sessions without a reachable server.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use zeroize::Zeroizing;

use super::*;
use crate::keystore::MemoryKeyStorage;

/// A server address on which nothing listens.
fn unreachable_server() -> Server {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    Server::parse(&format!("http://127.0.0.1:{port}")).unwrap()
}

fn options(directory: &std::path::Path, keys: Arc<MemoryKeyStorage>) -> SessionOptions {
    SessionOptions {
        paths: Paths::at(directory),
        keys,
        client: auth::DESKTOP_CLIENT,
    }
}

/// A user who has signed in and has no account yet.
fn signed_in(options: SessionOptions, server: Server) -> SignedIn {
    let refresh = Arc::new(Mutex::new(Some(Zeroizing::new("refresh-1".to_owned()))));
    let credentials = Arc::new(Credentials::new(
        server.clone(),
        auth::DESKTOP_CLIENT,
        Tokens::from_refresh_token("refresh-1"),
        |_| {},
    ));
    SignedIn {
        options,
        server,
        refresh,
        credentials,
        account: None,
    }
}

fn next_status(events: &mut mpsc::UnboundedReceiver<SessionEvent>) -> SyncStatus {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        match events.try_recv() {
            Ok(SessionEvent::Status(status)) => return status,
            Ok(_) => {}
            Err(mpsc::error::TryRecvError::Empty) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(error) => panic!("no status: {error}"),
        }
    }
}

#[test]
fn creates_an_account_store_and_resumes_it() {
    let directory = tempfile::tempdir().unwrap();
    let keys = Arc::new(MemoryKeyStorage::default());
    let server = unreachable_server();
    let user = signed_in(options(directory.path(), keys.clone()), server.clone());
    assert!(!user.has_account_here());

    let (mut session, recovery_key) = user.create_account(1_700_000_000_000).unwrap();
    assert_eq!(recovery_key.split('-').count(), 14);
    let account = session.account();
    let paths = Paths::at(directory.path());
    assert!(paths.database(&server, &account).exists());
    assert!(
        keys.load(&Paths::key_name(&server, &account))
            .unwrap()
            .is_some()
    );
    assert_eq!(
        paths.profiles(),
        vec![Profile {
            server: server.origin(),
            account
        }]
    );
    {
        let engine = session.engine().lock().unwrap();
        assert_eq!(engine.account().unwrap(), Some(account));
        // The account's first records wait in the outbox for the server.
        assert_eq!(
            engine.scopes_with_outbox().unwrap(),
            vec![crate::Scope::Account(account)]
        );
    }

    // Without a reachable server, the session reports that it is offline and
    // keeps the local data.
    let mut events = session.take_events().unwrap();
    assert_eq!(next_status(&mut events), SyncStatus::Connecting);
    assert!(matches!(next_status(&mut events), SyncStatus::Offline(_)));
    drop(session);

    let profile = paths.profiles().remove(0);
    let session = resume(options(directory.path(), keys.clone()), &profile).unwrap();
    assert_eq!(session.account(), account);
    let engine = session.engine().lock().unwrap();
    assert_eq!(engine.account().unwrap(), Some(account));
    let stored = crate::secrets::get(engine.store().connection(), REFRESH_TOKEN)
        .unwrap()
        .unwrap();
    assert_eq!(stored.as_slice(), b"refresh-1");
}

#[test]
fn signing_out_deletes_the_device_data() {
    let directory = tempfile::tempdir().unwrap();
    let keys = Arc::new(MemoryKeyStorage::default());
    let server = unreachable_server();
    let user = signed_in(options(directory.path(), keys.clone()), server.clone());
    let (session, _) = user.create_account(1).unwrap();
    let account = session.account();
    let paths = Paths::at(directory.path());
    session.sign_out().unwrap();
    assert!(!paths.database(&server, &account).exists());
    assert!(
        keys.load(&Paths::key_name(&server, &account))
            .unwrap()
            .is_none()
    );
    assert!(paths.profiles().is_empty());
}

#[test]
fn an_account_of_another_device_is_not_opened() {
    let directory = tempfile::tempdir().unwrap();
    let keys = Arc::new(MemoryKeyStorage::default());
    let mut user = signed_in(options(directory.path(), keys), unreachable_server());
    user.account = Some(Id([3; 16]));
    assert!(!user.has_account_here());
    assert!(matches!(user.open(), Err(SessionError::OtherDevice(_))));
}

#[test]
fn a_new_device_of_an_existing_account_waits_to_be_added() {
    let directory = tempfile::tempdir().unwrap();
    let keys = Arc::new(MemoryKeyStorage::default());
    let server = unreachable_server();
    let mut user = signed_in(options(directory.path(), keys.clone()), server.clone());
    user.account = Some(Id([4; 16]));
    let session = user.add_this_device().unwrap();
    assert!(!session.is_full_device());
    assert_eq!(session.account(), Id([4; 16]));
    let paths = Paths::at(directory.path());
    assert!(paths.database(&server, &Id([4; 16])).exists());
    assert!(matches!(
        session.restore_with_recovery_key("not a key"),
        Err(SessionError::Engine(_))
    ));
    drop(session);
    // The next start resumes waiting.
    let profile = paths.profiles().remove(0);
    let session = resume(options(directory.path(), keys), &profile).unwrap();
    assert!(!session.is_full_device());
}
