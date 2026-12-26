//! Client hook trait ([`Hooks`]) extending the shared [`Workbench`] with
//! desktop- or web-specific views, panels, file I/O, and plugin integration.

use std::rc::Rc;

use gpui_kit::component::menu::PopupMenu;
use gpui_kit::*;

use super::Workbench;
use crate::i18n::tr;
use crate::shared::backend::Backend;
use crate::shared::model::{BackendEvent, ItemId};

/// What a client adds to the shared workbench. Every hook has a default that
/// adds nothing.
pub trait Hooks:
    Backend + crate::shared::manage::Manage + crate::shared::comments::Comments + Sized
{
    /// The state of the client's own panels.
    type Extra: 'static;

    fn extra(window: &mut Window, cx: &mut Context<Workbench<Self>>) -> Self::Extra;

    /// The few frequent commands for the focused document, such as Share,
    /// shown in its pane's header before the document menu.
    fn document_commands(_: &Workbench<Self>, _: &mut Context<Workbench<Self>>) -> Vec<AnyElement> {
        Vec::new()
    }

    /// The commands of the document menu in the focused pane's header, such
    /// as its history or moving it; plugins' tools follow them.
    fn document_menu(
        _: &WeakEntity<Workbench<Self>>,
        menu: PopupMenu,
        _: &mut Window,
        _: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        menu
    }

    /// Prepares the views of the active document in the right sidebar, such
    /// as its links and tags, while the sidebar is open.
    fn prepare_side_views(
        _: &mut Workbench<Self>,
        _: &mut Window,
        _: &mut Context<Workbench<Self>>,
    ) {
    }

    /// The view of a folder, when the client has one.
    fn place_view(_: &Workbench<Self>, _: &mut Context<Workbench<Self>>) -> Option<AnyElement> {
        None
    }

    /// The client's own commands, which the command palette lists beside
    /// the workbench's and plugins' (F-EDIT-4): each with its title.
    fn palette_commands(_: &Workbench<Self>, _: &App) -> Vec<ClientCommand<Self>> {
        Vec::new()
    }

    /// More commands of the ribbon, after going to a document and the
    /// command palette.
    fn ribbon_actions(_: &Workbench<Self>, _: &mut Context<Workbench<Self>>) -> Vec<AnyElement> {
        Vec::new()
    }

    /// More commands in the status bar, before the account menu.
    fn status_actions(_: &Workbench<Self>, _: &mut Context<Workbench<Self>>) -> Vec<AnyElement> {
        Vec::new()
    }

    /// The client's pages of a workspace's dialog: its members and
    /// settings, audit log, trash, and transfers.
    fn workspace_pages(
        _: &mut Workbench<Self>,
        _: ItemId,
        _: &mut Window,
        _: &mut Context<Workbench<Self>>,
    ) -> Vec<crate::shared::settings_view::SettingsPage> {
        Vec::new()
    }

    /// Attaches files dropped from the system on the text of the open
    /// document, at its caret; a client that is given no paths does nothing.
    fn attach_dropped(
        _: &mut Workbench<Self>,
        _: Vec<std::path::PathBuf>,
        _: &mut Window,
        _: &mut Context<Workbench<Self>>,
    ) {
    }

    /// Imports files or folders dropped from the system on the file tree
    /// into the folder `parent`, or the top level.
    fn import_dropped(
        _: &mut Workbench<Self>,
        _: Option<ItemId>,
        _: Vec<std::path::PathBuf>,
        _: &mut Window,
        _: &mut Context<Workbench<Self>>,
    ) {
    }

    /// The client's panel for sharing a document or folder, shown in the
    /// popover under its share button.
    fn sharing_view(
        _: &mut Workbench<Self>,
        _: (ItemId, ItemId),
        _: &mut Context<Workbench<Self>>,
    ) -> Option<AnyView> {
        None
    }

    /// The client's pages of the settings, such as its account and
    /// plugins; the keyboard shortcuts follow them.
    fn settings_pages(
        _: &mut Workbench<Self>,
        _: &mut Window,
        _: &mut Context<Workbench<Self>>,
    ) -> Vec<crate::shared::settings_view::SettingsPage> {
        Vec::new()
    }

    /// A folder was selected in the tree.
    fn folder_selected(
        _: &mut Workbench<Self>,
        _: ItemId,
        _: &mut Window,
        _: &mut Context<Workbench<Self>>,
    ) {
    }

    /// Starts the optional Neovim WASI runtime for this client, downloading
    /// pinned assets on first use when needed.
    fn start_nvim(
        &self,
        _config: crate::shared::nvim::NvimConfig,
    ) -> crate::shared::backend::Reply<Rc<dyn crate::shared::nvim::NvimRuntime>> {
        Box::pin(futures::future::ready(Err(
            "Neovim mode is not available in this client.".into(),
        )))
    }

    /// Creates a platform [`refmd_git_sync::Host`] for the built-in Git
    /// synchronization feature scoped to `workspace`.
    fn git_sync_host(&self, _workspace: ItemId) -> Option<Box<dyn refmd_git_sync::Host>> {
        None
    }

    /// Prefetches any on-demand font subsets required by `text` (no-op on
    /// native Desktop; prefetches CJK/non-Latin web font subsets on Web so
    /// scrolling onto off-screen blocks never stalls a 60fps frame).
    fn prepare_document_fonts(&self, _text: &str, _cx: &mut App) {}

    /// Applies a language choice synchronized from another device (`None`
    /// meaning follow the system/browser) without re-triggering outbound sync.
    fn apply_synced_language(&self, choice: Option<crate::i18n::Language>, _cx: &mut App) {
        #[cfg(not(target_arch = "wasm32"))]
        let system = crate::i18n::system_language();
        #[cfg(target_arch = "wasm32")]
        let system: Option<String> = None;
        crate::i18n::apply(choice, system.as_deref());
    }

    /// Something changed; the shared lists and editor are refreshed already.
    fn changed(
        _: &mut Workbench<Self>,
        _: &BackendEvent,
        _: &mut Window,
        _: &mut Context<Workbench<Self>>,
    ) {
    }

    /// The client's rendering of Markdown text, such as a document's preview
    /// or a block of rendered editing; `None` draws it without plugins.
    fn markdown_view(
        _backend: &Rc<Self>,
        _text: SharedString,
        _workspace: ItemId,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<AnyView> {
        None
    }

    /// Whether rendered editing draws a block, given as its Markdown, with
    /// [`Hooks::markdown_view`], such as a diagram that a plugin renders.
    fn renders_block(_source: &str) -> bool {
        false
    }

    /// Updates the relative-path attachment map for a view from [`Hooks::markdown_view`].
    fn set_markdown_attachments(
        _view: &AnyView,
        _attachments: std::collections::BTreeMap<String, ItemId>,
        _cx: &mut App,
    ) {
    }

    /// Retries any attachments that failed or were missing before their chunks
    /// or manifests arrived from sync for a view from [`Hooks::markdown_view`].
    fn retry_markdown_attachments(_view: &AnyView, _cx: &mut App) {}

    /// Sets the active document identifier for a view from [`Hooks::markdown_view`],
    /// enabling inline attachment viewers for embedded non-image attachments.
    fn set_markdown_document(_view: &AnyView, _document: ItemId, _cx: &mut App) {}

    /// The client's attachments, for saving and opening files that aren't
    /// images; `None` offers neither.
    fn attachment_source(
        _backend: &Rc<Self>,
    ) -> Option<Rc<dyn crate::shared::attachments::AttachmentSource>> {
        None
    }

    /// The client's plugin block renderer (`mermaid`, `math`, and any enabled
    /// `render` plugins), used when exporting documents with rendered blocks.
    fn block_renderer(
        _backend: &Rc<Self>,
        _cx: &mut App,
    ) -> Option<std::sync::Arc<dyn crate::shared::preview::BlockRenderer>> {
        None
    }

    /// Resolves platform-appropriate fallback font entries (e.g. CJK system
    /// fonts on Desktop or on-demand font subsets on Web) for PDF export.
    fn pdf_fallback_fonts(
        _text: &str,
        _cx: &mut App,
    ) -> futures::future::LocalBoxFuture<'static, Vec<serde_json::Value>> {
        Box::pin(futures::future::ready(Vec::new()))
    }

    /// Saves an attachment's contents, which the user agreed to write
    /// without encryption, where the user chooses.
    fn save_attachment(
        _: &mut Workbench<Self>,
        _name: String,
        _content: Vec<u8>,
        _: &mut Window,
        _: &mut Context<Workbench<Self>>,
    ) {
    }

    /// Opens an attachment's contents in another application, or a new
    /// browser tab.
    fn open_attachment(
        _: &mut Workbench<Self>,
        _name: String,
        _content: Vec<u8>,
        _: &mut Window,
        _: &mut Context<Workbench<Self>>,
    ) -> Result<(), String> {
        Err(tr("attachments.unavailable").to_string())
    }

    /// Whether opening an attachment keeps a copy without encryption on the
    /// device for a while, which the confirmation says.
    fn opening_keeps_copy() -> bool {
        false
    }

    /// Saves a file the user exported, such as with a plugin's format,
    /// where the user chooses.
    fn save_file(
        _: &mut Workbench<Self>,
        _name: String,
        _content: Vec<u8>,
        _: &mut Window,
        _: &mut Context<Workbench<Self>>,
    ) {
    }

    /// Asks the user for a file with one of `extensions` to import, such as
    /// with a plugin's format: its name and contents, or `None`.
    fn open_file(
        _: &mut Workbench<Self>,
        _extensions: Vec<String>,
        _: &mut Window,
        _: &mut Context<Workbench<Self>>,
    ) -> crate::shared::plugins::ui::FileReply {
        Box::pin(futures::future::ready(None))
    }

    /// Downloads and offers to install a shared third-party plugin verified
    /// against its expected SHA-384 `hash`.
    fn install_shared_plugin(
        _: &mut Workbench<Self>,
        _url: String,
        _hash: String,
        _: &mut Window,
        _: &mut Context<Workbench<Self>>,
    ) {
    }

    /// Returns the client's [`PluginAdmin`] when plugins are available on this
    /// client, used by the workspace Plugins page so personal and workspace
    /// plugins share one unified [`PluginsPanel`].
    fn plugin_admin(
        _: &mut Workbench<Self>,
        _: &mut Context<Workbench<Self>>,
    ) -> Option<Rc<dyn crate::shared::plugins::panel::PluginAdmin>> {
        None
    }

    /// Lists distinct tag names used across `workspace` for inline `#` tag
    /// completion while editing.
    fn workspace_tags(
        _: &Workbench<Self>,
        _workspace: ItemId,
    ) -> crate::shared::backend::Reply<Vec<String>> {
        Box::pin(futures::future::ready(Ok(Vec::new())))
    }

    /// Loads the document link graph of `workspace` for Graph View.
    fn workspace_graph(
        _: &Workbench<Self>,
        _workspace: ItemId,
    ) -> crate::shared::backend::Reply<crate::shared::graph::WorkspaceGraphData> {
        Box::pin(futures::future::ready(Ok(
            crate::shared::graph::WorkspaceGraphData::default(),
        )))
    }

    /// Notifies sibling client contexts (e.g., other browser tabs on Web) that
    /// device-local temporary notes were persisted.
    fn notify_scratch_saved(&self) {}
}

/// Callback executed when a client-supplied palette command runs.
pub type ClientCommandHandler<B> =
    Rc<dyn Fn(&mut Workbench<B>, &mut Window, &mut Context<Workbench<B>>)>;

/// A command of a client, for the command palette: its title, cross-language
/// search aliases, and what it does.
pub struct ClientCommand<B: Hooks> {
    pub title: SharedString,
    pub aliases: Vec<SharedString>,
    pub run: ClientCommandHandler<B>,
}
