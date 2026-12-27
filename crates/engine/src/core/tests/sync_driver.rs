//! State-transition and error-handling tests for the platform-agnostic
//! synchronization driver (`core::sync_driver`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use refmd_protocol::sync::ServerRequest;
use refmd_protocol::wire::Id;

use crate::channel_wire::{CONFLICT, ScopeEvent, Sent};
use crate::core::sync_driver::{
    self, SyncHost, enrollment_prompts, fetch_opened, flush_all, flush_scope, handle,
    join_workspace,
};
use crate::document::{KIND_FOLDER, KIND_MARKDOWN};
use crate::enrollment::DeviceAccess;
use crate::testing::{LocalServer, engine, learn, person, role};
use crate::{AcceptedInvitation, Changes, Engine, EnrollmentPrompt, Error, Scope, outbox};

#[derive(Default)]
struct Recorded {
    changed: Vec<Changes>,
    rejected: Vec<String>,
    warnings: Vec<String>,
    prompts: Vec<Vec<EnrollmentPrompt>>,
    devices_online: Vec<u32>,
    invitations_accepted: Vec<AcceptedInvitation>,
    left_scopes: Vec<Scope>,
    fetched_resources: Vec<(Id, Id)>,
    uploaded_chunks: Vec<(Id, Id, u32)>,
    dismissed: Vec<(Id, String)>,
    resource_requests: Vec<(String, Id)>,
    account_record_requests: Vec<(Id, u64)>,
}

struct FakeHost {
    account: Id,
    now: Mutex<u64>,
    engine: Mutex<Engine>,
    server: Mutex<LocalServer>,
    pending_fetches: Mutex<Vec<(Id, Id)>>,
    fail_join: Mutex<BTreeSet<Scope>>,
    fail_fetch: Mutex<bool>,
    next_flush_override: Mutex<Option<Vec<Sent>>>,
    resource_request_reply: Mutex<Option<Result<(), String>>>,
    lookup_map: Mutex<BTreeMap<String, Id>>,
    recorded: Mutex<Recorded>,
}

impl FakeHost {
    fn new(engine: Engine, server: LocalServer) -> Self {
        let account = engine.account().unwrap().unwrap();
        Self {
            account,
            now: Mutex::new(100),
            engine: Mutex::new(engine),
            server: Mutex::new(server),
            pending_fetches: Mutex::default(),
            fail_join: Mutex::default(),
            fail_fetch: Mutex::default(),
            next_flush_override: Mutex::default(),
            resource_request_reply: Mutex::default(),
            lookup_map: Mutex::default(),
            recorded: Mutex::default(),
        }
    }

    fn set_now(&self, ts: u64) {
        *self.now.lock().unwrap() = ts;
    }
}

#[derive(Debug)]
enum FakeError {
    #[allow(dead_code)]
    Engine(Error),
}

impl From<Error> for FakeError {
    fn from(e: Error) -> Self {
        Self::Engine(e)
    }
}

impl From<rusqlite::Error> for FakeError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Engine(Error::from(e))
    }
}

impl SyncHost for FakeHost {
    type Channel = Scope;
    type Error = FakeError;

    fn account(&self) -> Id {
        self.account
    }

    fn now(&self) -> u64 {
        *self.now.lock().unwrap()
    }

    fn device_noun(&self) -> &'static str {
        "device"
    }

    fn with_engine<R>(
        &self,
        body: impl FnOnce(&mut Engine) -> Result<R, Error>,
    ) -> Result<R, Self::Error> {
        let mut guard = self.engine.lock().unwrap();
        body(&mut guard).map_err(FakeError::Engine)
    }

    fn pending_fetches(&self) -> Result<Vec<(Id, Id)>, Self::Error> {
        Ok(self.pending_fetches.lock().unwrap().clone())
    }

    fn finish_fetch(&self, workspace: Id, resource: Id) -> Result<(), Self::Error> {
        self.pending_fetches
            .lock()
            .unwrap()
            .retain(|item| *item != (workspace, resource));
        Ok(())
    }

    fn emit_changed(&self, changes: Changes) {
        self.recorded.lock().unwrap().changed.push(changes);
    }

    fn emit_rejected(&self, reason: String) {
        self.recorded.lock().unwrap().rejected.push(reason);
    }

    fn emit_warning(&self, warning: String) {
        self.recorded.lock().unwrap().warnings.push(warning);
    }

    fn emit_enrollment_prompts(&self, prompts: Vec<EnrollmentPrompt>) {
        self.recorded.lock().unwrap().prompts.push(prompts);
    }

    fn emit_devices_online(&self, full: u32) {
        self.recorded.lock().unwrap().devices_online.push(full);
    }

    fn emit_invitation_accepted(&self, invitation: AcceptedInvitation) {
        self.recorded
            .lock()
            .unwrap()
            .invitations_accepted
            .push(invitation);
    }

    async fn join_scope(&self, scope: Scope) -> Result<Self::Channel, ()> {
        if self.fail_join.lock().unwrap().contains(&scope) {
            return Err(());
        }
        Ok(scope)
    }

    async fn leave_scope(&self, channel: Self::Channel) {
        self.recorded.lock().unwrap().left_scopes.push(channel);
    }

    async fn flush_channel(&self, channel: &Self::Channel) -> Result<Vec<Sent>, Self::Error> {
        if let Some(overridden) = self.next_flush_override.lock().unwrap().take() {
            return Ok(overridden);
        }
        let scope = *channel;
        let mut eng = self.engine.lock().unwrap();
        let mut srv = self.server.lock().unwrap();
        let mut results = Vec::new();
        for item in eng.sendable(scope)? {
            if srv.submit(scope, &item.submission) {
                let positions = srv.last_positions(scope, item.submission.objects.len());
                eng.acknowledge(&item, &positions)?;
                results.push(Sent::Stored(positions));
            } else {
                results.push(Sent::Rejected("invalid".to_owned()));
                break;
            }
        }
        Ok(results)
    }

    async fn fetch_resource(&self, channel: &Self::Channel, resource: Id) -> Result<Changes, ()> {
        let Scope::Workspace(workspace) = *channel else {
            return Ok(Changes::default());
        };
        self.recorded
            .lock()
            .unwrap()
            .fetched_resources
            .push((workspace, resource));
        if *self.fail_fetch.lock().unwrap() {
            return Err(());
        }
        let batch = self
            .server
            .lock()
            .unwrap()
            .resource_objects(workspace, resource, 0);
        self.engine
            .lock()
            .unwrap()
            .take_in_resource(workspace, &batch.objects)
            .map_err(|_| ())
    }

    async fn resource_request(
        &self,
        _channel: &Self::Channel,
        event: &str,
        signed: &ServerRequest,
    ) -> Result<Result<(), String>, Self::Error> {
        self.recorded
            .lock()
            .unwrap()
            .resource_requests
            .push((event.to_owned(), signed.tbs.resource));
        if let Some(reply) = self.resource_request_reply.lock().unwrap().clone() {
            return Ok(reply);
        }
        Ok(Ok(()))
    }

    async fn dismiss_invitation(
        &self,
        _channel: &Self::Channel,
        email: &str,
        workspace: Id,
    ) -> Result<(), ()> {
        self.recorded
            .lock()
            .unwrap()
            .dismissed
            .push((workspace, email.to_owned()));
        Ok(())
    }

    async fn request_account_records(
        &self,
        _channel: &Self::Channel,
        account: Id,
        from: u64,
    ) -> Result<Changes, ()> {
        self.recorded
            .lock()
            .unwrap()
            .account_record_requests
            .push((account, from));
        let records = self.server.lock().unwrap().account_records(account);
        let mut eng = self.engine.lock().unwrap();
        let mut changes = Changes::default();
        for record in records {
            if record.tbs.sequence >= from {
                let _ = eng.add_account_record(account, &record);
                changes.accounts.insert(account);
            }
        }
        Ok(changes)
    }

    async fn lookup_account(&self, email: &str, _workspace: Id) -> Result<Option<Id>, Self::Error> {
        Ok(self
            .lookup_map
            .lock()
            .unwrap()
            .get(&email.trim().to_lowercase())
            .copied())
    }

    async fn upload_chunk(
        &self,
        workspace: Id,
        attachment: Id,
        index: u32,
        _bytes: &[u8],
    ) -> Result<(), Self::Error> {
        self.recorded
            .lock()
            .unwrap()
            .uploaded_chunks
            .push((workspace, attachment, index));
        Ok(())
    }

    async fn download_chunk(
        &self,
        _workspace: Id,
        _attachment: Id,
        _index: u32,
    ) -> Result<Vec<u8>, Self::Error> {
        Ok(Vec::new())
    }
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

#[test]
fn join_workspace_and_fetch_opened_state_transitions() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let workspace = alice.create_workspace("Driver", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let doc = alice
        .create_document(workspace, "Note", KIND_MARKDOWN, None, 3)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let missing_doc = Id([0x77; 16]);

    let host = FakeHost::new(alice, server);
    let mut joined = BTreeMap::new();

    block_on(async {
        // Failed join emits a workspace change without inserting into joined.
        host.fail_join
            .lock()
            .unwrap()
            .insert(Scope::Workspace(workspace));
        join_workspace(&host, &mut joined, workspace).await;
        assert!(!joined.contains_key(&Scope::Workspace(workspace)));
        assert!(
            host.recorded
                .lock()
                .unwrap()
                .changed
                .iter()
                .any(|c| c.workspaces.contains(&workspace))
        );

        // Successful join inserts into joined; second call is a no-op.
        host.fail_join.lock().unwrap().clear();
        join_workspace(&host, &mut joined, workspace).await;
        assert!(joined.contains_key(&Scope::Workspace(workspace)));
        join_workspace(&host, &mut joined, workspace).await;
        assert_eq!(joined.len(), 1);

        // fetch_opened keeps pending_fetches intact when fetch_resource fails,
        // and only finishes them once fetch_resource succeeds.
        host.pending_fetches
            .lock()
            .unwrap()
            .extend([(workspace, doc), (workspace, missing_doc)]);
        *host.fail_fetch.lock().unwrap() = true;
        fetch_opened(&host, &joined).await.unwrap();
        assert_eq!(
            *host.pending_fetches.lock().unwrap(),
            vec![(workspace, missing_doc)],
            "failed fetch_resource must leave unheld resource in pending_fetches for retry"
        );

        *host.fail_fetch.lock().unwrap() = false;
        fetch_opened(&host, &joined).await.unwrap();
        assert!(host.pending_fetches.lock().unwrap().is_empty());
        assert_eq!(
            host.recorded.lock().unwrap().fetched_resources,
            vec![(workspace, missing_doc), (workspace, missing_doc)]
        );
    });
}

#[test]
fn flush_scope_permanent_rejection_drops_attempted_tier_without_losing_older_outbox_edit() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let (mut bob, b) = person(&mut server);
    learn(&mut alice, &bob);
    let workspace = alice.create_workspace("TierOrder", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let editor = role(&alice, workspace, "Editor");
    let bob_log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &bob_log, editor, 3).unwrap();
    let doc = alice
        .create_document(workspace, "Doc", KIND_MARKDOWN, None, 4)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();

    // Queue a tier-2 UpdateBatchV2 FIRST (lower outbox.id), then mark the
    // attachment chunk uploaded so the tier-1 AttachmentManifestV2 enters the
    // outbox SECOND (higher outbox.id, sent first by sendable()).
    alice
        .set_document_text(workspace, doc, "preserved tier-2 edit", 5)
        .unwrap();
    let att = alice.add_attachment(workspace, doc, b"payload", 6).unwrap();
    alice.chunk_uploaded(workspace, att, 0, 7).unwrap();
    let scope = Scope::Workspace(workspace);
    {
        let pending_by_id = outbox::pending(alice.store().connection(), scope).unwrap();
        let sendable_by_tier = alice.sendable(scope).unwrap();
        assert_eq!(pending_by_id.len(), 2);
        assert_eq!(sendable_by_tier.len(), 2);
        assert_ne!(
            pending_by_id[0].id, sendable_by_tier[0].id,
            "tier-1 AttachmentManifestV2 must precede older tier-2 UpdateBatchV2 in sendable()"
        );
    }

    let host = FakeHost::new(alice, server);
    let mut joined = BTreeMap::new();
    joined.insert(scope, scope);

    block_on(async {
        // Permanent rejection on the first attempted submission (tier 1) must
        // delete ONLY that tier-1 item, leaving the older tier-2 edit intact.
        *host.next_flush_override.lock().unwrap() =
            Some(vec![Sent::Rejected("forbidden".to_owned())]);
        flush_scope(&host, &joined, scope).await.unwrap();
        assert_eq!(
            host.recorded.lock().unwrap().rejected,
            vec!["forbidden".to_owned()]
        );
        assert!(
            host.engine.lock().unwrap().has_outbox(scope).unwrap(),
            "older tier-2 edit must remain in outbox after newer tier-1 item is rejected"
        );

        // Next flush delivers the preserved tier-2 edit cleanly to LocalServer.
        flush_scope(&host, &joined, scope).await.unwrap();
        assert!(!host.engine.lock().unwrap().has_outbox(scope).unwrap());
    });

    host.server.lock().unwrap().sync(&mut bob).unwrap();
    assert_eq!(
        bob.document_text(workspace, doc).unwrap(),
        "preserved tier-2 edit"
    );
}

#[test]
fn flush_scope_handles_conflict_retryable_and_permanent_rejections() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let workspace = alice.create_workspace("Rejections", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let doc = alice
        .create_document(workspace, "Doc", KIND_MARKDOWN, None, 3)
        .unwrap();
    server.sync(&mut alice).unwrap();
    alice
        .set_document_text(workspace, doc, "queued", 4)
        .unwrap();
    let scope = Scope::Workspace(workspace);

    let host = FakeHost::new(alice, server);
    let mut joined = BTreeMap::new();
    joined.insert(scope, scope);

    block_on(async {
        // CONFLICT keeps outbox and does NOT emit rejected.
        *host.next_flush_override.lock().unwrap() = Some(vec![Sent::Rejected(CONFLICT.to_owned())]);
        flush_scope(&host, &joined, scope).await.unwrap();
        assert!(host.engine.lock().unwrap().has_outbox(scope).unwrap());
        assert!(host.recorded.lock().unwrap().rejected.is_empty());

        // RETRYABLE ("rate_limited") keeps outbox AND emits rejected.
        *host.next_flush_override.lock().unwrap() =
            Some(vec![Sent::Rejected("rate_limited".to_owned())]);
        flush_scope(&host, &joined, scope).await.unwrap();
        assert!(host.engine.lock().unwrap().has_outbox(scope).unwrap());
        assert_eq!(
            host.recorded.lock().unwrap().rejected,
            vec!["rate_limited".to_owned()]
        );

        // Permanent rejection ("forbidden") drops the blocking outbox entry and emits rejected.
        *host.next_flush_override.lock().unwrap() =
            Some(vec![Sent::Rejected("forbidden".to_owned())]);
        flush_scope(&host, &joined, scope).await.unwrap();
        assert!(!host.engine.lock().unwrap().has_outbox(scope).unwrap());
        assert_eq!(
            host.recorded.lock().unwrap().rejected,
            vec!["rate_limited".to_owned(), "forbidden".to_owned()]
        );
    });
}

#[test]
fn flush_all_uploads_chunks_flushes_outboxes_and_batches_purge_requests() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let workspace = alice.create_workspace("FlushAll", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let folder = alice
        .create_document(workspace, "Folder", KIND_FOLDER, None, 3)
        .unwrap();
    let d1 = alice
        .create_document(workspace, "Doc1", KIND_MARKDOWN, Some(folder), 4)
        .unwrap();
    let d2 = alice
        .create_document(workspace, "Doc2", KIND_MARKDOWN, Some(folder), 5)
        .unwrap();
    let d3 = alice
        .create_document(workspace, "Doc3", KIND_MARKDOWN, None, 6)
        .unwrap();
    let d4_att = alice
        .create_document(workspace, "DocAtt", KIND_MARKDOWN, None, 7)
        .unwrap();
    server.sync(&mut alice).unwrap();
    // Trash folder and its children and sync, then purge folder (cascading to d1, d2, then folder),
    // queue a chunk upload on d4_att, and queue a trash request on d3.
    alice.trash_document(workspace, d1, 8).unwrap();
    alice.trash_document(workspace, d2, 9).unwrap();
    alice.trash_document(workspace, folder, 10).unwrap();
    server.sync(&mut alice).unwrap();
    let _att = alice
        .add_attachment(workspace, d4_att, b"chunk-data", 11)
        .unwrap();
    alice.purge_document(workspace, folder).unwrap();
    alice.trash_document(workspace, d3, 12).unwrap();

    let host = FakeHost::new(alice, server);
    host.set_now(20);
    let scope = Scope::Workspace(workspace);
    let mut joined = BTreeMap::new();
    joined.insert(Scope::Account(host.account), Scope::Account(host.account));
    joined.insert(scope, scope);

    block_on(async {
        flush_all(&host, &mut joined).await.unwrap();
        {
            let rec = host.recorded.lock().unwrap();
            assert!(
                rec.rejected.is_empty(),
                "unexpected rejections: {:?}, requests: {:?}, has_outbox: {}",
                rec.rejected,
                rec.resource_requests,
                host.engine.lock().unwrap().has_outbox(scope).unwrap()
            );
            assert_eq!(rec.uploaded_chunks.len(), 1);
            assert!(
                rec.resource_requests
                    .iter()
                    .any(|(ev, res)| ev == "purge" && *res == d1),
                "requests={:?}",
                rec.resource_requests
            );
            assert!(
                rec.resource_requests
                    .iter()
                    .any(|(ev, res)| ev == "purge" && *res == d2)
            );
            assert!(
                rec.resource_requests
                    .iter()
                    .any(|(ev, res)| ev == "purge" && *res == folder)
            );
            assert!(
                rec.resource_requests
                    .iter()
                    .any(|(ev, res)| ev == "trash" && *res == d3)
            );
        }

        // Verify permanent rejection on a trash request removes it and emits rejected.
        let d4 = host
            .engine
            .lock()
            .unwrap()
            .create_document(workspace, "Doc4", KIND_MARKDOWN, None, 21)
            .unwrap();
        host.engine
            .lock()
            .unwrap()
            .trash_document(workspace, d4, 22)
            .unwrap();
        *host.resource_request_reply.lock().unwrap() = Some(Err("forbidden".to_owned()));
        flush_all(&host, &mut joined).await.unwrap();
        assert!(
            host.recorded
                .lock()
                .unwrap()
                .rejected
                .iter()
                .any(|msg| msg.contains("forbidden"))
        );
    });
}

#[test]
fn handle_covers_scope_events_invitations_trash_reconcile_and_close() {
    let mut server = LocalServer::default();
    let (mut alice, a) = person(&mut server);
    let (bob, b) = person(&mut server);
    learn(&mut alice, &bob);
    let workspace = alice.create_workspace("Events", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let doc = alice
        .create_document(workspace, "Secret", KIND_MARKDOWN, None, 3)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let viewer = role(&alice, workspace, "Viewer");
    let invitation = alice
        .sign_invitation(workspace, "bob@example.com", viewer, 10)
        .unwrap();

    let host = FakeHost::new(alice, server);
    host.set_now(20);
    host.lookup_map
        .lock()
        .unwrap()
        .insert("bob@example.com".to_owned(), b);
    let acct_scope = Scope::Account(a);
    let ws_scope = Scope::Workspace(workspace);
    let mut joined = BTreeMap::new();
    joined.insert(acct_scope, acct_scope);

    block_on(async {
        // Workspaces event joins the listed workspace.
        handle(
            &host,
            &mut joined,
            acct_scope,
            ScopeEvent::Workspaces(vec![workspace]),
        )
        .await
        .unwrap();
        assert!(joined.contains_key(&ws_scope));

        // DevicesOnline, InvitationsWaiting, FederatedInviteReceived, Reconnecting, EnrollmentExpired.
        handle(&host, &mut joined, acct_scope, ScopeEvent::DevicesOnline(2))
            .await
            .unwrap();
        assert_eq!(host.recorded.lock().unwrap().devices_online, vec![2]);

        handle(
            &host,
            &mut joined,
            acct_scope,
            ScopeEvent::InvitationsWaiting(3),
        )
        .await
        .unwrap();
        assert_eq!(host.engine.lock().unwrap().waiting_invitations(), 3);

        handle(
            &host,
            &mut joined,
            acct_scope,
            ScopeEvent::FederatedInviteReceived(workspace),
        )
        .await
        .unwrap();
        handle(&host, &mut joined, ws_scope, ScopeEvent::Reconnecting)
            .await
            .unwrap();
        handle(
            &host,
            &mut joined,
            acct_scope,
            ScopeEvent::EnrollmentExpired,
        )
        .await
        .unwrap();

        // CaughtUp on account and workspace scopes.
        handle(&host, &mut joined, acct_scope, ScopeEvent::CaughtUp)
            .await
            .unwrap();
        handle(&host, &mut joined, ws_scope, ScopeEvent::CaughtUp)
            .await
            .unwrap();

        // AccountRecords triggers retry_pending on joined workspaces.
        handle(
            &host,
            &mut joined,
            acct_scope,
            ScopeEvent::AccountRecords(Changes::default()),
        )
        .await
        .unwrap();

        // InvitationAccepted adds Bob and emits InvitationAccepted; second time dismisses as Done.
        handle(
            &host,
            &mut joined,
            acct_scope,
            ScopeEvent::InvitationAccepted {
                email: "bob@example.com".to_owned(),
                account: b,
                workspace,
                invitation: Some(invitation.clone()),
            },
        )
        .await
        .unwrap();
        assert_eq!(host.recorded.lock().unwrap().invitations_accepted.len(), 1);
        // Catch up so engine sees Bob as member, then replay InvitationAccepted -> queues dismissal.
        {
            let mut eng = host.engine.lock().unwrap();
            host.server
                .lock()
                .unwrap()
                .catch_up(&mut eng, ws_scope)
                .unwrap();
        }
        handle(
            &host,
            &mut joined,
            acct_scope,
            ScopeEvent::InvitationAccepted {
                email: "bob@example.com".to_owned(),
                account: b,
                workspace,
                invitation: Some(invitation),
            },
        )
        .await
        .unwrap();
        assert!(
            host.recorded
                .lock()
                .unwrap()
                .dismissed
                .iter()
                .any(|(ws, email)| *ws == workspace && email == "bob@example.com")
        );

        // TrashState with an unsigned server trash mark emits a warning and restores.
        handle(
            &host,
            &mut joined,
            ws_scope,
            ScopeEvent::TrashState(vec![(doc, b)]),
        )
        .await
        .unwrap();
        assert!(
            host.recorded
                .lock()
                .unwrap()
                .warnings
                .iter()
                .any(|w| w.contains("Secret"))
        );

        // Ingested live-doc-only fast path.
        let mut live = Changes::default();
        live.documents.insert((workspace, doc));
        handle(&host, &mut joined, ws_scope, ScopeEvent::Ingested(live))
            .await
            .unwrap();

        // Closed leaves the workspace scope and emits workspace change.
        handle(&host, &mut joined, ws_scope, ScopeEvent::Closed)
            .await
            .unwrap();
        assert!(!joined.contains_key(&ws_scope));
        assert!(
            host.recorded
                .lock()
                .unwrap()
                .left_scopes
                .contains(&ws_scope)
        );
    });
}

#[test]
fn enrollment_prompts_answers_pending_device_requests() {
    let mut server = LocalServer::default();
    let (mut owner, a) = person(&mut server);
    let mut new_dev = engine();
    new_dev.prepare_device(a).unwrap();
    server.sync(&mut new_dev).unwrap();
    new_dev.request_enrollment("Laptop", 10).unwrap();
    server.sync(&mut new_dev).unwrap();
    server.sync(&mut owner).unwrap();

    let host = FakeHost::new(owner, server);
    host.set_now(11);
    let acct_scope = Scope::Account(a);
    let mut joined = BTreeMap::new();
    joined.insert(acct_scope, acct_scope);

    block_on(async {
        // First call answers the pending enrollment request and flushes the account outbox.
        enrollment_prompts(&host, &joined).await.unwrap();
        {
            let mut srv = host.server.lock().unwrap();
            srv.sync(&mut new_dev).unwrap();
            let _ = new_dev.enrollment_progress(12).unwrap();
            srv.sync(&mut new_dev).unwrap();
            let mut eng = host.engine.lock().unwrap();
            srv.sync(&mut eng).unwrap();
        }
        // Second call emits the enrollment prompt for the user to approve.
        host.set_now(13);
        enrollment_prompts(&host, &joined).await.unwrap();
        assert!(
            host.recorded
                .lock()
                .unwrap()
                .prompts
                .iter()
                .any(|p| p.iter().any(|prompt| prompt.description == "Laptop"))
        );
    });
    let _ = DeviceAccess::Full;
    let _ = outbox::pending;
    let _ = sync_driver::flush_scope::<FakeHost>;
}
