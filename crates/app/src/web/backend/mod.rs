//! The web client's answers to the shared interface: each request goes to
//! the engine worker as a message, and the worker's reports become the
//! interface's events.
//!
//! The transport is a trait so that the shared interface can be tested
//! against this backend on native targets, with a worker held in memory.

use std::cell::RefCell;
use std::rc::Rc;

use futures::channel::mpsc;
use futures::future::LocalBoxFuture;
use futures::stream::StreamExt as _;
use gpui_kit::SharedString;
use refmd_model::{Call, Reply as Answer, WorkerMessage};

use crate::shared::{Backend, BackendEvent, ItemId, PresenceUpdate, Reply, Status};

/// Delivers requests to the engine worker and returns its answers.
pub trait Transport: 'static {
    fn call(&self, call: Call) -> LocalBoxFuture<'static, Result<Answer, String>>;
}

/// The backend of the web client's shared interface.
pub struct WebBackend<T: Transport> {
    transport: Rc<T>,
    label: SharedString,
    sender: mpsc::UnboundedSender<BackendEvent>,
    events: RefCell<Option<mpsc::UnboundedReceiver<BackendEvent>>>,
    presence_sender: mpsc::UnboundedSender<PresenceUpdate>,
    presence: RefCell<Option<mpsc::UnboundedReceiver<PresenceUpdate>>>,
    language: std::cell::Cell<Option<LanguageStore>>,
    /// Whether the worker last reported that it is online.
    connected: std::cell::Cell<bool>,
    /// The client's plugins, and the renderings of its renderer plugins.
    plugins: RefCell<Option<crate::shared::plugins::Host>>,
    renderer: RefCell<Option<std::sync::Arc<dyn crate::shared::preview::BlockRenderer>>>,
    /// How the client adds a passkey to the account, if it can.
    passkeys: std::cell::Cell<Option<AddPasskey>>,
    /// Documents the worker last said it was still fetching.
    pending: Rc<RefCell<std::collections::BTreeSet<(ItemId, ItemId)>>>,
    /// How many documents the worker last said wait to be indexed.
    unindexed: Rc<std::cell::Cell<u64>>,
    /// The attached images of each workspace the preview has drawn.
    images: RefCell<std::collections::HashMap<ItemId, std::sync::Arc<WebImages>>>,
    /// The plugins sheet's view of the client's plugins.
    plugin_admin: RefCell<Option<Rc<dyn crate::shared::plugins::panel::PluginAdmin>>>,
    /// When opened from a share link, the guest's state; `None` for an account.
    guest: Rc<RefCell<Option<refmd_model::Guest>>>,
    /// Progress channel for the active import, if any.
    import_progress: RefCell<Option<crate::shared::transfer::ImportProgressSink>>,
    /// Platform notifications recorded during native tests.
    #[cfg(test)]
    platform_notifications: RefCell<Vec<(String, String)>>,
    /// Lazily started Web Git transport worker (zero-knowledge relay).
    #[cfg(target_arch = "wasm32")]
    git_relay: crate::web::git_sync::SharedGitRelay,
}

/// How a client adds a passkey to the account.
pub type AddPasskey = fn() -> Reply<()>;

thread_local! {
    /// The languages of fenced blocks the renderer plugins draw.
    static RENDERED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// How the client keeps the user's choice of the interface's language.
#[derive(Clone, Copy)]
pub struct LanguageStore {
    /// The language the user chose, if any.
    pub chosen: fn() -> Option<crate::i18n::Language>,
    /// Records and applies a choice made locally, `None` following the browser.
    pub choose: fn(Option<crate::i18n::Language>, &mut gpui_kit::App),
    /// Records and applies a choice synchronized from another device without
    /// re-triggering outbound sync.
    pub apply_synced: fn(Option<crate::i18n::Language>, &mut gpui_kit::App),
}

#[cfg(target_arch = "wasm32")]
pub use panels::language_choice;

impl<T: Transport> WebBackend<T> {
    /// A backend that sends requests over `transport`, labelled with the
    /// server's origin, which starts in the connection state `status`.
    pub fn new(transport: Rc<T>, label: impl Into<SharedString>, status: Status) -> Self {
        let connected = matches!(status, Status::Online);
        let (sender, events) = mpsc::unbounded();
        let _ = sender.unbounded_send(BackendEvent::Status(status));
        let (presence_sender, presence) = mpsc::unbounded();
        Self {
            transport,
            label: label.into(),
            sender,
            events: RefCell::new(Some(events)),
            presence_sender,
            presence: RefCell::new(Some(presence)),
            language: std::cell::Cell::new(None),
            connected: std::cell::Cell::new(connected),
            plugins: RefCell::new(None),
            renderer: RefCell::new(None),
            passkeys: std::cell::Cell::new(None),
            pending: Rc::default(),
            unindexed: Rc::default(),
            images: RefCell::default(),
            plugin_admin: RefCell::new(None),
            guest: Rc::new(RefCell::new(None)),
            import_progress: RefCell::new(None),
            #[cfg(test)]
            platform_notifications: RefCell::new(Vec::new()),
            #[cfg(target_arch = "wasm32")]
            git_relay: Rc::new(RefCell::new(None)),
        }
    }

    /// A backend for a guest opening a share link, sharing the same workbench
    /// UI and renderer pipeline as an account.
    pub fn new_guest(
        transport: Rc<T>,
        guest: refmd_model::Guest,
        label: impl Into<SharedString>,
        status: Status,
    ) -> Self {
        let backend = Self::new(transport, label, status);
        *backend.guest.borrow_mut() = Some(guest);
        backend
    }

    /// Whether this backend is opened from a share link as a guest.
    pub fn is_guest(&self) -> bool {
        self.guest.borrow().is_some()
    }

    /// The guest's current share-link state, if opened as a guest.
    pub fn guest(&self) -> Option<refmd_model::Guest> {
        self.guest.borrow().clone()
    }

    /// Updates the guest's display name for presence and comments.
    pub fn set_guest_display_name(&self, name: String) -> Reply<()> {
        let answer = self
            .transport
            .call(Call::SetDisplayName { name: name.clone() });
        let guest = self.guest.clone();
        Box::pin(async move {
            match answer.await? {
                Answer::Done => {
                    if let Some(slot) = guest.borrow_mut().as_mut() {
                        slot.display_name = (!name.is_empty()).then_some(name);
                    }
                    Ok(())
                }
                _ => Err(crate::i18n::tr("web.unexpected").to_string()),
            }
        })
    }

    /// Lets the account menu open the plugins sheet.
    pub fn set_plugin_admin(&self, admin: Rc<dyn crate::shared::plugins::panel::PluginAdmin>) {
        *self.plugin_admin.borrow_mut() = Some(admin);
    }

    /// The plugins sheet's view of the client's plugins, if it has any.
    pub fn plugin_admin(&self) -> Option<Rc<dyn crate::shared::plugins::panel::PluginAdmin>> {
        self.plugin_admin.borrow().clone()
    }

    /// Lets the account sheet add passkeys with `add`.
    pub fn set_passkeys(&self, add: AddPasskey) {
        self.passkeys.set(Some(add));
    }

    /// Lets the interface use the client's plugins, and draw previews with
    /// its renderers, which render the blocks of `languages`.
    pub fn set_plugins(
        &self,
        host: crate::shared::plugins::Host,
        renderer: std::sync::Arc<dyn crate::shared::preview::BlockRenderer>,
        languages: Vec<String>,
    ) {
        *self.plugins.borrow_mut() = Some(host);
        *self.renderer.borrow_mut() = Some(renderer);
        RENDERED.with(|rendered| *rendered.borrow_mut() = languages);
    }

    /// Refuses a change that needs the server while it can't be reached:
    /// membership, roles, share links, and devices (requirement 2.4).
    fn offline<R: 'static>(&self) -> Option<Reply<R>> {
        (!self.connected.get()).then(|| {
            Box::pin(futures::future::ready(Err(crate::i18n::tr(
                "offline.needs_connection",
            )
            .to_string()))) as Reply<R>
        })
    }

    /// Lets the workbench offer the choice of language.
    pub fn set_language_store(&self, store: LanguageStore) {
        self.language.set(Some(store));
    }

    /// Drains platform notifications recorded in native tests.
    #[cfg(test)]
    pub fn take_platform_notifications(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *self.platform_notifications.borrow_mut())
    }

    /// Passes on a report of the worker that the interface shows.
    pub fn report(&self, message: WorkerMessage) {
        if let WorkerMessage::Status { status } = &message {
            self.connected
                .set(matches!(status, refmd_model::Status::Online));
        }
        if let Some(update) = presence(&message) {
            let _ = self.presence_sender.unbounded_send(update);
        } else if let Some(event) = event(message) {
            let _ = self.sender.unbounded_send(event);
        }
    }

    /// Sends a request whose answer the interface does not wait for.
    fn notify(&self, call: Call) {
        drop(self.transport.call(call));
    }

    /// Sends a request and turns its answer into a value with `take`, which
    /// returns `None` for an answer of another kind.
    fn ask<V: 'static>(&self, call: Call, take: fn(Answer) -> Option<V>) -> Reply<V> {
        let answer = self.transport.call(call);
        Box::pin(async move {
            take(answer.await?).ok_or_else(|| crate::i18n::tr("web.unexpected").to_string())
        })
    }

    fn done(&self, call: Call) -> Reply<()> {
        self.ask(call, |answer| matches!(answer, Answer::Done).then_some(()))
    }
}

/// The connection state of a worker report.
pub fn status(status: refmd_model::Status) -> Status {
    match status {
        refmd_model::Status::Connecting => Status::Connecting,
        refmd_model::Status::Online => Status::Online,
        refmd_model::Status::Offline { reason } => Status::Offline(reason),
        refmd_model::Status::SignedOut => Status::SignedOut,
        refmd_model::Status::Revoked => Status::Revoked,
    }
}

fn ids(texts: Vec<String>) -> Vec<ItemId> {
    texts
        .iter()
        .filter_map(|text| ItemId::decode(text))
        .collect()
}

/// Another person's selection, from a worker report.
pub fn presence(message: &WorkerMessage) -> Option<PresenceUpdate> {
    let WorkerMessage::Presence {
        workspace,
        resource,
        device,
        sender,
        anchor,
        head,
        view_presence,
    } = message
    else {
        return None;
    };
    let person = match sender {
        refmd_model::PresenceSender::OwnDevice => crate::shared::model::Person::OwnDevice,
        refmd_model::PresenceSender::Member { account, email } => {
            crate::shared::model::Person::Member {
                account: ItemId::decode(account)?,
                email: email.clone(),
            }
        }
        refmd_model::PresenceSender::Guest { name } => {
            crate::shared::model::Person::Guest { name: name.clone() }
        }
        refmd_model::PresenceSender::StatedMember { account, name } => {
            crate::shared::model::Person::StatedMember {
                account: ItemId::decode(account)?,
                name: name.clone(),
            }
        }
    };
    Some(PresenceUpdate {
        workspace: ItemId::decode(workspace)?,
        resource: ItemId::decode(resource)?,
        device: device.clone(),
        person,
        anchor: *anchor as usize,
        head: *head as usize,
        view_presence: view_presence
            .as_ref()
            .map(|vp| crate::shared::model::ViewPresenceUpdate {
                plugin: vp.plugin.clone(),
                view: vp.view.clone(),
                peer_name: vp.peer_name.clone(),
                state: vp.state.clone(),
            }),
    })
}

/// The interface's event for a worker report, if the interface shows it.
pub fn event(message: WorkerMessage) -> Option<BackendEvent> {
    Some(match message {
        WorkerMessage::Status { status: reported } => BackendEvent::Status(status(reported)),
        WorkerMessage::Changed {
            workspaces,
            documents,
            accounts,
            account_messages,
        } => BackendEvent::Changed {
            workspaces: ids(workspaces),
            documents: documents
                .iter()
                .filter_map(|(workspace, resource)| {
                    Some((ItemId::decode(workspace)?, ItemId::decode(resource)?))
                })
                .collect(),
            account: account_messages || !accounts.is_empty(),
        },
        WorkerMessage::Rejected { reason } => BackendEvent::Rejected(reason),
        WorkerMessage::EnrollmentPrompts { prompts } => BackendEvent::EnrollmentPrompts(
            prompts
                .into_iter()
                .filter_map(|prompt| {
                    Some(crate::shared::model::EnrollmentPromptItem {
                        emoji: prompt.emoji.as_slice().try_into().ok()?,
                        request: prompt.request,
                        description: prompt.description,
                        stored: prompt.stored,
                    })
                })
                .collect(),
        ),
        WorkerMessage::Warning { message } => BackendEvent::Warning(message),
        WorkerMessage::InvitationAccepted { invitation } => BackendEvent::InvitationAccepted {
            email: invitation.email,
            account: ItemId::decode(&invitation.account)?,
            workspace: ItemId::decode(&invitation.workspace)?,
        },
        WorkerMessage::CaughtUp => BackendEvent::CaughtUp,
        WorkerMessage::Ready
        | WorkerMessage::Response { .. }
        | WorkerMessage::OpeningProgress { .. }
        | WorkerMessage::Enrollment { .. }
        | WorkerMessage::DevicesOnline { .. }
        | WorkerMessage::Presence { .. } => return None,
    })
}

fn item(text: &str) -> Option<ItemId> {
    ItemId::decode(text)
}

mod attachments;
mod audit;
#[cfg(target_arch = "wasm32")]
pub(crate) mod browser_io;
mod comments;
mod core;
use core::document_items;
mod hooks;
mod manage;
mod palette;
mod panels;
mod references;
pub(crate) mod transfer;

#[cfg(target_arch = "wasm32")]
pub(crate) use transfer::picker::pick_file;

/// Where to go after signing in, as the server names it: an address of this
/// origin, resolved as the browser would resolve it and returned whole, or
/// `None` for anything else. Control characters, which browsers drop from
/// addresses, are refused rather than dropped, so that `/\t/other.example`
/// is not taken for a path.
pub fn same_origin_url(redirect: &str, origin: &str) -> Option<String> {
    if redirect.chars().any(char::is_control) {
        return None;
    }
    let base = url::Url::parse(origin).ok()?;
    let target = base.join(redirect).ok()?;
    (target.origin() == base.origin()).then(|| target.to_string())
}

/// Renders the blocks of `languages` in rendered editing, as the renderer
/// plugins turned on now draw them.
pub fn set_rendered_languages(languages: Vec<String>) {
    RENDERED.with(|rendered| *rendered.borrow_mut() = languages);
}

impl<T: Transport> WebBackend<T> {
    /// Lets the user pick a file and attaches it to a document; answers the
    /// Markdown link to insert, or `None` when the user cancels.
    pub fn attach_file(
        self: &Rc<Self>,
        workspace: ItemId,
        resource: ItemId,
    ) -> Reply<Option<String>> {
        let this = self.clone();
        Box::pin(async move {
            let Some((name, bytes)) = transfer::picker::pick_file().await? else {
                return Ok(None);
            };
            let (_, path) = this
                .attach_bytes(workspace, resource, name.clone(), bytes)
                .await?;
            Ok(Some(crate::shared::preview::attachment_link(&name, &path)))
        })
    }

    /// The attached images of a workspace, which load through the worker.
    fn images_of(
        self: &Rc<Self>,
        workspace: ItemId,
        cx: &mut gpui_kit::App,
    ) -> std::sync::Arc<WebImages> {
        if let Some(images) = self.images.borrow().get(&workspace) {
            return images.clone();
        }
        let (jobs, mut queued) = mpsc::unbounded::<ItemId>();
        let images = std::sync::Arc::new(WebImages {
            cache: std::sync::Mutex::default(),
            generation: std::sync::atomic::AtomicU64::new(0),
            invalidation_epoch: std::sync::atomic::AtomicU64::new(0),
            loading: std::sync::atomic::AtomicUsize::new(0),
            jobs,
            watchers: std::sync::Mutex::default(),
        });
        let (this, loaded) = (Rc::downgrade(self), images.clone());
        cx.spawn(async move |cx| {
            while let Some(attachment) = queued.next().await {
                let Some(backend) = this.upgrade() else {
                    break;
                };
                let start_epoch = loaded.invalidation_epoch();
                let call = Call::Attachment {
                    workspace: workspace.encode(),
                    attachment: attachment.encode(),
                };
                let data = backend.ask(call, |answer| match answer {
                    Answer::Attachment { data } => Some(data),
                    _ => None,
                });
                drop(backend);
                let rendered = match data.await {
                    Ok(Some(data)) => match refmd_model::decode_bytes(&data) {
                        Some(bytes) => crate::shared::preview::attached_image(bytes),
                        None => Rendered::Failed(
                            crate::i18n::tr("preview.attachment_unreadable").to_string(),
                        ),
                    },
                    Ok(None) => {
                        Rendered::Failed(crate::i18n::tr("preview.attachment_missing").to_string())
                    }
                    Err(error) => Rendered::Failed(error),
                };
                if matches!(rendered, Rendered::Failed(_))
                    && loaded.invalidation_epoch() != start_epoch
                {
                    // A sync Changed event arrived while this fetch was in
                    // flight (e.g. AttachmentManifestV2 landed after the worker
                    // queried missing_chunks); retry immediately instead of
                    // caching a stale failure.
                    loaded.requeue_in_flight(attachment);
                    continue;
                }
                loaded.finished(attachment, rendered);
                let watchers = loaded.watchers();
                if !watchers.is_empty() {
                    cx.update(|cx| {
                        for watcher in watchers {
                            cx.notify(watcher);
                        }
                    });
                }
            }
        })
        .detach();
        self.images.borrow_mut().insert(workspace, images.clone());
        images
    }
    /// Clears cached failed image loads for `workspace` so newly synced
    /// attachments are fetched again.
    pub(crate) fn invalidate_failed_images(&self, workspace: ItemId) {
        if let Some(images) = self.images.borrow().get(&workspace) {
            images.invalidate_failed();
        }
    }
}

use crate::shared::preview::Rendered;

/// The attached images of a workspace as the web preview draws them. The
/// preview reads them on any thread; the page loads them from the worker.
pub struct WebImages {
    cache: std::sync::Mutex<std::collections::HashMap<ItemId, Rendered>>,
    generation: std::sync::atomic::AtomicU64,
    invalidation_epoch: std::sync::atomic::AtomicU64,
    loading: std::sync::atomic::AtomicUsize,
    jobs: mpsc::UnboundedSender<ItemId>,
    watchers: std::sync::Mutex<Vec<gpui_kit::EntityId>>,
}

impl WebImages {
    fn invalidation_epoch(&self) -> u64 {
        self.invalidation_epoch
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    fn watchers(&self) -> Vec<gpui_kit::EntityId> {
        self.watchers
            .lock()
            .map(|watchers| watchers.clone())
            .unwrap_or_default()
    }

    fn requeue_in_flight(&self, attachment: ItemId) {
        let _ = self.jobs.unbounded_send(attachment);
    }

    fn finished(&self, attachment: ItemId, rendered: Rendered) {
        use std::sync::atomic::Ordering;
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(attachment, rendered);
        }
        self.loading.fetch_sub(1, Ordering::Relaxed);
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    fn invalidate_failed(&self) {
        use std::sync::atomic::Ordering;
        self.invalidation_epoch.fetch_add(1, Ordering::Relaxed);
        let removed = if let Ok(mut cache) = self.cache.lock() {
            let before = cache.len();
            cache.retain(|_, rendered| !matches!(rendered, Rendered::Failed(_)));
            cache.len() != before
        } else {
            false
        };
        if removed {
            self.generation.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl crate::shared::preview::AttachedImages for WebImages {
    fn get(&self, attachment: ItemId) -> Rendered {
        use std::sync::atomic::Ordering;
        let Ok(mut cache) = self.cache.lock() else {
            return Rendered::Pending;
        };
        if let Some(rendered) = cache.get(&attachment) {
            return rendered.clone();
        }
        cache.insert(attachment, Rendered::Pending);
        self.loading.fetch_add(1, Ordering::Relaxed);
        let _ = self.jobs.unbounded_send(attachment);
        Rendered::Pending
    }

    fn watch(&self, view: gpui_kit::EntityId) {
        if let Ok(mut watchers) = self.watchers.lock()
            && !watchers.contains(&view)
        {
            watchers.push(view);
        }
    }

    fn invalidate_failed(&self) {
        WebImages::invalidate_failed(self);
    }

    #[cfg(test)]
    fn ready(&self, attachment: ItemId) -> bool {
        self.cache
            .lock()
            .is_ok_and(|cache| matches!(cache.get(&attachment), Some(Rendered::Image(..))))
    }

    fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn busy(&self) -> bool {
        self.loading.load(std::sync::atomic::Ordering::Relaxed) > 0
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "tests/forks.rs"]
mod forks;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
