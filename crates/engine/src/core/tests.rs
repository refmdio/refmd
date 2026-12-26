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

    use refmd_protocol::federation::FederatedWorkspaceView;
    use refmd_protocol::sync::{AccountView, ObjectBatch, StoredObject, Submission};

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
        let refmd_protocol::sync::AnyObject::AuthorizationEntryV2(entry) =
            submission.objects[0].parse().unwrap()
        else {
            panic!("creation entry")
        };
        let mut server = FederatedWorkspaceView::create_v2(&entry, accounts)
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
        assert!(view.current_state().members.contains_key(&created.account));
        let active_key_id = *view
            .current_state()
            .active_workspace_keys
            .iter()
            .next()
            .unwrap();
        assert!(
            engine
                .load_workspace_key(workspace, active_key_id)
                .unwrap()
                .is_some()
        );
        drop(engine);

        let engine = Engine::open(Store::open(&path, &key).unwrap()).unwrap();
        assert_eq!(engine.account_log(&created.account).unwrap().sequence(), 3);
        assert!(engine.workspace(&workspace).unwrap().is_v2());
        assert_eq!(engine.workspace(&workspace).unwrap().dag().len(), 1);
    }
}

mod collaboration {
    use std::collections::BTreeMap;

    use refmd_protocol::federation::FederatedWorkspaceView;
    use refmd_protocol::sync::{AccountView, AnyObject, ObjectBatch, StoredObject, Submission};
    use refmd_protocol::wire::Id;

    use crate::store::{DatabaseKey, Store};
    use crate::{Engine, Scope, outbox};

    /// A server that evaluates submissions like the real one and numbers the
    /// stored objects.
    #[derive(Default)]
    struct Server {
        accounts: BTreeMap<Id, AccountView>,
        workspaces: BTreeMap<Id, (FederatedWorkspaceView, Vec<StoredObject>)>,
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
                        let AnyObject::AuthorizationEntryV2(entry) =
                            submission.objects[0].parse().unwrap()
                        else {
                            panic!()
                        };
                        let logs = self
                            .accounts
                            .iter()
                            .map(|(id, view)| (*id, view.log().unwrap().clone()))
                            .collect();
                        let view = FederatedWorkspaceView::create_v2(&entry, logs)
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
        let active_key_id = *bob
            .workspace(&workspace)
            .unwrap()
            .current_state()
            .active_workspace_keys
            .iter()
            .next()
            .unwrap();
        assert!(
            bob.load_workspace_key(workspace, active_key_id)
                .unwrap()
                .is_some()
        );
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

mod unknown_objects {
    use refmd_protocol::sync::{AnyObject, ObjectBatch, StoredObject};
    use refmd_protocol::wire::{Writer, encode};

    use crate::store::{DatabaseKey, Store, StoreError};
    use crate::testing::LocalServer;
    use crate::{Engine, Error, Scope};

    fn engine() -> Engine {
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap()
    }

    /// A batch the server pushed, as bytes, with an object of a type this
    /// client does not know at `unknown_at`.
    fn batch_with_unknown(objects: &[StoredObject], unknown_at: u64) -> Vec<u8> {
        let mut entries = Writer::default();
        for object in objects {
            entries.u64(object.position);
            entries.u64(object.stored);
            entries.u16(object.object.object_type.value());
            entries.opaque(1 << 23, &object.object.bytes);
        }
        entries.u64(unknown_at);
        entries.u64(0);
        entries.u16(0xfffe);
        entries.opaque(1 << 23, b"from a newer server");
        let body = entries.into_bytes();
        let mut batch = Writer::default();
        batch.opaque(0xffff_ffff, &body);
        batch.u8(1);
        batch.into_bytes()
    }

    /// An object of a type this client does not know, pushed by a newer
    /// server, is skipped and counted: the rest of its batch is taken in,
    /// and the cursor moves past it so it is not delivered again.
    #[test]
    fn unknown_object_types_in_a_batch_are_skipped_and_counted() {
        let mut server = LocalServer::default();
        let mut alice = engine();
        let account = alice.create_account(1).unwrap().account;
        server.sync(&mut alice).unwrap();
        let mut other = engine();
        let records = alice.account_records(account).unwrap();
        let objects: Vec<StoredObject> = records
            .iter()
            .enumerate()
            .map(|(index, record)| StoredObject {
                position: index as u64 + 1,
                stored: 0,
                object: AnyObject::AccountRecord(record.clone()).to_object(),
            })
            .collect();
        let unknown_at = objects.len() as u64 + 1;
        let bytes = batch_with_unknown(&objects, unknown_at);
        // The strict decoding fails the whole batch.
        assert!(refmd_protocol::wire::decode::<ObjectBatch>(&bytes).is_err());
        let (batch, skipped) = crate::engine::decode_batch(&bytes).unwrap();
        assert_eq!(batch.objects.len(), objects.len());
        assert_eq!(skipped, vec![(unknown_at, 0xfffe)]);
        let scope = Scope::Account(account);
        let (_, count) = other.ingest_bytes(scope, &bytes).unwrap();
        assert_eq!(count, 1);
        assert_eq!(other.cursor(scope).unwrap(), unknown_at);
        assert_eq!(other.skipped_objects().unwrap(), 1);
        assert!(
            other.account_log(&account).is_some(),
            "the rest was taken in"
        );
        let _ = encode(&batch);
    }

    /// A stored object that does not decode is skipped where objects are
    /// read during operation; one that decodes but not as what the store's
    /// format says makes the store incompatible when it opens.
    #[test]
    fn undecodable_stored_data_is_skipped_or_refused_at_open() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("refmd.db");
        let key = DatabaseKey::generate().unwrap();
        let workspace = {
            let mut server = LocalServer::default();
            let mut alice = Engine::open(Store::open(&path, &key).unwrap()).unwrap();
            alice.create_account(1).unwrap();
            server.sync(&mut alice).unwrap();
            let workspace = alice.create_workspace("Notes", 2).unwrap();
            server.sync(&mut alice).unwrap();
            // A waiting object of a type this client does not know.
            alice
                .store()
                .connection()
                .execute(
                    "INSERT INTO objects (scope_kind, scope_id, position, object_type, stored_at, status, object)
                     VALUES (1, ?1, 999, 65534, 0, 0, x'fffe00000001ff')",
                    [workspace.0.to_vec()],
                )
                .unwrap();
            assert!(alice.retry_pending(workspace).is_ok());
            workspace
        };
        let _ = workspace;
        // An account record whose encoding this client does not read.
        {
            let store = Store::open(&path, &key).unwrap();
            store
                .connection()
                .execute(
                    "UPDATE account_records SET record = x'0112' WHERE sequence = 0",
                    [],
                )
                .unwrap();
        }
        assert!(matches!(
            Engine::open(Store::open(&path, &key).unwrap()),
            Err(Error::Store(StoreError::Incompatible))
        ));
    }

    #[test]
    fn model_validators_and_permissions_match_protocol() {
        use refmd_protocol::authorization::{Permission as ProtoPerm, Permissions};
        use refmd_protocol::federation::{
            FederatedHandle, is_valid_handle_localpart as proto_localpart,
            is_valid_server_name as proto_server,
        };

        let model_perms = [
            (refmd_model::Permission::Edit, ProtoPerm::Edit),
            (refmd_model::Permission::Delete, ProtoPerm::Delete),
            (refmd_model::Permission::Purge, ProtoPerm::Purge),
            (refmd_model::Permission::Comment, ProtoPerm::Comment),
            (
                refmd_model::Permission::ManageComments,
                ProtoPerm::ManageComments,
            ),
            (refmd_model::Permission::Share, ProtoPerm::Share),
            (
                refmd_model::Permission::ManageSharing,
                ProtoPerm::ManageSharing,
            ),
            (refmd_model::Permission::Publish, ProtoPerm::Publish),
            (refmd_model::Permission::ViewAudit, ProtoPerm::ViewAudit),
            (
                refmd_model::Permission::ManageMembers,
                ProtoPerm::ManageMembers,
            ),
            (refmd_model::Permission::ManageRoles, ProtoPerm::ManageRoles),
            (
                refmd_model::Permission::ManageWorkspace,
                ProtoPerm::ManageWorkspace,
            ),
            (refmd_model::Permission::Automation, ProtoPerm::Automation),
            (
                refmd_model::Permission::PersonalPlugins,
                ProtoPerm::PersonalPlugins,
            ),
            (refmd_model::Permission::Export, ProtoPerm::Export),
        ];
        assert_eq!(model_perms.len(), ProtoPerm::ALL.len());
        for (m, p) in model_perms {
            assert_eq!(m.bit(), Permissions::of(&[p]).bits());
        }

        let localparts = [
            "",
            "a",
            "ab",
            "abc",
            "alice",
            "alice.smith_01-dev",
            "Alice",
            ".alice",
            "alice.",
            "a..b",
            "admin",
            "administrator",
            "root",
            "system",
            "postmaster",
            "hostmaster",
            "webmaster",
            "security",
            "abuse",
            "support",
            "noreply",
            "no-reply",
            "refmd",
            "federation",
            "server",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ];
        for lp in localparts {
            assert_eq!(
                refmd_model::is_valid_handle_localpart(lp),
                proto_localpart(lp),
                "localpart parity mismatch for {lp:?}"
            );
        }

        let servers = [
            "",
            "localhost",
            "localhost:4000",
            "example.com",
            "Example.com",
            "example.com:443",
            "example.com:80",
            "example.com:8448",
            "example.com:0443",
            "example.com:1023",
            "example.com:1024",
            "example.com:65535",
            "example.com:65536",
            "127.0.0.1",
            "[::1]",
            "a.123",
            "-bad.example.com",
            "bad-.example.com",
            "sub.example.co.jp:8448",
        ];
        for srv in servers {
            assert_eq!(
                refmd_model::is_valid_server_name(srv.as_bytes()),
                proto_server(srv.as_bytes()),
                "server name parity mismatch for {srv:?}"
            );
        }

        let handles = [
            "@alice:example.com",
            "@Alice:Example.COM:8448",
            "@a:example.com",
            "@alice:localhost",
            "@alice:example.com:80",
            "@admin:example.com",
            "@server:example.com",
            "@alice:127.0.0.1",
            "alice@example.com",
            "@alice",
        ];
        for h in handles {
            assert_eq!(
                refmd_model::is_federated_handle(h),
                FederatedHandle::parse(h).is_some(),
                "handle parity mismatch for {h:?}"
            );
        }

        let share_urls = [
            "https://app.refmd.io/s/abc#pwd=deadbeef",
            "http://localhost:4000/s/abc#pwd=deadbeef",
            "http://127.0.0.1:4000/s/abc#pwd=deadbeef",
            "http://[::1]:4000/s/abc#pwd=deadbeef",
            "http://evil.com/s/abc#pwd=deadbeef",
            "http://localhost@evil.com/s/abc#pwd=deadbeef",
            "https://app.refmd.io/s/abc#key",
        ];
        for u in share_urls {
            assert_eq!(
                refmd_model::is_password_protected_share_url(u),
                refmd_protocol::keys::ShareLinkUrl::is_password_protected(u),
                "share url parity mismatch for {u:?}"
            );
        }
    }
}
