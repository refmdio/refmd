//! The backend the shared user interface asks: the desktop answers from its
//! engine at once, and the web client from its engine worker.

pub mod attachments;
pub mod enrollment;
pub mod features;
pub mod forks;
pub mod manage;
pub mod model;
pub mod transfer;

use futures::future::LocalBoxFuture;
use futures::stream::LocalBoxStream;
use gpui_kit::SharedString;

use model::{BackendEvent, DocumentItem, ItemId, PresenceUpdate, SearchItem, WorkspaceItem};

/// The answer of a backend: a future that resolves on the interface's
/// thread, with an error to show the user.
pub type Reply<T> = LocalBoxFuture<'static, Result<T, String>>;

/// The features a backend offers beyond the shared ones, which decide the
/// commands the interface shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Features {
    /// Opened from a share link as a guest: no account management, workspace
    /// switching, or document creation.
    pub guest: bool,
}

/// What the shared interface needs from a client's engine.
pub trait Backend: 'static {
    /// Where the account lives, such as `https://refmd.example`.
    fn label(&self) -> SharedString;
    fn features(&self) -> Features;

    fn workspaces(&self) -> Reply<Vec<WorkspaceItem>>;
    /// How many invitations wait for this account to be added to a
    /// workspace, as the server last said (sync, section 11.3).
    fn waiting_invitations(&self) -> Reply<u32> {
        Box::pin(futures::future::ready(Ok(0)))
    }
    fn documents(&self, workspace: ItemId) -> Reply<Vec<DocumentItem>>;
    fn document_text(&self, workspace: ItemId, resource: ItemId) -> Reply<String>;

    /// How many changed documents wait to be indexed for search, as of the
    /// last answer of [`Backend::search`]; until none do, results may be
    /// incomplete.
    fn unindexed_documents(&self) -> u64 {
        0
    }

    /// Whether the document is being fetched because this device does not
    /// hold it yet, as of the last answer of [`Backend::document_text`]; it
    /// is reported as changed when it arrives.
    fn document_pending(&self, _workspace: ItemId, _resource: ItemId) -> bool {
        false
    }
    fn search(&self, query: String) -> Reply<Vec<SearchItem>>;

    fn create_workspace(&self, name: String) -> Reply<ItemId>;
    fn create_document(
        &self,
        workspace: ItemId,
        title: String,
        kind: String,
        parent: Option<ItemId>,
    ) -> Reply<ItemId>;
    /// Replaces a document's text; only the span that changed is sent.
    fn set_text(&self, workspace: ItemId, resource: ItemId, text: String) -> Reply<()>;
    fn rename(&self, workspace: ItemId, resource: ItemId, title: String) -> Reply<()>;

    fn move_item(
        &self,
        _workspace: ItemId,
        _resource: ItemId,
        _parent: Option<ItemId>,
    ) -> Reply<()> {
        unsupported()
    }
    fn trash(&self, _workspace: ItemId, _resource: ItemId) -> Reply<()> {
        unsupported()
    }
    fn restore(&self, _workspace: ItemId, _resource: ItemId) -> Reply<()> {
        unsupported()
    }

    /// The forks the engine detected and the user has not dismissed
    /// (threat model, C4).
    fn forks(&self) -> Reply<Vec<super::forks::ForkItem>> {
        Box::pin(futures::future::ready(Ok(Vec::new())))
    }
    /// Dismisses a fork, trusting the history the server shows now.
    fn dismiss_fork(&self, _scope: super::forks::ForkScope) -> Reply<()> {
        unsupported()
    }
    /// Active federation security warnings (such as stale-branch / eclipse
    /// changes detected after a member removal or device revocation).
    fn federation_warnings(&self) -> Reply<Vec<super::forks::FederationWarningItem>> {
        Box::pin(futures::future::ready(Ok(Vec::new())))
    }
    /// Dismisses a federation security warning for a workspace.
    fn dismiss_federation_warning(&self, _workspace: ItemId, _warning_kind: &str) -> Reply<()> {
        unsupported()
    }

    /// What the backend reports while the interface is open; taken once.
    fn take_events(&self) -> Option<LocalBoxStream<'static, BackendEvent>>;

    /// A setting of this device for the account, such as the layout of the
    /// window. Kept in memory for minimal test stubs that do not store them.
    fn setting(&self, name: &str) -> Reply<Option<String>> {
        #[cfg(test)]
        {
            let key = (self.label().to_string(), name.to_owned());
            let value = MEMORY.with(|memory| memory.borrow().get(&key).cloned());
            Box::pin(futures::future::ready(Ok(value)))
        }
        #[cfg(not(test))]
        {
            let _ = name;
            Box::pin(futures::future::ready(Ok(None)))
        }
    }

    fn set_setting(&self, name: &str, value: String) -> Reply<()> {
        #[cfg(test)]
        {
            let key = (self.label().to_string(), name.to_owned());
            MEMORY.with(|memory| memory.borrow_mut().insert(key, value));
            Box::pin(futures::future::ready(Ok(())))
        }
        #[cfg(not(test))]
        {
            let _ = (name, value);
            unsupported()
        }
    }

    /// The workspace's E2EE-synced shared plugin configuration JSON, if stored.
    fn workspace_plugins(&self, workspace: ItemId) -> Reply<Option<String>> {
        #[cfg(test)]
        {
            let key = (
                self.label().to_string(),
                format!("workspace_plugins.{}", workspace.encode()),
            );
            let value = MEMORY.with(|memory| memory.borrow().get(&key).cloned());
            Box::pin(futures::future::ready(Ok(value)))
        }
        #[cfg(not(test))]
        {
            let _ = workspace;
            Box::pin(futures::future::ready(Ok(None)))
        }
    }

    /// Saves the workspace's E2EE-synced shared plugin configuration JSON.
    fn set_workspace_plugins(&self, workspace: ItemId, value: String) -> Reply<()> {
        #[cfg(test)]
        {
            let key = (
                self.label().to_string(),
                format!("workspace_plugins.{}", workspace.encode()),
            );
            MEMORY.with(|memory| memory.borrow_mut().insert(key, value));
            Box::pin(futures::future::ready(Ok(())))
        }
        #[cfg(not(test))]
        {
            let _ = (workspace, value);
            unsupported()
        }
    }

    /// This device opened a document; others' carets in it are reported.
    fn open_presence(&self, _workspace: ItemId, _resource: ItemId) {}

    /// This device's caret and selection in an open document, as character
    /// offsets of its text.
    fn send_presence(&self, _workspace: ItemId, _resource: ItemId, _anchor: usize, _head: usize) {}

    /// Ephemeral plugin `view.presence` scoped to `(workspace, resource, plugin, view)`.
    fn send_view_presence(
        &self,
        _workspace: ItemId,
        _resource: ItemId,
        _plugin: String,
        _view: String,
        _state: Option<String>,
    ) {
    }

    /// This device closed a document.
    fn close_presence(&self, _workspace: ItemId, _resource: ItemId) {}

    /// Others' carets and selections in the open documents; taken once.
    fn take_presence(&self) -> Option<LocalBoxStream<'static, PresenceUpdate>> {
        None
    }

    /// Whether the server can be reached now. Changes to membership,
    /// roles, share links, and devices need a connection (requirement 2.4).
    fn connected(&self) -> bool {
        true
    }

    /// The plugins of this client, if it runs them (docs/plugins.md).
    fn plugin_host(&self) -> Option<super::plugins::Host> {
        None
    }

    /// Attaches raw bytes to a document under a preferred filename, returning
    /// the new attachment's id and its `./attachments/<unique>` relative path.
    fn attach_bytes(
        &self,
        _workspace: ItemId,
        _resource: ItemId,
        _name: String,
        _data: Vec<u8>,
    ) -> Reply<(ItemId, String)> {
        unsupported()
    }

    /// The relative attachment paths (`attachments/<name>`) mapped to their
    /// encrypted attachment identifiers for a document.
    fn document_attachments(
        &self,
        _workspace: ItemId,
        _resource: ItemId,
    ) -> Reply<std::collections::BTreeMap<String, ItemId>> {
        Box::pin(futures::future::ready(
            Ok(std::collections::BTreeMap::new()),
        ))
    }

    /// Something other than these methods changed documents or data, such
    /// as a plugin through its host functions; sends the changes.
    fn changed_locally(&self) {}
}

#[cfg(test)]
thread_local! {
    /// Device settings of minimal test stubs that do not store them.
    static MEMORY: std::cell::RefCell<std::collections::BTreeMap<(String, String), String>> =
        std::cell::RefCell::default();
}

pub(crate) fn unsupported<T: 'static>() -> Reply<T> {
    Box::pin(futures::future::ready(Err(crate::i18n::tr(
        "manage.unavailable",
    )
    .to_string())))
}

/// Applies a reply to a view: at once when the backend has already answered,
/// as the desktop's engine does, or when the answer arrives, as from the web
/// client's worker.
pub fn settle<V: 'static, T: 'static>(
    view: &mut V,
    cx: &mut gpui_kit::Context<V>,
    mut reply: Reply<T>,
    apply: impl FnOnce(&mut V, Result<T, String>, &mut gpui_kit::Context<V>) + 'static,
) {
    use futures::FutureExt as _;
    match (&mut reply).now_or_never() {
        Some(result) => apply(view, result, cx),
        None => {
            #[cfg(feature = "perf-harness")]
            let guard = crate::perf::track::begin_async();
            cx.spawn(async move |this, cx| {
                #[cfg(feature = "perf-harness")]
                let _guard = guard;
                let result = reply.await;
                this.update(cx, |view, cx| apply(view, result, cx)).ok();
            })
            .detach();
        }
    }
}

/// Like [`settle`], for answers that need the window.
pub fn settle_in<V: 'static, T: 'static>(
    view: &mut V,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<V>,
    mut reply: Reply<T>,
    apply: impl FnOnce(&mut V, Result<T, String>, &mut gpui_kit::Window, &mut gpui_kit::Context<V>)
    + 'static,
) {
    use futures::FutureExt as _;
    match (&mut reply).now_or_never() {
        Some(result) => apply(view, result, window, cx),
        None => {
            #[cfg(feature = "perf-harness")]
            let guard = crate::perf::track::begin_async();
            cx.spawn_in(window, async move |this, cx| {
                #[cfg(feature = "perf-harness")]
                let _guard = guard;
                let result = reply.await;
                this.update_in(cx, |view, window, cx| apply(view, result, window, cx))
                    .ok();
            })
            .detach();
        }
    }
}
