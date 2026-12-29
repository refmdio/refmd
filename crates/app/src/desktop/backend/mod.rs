//! The account the window works with: a signed-in session, or for tests an
//! engine synchronized with a server held in memory.

use std::cell::RefCell;
#[cfg(any(test, feature = "perf-harness"))]
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::i18n::{tr, tr_with};
use refmd_engine::session::api::{Api, Invited};
use refmd_engine::session::tokio_mpsc::UnboundedReceiver;
use refmd_engine::session::{Session, SessionEvent};
use refmd_engine::{Engine, Error, Id};

/// How invitations reach the server: its HTTP API, or for tests a fixed
/// directory of email addresses whose account logs the engine holds.
#[derive(Clone)]
pub enum Inviter {
    Api(Api),
    #[cfg(any(test, feature = "perf-harness"))]
    Directory(BTreeMap<String, Id>),
}

/// The invitations a test directory holds, as the server would: (email,
/// signed invitation, whether the address has an account).
#[cfg(any(test, feature = "perf-harness"))]
pub type HeldInvitations =
    std::rc::Rc<RefCell<Vec<(String, refmd_protocol::sync::Invitation, bool)>>>;

impl Inviter {
    /// Looks up `email`, or invites it with `role`; runs on a background
    /// thread.
    pub fn invite(&self, email: &str, workspace: Id, role: Id) -> Result<Invited, String> {
        match self {
            Self::Api(api) => {
                refmd_engine::session::run_blocking(api.invite(email, workspace, role))
                    .and_then(|result| result)
                    .map_err(|error| error.to_string())
            }
            #[cfg(any(test, feature = "perf-harness"))]
            Self::Directory(directory) => Ok(directory
                .get(&email.trim().to_lowercase())
                .copied()
                .map_or(Invited::Pending, Invited::Account)),
        }
    }
}

mod transfer;
mod write_queue;

#[cfg(not(test))]
use write_queue::{SetTextJob, SetTextWorker};
#[cfg(test)]
use write_queue::{TestSetTextJob, TestSetTextQueue, drain_test_writes};

/// The engine of the open account and how to tell it about local changes.
pub struct Backend {
    engine: Arc<Mutex<Engine>>,
    session: RefCell<Option<Session>>,
    events: RefCell<Option<UnboundedReceiver<SessionEvent>>>,
    #[cfg(any(test, feature = "perf-harness"))]
    directory: RefCell<BTreeMap<String, Id>>,
    /// Without a session, the invitations held for tests.
    #[cfg(any(test, feature = "perf-harness"))]
    held: HeldInvitations,
    plugins: std::cell::OnceCell<std::rc::Rc<super::plugins::PluginManager>>,
    on_change: std::rc::Rc<dyn Fn()>,
    label: String,
    /// Whether the session last reported that it is online.
    connected: std::rc::Rc<std::cell::Cell<bool>>,
    /// Progress channel for the active import, if any.
    import_progress: Arc<Mutex<Option<crate::shared::transfer::ImportProgressSink>>>,
    #[cfg(not(test))]
    set_text_worker: SetTextWorker,
    #[cfg(test)]
    test_set_text_queue: std::rc::Rc<RefCell<TestSetTextQueue>>,
}

impl Backend {
    /// The backend of a session.
    pub fn from_session(mut session: Session) -> Self {
        let label = session.server().origin();
        let events = session.take_events();
        let engine = session.engine().clone();
        #[cfg(not(test))]
        let set_text_worker = SetTextWorker::new(engine.clone());
        Self {
            engine,
            events: RefCell::new(events),
            #[cfg(any(test, feature = "perf-harness"))]
            directory: RefCell::new(BTreeMap::new()),
            #[cfg(any(test, feature = "perf-harness"))]
            held: HeldInvitations::default(),
            plugins: std::cell::OnceCell::new(),
            session: RefCell::new(Some(session)),
            on_change: std::rc::Rc::new(|| {}),
            label,
            connected: std::rc::Rc::new(std::cell::Cell::new(false)),
            import_progress: Arc::new(Mutex::new(None)),
            #[cfg(not(test))]
            set_text_worker,
            #[cfg(test)]
            test_set_text_queue: std::rc::Rc::default(),
        }
    }

    /// The active account identifier of this backend, if known.
    pub fn account(&self) -> Option<refmd_protocol::wire::Id> {
        self.session
            .borrow()
            .as_ref()
            .map(Session::account)
            .or_else(|| {
                self.flush_pending_writes();
                self.engine
                    .lock()
                    .ok()
                    .and_then(|engine| engine.account().ok().flatten())
            })
    }

    /// A backend over an engine, which calls `on_change` after each local
    /// change. Used by tests and the opt-in `perf-harness` binary mode.
    #[cfg(any(test, feature = "perf-harness"))]
    pub fn local(engine: Arc<Mutex<Engine>>, label: &str, on_change: impl Fn() + 'static) -> Self {
        #[cfg(not(test))]
        let set_text_worker = SetTextWorker::new(engine.clone());
        Self {
            engine,
            session: RefCell::new(None),
            events: RefCell::new(None),
            directory: RefCell::new(BTreeMap::new()),
            held: HeldInvitations::default(),
            plugins: std::cell::OnceCell::new(),
            on_change: std::rc::Rc::new(on_change),
            label: label.to_owned(),
            connected: std::rc::Rc::new(std::cell::Cell::new(true)),
            import_progress: Arc::new(Mutex::new(None)),
            #[cfg(not(test))]
            set_text_worker,
            #[cfg(test)]
            test_set_text_queue: std::rc::Rc::default(),
        }
    }

    /// Gives a local backend the events a session would report. Used by
    /// tests.
    #[cfg(test)]
    pub fn with_events(self, events: UnboundedReceiver<SessionEvent>) -> Self {
        *self.events.borrow_mut() = Some(events);
        self
    }

    /// The invitations held without a session, for tests.
    #[cfg(any(test, feature = "perf-harness"))]
    pub fn held_invitations(&self) -> HeldInvitations {
        self.held.clone()
    }

    /// Points an address of the test directory at another account.
    #[cfg(test)]
    pub fn set_directory_entry(&self, email: &str, account: Id) {
        self.directory
            .borrow_mut()
            .insert(email.trim().to_lowercase(), account);
    }

    #[cfg(test)]
    pub fn with_directory(self, entries: impl IntoIterator<Item = (String, Id)>) -> Self {
        self.directory.borrow_mut().extend(entries);
        self
    }

    /// The server's HTTP API, for a backend with a session.
    pub fn api(&self) -> Option<Api> {
        self.session.borrow().as_ref().map(Session::api)
    }

    /// The server's HTTP origin, for opening browser sign-in/linking flows.
    pub fn server_origin(&self) -> Option<String> {
        self.session
            .borrow()
            .as_ref()
            .map(|session| session.server().origin())
    }

    /// How to reach the server for invitations.
    pub fn inviter(&self) -> Option<Inviter> {
        match self.session.borrow().as_ref() {
            Some(session) => Some(Inviter::Api(session.api())),
            #[cfg(any(test, feature = "perf-harness"))]
            None => Some(Inviter::Directory(self.directory.borrow().clone())),
            #[cfg(not(any(test, feature = "perf-harness")))]
            None => None,
        }
    }

    fn flush_pending_writes(&self) {
        #[cfg(not(test))]
        self.set_text_worker.flush();

        #[cfg(test)]
        drain_test_writes(
            &self.test_set_text_queue,
            &self.engine,
            &self.on_change,
            None,
        );
    }

    pub fn engine(&self) -> MutexGuard<'_, Engine> {
        self.flush_pending_writes();
        // A panic while the engine was locked leaves it usable: every change
        // is committed in a database transaction.
        self.engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The plugins of this device, loaded on first use.
    pub fn plugins(&self) -> std::rc::Rc<super::plugins::PluginManager> {
        self.plugins
            .get_or_init(|| {
                let forbidden_origin = self.server_origin().or_else(|| {
                    (self.label.starts_with("https://") || self.label.starts_with("http://"))
                        .then(|| self.label.clone())
                });
                std::rc::Rc::new(
                    super::plugins::PluginManager::new(self.engine.clone())
                        .with_forbidden_origin(forbidden_origin),
                )
            })
            .clone()
    }

    pub fn shared_engine(&self) -> Arc<Mutex<Engine>> {
        self.engine.clone()
    }

    /// Where the account lives, such as `https://refmd.example`.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// What tells the synchronization loop of local changes made later, on
    /// another task; none without a session.
    pub fn waker(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        self.session.borrow().as_ref().map(Session::waker)
    }

    /// Creates a desktop Git synchronization host scoped to `workspace`.
    pub fn git_sync_host(
        &self,
        workspace: crate::shared::model::ItemId,
    ) -> Box<dyn refmd_git::Host> {
        let waker = self.waker();
        let on_write: std::rc::Rc<dyn Fn()> = std::rc::Rc::new(move || {
            if let Some(wake) = &waker {
                wake();
            }
        });
        let transport = super::git_sync::DesktopGitTransport::new(
            Arc::downgrade(&self.engine),
            Id::from(workspace),
            on_write,
        );
        Box::new(crate::shared::git_sync::AppGitHost(transport))
    }

    /// Tells the synchronization loop that local changes wait to be sent.
    pub fn changed(&self) {
        if let Some(session) = self.session.borrow().as_ref() {
            session.changed();
        }
        (self.on_change)();
    }

    /// The session's events, once.
    pub fn take_session_events(&self) -> Option<UnboundedReceiver<SessionEvent>> {
        self.events.borrow_mut().take()
    }

    /// Returns the session's events for the next view to take.
    pub fn restore_events(&self, events: UnboundedReceiver<SessionEvent>) {
        *self.events.borrow_mut() = Some(events);
    }

    /// Refuses a change that needs the server while it can't be reached:
    /// membership, roles, share links, and devices (requirement 2.4).
    pub fn require_connection(&self) -> Result<(), String> {
        if self.connected.get() {
            Ok(())
        } else {
            Err(tr("offline.needs_connection").to_string())
        }
    }

    /// Whether this device holds the account secrets.
    pub fn is_full_device(&self) -> bool {
        self.engine().is_full_device().unwrap_or(false)
    }

    /// Whether this device is enrolled with restricted (limited) access.
    pub fn is_restricted_device(&self) -> bool {
        self.engine().is_restricted_device().unwrap_or(false)
    }

    /// Adds this device to its account with the recovery key.
    /// Asks again to add this device to the account, after a request was
    /// denied or expired.
    pub fn request_enrollment(&self) -> Result<(), String> {
        let result = self
            .engine()
            .request_enrollment(&refmd_engine::native_description("RefMD"), now())
            .map_err(|error| describe(&error));
        if result.is_ok() {
            self.changed();
        }
        result
    }

    pub fn restore_with_recovery_key(&self, key: &str) -> Result<(), String> {
        let result = self
            .engine()
            .restore_with_recovery_key_named(key, &refmd_engine::native_description("RefMD"), now())
            .map_err(|error| match error {
                Error::Refused(_) => "That recovery key doesn't open this account's backup. \
                     Check the key and try again."
                    .to_owned(),
                other => describe(&other),
            });
        if result.is_ok() {
            self.changed();
        }
        result
    }

    /// Takes the session out, to sign out.
    pub fn take_session(&self) -> Option<Session> {
        self.session.borrow_mut().take()
    }
}

/// The current time in milliseconds since the Unix epoch.
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// A message for the user about an engine failure.
pub fn describe(error: &Error) -> String {
    match error {
        Error::NoWorkspace => tr("error.no_workspace").to_string(),
        Error::NoAccount => tr("error.no_account").to_string(),
        other => tr_with("error.other", &[("error", &other.to_string())]).to_string(),
    }
}

impl From<crate::shared::ItemId> for Id {
    fn from(id: crate::shared::ItemId) -> Self {
        Id(id.0)
    }
}

impl From<Id> for crate::shared::ItemId {
    fn from(id: Id) -> Self {
        Self(id.0)
    }
}

/// The desktop answers the shared interface from its engine, at once.
pub(crate) mod shared_backend {
    use futures::future::ready;
    use futures::stream::{self, StreamExt as _};
    use gpui_kit::SharedString;
    use refmd_engine::session::{SessionEvent, SyncStatus};

    use super::{Backend, describe, now};
    use crate::shared::{
        BackendEvent, DocumentItem, Features, ItemId, Reply, SearchItem, Status, WorkspaceItem,
    };

    fn answer<T: 'static>(result: Result<T, String>) -> Reply<T> {
        Box::pin(ready(result))
    }

    fn item(id: refmd_engine::Id) -> ItemId {
        id.into()
    }

    impl crate::shared::Backend for Backend {
        fn label(&self) -> SharedString {
            self.label().to_owned().into()
        }

        fn waiting_invitations(&self) -> Reply<u32> {
            Box::pin(futures::future::ready(Ok(self
                .engine()
                .waiting_invitations())))
        }

        fn features(&self) -> Features {
            Features { guest: false }
        }

        fn workspaces(&self) -> Reply<Vec<WorkspaceItem>> {
            let result = self.engine().workspaces().map_err(|error| describe(&error));
            answer(result.map(|workspaces| {
                workspaces
                    .into_iter()
                    .map(|summary| WorkspaceItem {
                        workspace: item(summary.workspace),
                        name: summary.name,
                        pending: summary.pending,
                        can_edit: summary.can_edit,
                        personal: summary.personal,
                        permissions: summary.permissions,
                        owned_by_other: summary.owned_by_other,
                        owner_name: summary.owner_name,
                    })
                    .collect()
            }))
        }

        fn documents(&self, workspace: ItemId) -> Reply<Vec<DocumentItem>> {
            let result = self
                .engine()
                .documents(workspace.into())
                .map_err(|error| describe(&error));
            answer(result.map(|documents| {
                documents
                    .into_iter()
                    .map(|summary| DocumentItem {
                        resource: item(summary.resource),
                        title: summary.title,
                        kind: summary.kind,
                        parent: summary.parent.map(item),
                        trashed: summary.trashed,
                    })
                    .collect()
            }))
        }

        fn document_text(&self, workspace: ItemId, resource: ItemId) -> Reply<String> {
            // A document the catch-up has not reached yet is fetched; it is
            // reported as changed when it arrives.
            if let Some(session) = self.session.borrow().as_ref() {
                session.open_document(workspace.into(), resource.into());
            }
            answer(
                self.engine()
                    .document_text(workspace.into(), resource.into())
                    .map_err(|error| describe(&error)),
            )
        }

        fn unindexed_documents(&self) -> u64 {
            self.engine().index_pending_count().unwrap_or(0)
        }

        fn document_pending(&self, workspace: ItemId, resource: ItemId) -> bool {
            self.session
                .borrow()
                .as_ref()
                .is_some_and(|session| session.document_pending(workspace.into(), resource.into()))
        }

        fn search(&self, query: String) -> Reply<Vec<SearchItem>> {
            let result = self
                .engine()
                .search(&query)
                .map_err(|error| describe(&error));
            answer(result.map(|hits| {
                hits.into_iter()
                    .map(|hit| SearchItem {
                        workspace: item(hit.workspace),
                        resource: item(hit.resource),
                        title: hit.title,
                        snippet: hit.snippet,
                        line: hit.line,
                    })
                    .collect()
            }))
        }

        fn create_workspace(&self, name: String) -> Reply<ItemId> {
            let result = self.engine().create_workspace(&name, now());
            self.changed();
            answer(result.map(item).map_err(|error| describe(&error)))
        }

        fn create_document(
            &self,
            workspace: ItemId,
            title: String,
            kind: String,
            parent: Option<ItemId>,
        ) -> Reply<ItemId> {
            let result = self.engine().create_document(
                workspace.into(),
                &title,
                &kind,
                parent.map(Into::into),
                now(),
            );
            self.changed();
            answer(result.map(item).map_err(|error| describe(&error)))
        }

        fn set_text(&self, workspace: ItemId, resource: ItemId, text: String) -> Reply<()> {
            #[cfg(not(test))]
            {
                let (tx, rx) = futures::channel::oneshot::channel();
                let job = super::SetTextJob {
                    workspace: workspace.into(),
                    resource: resource.into(),
                    text,
                    timestamp: now(),
                    waker: self.waker(),
                    reply: tx,
                };
                match self.set_text_worker.enqueue(job) {
                    Ok(()) => {
                        let on_change = self.on_change.clone();
                        Box::pin(async move {
                            let result = rx
                                .await
                                .map_err(|_| "local write worker stopped".to_owned())?;
                            match result {
                                Ok(changed) => {
                                    if changed {
                                        on_change();
                                    }
                                    Ok(())
                                }
                                Err(error) => Err(describe(&error)),
                            }
                        })
                    }
                    Err(job) => {
                        let result = self.engine().set_document_text(
                            job.workspace,
                            job.resource,
                            &job.text,
                            job.timestamp,
                        );
                        if matches!(result, Ok(true)) {
                            self.changed();
                        }
                        answer(result.map(|_| ()).map_err(|error| describe(&error)))
                    }
                }
            }
            #[cfg(test)]
            {
                let id = {
                    let mut q = self.test_set_text_queue.borrow_mut();
                    q.next_id = q.next_id.wrapping_add(1);
                    let id = q.next_id;
                    q.jobs.push_back(super::TestSetTextJob {
                        id,
                        workspace: workspace.into(),
                        resource: resource.into(),
                        text,
                        timestamp: now(),
                        waker: self.waker(),
                        result: None,
                    });
                    id
                };
                let queue = self.test_set_text_queue.clone();
                let engine = self.engine.clone();
                let on_change = self.on_change.clone();
                let mut yielded = false;
                Box::pin(std::future::poll_fn(move |cx| {
                    if !yielded {
                        yielded = true;
                        cx.waker().wake_by_ref();
                        return std::task::Poll::Pending;
                    }
                    let res = super::drain_test_writes(&queue, &engine, &on_change, Some(id))
                        .unwrap_or(Ok(()));
                    std::task::Poll::Ready(res)
                }))
            }
        }

        fn rename(&self, workspace: ItemId, resource: ItemId, title: String) -> Reply<()> {
            let result =
                self.engine()
                    .rename_document(workspace.into(), resource.into(), &title, now());
            self.changed();
            answer(result.map_err(|error| describe(&error)))
        }

        fn move_item(
            &self,
            workspace: ItemId,
            resource: ItemId,
            parent: Option<ItemId>,
        ) -> Reply<()> {
            let result = self.engine().move_document(
                workspace.into(),
                resource.into(),
                parent.map(Into::into),
                now(),
            );
            self.changed();
            answer(result.map_err(|error| describe(&error)))
        }

        fn trash(&self, workspace: ItemId, resource: ItemId) -> Reply<()> {
            let result = self
                .engine()
                .trash_document(workspace.into(), resource.into(), now());
            self.changed();
            answer(result.map_err(|error| describe(&error)))
        }

        fn restore(&self, workspace: ItemId, resource: ItemId) -> Reply<()> {
            let result = self
                .engine()
                .restore_document(workspace.into(), resource.into(), now());
            self.changed();
            answer(result.map_err(|error| describe(&error)))
        }

        fn forks(&self) -> Reply<Vec<crate::shared::forks::ForkItem>> {
            use crate::shared::forks::{ForkEvidence, ForkItem, ForkScope};
            use refmd_engine::{ForkEvidence as Evidence, Scope};
            let engine = self.engine();
            let own = engine.account().ok().flatten();
            let forks = engine.forks().map_err(|error| describe(&error));
            drop(engine);
            answer(forks.map(|forks| {
                forks
                    .into_iter()
                    .map(|fork| ForkItem {
                        scope: match fork.scope {
                            Scope::Workspace(workspace) => ForkScope::Workspace(workspace.into()),
                            Scope::Account(account) => ForkScope::Account {
                                account: account.into(),
                                own: Some(account) == own,
                            },
                        },
                        evidence: match fork.evidence {
                            Evidence::SecondEntry { sequence } => {
                                ForkEvidence::SecondEntry(sequence)
                            }
                            Evidence::OtherHistory { sequence } => {
                                ForkEvidence::OtherHistory(sequence)
                            }
                            Evidence::ConflictingObject => ForkEvidence::ConflictingObject,
                            Evidence::SecondRecord { sequence } => {
                                ForkEvidence::SecondRecord(sequence)
                            }
                        },
                    })
                    .collect()
            }))
        }

        fn dismiss_fork(&self, scope: crate::shared::forks::ForkScope) -> Reply<()> {
            use crate::shared::forks::ForkScope;
            let scope = match scope {
                ForkScope::Workspace(workspace) => refmd_engine::Scope::Workspace(workspace.into()),
                ForkScope::Account { account, .. } => refmd_engine::Scope::Account(account.into()),
            };
            let result = self.engine().dismiss_fork(scope);
            // What the fork held back is sent now.
            self.changed();
            answer(result.map_err(|error| describe(&error)))
        }

        fn federation_warnings(&self) -> Reply<Vec<crate::shared::forks::FederationWarningItem>> {
            use crate::shared::forks::FederationWarningItem;
            let result = self
                .engine()
                .all_eclipse_warnings()
                .map_err(|error| describe(&error));
            answer(result.map(|warnings| {
                warnings
                    .into_iter()
                    .map(|w| FederationWarningItem {
                        workspace: w.workspace.into(),
                        warning_kind: w.warning_kind,
                        detail: w.detail,
                        recorded_at: w.recorded_at,
                    })
                    .collect()
            }))
        }

        fn dismiss_federation_warning(&self, workspace: ItemId, warning_kind: &str) -> Reply<()> {
            let result = self
                .engine()
                .clear_eclipse_warning(workspace.into(), warning_kind);
            answer(result.map_err(|error| describe(&error)))
        }

        fn take_events(&self) -> Option<futures::stream::LocalBoxStream<'static, BackendEvent>> {
            let events = self.take_session_events()?;
            let connected = self.connected.clone();
            Some(
                stream::unfold(events, |mut events| async move {
                    let event = events.recv().await?;
                    Some((event, events))
                })
                .inspect(move |event| {
                    if let SessionEvent::Status(status) = event {
                        connected.set(matches!(status, SyncStatus::Online));
                    }
                })
                .filter_map(|event| ready(translate(event)))
                .boxed_local(),
            )
        }

        /// Device settings live in the account's encrypted database.
        fn setting(&self, name: &str) -> Reply<Option<String>> {
            self.flush_pending_writes();
            let value = self
                .engine
                .lock()
                .ok()
                .and_then(|engine| engine.device_setting(&format!("ui.{name}")).ok().flatten())
                .and_then(|bytes| String::from_utf8(bytes).ok());
            Box::pin(ready(Ok(value)))
        }

        fn set_setting(&self, name: &str, value: String) -> Reply<()> {
            self.flush_pending_writes();
            let result = match self.engine.lock() {
                Ok(mut engine) => {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|elapsed| elapsed.as_millis() as u64)
                        .unwrap_or(0);
                    engine
                        .set_ui_setting(name, &value, now)
                        .map(|queued| {
                            if queued && let Some(wake) = self.waker() {
                                wake();
                            }
                        })
                        .map_err(|error| error.to_string())
                }
                Err(_) => Err("The local database is unavailable.".to_owned()),
            };
            Box::pin(ready(result))
        }

        fn workspace_plugins(&self, workspace: ItemId) -> Reply<Option<String>> {
            self.flush_pending_writes();
            let value = self.engine.lock().ok().and_then(|engine| {
                engine
                    .plugin_data(
                        workspace.into(),
                        refmd_engine::plugins::DataPlace::Workspace,
                        crate::shared::plugins::WORKSPACE_PLUGINS_KEY,
                    )
                    .ok()
                    .flatten()
            });
            Box::pin(ready(Ok(value)))
        }

        fn set_workspace_plugins(&self, workspace: ItemId, value: String) -> Reply<()> {
            self.flush_pending_writes();
            let result = match self.engine.lock() {
                Ok(mut engine) => engine
                    .set_plugin_data(
                        workspace.into(),
                        refmd_engine::plugins::DataPlace::Workspace,
                        crate::shared::plugins::WORKSPACE_PLUGINS_KEY,
                        Some(&value),
                        now(),
                    )
                    .map_err(|error| error.to_string()),
                Err(_) => Err("The local database is unavailable.".to_owned()),
            };
            if result.is_ok() {
                self.changed();
            }
            Box::pin(ready(result))
        }

        fn open_presence(&self, workspace: ItemId, resource: ItemId) {
            if let Some(session) = self.session.borrow().as_ref() {
                session.presence().open(workspace.into(), resource.into());
            }
        }

        fn send_presence(&self, workspace: ItemId, resource: ItemId, anchor: usize, head: usize) {
            if let Some(session) = self.session.borrow().as_ref() {
                session
                    .presence()
                    .update(workspace.into(), resource.into(), anchor, head);
            }
        }

        fn send_view_presence(
            &self,
            workspace: ItemId,
            resource: ItemId,
            plugin: String,
            view: String,
            state: Option<String>,
        ) {
            if let Some(session) = self.session.borrow().as_ref() {
                session.presence().send_view_presence(
                    workspace.into(),
                    resource.into(),
                    plugin,
                    view,
                    state,
                );
            }
        }

        fn close_presence(&self, workspace: ItemId, resource: ItemId) {
            if let Some(session) = self.session.borrow().as_ref() {
                session.presence().close(workspace.into(), resource.into());
            }
        }

        fn connected(&self) -> bool {
            self.connected.get()
        }

        fn plugin_host(&self) -> Option<crate::shared::plugins::Host> {
            Some(self.plugins())
        }

        fn attach_bytes(
            &self,
            workspace: ItemId,
            resource: ItemId,
            name: String,
            data: Vec<u8>,
        ) -> Reply<(ItemId, String)> {
            let result = self
                .engine()
                .add_named_attachment(
                    refmd_engine::Id::from(workspace),
                    refmd_engine::Id::from(resource),
                    &name,
                    &data,
                    now(),
                )
                .map(|(id, path)| (ItemId::from(id), path))
                .map_err(|error| error.to_string());
            if result.is_ok() {
                self.changed();
            }
            Box::pin(ready(result))
        }

        fn document_attachments(
            &self,
            workspace: ItemId,
            resource: ItemId,
        ) -> Reply<std::collections::BTreeMap<String, ItemId>> {
            let result = self
                .engine()
                .document_attachments(
                    refmd_engine::Id::from(workspace),
                    refmd_engine::Id::from(resource),
                )
                .map(|map| map.into_iter().map(|(k, v)| (k, ItemId::from(v))).collect())
                .map_err(|error| describe(&error));
            Box::pin(ready(result))
        }

        fn changed_locally(&self) {
            self.changed();
        }

        fn take_presence(
            &self,
        ) -> Option<futures::stream::LocalBoxStream<'static, crate::shared::PresenceUpdate>>
        {
            let events = self.session.borrow().as_ref()?.presence().take_events()?;
            Some(
                stream::unfold(events, |mut events| async move {
                    let event = events.recv().await?;
                    Some((event, events))
                })
                .map(|event| crate::shared::PresenceUpdate {
                    workspace: item(event.workspace),
                    resource: item(event.resource),
                    device: event
                        .peer
                        .device
                        .0
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect(),
                    person: super::person(event.peer.sender),
                    anchor: event.peer.anchor,
                    head: event.peer.head,
                    view_presence: event.peer.view_presence.map(|vp| {
                        crate::shared::model::ViewPresenceUpdate {
                            plugin: vp.plugin,
                            view: vp.view,
                            peer_name: vp.peer_name,
                            state: vp.state,
                        }
                    }),
                })
                .boxed_local(),
            )
        }
    }

    /// A session event as the shared interface sees it.
    pub(crate) fn translate(event: SessionEvent) -> Option<BackendEvent> {
        Some(match event {
            SessionEvent::Status(status) => BackendEvent::Status(match status {
                SyncStatus::Connecting => Status::Connecting,
                SyncStatus::Online => Status::Online,
                SyncStatus::Offline(reason) => Status::Offline(reason),
                SyncStatus::SignedOut => Status::SignedOut,
                SyncStatus::Revoked => Status::Revoked,
            }),
            SessionEvent::Changed(changes) => BackendEvent::Changed {
                workspaces: changes.workspaces.iter().copied().map(item).collect(),
                documents: changes
                    .documents
                    .iter()
                    .map(|(workspace, resource)| (item(*workspace), item(*resource)))
                    .collect(),
                account: changes.account_messages || !changes.accounts.is_empty(),
            },
            SessionEvent::Warning(message) => BackendEvent::Warning(message),
            SessionEvent::Rejected(reason) => BackendEvent::Rejected(reason),
            SessionEvent::InvitationAccepted(invitation) => BackendEvent::InvitationAccepted {
                email: invitation.email,
                account: item(invitation.account),
                workspace: item(invitation.workspace),
            },
            SessionEvent::EnrollmentPrompts(prompts) => BackendEvent::EnrollmentPrompts(
                prompts
                    .into_iter()
                    .map(|prompt| crate::shared::model::EnrollmentPromptItem {
                        request: {
                            use base64ct::{Base64UrlUnpadded, Encoding};
                            Base64UrlUnpadded::encode_string(&prompt.request.0)
                        },
                        description: prompt.description,
                        stored: prompt.stored,
                        emoji: prompt.emoji,
                    })
                    .collect(),
            ),
            SessionEvent::CaughtUp => BackendEvent::CaughtUp,
            SessionEvent::Enrollment(_) | SessionEvent::DevicesOnline(_) => return None,
        })
    }
}

/// Whose caret a presence message from the engine is.
fn person(sender: refmd_engine::presence::Sender) -> crate::shared::model::Person {
    use crate::shared::model::Person;
    use refmd_engine::presence::Sender;
    match sender {
        Sender::OwnDevice => Person::OwnDevice,
        Sender::Member { account, email } => Person::Member {
            account: account.into(),
            email,
        },
        Sender::Guest { name } => Person::Guest { name },
        Sender::StatedMember { account, name } => Person::StatedMember {
            account: account.into(),
            name,
        },
    }
}

#[cfg(test)]
mod presence_tests {
    use refmd_engine::Id;
    use refmd_engine::presence::Sender;

    use super::person;
    use crate::shared::model::Person;

    #[test]
    fn the_engine_s_senders_become_people() {
        assert_eq!(person(Sender::OwnDevice), Person::OwnDevice);
        assert_eq!(
            person(Sender::Member {
                account: Id([4; 16]),
                email: Some("bob@example.com".into())
            }),
            Person::Member {
                account: crate::shared::ItemId([4; 16]),
                email: Some("bob@example.com".into())
            }
        );
        assert_eq!(
            person(Sender::Guest { name: None }),
            Person::Guest { name: None }
        );
    }
}
