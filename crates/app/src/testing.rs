//! Centralized, composable test doubles for `crates/app` unit and headless
//! UI tests.
//!
//! Provides reusable adapters at the core application seams:
//! - [`TestBackend`] (+ [`delegate_backend!`]) for [`Backend`]
//! - [`TestPluginHost`] and [`TestPluginStore`] for [`PluginHost`] / [`PluginStore`]
//! - [`TestNvimRuntime`] for [`NvimRuntime`]

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures::stream::{LocalBoxStream, StreamExt as _};
use gpui_kit::{App, Context, SharedString, Window};
use refmd_plugins::PluginError;
use refmd_plugins::capability::Capability;
use refmd_plugins::manifest::Manifest;
use serde_json::Value;

use crate::shared::backend::{Backend, Features, Reply};
use crate::shared::model::{
    BackendEvent, DocumentItem, ItemId, PresenceUpdate, SearchItem, WorkspaceItem,
};
use crate::shared::nvim::{NvimEvent, NvimRuntime};
use crate::shared::plugins::manager::PluginStore;
use crate::shared::plugins::{Host, Insertion, Opened, PluginHost, PluginInfo, PluginReply};
use crate::shared::workbench::{Hooks, Workbench};

/// A future that yields `Poll::Pending` once before resolving, simulating
/// asynchronous worker/IPC replies in single-threaded headless tests.
pub struct YieldOnce(bool);

impl YieldOnce {
    pub fn new() -> Self {
        Self(false)
    }
}

impl Future for YieldOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        if self.0 {
            Poll::Ready(())
        } else {
            self.0 = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

/// Returns a [`Reply`] that yields once before resolving with `result`.
pub fn later<T: 'static>(result: Result<T, String>) -> Reply<T> {
    Box::pin(async move {
        YieldOnce::new().await;
        result
    })
}

/// Builds a standard editable personal [`WorkspaceItem`] for tests.
pub fn workspace_item(workspace: ItemId, name: impl Into<String>) -> WorkspaceItem {
    WorkspaceItem {
        workspace,
        name: Some(name.into()),
        pending: false,
        can_edit: true,
        personal: true,
        permissions: refmd_model::Permission::bits_of(&refmd_model::Permission::ALL),
        owned_by_other: false,
        owner_name: None,
    }
}

/// Builds a standard Markdown [`DocumentItem`] for tests.
pub fn document_item(resource: ItemId, title: impl Into<String>) -> DocumentItem {
    DocumentItem {
        resource,
        title: title.into(),
        kind: refmd_model::KIND_MARKDOWN.into(),
        parent: None,
        trashed: None,
    }
}

/// Event and presence channel senders paired with a [`TestBackend`].
pub struct BackendSenders {
    pub events: UnboundedSender<BackendEvent>,
    pub presence: UnboundedSender<PresenceUpdate>,
}

type WorkspacesHook = Rc<dyn Fn() -> Reply<Vec<WorkspaceItem>>>;
type DocumentsHook = Rc<dyn Fn(ItemId) -> Reply<Vec<DocumentItem>>>;
type DocumentTextHook = Rc<dyn Fn(ItemId, ItemId) -> Reply<String>>;
type SearchHook = Rc<dyn Fn(String) -> Reply<Vec<SearchItem>>>;
type SettingHook = Rc<dyn Fn(&str) -> Reply<Option<String>>>;
type SetSettingHook = Rc<dyn Fn(&str, String) -> Reply<()>>;
type SetTextHook = Rc<dyn Fn(ItemId, ItemId, String) -> Reply<()>>;
pub type SentViewPresenceRecord = (ItemId, String, String, Option<String>);

type RenameHook = Rc<dyn Fn(ItemId, ItemId, String) -> Reply<()>>;

/// Configurable in-memory [`Backend`] test adapter.
///
/// Supports immediate or deferred (`async_replies`) resolution, workspace and
/// document CRUD, settings, attachments, presence recording, event streams,
/// plugin hosts, and per-method closure hooks for tests that gate async
/// responses on channels.
pub struct TestBackend {
    pub label: RefCell<SharedString>,
    pub features: Cell<Features>,
    pub async_replies: Cell<bool>,
    pub workspaces: RefCell<Vec<WorkspaceItem>>,
    pub documents: RefCell<BTreeMap<ItemId, Vec<DocumentItem>>>,
    pub texts: RefCell<BTreeMap<(ItemId, ItemId), String>>,
    pub attachments: RefCell<BTreeMap<(ItemId, ItemId), BTreeMap<String, ItemId>>>,
    pub settings: RefCell<BTreeMap<String, String>>,
    pub setting_writes: RefCell<Vec<(String, String)>>,
    pub unindexed: Cell<u64>,
    pub pending: RefCell<BTreeSet<(ItemId, ItemId)>>,
    pub save_count: Cell<usize>,
    pub opened_presence: RefCell<Vec<ItemId>>,
    pub sent_presence: RefCell<Vec<(ItemId, usize, usize)>>,
    pub sent_view_presence: RefCell<Vec<SentViewPresenceRecord>>,
    pub plugin_host: RefCell<Option<Host>>,
    events: RefCell<Option<UnboundedReceiver<BackendEvent>>>,
    presence: RefCell<Option<UnboundedReceiver<PresenceUpdate>>>,
    next_id: Cell<u8>,
    on_workspaces: RefCell<Option<WorkspacesHook>>,
    on_documents: RefCell<Option<DocumentsHook>>,
    on_document_text: RefCell<Option<DocumentTextHook>>,
    on_search: RefCell<Option<SearchHook>>,
    on_setting: RefCell<Option<SettingHook>>,
    on_set_setting: RefCell<Option<SetSettingHook>>,
    on_set_text: RefCell<Option<SetTextHook>>,
    on_rename: RefCell<Option<RenameHook>>,
}

impl TestBackend {
    pub fn new() -> Rc<Self> {
        Rc::new(Self {
            label: RefCell::new("refmd.example".into()),
            features: Cell::new(Features::default()),
            async_replies: Cell::new(false),
            workspaces: RefCell::new(Vec::new()),
            documents: RefCell::new(BTreeMap::new()),
            texts: RefCell::new(BTreeMap::new()),
            attachments: RefCell::new(BTreeMap::new()),
            settings: RefCell::new(BTreeMap::new()),
            setting_writes: RefCell::new(Vec::new()),
            unindexed: Cell::new(0),
            pending: RefCell::new(BTreeSet::new()),
            save_count: Cell::new(0),
            opened_presence: RefCell::new(Vec::new()),
            sent_presence: RefCell::new(Vec::new()),
            sent_view_presence: RefCell::new(Vec::new()),
            plugin_host: RefCell::new(None),
            events: RefCell::new(None),
            presence: RefCell::new(None),
            next_id: Cell::new(10),
            on_workspaces: RefCell::new(None),
            on_documents: RefCell::new(None),
            on_document_text: RefCell::new(None),
            on_search: RefCell::new(None),
            on_setting: RefCell::new(None),
            on_set_setting: RefCell::new(None),
            on_set_text: RefCell::new(None),
            on_rename: RefCell::new(None),
        })
    }

    /// Creates a [`TestBackend`] with event and presence channels wired.
    pub fn with_streams() -> (Rc<Self>, BackendSenders) {
        let backend = Self::new();
        let senders = backend.reset_streams();
        (backend, senders)
    }

    pub fn set_label(&self, label: impl Into<SharedString>) -> &Self {
        *self.label.borrow_mut() = label.into();
        self
    }

    pub fn set_async_replies(&self, async_replies: bool) -> &Self {
        self.async_replies.set(async_replies);
        self
    }

    pub fn add_workspace(&self, item: WorkspaceItem) -> &Self {
        self.workspaces.borrow_mut().push(item);
        self
    }

    pub fn add_document(
        &self,
        workspace: ItemId,
        doc: DocumentItem,
        text: impl Into<String>,
    ) -> &Self {
        let resource = doc.resource;
        self.documents
            .borrow_mut()
            .entry(workspace)
            .or_default()
            .push(doc);
        self.texts
            .borrow_mut()
            .insert((workspace, resource), text.into());
        self
    }

    pub fn set_document_text(&self, workspace: ItemId, resource: ItemId, text: impl Into<String>) {
        self.texts
            .borrow_mut()
            .insert((workspace, resource), text.into());
    }

    pub fn document_text_sync(&self, workspace: ItemId, resource: ItemId) -> String {
        self.texts
            .borrow()
            .get(&(workspace, resource))
            .cloned()
            .unwrap_or_default()
    }

    pub fn text_by_resource(&self, resource: ItemId) -> String {
        self.texts
            .borrow()
            .iter()
            .find(|((_, r), _)| *r == resource)
            .map(|(_, t)| t.clone())
            .unwrap_or_default()
    }

    pub fn set_plugin_host(&self, host: Host) -> &Self {
        *self.plugin_host.borrow_mut() = Some(host);
        self
    }

    pub fn reset_streams(&self) -> BackendSenders {
        let (events, event_rx) = unbounded();
        let (presence, presence_rx) = unbounded();
        *self.events.borrow_mut() = Some(event_rx);
        *self.presence.borrow_mut() = Some(presence_rx);
        BackendSenders { events, presence }
    }

    pub fn on_workspaces(&self, f: impl Fn() -> Reply<Vec<WorkspaceItem>> + 'static) {
        *self.on_workspaces.borrow_mut() = Some(Rc::new(f));
    }

    pub fn on_documents(&self, f: impl Fn(ItemId) -> Reply<Vec<DocumentItem>> + 'static) {
        *self.on_documents.borrow_mut() = Some(Rc::new(f));
    }

    pub fn on_document_text(&self, f: impl Fn(ItemId, ItemId) -> Reply<String> + 'static) {
        *self.on_document_text.borrow_mut() = Some(Rc::new(f));
    }

    pub fn on_search(&self, f: impl Fn(String) -> Reply<Vec<SearchItem>> + 'static) {
        *self.on_search.borrow_mut() = Some(Rc::new(f));
    }

    pub fn on_setting(&self, f: impl Fn(&str) -> Reply<Option<String>> + 'static) {
        *self.on_setting.borrow_mut() = Some(Rc::new(f));
    }

    pub fn on_set_setting(&self, f: impl Fn(&str, String) -> Reply<()> + 'static) {
        *self.on_set_setting.borrow_mut() = Some(Rc::new(f));
    }

    pub fn on_set_text(&self, f: impl Fn(ItemId, ItemId, String) -> Reply<()> + 'static) {
        *self.on_set_text.borrow_mut() = Some(Rc::new(f));
    }

    pub fn on_rename(&self, f: impl Fn(ItemId, ItemId, String) -> Reply<()> + 'static) {
        *self.on_rename.borrow_mut() = Some(Rc::new(f));
    }

    pub fn next_id(&self) -> ItemId {
        let next = self.next_id.get().wrapping_add(1);
        self.next_id.set(next);
        ItemId([next; 16])
    }

    fn reply<T: 'static>(&self, result: Result<T, String>) -> Reply<T> {
        if self.async_replies.get() {
            later(result)
        } else {
            Box::pin(futures::future::ready(result))
        }
    }
}

impl Backend for TestBackend {
    fn label(&self) -> SharedString {
        self.label.borrow().clone()
    }

    fn features(&self) -> Features {
        self.features.get()
    }

    fn workspaces(&self) -> Reply<Vec<WorkspaceItem>> {
        if let Some(hook) = self.on_workspaces.borrow().as_ref() {
            return hook();
        }
        self.reply(Ok(self.workspaces.borrow().clone()))
    }

    fn documents(&self, workspace: ItemId) -> Reply<Vec<DocumentItem>> {
        if let Some(hook) = self.on_documents.borrow().as_ref() {
            return hook(workspace);
        }
        let docs = self
            .documents
            .borrow()
            .get(&workspace)
            .cloned()
            .unwrap_or_default();
        self.reply(Ok(docs))
    }

    fn document_text(&self, workspace: ItemId, resource: ItemId) -> Reply<String> {
        if let Some(hook) = self.on_document_text.borrow().as_ref() {
            return hook(workspace, resource);
        }
        let text = self
            .texts
            .borrow()
            .get(&(workspace, resource))
            .cloned()
            .unwrap_or_default();
        self.reply(Ok(text))
    }

    fn document_attachments(
        &self,
        workspace: ItemId,
        resource: ItemId,
    ) -> Reply<BTreeMap<String, ItemId>> {
        let map = self
            .attachments
            .borrow()
            .get(&(workspace, resource))
            .cloned()
            .unwrap_or_default();
        self.reply(Ok(map))
    }

    fn unindexed_documents(&self) -> u64 {
        self.unindexed.get()
    }

    fn document_pending(&self, workspace: ItemId, resource: ItemId) -> bool {
        self.pending.borrow().contains(&(workspace, resource))
    }

    fn search(&self, query: String) -> Reply<Vec<SearchItem>> {
        if let Some(hook) = self.on_search.borrow().as_ref() {
            return hook(query);
        }
        let texts = self.texts.borrow();
        let documents = self.documents.borrow();
        let hits = texts
            .iter()
            .filter(|(_, text)| !query.is_empty() && text.contains(&query))
            .filter_map(|((workspace, resource), _)| {
                let title = documents
                    .get(workspace)?
                    .iter()
                    .find(|d| d.resource == *resource)?
                    .title
                    .clone();
                Some(SearchItem {
                    workspace: *workspace,
                    resource: *resource,
                    title,
                    snippet: None,
                    line: None,
                })
            })
            .collect();
        self.reply(Ok(hits))
    }

    fn create_workspace(&self, name: String) -> Reply<ItemId> {
        let id = self.next_id();
        self.workspaces.borrow_mut().push(workspace_item(id, name));
        self.reply(Ok(id))
    }

    fn create_document(
        &self,
        workspace: ItemId,
        title: String,
        kind: String,
        parent: Option<ItemId>,
    ) -> Reply<ItemId> {
        let id = self.next_id();
        self.documents
            .borrow_mut()
            .entry(workspace)
            .or_default()
            .push(DocumentItem {
                resource: id,
                title,
                kind,
                parent,
                trashed: None,
            });
        self.reply(Ok(id))
    }

    fn set_text(&self, workspace: ItemId, resource: ItemId, text: String) -> Reply<()> {
        if let Some(hook) = self.on_set_text.borrow().as_ref() {
            return hook(workspace, resource, text);
        }
        self.save_count.set(self.save_count.get() + 1);
        self.texts.borrow_mut().insert((workspace, resource), text);
        self.reply(Ok(()))
    }

    fn rename(&self, workspace: ItemId, resource: ItemId, title: String) -> Reply<()> {
        if let Some(hook) = self.on_rename.borrow().as_ref() {
            return hook(workspace, resource, title);
        }
        let mut docs = self.documents.borrow_mut();
        let doc = docs
            .get_mut(&workspace)
            .and_then(|list| list.iter_mut().find(|d| d.resource == resource));
        match doc {
            Some(doc) => {
                doc.title = title;
                self.reply(Ok(()))
            }
            None => self.reply(Err("No such document.".to_owned())),
        }
    }

    fn take_events(&self) -> Option<LocalBoxStream<'static, BackendEvent>> {
        self.events.borrow_mut().take().map(|rx| rx.boxed_local())
    }

    fn setting(&self, name: &str) -> Reply<Option<String>> {
        if let Some(hook) = self.on_setting.borrow().as_ref() {
            return hook(name);
        }
        self.reply(Ok(self.settings.borrow().get(name).cloned()))
    }

    fn set_setting(&self, name: &str, value: String) -> Reply<()> {
        if let Some(hook) = self.on_set_setting.borrow().as_ref() {
            return hook(name, value);
        }
        self.setting_writes
            .borrow_mut()
            .push((name.to_owned(), value.clone()));
        self.settings.borrow_mut().insert(name.to_owned(), value);
        self.reply(Ok(()))
    }

    fn open_presence(&self, _: ItemId, resource: ItemId) {
        self.opened_presence.borrow_mut().push(resource);
    }

    fn send_presence(&self, _: ItemId, resource: ItemId, anchor: usize, head: usize) {
        self.sent_presence
            .borrow_mut()
            .push((resource, anchor, head));
    }

    fn send_view_presence(
        &self,
        _: ItemId,
        resource: ItemId,
        plugin: String,
        view: String,
        state: Option<String>,
    ) {
        self.sent_view_presence
            .borrow_mut()
            .push((resource, plugin, view, state));
    }

    fn take_presence(&self) -> Option<LocalBoxStream<'static, PresenceUpdate>> {
        self.presence.borrow_mut().take().map(|rx| rx.boxed_local())
    }

    fn plugin_host(&self) -> Option<Host> {
        self.plugin_host.borrow().clone()
    }
}

impl crate::shared::manage::Manage for TestBackend {}

impl crate::shared::comments::Comments for TestBackend {}

impl Hooks for TestBackend {
    type Extra = ();

    fn extra(_: &mut Window, _: &mut Context<Workbench<Self>>) {}
}

/// Delegates `Backend` for a thin newtype wrapper around `Rc<TestBackend>`,
/// allowing tests to attach custom `Hooks`, `Manage`, `Transfer`, `References`,
/// or `Audit` implementations without duplicating `impl Backend`.
macro_rules! delegate_backend {
    ($wrapper:ty, $field:ident) => {
        impl crate::shared::Backend for $wrapper {
            fn label(&self) -> gpui_kit::SharedString {
                self.$field.label()
            }
            fn features(&self) -> crate::shared::Features {
                self.$field.features()
            }
            fn workspaces(&self) -> crate::shared::Reply<Vec<crate::shared::WorkspaceItem>> {
                self.$field.workspaces()
            }
            fn documents(
                &self,
                workspace: crate::shared::ItemId,
            ) -> crate::shared::Reply<Vec<crate::shared::DocumentItem>> {
                self.$field.documents(workspace)
            }
            fn document_text(
                &self,
                workspace: crate::shared::ItemId,
                resource: crate::shared::ItemId,
            ) -> crate::shared::Reply<String> {
                self.$field.document_text(workspace, resource)
            }
            fn document_attachments(
                &self,
                workspace: crate::shared::ItemId,
                resource: crate::shared::ItemId,
            ) -> crate::shared::Reply<std::collections::BTreeMap<String, crate::shared::ItemId>>
            {
                self.$field.document_attachments(workspace, resource)
            }
            fn unindexed_documents(&self) -> u64 {
                self.$field.unindexed_documents()
            }
            fn document_pending(
                &self,
                workspace: crate::shared::ItemId,
                resource: crate::shared::ItemId,
            ) -> bool {
                self.$field.document_pending(workspace, resource)
            }
            fn search(
                &self,
                query: String,
            ) -> crate::shared::Reply<Vec<crate::shared::SearchItem>> {
                self.$field.search(query)
            }
            fn create_workspace(
                &self,
                name: String,
            ) -> crate::shared::Reply<crate::shared::ItemId> {
                self.$field.create_workspace(name)
            }
            fn create_document(
                &self,
                workspace: crate::shared::ItemId,
                title: String,
                kind: String,
                parent: Option<crate::shared::ItemId>,
            ) -> crate::shared::Reply<crate::shared::ItemId> {
                self.$field.create_document(workspace, title, kind, parent)
            }
            fn set_text(
                &self,
                workspace: crate::shared::ItemId,
                resource: crate::shared::ItemId,
                text: String,
            ) -> crate::shared::Reply<()> {
                self.$field.set_text(workspace, resource, text)
            }
            fn rename(
                &self,
                workspace: crate::shared::ItemId,
                resource: crate::shared::ItemId,
                title: String,
            ) -> crate::shared::Reply<()> {
                self.$field.rename(workspace, resource, title)
            }
            fn take_events(
                &self,
            ) -> Option<futures::stream::LocalBoxStream<'static, crate::shared::BackendEvent>> {
                self.$field.take_events()
            }
            fn setting(&self, name: &str) -> crate::shared::Reply<Option<String>> {
                self.$field.setting(name)
            }
            fn set_setting(&self, name: &str, value: String) -> crate::shared::Reply<()> {
                self.$field.set_setting(name, value)
            }
            fn open_presence(
                &self,
                workspace: crate::shared::ItemId,
                resource: crate::shared::ItemId,
            ) {
                self.$field.open_presence(workspace, resource);
            }
            fn send_presence(
                &self,
                workspace: crate::shared::ItemId,
                resource: crate::shared::ItemId,
                anchor: usize,
                head: usize,
            ) {
                self.$field.send_presence(workspace, resource, anchor, head);
            }
            fn send_view_presence(
                &self,
                workspace: crate::shared::ItemId,
                resource: crate::shared::ItemId,
                plugin: String,
                view: String,
                state: Option<String>,
            ) {
                self.$field
                    .send_view_presence(workspace, resource, plugin, view, state);
            }
            fn take_presence(
                &self,
            ) -> Option<futures::stream::LocalBoxStream<'static, crate::shared::PresenceUpdate>>
            {
                self.$field.take_presence()
            }
            fn plugin_host(&self) -> Option<crate::shared::plugins::Host> {
                self.$field.plugin_host()
            }
        }
    };
}
pub(crate) use delegate_backend;

/// A recorded call to [`PluginHost::request`].
#[derive(Clone, Debug)]
pub struct RecordedPluginRequest {
    pub plugin: String,
    pub method: String,
    pub params: Value,
    pub documents: Vec<String>,
}

type PluginResponder = Box<dyn FnMut(&str, &str, Value, Vec<String>) -> PluginReply>;
type InstalledHook = Box<dyn Fn() -> Vec<PluginInfo>>;
type LoadedHook = Box<dyn Fn() -> bool>;
type ActiveWorkspaceHook = Box<dyn Fn(Option<String>, BTreeMap<String, bool>, bool)>;
type GrantHook = Box<dyn Fn(&str, Option<&str>, &[Capability]) -> Result<(), String>>;

/// Configurable in-memory [`PluginHost`] test adapter.
///
/// Replaces bespoke per-test `PluginHost` stubs with either:
/// - scripted sequential answers ([`TestPluginHost::push_answer`], [`TestPluginHost::push_error`]), or
/// - a custom closure responder ([`TestPluginHost::on_request`]).
pub struct TestPluginHost {
    pub installed: RefCell<Vec<PluginInfo>>,
    pub loaded: Cell<bool>,
    pub requests: RefCell<Vec<RecordedPluginRequest>>,
    answers: RefCell<VecDeque<Result<Value, PluginError>>>,
    responder: RefCell<Option<PluginResponder>>,
    on_installed: RefCell<Option<InstalledHook>>,
    on_is_loaded: RefCell<Option<LoadedHook>>,
    on_active_workspace: RefCell<Option<ActiveWorkspaceHook>>,
    on_grant: RefCell<Option<GrantHook>>,
    pub wrote: Cell<bool>,
    pub insertions: RefCell<Vec<Insertion>>,
    pub openings: RefCell<Vec<Opened>>,
}

impl TestPluginHost {
    /// Creates an empty [`TestPluginHost`] with no installed plugins that
    /// returns an error on any request.
    pub fn empty() -> Rc<Self> {
        let host = Rc::new(Self {
            installed: RefCell::new(Vec::new()),
            loaded: Cell::new(true),
            requests: RefCell::new(Vec::new()),
            answers: RefCell::new(VecDeque::new()),
            responder: RefCell::new(None),
            on_installed: RefCell::new(None),
            on_is_loaded: RefCell::new(None),
            on_active_workspace: RefCell::new(None),
            on_grant: RefCell::new(None),
            wrote: Cell::new(false),
            insertions: RefCell::new(Vec::new()),
            openings: RefCell::new(Vec::new()),
        });
        host.on_request(|_, _, _, _| {
            Box::pin(futures::future::ready(Err(PluginError::failed(
                "no plugins",
            ))))
        });
        host
    }

    /// Creates a [`TestPluginHost`] with a single enabled plugin from `manifest`.
    pub fn with_manifest(manifest: Manifest) -> Rc<Self> {
        let info = PluginInfo {
            id: manifest.id.clone(),
            manifest,
            enabled: true,
            personal_enabled: true,
            workspace_scoped: false,
            grants: Default::default(),
        };
        Rc::new(Self {
            installed: RefCell::new(vec![info]),
            loaded: Cell::new(true),
            requests: RefCell::new(Vec::new()),
            answers: RefCell::new(VecDeque::new()),
            responder: RefCell::new(None),
            on_installed: RefCell::new(None),
            on_is_loaded: RefCell::new(None),
            on_active_workspace: RefCell::new(None),
            on_grant: RefCell::new(None),
            wrote: Cell::new(false),
            insertions: RefCell::new(Vec::new()),
            openings: RefCell::new(Vec::new()),
        })
    }

    /// Creates a [`TestPluginHost`] with custom `installed` / `is_loaded` /
    /// `set_active_workspace` / `grant_capabilities` hooks.
    pub fn custom() -> Rc<Self> {
        Rc::new(Self {
            installed: RefCell::new(Vec::new()),
            loaded: Cell::new(true),
            requests: RefCell::new(Vec::new()),
            answers: RefCell::new(VecDeque::new()),
            responder: RefCell::new(None),
            on_installed: RefCell::new(None),
            on_is_loaded: RefCell::new(None),
            on_active_workspace: RefCell::new(None),
            on_grant: RefCell::new(None),
            wrote: Cell::new(false),
            insertions: RefCell::new(Vec::new()),
            openings: RefCell::new(Vec::new()),
        })
    }

    pub fn push_answer(&self, value: Value) -> &Self {
        self.answers.borrow_mut().push_back(Ok(value));
        self
    }

    pub fn push_error(&self, err: PluginError) -> &Self {
        self.answers.borrow_mut().push_back(Err(err));
        self
    }

    pub fn on_request(
        &self,
        f: impl FnMut(&str, &str, Value, Vec<String>) -> PluginReply + 'static,
    ) -> &Self {
        *self.responder.borrow_mut() = Some(Box::new(f));
        self
    }

    pub fn on_request_value(&self, mut f: impl FnMut(&str, &Value) -> Value + 'static) -> &Self {
        self.on_request(move |_, method, params, _| {
            let answer = f(method, &params);
            Box::pin(async move { Ok::<_, PluginError>(answer) })
        })
    }

    pub fn on_installed(&self, f: impl Fn() -> Vec<PluginInfo> + 'static) -> &Self {
        *self.on_installed.borrow_mut() = Some(Box::new(f));
        self
    }

    pub fn on_is_loaded(&self, f: impl Fn() -> bool + 'static) -> &Self {
        *self.on_is_loaded.borrow_mut() = Some(Box::new(f));
        self
    }

    pub fn on_active_workspace(
        &self,
        f: impl Fn(Option<String>, BTreeMap<String, bool>, bool) + 'static,
    ) -> &Self {
        *self.on_active_workspace.borrow_mut() = Some(Box::new(f));
        self
    }

    pub fn on_grant(
        &self,
        f: impl Fn(&str, Option<&str>, &[Capability]) -> Result<(), String> + 'static,
    ) -> &Self {
        *self.on_grant.borrow_mut() = Some(Box::new(f));
        self
    }

    /// Returns recorded `(method, params)` pairs.
    pub fn method_params(&self) -> Vec<(String, Value)> {
        self.requests
            .borrow()
            .iter()
            .map(|r| (r.method.clone(), r.params.clone()))
            .collect()
    }
}

impl PluginHost for TestPluginHost {
    fn installed(&self) -> Vec<PluginInfo> {
        if let Some(hook) = self.on_installed.borrow().as_ref() {
            return hook();
        }
        self.installed.borrow().clone()
    }

    fn is_loaded(&self) -> bool {
        if let Some(hook) = self.on_is_loaded.borrow().as_ref() {
            return hook();
        }
        self.loaded.get()
    }

    fn request(
        &self,
        plugin: &str,
        method: &str,
        params: Value,
        documents: Vec<String>,
        _: &App,
    ) -> PluginReply {
        self.requests.borrow_mut().push(RecordedPluginRequest {
            plugin: plugin.to_owned(),
            method: method.to_owned(),
            params: params.clone(),
            documents: documents.clone(),
        });
        if let Some(responder) = self.responder.borrow_mut().as_mut() {
            return responder(plugin, method, params, documents);
        }
        let mut answers = self.answers.borrow_mut();
        let answer = if answers.len() > 1 {
            answers.pop_front().unwrap()
        } else {
            answers.front().cloned().unwrap_or(Ok(Value::Null))
        };
        Box::pin(async move { answer })
    }

    fn take_wrote(&self) -> bool {
        self.wrote.replace(false)
    }

    fn take_insertions(&self) -> Vec<Insertion> {
        std::mem::take(&mut *self.insertions.borrow_mut())
    }

    fn take_openings(&self) -> Vec<Opened> {
        std::mem::take(&mut *self.openings.borrow_mut())
    }

    fn set_active_workspace(
        &self,
        workspace: Option<String>,
        plugins: BTreeMap<String, bool>,
        allows_personal_plugins: bool,
    ) {
        if let Some(hook) = self.on_active_workspace.borrow().as_ref() {
            hook(workspace, plugins, allows_personal_plugins);
        }
    }

    fn grant_capabilities(
        &self,
        plugin: &str,
        workspace: Option<&str>,
        capabilities: &[Capability],
    ) -> Result<(), String> {
        if let Some(hook) = self.on_grant.borrow().as_ref() {
            return hook(plugin, workspace, capabilities);
        }
        Ok(())
    }
}

/// No-op [`PluginStore`] adapter for tests that do not exercise persistence.
#[derive(Default)]
pub struct NoopPluginStore;

impl PluginStore for NoopPluginStore {
    fn write(&self, _: &str, _: Option<&[u8]>) {}
    fn delete_secrets(&self, _: &str) {}
    fn stop(&self, _: &str) {}
}

/// Composable [`NvimRuntime`] test adapter.
///
/// Works in two modes:
/// - [`TestNvimRuntime::mock`]: pure in-memory fake with event queue and input
///   recording.
/// - [`TestNvimRuntime::wrapping`]: delegates to a real runtime (such as
///   `DesktopNvim`) while driving `subscribe_wake` on GPUI's single-threaded
///   `TestScheduler` via [`TestNvimRuntime::wake`].
pub struct TestNvimRuntime {
    inner: Option<Rc<dyn NvimRuntime>>,
    ready: Cell<bool>,
    pub sent_inputs: RefCell<Vec<String>>,
    events: RefCell<Vec<NvimEvent>>,
    wakers: RefCell<Vec<UnboundedSender<()>>>,
}

impl TestNvimRuntime {
    /// Creates an in-memory mock [`NvimRuntime`] seeded with [`NvimEvent::Ready`].
    pub fn mock() -> Rc<Self> {
        Rc::new(Self {
            inner: None,
            ready: Cell::new(true),
            sent_inputs: RefCell::new(Vec::new()),
            events: RefCell::new(vec![NvimEvent::Ready]),
            wakers: RefCell::new(Vec::new()),
        })
    }

    /// Wraps an existing [`NvimRuntime`] (e.g. `DesktopNvim`) so tests can pump
    /// wake notifications on GPUI's deterministic `TestScheduler`.
    pub fn wrapping(inner: Rc<dyn NvimRuntime>) -> Rc<Self> {
        Rc::new(Self {
            inner: Some(inner),
            ready: Cell::new(false),
            sent_inputs: RefCell::new(Vec::new()),
            events: RefCell::new(Vec::new()),
            wakers: RefCell::new(Vec::new()),
        })
    }

    /// Pushes a synthetic [`NvimEvent`] (mock mode) and wakes subscribers.
    pub fn push_event(&self, event: NvimEvent) {
        self.events.borrow_mut().push(event);
        self.wake();
    }

    /// Signals all live `subscribe_wake` receivers.
    pub fn wake(&self) {
        self.wakers
            .borrow_mut()
            .retain(|tx| tx.unbounded_send(()).is_ok());
    }
}

impl NvimRuntime for TestNvimRuntime {
    fn is_ready(&self) -> bool {
        if let Some(inner) = &self.inner {
            inner.is_ready()
        } else {
            self.ready.get()
        }
    }

    fn send_input(&self, keys: &str) {
        self.sent_inputs.borrow_mut().push(keys.to_owned());
        if let Some(inner) = &self.inner {
            inner.send_input(keys);
        }
    }

    fn sync_text(&self, text: &str, cursor: Option<(usize, usize)>) {
        if let Some(inner) = &self.inner {
            inner.sync_text(text, cursor);
        }
    }

    fn switch_document(&self, doc_key: &str, text: &str, cursor: Option<(usize, usize)>) {
        if let Some(inner) = &self.inner {
            inner.switch_document(doc_key, text, cursor);
        }
    }

    fn sync_text_and_input(&self, text: &str, cursor: Option<(usize, usize)>, keys: &str) {
        if let Some(inner) = &self.inner {
            inner.sync_text_and_input(text, cursor, keys);
        } else {
            self.sync_text(text, cursor);
            self.send_input(keys);
        }
    }

    fn set_cursor(&self, line: usize, col: usize) {
        if let Some(inner) = &self.inner {
            inner.set_cursor(line, col);
        }
    }

    fn set_clipboard(&self, text: &str, keys: Option<&str>) {
        if let Some(inner) = &self.inner {
            inner.set_clipboard(text, keys);
        }
    }

    fn respond_display_motion(&self, msgid: u64, target: Option<(usize, usize)>) {
        if let Some(inner) = &self.inner {
            inner.respond_display_motion(msgid, target);
        }
    }

    fn set_viewport(&self, cols: u64, rows: u64, has_display_lines: bool) {
        if let Some(inner) = &self.inner {
            inner.set_viewport(cols, rows, has_display_lines);
        }
    }

    fn drain_events(&self) -> Vec<NvimEvent> {
        if let Some(inner) = &self.inner {
            inner.drain_events()
        } else {
            self.events.borrow_mut().drain(..).collect()
        }
    }

    fn subscribe_wake(&self) -> UnboundedReceiver<()> {
        let (tx, rx) = unbounded();
        if self.inner.is_some() || !self.events.borrow().is_empty() {
            let _ = tx.unbounded_send(());
        }
        self.wakers.borrow_mut().push(tx);
        rx
    }
}
