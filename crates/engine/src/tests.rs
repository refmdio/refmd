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

mod collaboration {
    use std::collections::BTreeMap;

    use refmd_protocol::sync::{
        AccountView, AnyObject, ObjectBatch, StoredObject, Submission, WorkspaceView,
    };
    use refmd_protocol::wire::Id;

    use crate::store::{DatabaseKey, Store};
    use crate::{Engine, Scope, outbox};

    /// A server that evaluates submissions like the real one and numbers the
    /// stored objects.
    #[derive(Default)]
    struct Server {
        accounts: BTreeMap<Id, AccountView>,
        workspaces: BTreeMap<Id, (WorkspaceView, Vec<StoredObject>)>,
    }

    impl Server {
        fn submit(&mut self, scope: Scope, submission: &Submission) {
            match scope {
                Scope::Account(account) => {
                    self.accounts
                        .entry(account)
                        .or_insert_with(|| AccountView::new(account))
                        .apply(submission)
                        .unwrap();
                }
                Scope::Workspace(workspace) => {
                    if !self.workspaces.contains_key(&workspace) {
                        let AnyObject::AuthorizationEntry(entry) =
                            submission.objects[0].parse().unwrap()
                        else {
                            panic!()
                        };
                        let logs = self
                            .accounts
                            .iter()
                            .map(|(id, view)| (*id, view.log().unwrap().clone()))
                            .collect();
                        let view = WorkspaceView::create(&entry, logs)
                            .unwrap()
                            .without_sequence_tracking();
                        self.workspaces.insert(workspace, (view, Vec::new()));
                        let (view, stored) = self.workspaces.get_mut(&workspace).unwrap();
                        view.apply(&Submission {
                            objects: submission.objects[1..].to_vec(),
                        })
                        .unwrap();
                        for object in &submission.objects {
                            stored.push(StoredObject {
                                position: stored.len() as u64 + 1,
                                stored: 0,
                                object: object.clone(),
                            });
                        }
                        return;
                    }
                    let (view, stored) = self.workspaces.get_mut(&workspace).unwrap();
                    for account in self.accounts.values() {
                        if let Some(log) = account.log() {
                            view.update_account(log.clone());
                        }
                    }
                    view.apply(submission).unwrap();
                    for object in &submission.objects {
                        stored.push(StoredObject {
                            position: stored.len() as u64 + 1,
                            stored: 0,
                            object: object.clone(),
                        });
                    }
                }
            }
        }

        /// Sends an engine's outbox for a scope and removes it.
        fn flush(&mut self, engine: &mut Engine, scope: Scope) {
            let queued = outbox::pending(engine.store().connection(), scope).unwrap();
            for item in queued {
                self.submit(scope, &item.submission);
                outbox::remove(engine.store().connection(), item.id).unwrap();
            }
        }

        /// Delivers the objects of a workspace after an engine's cursor.
        fn catch_up(&self, engine: &mut Engine, workspace: Id) {
            let cursor = engine.cursor(Scope::Workspace(workspace)).unwrap();
            let objects: Vec<StoredObject> = self.workspaces[&workspace]
                .1
                .iter()
                .filter(|stored| stored.position > cursor)
                .cloned()
                .collect();
            engine
                .ingest(
                    Scope::Workspace(workspace),
                    &ObjectBatch {
                        objects,
                        caught_up: true,
                    },
                )
                .unwrap();
        }
    }

    fn engine() -> Engine {
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap()
    }

    #[test]
    fn two_members_edit_one_document() {
        let mut server = Server::default();
        let mut alice = engine();
        let mut bob = engine();
        let a = alice.create_account(1).unwrap();
        let b = bob.create_account(1).unwrap();
        server.flush(&mut alice, Scope::Account(a.account));
        server.flush(&mut bob, Scope::Account(b.account));

        let workspace = alice.create_workspace("Team", 2).unwrap();
        server.flush(&mut alice, Scope::Workspace(workspace));
        server.catch_up(&mut alice, workspace);
        let editor = alice
            .roles(workspace)
            .unwrap()
            .into_iter()
            .find(|(_, name, _)| name == "Editor")
            .unwrap()
            .0;

        // Alice verifies Bob's account log before adding him.
        let bob_log = bob.account_log(&b.account).unwrap().clone();
        for record in &b.submission.objects {
            if let Ok(AnyObject::AccountRecord(record)) = record.parse() {
                alice.add_account_record(b.account, &record).unwrap();
            }
        }
        alice.add_member(workspace, &bob_log, editor, 3).unwrap();
        server.flush(&mut alice, Scope::Workspace(workspace));
        server.catch_up(&mut alice, workspace);

        let document = alice
            .create_document(workspace, "Plan", "markdown", None, 4)
            .unwrap();
        server.flush(&mut alice, Scope::Workspace(workspace));
        server.catch_up(&mut alice, workspace);
        alice
            .edit_document(workspace, document, 5, |document| {
                document
                    .body()
                    .insert(0, "Hello")
                    .map_err(|_| crate::Error::Internal("insert"))
            })
            .unwrap();
        server.flush(&mut alice, Scope::Workspace(workspace));

        // Bob learns Alice's account log and catches up on the workspace.
        for record in &a.submission.objects {
            if let Ok(AnyObject::AccountRecord(record)) = record.parse() {
                bob.add_account_record(a.account, &record).unwrap();
            }
        }
        server.catch_up(&mut bob, workspace);
        assert!(bob.workspace_key(workspace, 0).unwrap().is_some());
        assert_eq!(bob.document_text(workspace, document).unwrap(), "Hello");

        bob.edit_document(workspace, document, 6, |document| {
            document
                .body()
                .insert(5, " world")
                .map_err(|_| crate::Error::Internal("insert"))
        })
        .unwrap();
        server.flush(&mut bob, Scope::Workspace(workspace));
        server.catch_up(&mut alice, workspace);
        assert_eq!(
            alice.document_text(workspace, document).unwrap(),
            "Hello world"
        );

        // Changed documents are indexed before a search.
        assert_eq!(alice.index_documents().unwrap(), 1);
        let hits = crate::document::search(alice.store().connection(), "lo wor").unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].2, "Plan");
    }

    #[test]
    fn a_member_learns_logs_lists_documents_and_sees_changes() {
        let mut server = Server::default();
        let mut alice = engine();
        let mut bob = engine();
        let a = alice.create_account(1).unwrap();
        let b = bob.create_account(1).unwrap();
        server.flush(&mut alice, Scope::Account(a.account));
        server.flush(&mut bob, Scope::Account(b.account));

        let workspace = alice.create_workspace("Team notes", 2).unwrap();
        let pending = alice.workspaces().unwrap();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].pending);
        assert_eq!(pending[0].name.as_deref(), Some("Team notes"));
        server.flush(&mut alice, Scope::Workspace(workspace));
        server.catch_up(&mut alice, workspace);
        let workspaces = alice.workspaces().unwrap();
        assert_eq!(workspaces.len(), 1);
        assert_eq!(workspaces[0].name.as_deref(), Some("Team notes"));
        assert!(!workspaces[0].pending);

        for record in &b.submission.objects {
            if let Ok(AnyObject::AccountRecord(record)) = record.parse() {
                alice.add_account_record(b.account, &record).unwrap();
            }
        }
        let bob_log = alice.account_log(&b.account).unwrap().clone();
        let editor = alice
            .roles(workspace)
            .unwrap()
            .into_iter()
            .find(|(_, name, _)| name == "Editor")
            .unwrap()
            .0;
        alice.add_member(workspace, &bob_log, editor, 3).unwrap();
        let folder = alice
            .create_document(workspace, "Projects", crate::document::KIND_FOLDER, None, 4)
            .unwrap();
        let document = alice
            .create_document(
                workspace,
                "Plan",
                crate::document::KIND_MARKDOWN,
                Some(folder),
                4,
            )
            .unwrap();
        // A document this device created is editable before the server
        // returns its keys.
        assert!(
            alice
                .set_document_text(workspace, document, "Hello wörld", 5)
                .unwrap()
        );
        assert!(
            !alice
                .set_document_text(workspace, document, "Hello wörld", 5)
                .unwrap()
        );
        server.flush(&mut alice, Scope::Workspace(workspace));
        server.catch_up(&mut alice, workspace);

        // Bob catches up before he holds Alice's account log: everything
        // waits, and the engine names the log it needs.
        let changes = bob.ingest_all(&server, workspace);
        assert!(changes.documents.is_empty());
        assert_eq!(bob.missing_accounts(workspace).unwrap(), vec![a.account]);
        for record in &a.submission.objects {
            if let Ok(AnyObject::AccountRecord(record)) = record.parse() {
                bob.add_account_record(a.account, &record).unwrap();
            }
        }
        let changes = bob.retry_pending(workspace).unwrap();
        assert!(changes.workspaces.contains(&workspace));
        assert!(changes.documents.contains(&(workspace, document)));
        assert!(bob.missing_accounts(workspace).unwrap().is_empty());
        assert_eq!(
            bob.document_text(workspace, document).unwrap(),
            "Hello wörld"
        );
        assert_eq!(
            bob.workspaces().unwrap()[0].name.as_deref(),
            Some("Team notes")
        );

        let documents = bob.documents(workspace).unwrap();
        let plan = documents
            .iter()
            .find(|entry| entry.resource == document)
            .unwrap();
        assert_eq!(plan.title, "Plan");
        assert_eq!(plan.kind, crate::document::KIND_MARKDOWN);
        assert_eq!(plan.parent, Some(folder));
        let projects = documents
            .iter()
            .find(|entry| entry.resource == folder)
            .unwrap();
        assert_eq!(projects.kind, crate::document::KIND_FOLDER);

        // Bob's edit reaches Alice and is reported as a document change.
        assert!(
            bob.set_document_text(workspace, document, "Hello, wörld!", 6)
                .unwrap()
        );
        bob.rename_document(workspace, document, "Plan B", 6)
            .unwrap();
        server.flush(&mut bob, Scope::Workspace(workspace));
        let changes = alice.ingest_all(&server, workspace);
        assert!(changes.documents.contains(&(workspace, document)));
        assert_eq!(
            alice.document_text(workspace, document).unwrap(),
            "Hello, wörld!"
        );
        assert_eq!(alice.search("wörld").unwrap()[0].title, "Plan B");
        assert_eq!(alice.search("pl").unwrap()[0].resource, document);
        assert!(alice.search("").unwrap().is_empty());
    }

    impl Engine {
        /// Ingests every object of a workspace after this engine's cursor.
        fn ingest_all(&mut self, server: &Server, workspace: Id) -> crate::Changes {
            let cursor = self.cursor(Scope::Workspace(workspace)).unwrap();
            let objects: Vec<StoredObject> = server.workspaces[&workspace]
                .1
                .iter()
                .filter(|stored| stored.position > cursor)
                .cloned()
                .collect();
            self.ingest(
                Scope::Workspace(workspace),
                &ObjectBatch {
                    objects,
                    caught_up: true,
                },
            )
            .unwrap()
        }
    }

    #[test]
    fn splices_change_only_the_differing_span() {
        use crate::document::splice;
        assert_eq!(splice("abc", "abc"), None);
        assert_eq!(splice("abc", "abXc"), Some((2, 0, "X")));
        assert_eq!(splice("hello world", "hello"), Some((5, 6, "")));
        assert_eq!(splice("wörld", "würld"), Some((1, 2, "ü")));
        assert_eq!(splice("aaa", "aa"), Some((2, 1, "")));
        assert_eq!(splice("", "日本"), Some((0, 0, "日本")));
    }
}
