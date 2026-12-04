//! Tests of the engine's account flows.

use refmd_protocol::sync::{AccountView, AnyObject};

use crate::account::{account_id, create_account, device_keys};
use crate::outbox;
use crate::store::{DatabaseKey, Store};
use crate::{Error, Scope};

#[test]
fn creating_an_account_queues_records_the_server_admits() {
    let mut store = Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap();
    let created = create_account(&mut store, 1_700_000_000_000).unwrap();
    assert_eq!(account_id(&store).unwrap(), Some(created.account));
    assert_eq!(device_keys(&store).unwrap().unwrap().device, created.device);
    assert_eq!(created.recovery_key.split('-').count(), 14);

    let queued = outbox::pending(store.connection(), Scope::Account(created.account)).unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].submission, created.submission);
    let types: Vec<_> = created
        .submission
        .objects
        .iter()
        .map(|object| object.parse().unwrap())
        .collect();
    assert!(matches!(types.last(), Some(AnyObject::RecoveryBackup(_))));

    // The same evaluation the server performs admits the submission.
    let mut view = AccountView::new(created.account);
    view.apply(&created.submission).unwrap();
    let log = view.log().unwrap();
    assert_eq!(log.sequence(), 3);
    assert!(log.device(&created.device).is_some());

    assert!(matches!(
        create_account(&mut store, 1),
        Err(Error::AccountExists)
    ));
}

mod engine {
    use std::collections::BTreeMap;

    use refmd_protocol::sync::{AccountView, ObjectBatch, StoredObject, Submission, WorkspaceView};

    use crate::store::{DatabaseKey, Store};
    use crate::{Engine, Scope, outbox};

    /// Plays the server's part: evaluates a submission and numbers its
    /// objects.
    fn stored(submission: &Submission, first: u64) -> ObjectBatch {
        ObjectBatch {
            objects: submission
                .objects
                .iter()
                .enumerate()
                .map(|(index, object)| StoredObject {
                    position: first + index as u64,
                    stored: 1,
                    object: object.clone(),
                })
                .collect(),
            caught_up: true,
        }
    }

    #[test]
    fn accounts_and_workspaces_round_trip_through_the_server_and_reload() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("refmd.db");
        let key = DatabaseKey::generate().unwrap();
        let mut engine = Engine::open(Store::open(&path, &key).unwrap()).unwrap();

        let created = engine.create_account(1_700_000_000_000).unwrap();
        let mut account_view = AccountView::new(created.account);
        account_view.apply(&created.submission).unwrap();
        engine
            .ingest(
                Scope::Account(created.account),
                &stored(&created.submission, 1),
            )
            .unwrap();
        assert_eq!(engine.cursor(Scope::Account(created.account)).unwrap(), 5);

        let workspace = engine.create_workspace("Notes", 1_700_000_000_001).unwrap();
        let queued =
            outbox::pending(engine.store().connection(), Scope::Workspace(workspace)).unwrap();
        let submission = &queued[0].submission;
        let accounts = BTreeMap::from([(created.account, account_view.log().unwrap().clone())]);
        let refmd_protocol::sync::AnyObject::AuthorizationEntry(entry) =
            submission.objects[0].parse().unwrap()
        else {
            panic!("creation entry")
        };
        let mut server = WorkspaceView::create(&entry, accounts)
            .unwrap()
            .without_sequence_tracking();
        server
            .apply(&Submission {
                objects: submission.objects[1..].to_vec(),
            })
            .unwrap();

        engine
            .ingest(Scope::Workspace(workspace), &stored(submission, 1))
            .unwrap();
        let view = engine.workspace(&workspace).unwrap();
        assert!(
            view.log()
                .current()
                .members()
                .contains_key(&created.account)
        );
        assert!(engine.workspace_key(workspace, 0).unwrap().is_some());
        drop(engine);

        let engine = Engine::open(Store::open(&path, &key).unwrap()).unwrap();
        assert_eq!(engine.account_log(&created.account).unwrap().sequence(), 3);
        assert_eq!(
            engine
                .workspace(&workspace)
                .unwrap()
                .log()
                .current()
                .sequence(),
            0
        );
    }
}
