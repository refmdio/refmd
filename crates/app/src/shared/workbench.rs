//! The main window of a signed-in account, shared by both clients:
//! workspaces and their documents in the sidebar, the open document beside
//! them, search across documents, and the connection's state. Each client
//! adds its own panels through [`Hooks`].

use crate::shared::theme_parts::{alert_part, dialog_part};
use std::collections::BTreeMap;
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_web_api::{KIND_FOLDER, KIND_MARKDOWN};

use super::backend::{Backend, settle, settle_in};
use super::editor::DocumentEditor;
use super::model::{BackendEvent, DocumentItem, ItemId, SearchItem, Status, WorkspaceItem};
use super::sidebar_tree::{TreeRow, TreeState};
use super::text::display_title;
use super::theme_parts::{PartName, Themed as _, area_layer, chain, within};
use super::theme_style::States;
use crate::i18n::{tr, tr_with};
use crate::{FocusSearch, NewDocument, NewFolder, NewWorkspace};

/// A client-side navigation route reflected in the web client's URL bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppRoute {
    Home,
    Workspace(ItemId),
    Document { workspace: ItemId, resource: ItemId },
    Settings(Option<String>),
}

impl AppRoute {
    /// Serializes this route to an absolute URL path.
    pub fn to_path(&self) -> String {
        match self {
            AppRoute::Home => "/".to_owned(),
            AppRoute::Workspace(workspace) => format!("/{}", workspace.encode()),
            AppRoute::Document {
                workspace,
                resource,
            } => format!("/{}/{}", workspace.encode(), resource.encode()),
            AppRoute::Settings(None) => "/settings".to_owned(),
            AppRoute::Settings(Some(page)) => format!("/settings/{page}"),
        }
    }

    /// Parses a URL pathname into an [`AppRoute`].
    pub fn from_path(path: &str) -> Option<Self> {
        let trimmed = path.trim_matches('/');
        if trimmed.is_empty() {
            return Some(AppRoute::Home);
        }
        let segments: Vec<&str> = trimmed.split('/').collect();
        match segments.as_slice() {
            ["settings"] => Some(AppRoute::Settings(None)),
            ["settings", page] if !page.is_empty() => {
                Some(AppRoute::Settings(Some((*page).to_owned())))
            }
            [workspace] => ItemId::decode(workspace).map(AppRoute::Workspace),
            [workspace, resource] => Some(AppRoute::Document {
                workspace: ItemId::decode(workspace)?,
                resource: ItemId::decode(resource)?,
            }),
            _ => None,
        }
    }
}

pub enum WorkbenchEvent {
    /// The user signed out (or this device was revoked); local data and keys
    /// are wiped and the window returns to the sign-in screen.
    SignedOut,
    /// The user switches to another account while keeping this account's
    /// encrypted local database and keys on the device.
    SwitchAccount,
    /// The sign-in expired; the user must sign in again.
    SignInAgain,
    /// The active route changed; `replace` is true for initial normalization.
    RouteChanged { route: AppRoute, replace: bool },
}

/// What the name dialog creates.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Creating {
    Workspace,
    Folder,
}

/// What the main area shows when no document is open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Place {
    #[default]
    Nothing,
    /// The folder selected in the tree.
    Folder(ItemId),
}

/// What a client adds to the shared workbench. Every hook has a default that
/// adds nothing.
pub trait Hooks: Backend + super::manage::Manage + super::comments::Comments + Sized {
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

    /// What shows in place of the open document's editor, such as its
    /// preview, with anything beside it.
    fn document_content(
        _: &Workbench<Self>,
        editor: AnyElement,
        _: &mut Context<Workbench<Self>>,
    ) -> AnyElement {
        editor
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
    ) -> Vec<super::settings_view::SettingsPage> {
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
    ) -> Vec<super::settings_view::SettingsPage> {
        Vec::new()
    }

    /// More actions the workbench handles.
    fn actions(element: Stateful<Div>, _: &mut Context<Workbench<Self>>) -> Stateful<Div> {
        element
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
        _config: super::nvim::NvimConfig,
    ) -> super::backend::Reply<Rc<dyn super::nvim::NvimRuntime>> {
        Box::pin(futures::future::ready(Err(
            "Neovim mode is not available in this client.".into(),
        )))
    }

    /// A document was opened in the editor.
    fn document_opened(_: &mut Workbench<Self>, _: &mut Window, _: &mut Context<Workbench<Self>>) {}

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

    /// Shows new text in a view from [`Hooks::markdown_view`].
    fn update_markdown_view(_view: &AnyView, _text: SharedString, _cx: &mut App) {}

    /// Updates the relative-path attachment map for a view from [`Hooks::markdown_view`].
    fn set_markdown_attachments(
        _view: &AnyView,
        _attachments: std::collections::BTreeMap<String, ItemId>,
        _cx: &mut App,
    ) {
    }

    /// Sets the active document identifier for a view from [`Hooks::markdown_view`],
    /// enabling inline attachment viewers for embedded non-image attachments.
    fn set_markdown_document(_view: &AnyView, _document: ItemId, _cx: &mut App) {}

    /// The client's attachments, for saving and opening files that aren't
    /// images; `None` offers neither.
    fn attachment_source(
        _backend: &Rc<Self>,
    ) -> Option<Rc<dyn super::attachments::AttachmentSource>> {
        None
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
    ) -> super::plugins::ui::FileReply {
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
}

/// A command of a client, for the command palette: its title, and what it
/// does.
pub type ClientCommand<B> = (
    SharedString,
    Rc<dyn Fn(&mut Workbench<B>, &mut Window, &mut Context<Workbench<B>>)>,
);

/// Progress state while encrypting and uploading dropped/picked attachments.
#[derive(Clone, Debug)]
pub(crate) struct UploadingAttachment {
    pub current: usize,
    pub total: usize,
    pub name: String,
}

pub struct Workbench<B: Hooks> {
    pub backend: Rc<B>,
    pub status: Status,
    pub workspaces: Vec<WorkspaceItem>,
    pub workspace: Option<ItemId>,
    pub documents: Vec<DocumentItem>,
    /// The folder new documents go to.
    pub folder: Option<ItemId>,
    pub editor: Option<Entity<DocumentEditor<B>>>,
    /// What the main area shows when no document is open.
    pub place: Place,
    pub search: Entity<InputState>,
    pub results: Vec<(SearchItem, SharedString)>,
    /// How many changed documents wait to be indexed, as of the last search;
    /// while any do, the search runs again every second.
    pub unindexed: u64,
    research: Option<Task<()>>,
    name: Entity<InputState>,
    creating: Option<Creating>,
    pub focus: FocusHandle,
    /// The state of the client's own panels.
    pub extra: B::Extra,
    /// The open tabs and panes, commands, and the carets of others.
    pub editing: super::tabs::Editing<B>,
    /// The banner shown while forks are not dismissed.
    pub forks: Entity<super::forks::ForkBanner<B>>,
    /// What plugins show: panes, dialogs, and decorations.
    pub plugins: super::plugins::ui::PluginUi,
    /// The language placeholders were last given in, so that choosing
    /// another language, or the web client learning the browser's after the
    /// workbench opened, shows them in it.
    language: Option<crate::i18n::Language>,
    /// In a narrow window, whether the sidebar is shown in place of the
    /// document (WCAG 1.4.10).
    pub sidebar_open: bool,
    /// The sidebars, their views, and the order of files.
    pub shell: super::shell::Shell,
    /// Where the keyboard is in the tree of documents, and which of its
    /// folders are open.
    pub document_tree: Entity<TreeState>,
    /// The action of the empty window, such as New workspace, where focus
    /// lands when nothing else can take it.
    pub(crate) empty_focus: FocusHandle,
    /// Whether focus waits to land on a control once the lists arrive, as
    /// when the workbench opens after signing in (WCAG 2.4.3).
    land_pending: bool,
    lists_loaded: bool,
    /// How many invitations wait for this account, shown while it has no
    /// workspace.
    waiting_invitations: u32,
    _events: Option<Task<()>>,
    pub subscriptions: Vec<Subscription>,
    /// The request to join the account shown in a dialog, if any: its
    /// hash, and its view while the dialog holds it.
    pub enrollment_prompt: Option<(
        String,
        WeakEntity<super::enrollment::EnrollmentPromptView<B>>,
    )>,
    /// The request whose prompt the user closed without deciding, which is
    /// not shown again; a newer request is.
    dismissed_prompt: Option<String>,
    /// A newer enrollment prompt that arrived while a denial dialog stayed open,
    /// shown as soon as the user closes the denial dialog.
    deferred_enrollment_prompt: Option<super::model::EnrollmentPromptItem>,
    /// The preview of a linked document the pointer rests on.
    pub link_preview: Option<super::link_preview::LinkPreview>,
    /// Per-device enablement of built-in core plugins.
    pub core_plugins: super::core_plugins::CorePlugins,
    /// Pinned document bookmarks stored on this device.
    pub bookmarks: Vec<super::core_plugins::Bookmark>,
    /// Saved workspace tab layout presets stored on this device.
    pub workspace_presets: Vec<super::core_plugins::WorkspaceLayoutPreset>,
    /// E2EE-synced shared plugins configuration per workspace.
    pub workspace_plugins: BTreeMap<ItemId, super::plugins::WorkspacePlugins>,
    pub(crate) workspace_plugins_gen: BTreeMap<ItemId, u64>,
    /// Shared plugins being selected inside the "New workspace" dialog.
    pending_workspace_plugins: Option<super::plugins::WorkspacePlugins>,
    /// Workspaces for which the user dismissed the "missing shared plugins" banner.
    pub(crate) dismissed_missing_plugins: std::collections::BTreeSet<ItemId>,
    /// Whether optional Neovim mode is enabled for this device.
    pub nvim_enabled: bool,
    /// Whether relative line numbers are shown in rendered editing when Neovim
    /// mode is enabled.
    pub nvim_relative_line_numbers: bool,
    /// User's `init.lua` stored on this device.
    pub nvim_init_lua: String,
    /// User's Pure Lua plugins stored on this device.
    pub nvim_plugins: Vec<super::nvim::NvimPlugin>,
    /// Shared Neovim WASI runtime while Neovim mode is enabled.
    pub nvim_runtime: Option<Rc<dyn super::nvim::NvimRuntime>>,
    /// Main-area Lua editor for `init.lua` or a Pure Lua plugin, when open.
    pub nvim_config_editor: Option<Entity<super::nvim_config_view::NvimConfigEditor<B>>>,
    /// Debounced sidebar/metadata refresh for high-frequency live document edits.
    list_refresh: Option<Task<()>>,
    /// A document to open automatically once the initial document list arrives
    /// (used to present the welcome tutorial right after account creation).
    pending_open: Option<ItemId>,
    /// A deep-linked route from the initial URL to apply once workspaces load.
    pending_route: Option<AppRoute>,
    /// The currently open settings dialog view, if any (used for URL sync).
    pub(crate) settings_view: Option<WeakEntity<super::settings_view::PagedView>>,
    /// Live status of the current or most recent import, shown in Settings.
    pub(crate) import_status: super::transfer::ImportStatus,
    /// The last route emitted via [`WorkbenchEvent::RouteChanged`].
    last_emitted_route: Option<AppRoute>,
    /// A pending file-picker attachment requested by a plugin view (e.g. Journal).
    pub(crate) pending_plugin_attach: Option<(Entity<super::plugins::view::PluginView>, String)>,
    /// Active attachment upload progress shown as a floating indicator.
    pub(crate) uploading_attachment: Option<UploadingAttachment>,
}

impl<B: Hooks> EventEmitter<WorkbenchEvent> for Workbench<B> {}

impl<B: Hooks> Workbench<B> {
    pub fn new(backend: Rc<B>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr("workbench.search")));
        let name = cx.new(|cx| InputState::new(window, cx));
        let subscriptions = vec![
            // Focus that has nowhere to return, as after a dialog opened from
            // a menu closes, lands on a control of the workbench, so that its
            // shortcuts keep working and a screen reader is not left on the
            // window (WCAG 2.4.3).
            cx.on_focus_lost(window, |this, window, cx| {
                this.land_focus(window, cx);
            }),
            cx.subscribe_in(&search, window, |this, _, event, window, cx| match event {
                InputEvent::Change => this.update_results(cx),
                InputEvent::PressEnter { .. } => {
                    if let Some((hit, _)) = this.results.first().cloned() {
                        this.open_hit(&hit, window, cx);
                    }
                }
                _ => {}
            }),
            cx.subscribe_in(&name, window, |this, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.commit_name(window, cx);
                }
            }),
        ];
        let events = backend.take_events().map(|mut events| {
            cx.spawn_in(window, async move |this, cx| {
                use futures::StreamExt as _;
                while let Some(event) = events.next().await {
                    if this
                        .update_in(cx, |this, window, cx| this.on_event(event, window, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
        });
        let extra = B::extra(window, cx);
        let forks = cx.new(|cx| super::forks::ForkBanner::new(backend.clone(), cx));
        let mut workbench = Self {
            backend,
            status: Status::Connecting,
            workspaces: Vec::new(),
            workspace: None,
            documents: Vec::new(),
            folder: None,
            editor: None,
            place: Place::Nothing,
            search,
            results: Vec::new(),
            unindexed: 0,
            research: None,
            name,
            creating: None,
            focus: cx.focus_handle(),
            extra,
            editing: Default::default(),
            forks,
            plugins: Default::default(),
            language: None,
            sidebar_open: false,
            shell: Default::default(),
            document_tree: cx.new(|cx| TreeState::new(cx)),
            empty_focus: cx.focus_handle(),
            land_pending: true,
            lists_loaded: false,
            waiting_invitations: 0,
            _events: events,
            subscriptions,
            enrollment_prompt: None,
            dismissed_prompt: None,
            deferred_enrollment_prompt: None,
            link_preview: None,
            core_plugins: super::core_plugins::CorePlugins::default(),
            bookmarks: Vec::new(),
            workspace_presets: Vec::new(),
            workspace_plugins: BTreeMap::new(),
            workspace_plugins_gen: BTreeMap::new(),
            pending_workspace_plugins: None,
            dismissed_missing_plugins: std::collections::BTreeSet::new(),
            nvim_enabled: false,
            nvim_relative_line_numbers: false,
            nvim_init_lua: String::new(),
            nvim_plugins: Vec::new(),
            nvim_runtime: None,
            nvim_config_editor: None,
            list_refresh: None,
            pending_open: None,
            pending_route: None,
            settings_view: None,
            import_status: super::transfer::ImportStatus::Idle,
            last_emitted_route: None,
            pending_plugin_attach: None,
            uploading_attachment: None,
        };
        if workbench.is_guest() {
            workbench.editing.open_mode = super::layout::OpenMode::Rendered;
        }
        workbench.refresh_lists(cx);
        if !workbench.is_guest() {
            let sync_backend = workbench.backend.clone();
            super::appearance::Appearance::set_sync_callback(
                Rc::new(move |json| {
                    drop(sync_backend.set_setting("appearance", json));
                }),
                cx,
            );
            let pkg_backend = workbench.backend.clone();
            super::appearance::Appearance::set_package_sync_callback(
                Rc::new(move |b64| {
                    drop(pkg_backend.set_setting("theme_package", b64));
                }),
                cx,
            );
            let lang_backend = workbench.backend.clone();
            super::appearance::LanguageSync::set(
                Rc::new(move |choice| {
                    let value = choice
                        .map(|lang| lang.tag().to_owned())
                        .unwrap_or_else(|| "auto".to_owned());
                    drop(lang_backend.set_setting("language", value));
                }),
                cx,
            );
        }
        workbench.load_nvim_setting(window, cx);
        workbench.load_core_plugins_setting(window, cx);
        window.focus(&workbench.focus, cx);
        workbench.start_editing(window, cx);
        let this = cx.entity().downgrade();
        super::links::on_document_link(window, cx, move |workspace, item, window, cx| {
            this.update(cx, |this, cx| this.open_item(workspace, item, window, cx))
                .ok();
        });
        let this = cx.entity().downgrade();
        super::links::on_document_hover(window, cx, move |workspace, item, pointer, window, cx| {
            this.update(cx, |this, cx| {
                this.link_hovered(workspace, item, pointer, window, cx)
            })
            .ok();
        });
        super::attachments::register(window, cx);
        workbench
    }

    pub fn backend(&self) -> &Rc<B> {
        &self.backend
    }

    /// Whether this workbench is opened from a share link as a guest.
    pub fn is_guest(&self) -> bool {
        self.backend.features().guest
    }

    /// Opens `resource` as soon as the workspace's document list has loaded.
    pub fn open_initial_document(
        &mut self,
        resource: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.is_some() && self.documents.iter().any(|doc| doc.resource == resource) {
            self.pending_open = None;
            self.open_document(resource, window, cx);
        } else {
            self.pending_open = Some(resource);
        }
    }

    /// Sets a deep-linked initial route (from the browser URL) to open once
    /// the workspace list has loaded.
    pub fn set_initial_route(
        &mut self,
        route: AppRoute,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(route, AppRoute::Home) {
            return;
        }
        self.last_emitted_route = Some(route.clone());
        match route {
            AppRoute::Settings(page) => {
                self.open_settings(page.as_deref(), window, cx);
            }
            other => {
                self.pending_route = Some(other);
            }
        }
    }

    /// Applies a route from browser Back / Forward (`popstate`) without
    /// pushing a duplicate history entry.
    pub fn navigate_route(&mut self, route: AppRoute, window: &mut Window, cx: &mut Context<Self>) {
        self.last_emitted_route = Some(route.clone());
        match route {
            AppRoute::Settings(page) => {
                if let Some(view) = self.settings_view.as_ref().and_then(WeakEntity::upgrade) {
                    if let Some(id) = page.as_deref() {
                        view.update(cx, |view, cx| view.select(id, cx));
                    }
                } else {
                    self.open_settings(page.as_deref(), window, cx);
                }
            }
            AppRoute::Document {
                workspace,
                resource,
            } => {
                if self
                    .settings_view
                    .take()
                    .and_then(|v| v.upgrade())
                    .is_some()
                {
                    window.close_all_dialogs(cx);
                }
                self.open_item(workspace, resource, window, cx);
            }
            AppRoute::Workspace(workspace) => {
                if self
                    .settings_view
                    .take()
                    .and_then(|v| v.upgrade())
                    .is_some()
                {
                    window.close_all_dialogs(cx);
                }
                if self.workspaces.iter().any(|w| w.workspace == workspace) {
                    self.select_workspace(workspace, cx);
                }
            }
            AppRoute::Home => {
                if self
                    .settings_view
                    .take()
                    .and_then(|v| v.upgrade())
                    .is_some()
                {
                    window.close_all_dialogs(cx);
                }
            }
        }
    }

    fn current_route(&self, cx: &App) -> AppRoute {
        if let Some(view) = self.settings_view.as_ref().and_then(WeakEntity::upgrade) {
            let page = view.read(cx).selected().map(str::to_owned);
            return AppRoute::Settings(page);
        }
        if let Some((workspace, resource)) = self
            .editing
            .layout
            .active_tab()
            .and_then(super::layout::Tab::document)
        {
            return AppRoute::Document {
                workspace,
                resource,
            };
        }
        if let Some(workspace) = self.workspace {
            return AppRoute::Workspace(workspace);
        }
        AppRoute::Home
    }

    fn apply_pending_route(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspaces.is_empty() {
            return;
        }
        let Some(route) = self.pending_route.take() else {
            return;
        };
        match route {
            AppRoute::Document {
                workspace,
                resource,
            } => {
                if self.workspaces.iter().any(|w| w.workspace == workspace) {
                    self.open_item(workspace, resource, window, cx);
                }
            }
            AppRoute::Workspace(workspace) => {
                if self.workspaces.iter().any(|w| w.workspace == workspace) {
                    self.select_workspace(workspace, cx);
                }
            }
            AppRoute::Settings(page) => {
                self.open_settings(page.as_deref(), window, cx);
            }
            AppRoute::Home => {}
        }
    }

    fn sync_route(&mut self, cx: &mut Context<Self>) {
        if self.is_guest() || self.pending_route.is_some() {
            return;
        }
        let route = self.current_route(cx);
        if self.last_emitted_route.as_ref() == Some(&route) {
            return;
        }
        let replace = self.last_emitted_route.is_none();
        self.last_emitted_route = Some(route.clone());
        cx.emit(WorkbenchEvent::RouteChanged { route, replace });
    }

    pub(crate) fn active_plugin_view(
        &self,
    ) -> Option<(ItemId, ItemId, Entity<super::plugins::view::PluginView>)> {
        let focused = self.editing.layout.focused;
        let (workspace, resource) = self
            .editing
            .layout
            .active_tab()
            .and_then(super::layout::Tab::document)?;
        let view = self
            .editing
            .open
            .get(&(focused, workspace, resource))
            .and_then(|open| open.view.clone())?;
        Some((workspace, resource, view))
    }

    fn plugin_view_document(
        &self,
        view: &Entity<super::plugins::view::PluginView>,
    ) -> Option<(ItemId, ItemId)> {
        self.editing
            .open
            .iter()
            .find(|(_, open)| open.view.as_ref() == Some(view))
            .map(|(&(_, workspace, resource), _)| (workspace, resource))
    }

    fn apply_pending_plugin_attach(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((view, target)) = self.pending_plugin_attach.take() else {
            return;
        };
        let Some((workspace, resource)) = self.plugin_view_document(&view) else {
            return;
        };
        let picked = B::open_file(self, Vec::new(), window, cx);
        let backend = self.backend.clone();
        cx.spawn_in(window, async move |_, cx| {
            let Some((name, content)) = picked.await else {
                return;
            };
            let result = backend
                .attach_bytes(workspace, resource, name.clone(), content)
                .await;
            cx.update(|window, cx| match result {
                Ok((_, relative_path)) => {
                    let link = super::preview::attachment_link(&name, &relative_path);
                    view.update(cx, |view, cx| view.deliver_attachment(&target, link, cx));
                }
                Err(error) => notify(window, error, cx),
            })
            .ok();
        })
        .detach();
    }

    fn active_rendered_caret(&self, cx: &App) -> Option<usize> {
        let focused = self.editing.layout.focused;
        let (workspace, resource) = self
            .editing
            .layout
            .active_tab()
            .and_then(super::layout::Tab::document)?;
        let open = self.editing.open.get(&(focused, workspace, resource))?;
        if open.as_text {
            return None;
        }
        open.rendered.as_ref()?.read(cx).caret_offset(cx)
    }

    /// Highlights editable text areas of the active plugin view (e.g. Journal
    /// composer) during a file drag. Returns `true` when an editable plugin
    /// view handled the drop indicator itself (so the outer full-window drop
    /// overlay should stay hidden).
    pub fn set_file_drop_active(&mut self, active: bool, cx: &mut Context<Self>) -> bool {
        let mut handled = false;
        let active_view = self.active_plugin_view().map(|(_, _, view)| view);
        let editable = self
            .active_tab()
            .is_some_and(|open| open.editor.read(cx).editable());
        for open in self.editing.open.values() {
            if let Some(view) = &open.view {
                let highlight = active && editable && active_view.as_ref() == Some(view);
                if highlight {
                    handled = true;
                }
                view.update(cx, |view, cx| view.set_file_drop_active(highlight, cx));
            }
        }
        handled
    }

    /// Encrypts and attaches dropped files (from Web DataTransfer or Desktop
    /// drag-and-drop) to the active Markdown editor or plugin view (e.g. Journal).
    pub fn attach_dropped_bytes(
        &mut self,
        files: Vec<(String, Vec<u8>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if files.is_empty() {
            return;
        }
        let total = files.len();
        let backend = self.backend.clone();
        // Check the active plugin view before `self.editor`, because plugin
        // tabs also keep a backing `Editor` entity in `self.editor`.
        if let Some((workspace, resource, view)) = self.active_plugin_view() {
            if !self
                .active_tab()
                .is_some_and(|open| open.editor.read(cx).editable())
            {
                return;
            }
            cx.spawn_in(window, async move |this, cx| {
                for (index, (name, bytes)) in files.into_iter().enumerate() {
                    let _ = this.update(cx, |this, cx| {
                        this.uploading_attachment = Some(UploadingAttachment {
                            current: index + 1,
                            total,
                            name: name.clone(),
                        });
                        cx.notify();
                    });
                    let result = backend
                        .attach_bytes(workspace, resource, name.clone(), bytes)
                        .await;
                    let keep = cx
                        .update(|window, cx| match result {
                            Ok((_, relative_path)) => {
                                let link = super::preview::attachment_link(&name, &relative_path);
                                view.update(cx, |view, cx| {
                                    view.deliver_attachment("composer", link, cx)
                                });
                            }
                            Err(error) => notify(window, error, cx),
                        })
                        .is_ok();
                    if !keep {
                        break;
                    }
                }
                let _ = this.update(cx, |this, cx| {
                    this.uploading_attachment = None;
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        if let Some(editor) = self.editor.clone() {
            if !editor.read(cx).editable() {
                return;
            }
            let (workspace, resource, initial_caret) = {
                let ed = editor.read(cx);
                let caret = self
                    .active_rendered_caret(cx)
                    .unwrap_or_else(|| ed.cursor_offset(cx));
                (ed.workspace(), ed.resource(), caret)
            };
            cx.spawn_in(window, async move |this, cx| {
                let mut next_offset = initial_caret;
                for (index, (name, bytes)) in files.into_iter().enumerate() {
                    let _ = this.update(cx, |this, cx| {
                        this.uploading_attachment = Some(UploadingAttachment {
                            current: index + 1,
                            total,
                            name: name.clone(),
                        });
                        cx.notify();
                    });
                    let result = backend
                        .attach_bytes(workspace, resource, name.clone(), bytes)
                        .await;
                    let keep = cx
                        .update(|window, cx| match result {
                            Ok((_, relative_path)) => {
                                let link = super::preview::attachment_link(&name, &relative_path);
                                editor.update(cx, |editor, cx| {
                                    let before_len = editor.text_len(cx);
                                    editor.insert_attachment_link_at(
                                        next_offset,
                                        &link,
                                        window,
                                        cx,
                                    );
                                    let added = editor.text_len(cx).saturating_sub(before_len);
                                    next_offset = next_offset.saturating_add(added);
                                });
                            }
                            Err(error) => notify(window, error, cx),
                        })
                        .is_ok();
                    if !keep {
                        break;
                    }
                }
                let _ = this.update(cx, |this, cx| {
                    this.uploading_attachment = None;
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// Whether this device may change the documents of `workspace`; a
    /// workspace not listed yet counts as editable until the list arrives.
    pub fn can_edit_in(&self, workspace: ItemId) -> bool {
        self.workspaces
            .iter()
            .find(|item| item.workspace == workspace)
            .is_none_or(|item| item.can_edit)
    }

    /// Whether the open document may be changed on this device.
    pub fn can_edit_open(&self, cx: &App) -> bool {
        self.editor
            .as_ref()
            .is_none_or(|editor| editor.read(cx).editable())
    }

    pub fn workspaces(&self) -> &[WorkspaceItem] {
        &self.workspaces
    }

    pub fn selected_workspace(&self) -> Option<ItemId> {
        self.workspace
    }

    pub fn documents(&self) -> &[DocumentItem] {
        &self.documents
    }

    pub fn editor(&self) -> Option<&Entity<DocumentEditor<B>>> {
        self.editor.as_ref()
    }

    /// The titles of the current search results.
    pub fn result_titles(&self) -> Vec<String> {
        self.results
            .iter()
            .map(|(hit, _)| hit.title.clone())
            .collect()
    }

    pub fn search_input(&self) -> &Entity<InputState> {
        &self.search
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn place(&self) -> Place {
        self.place
    }

    /// Handles what the backend reports.
    pub fn on_event(&mut self, event: BackendEvent, window: &mut Window, cx: &mut Context<Self>) {
        let doc_only_live = matches!(
            &event,
            BackendEvent::Changed {
                workspaces,
                documents,
                account: false,
            } if workspaces.is_empty()
                && !documents.is_empty()
                && documents.iter().all(|(ws, doc)| {
                    self.workspace == Some(*ws)
                        && self.documents.iter().any(|d| d.resource == *doc)
                })
        );
        // A fork is reported with a warning and workspace/account changes (forks.rs).
        if !doc_only_live
            && matches!(
                event,
                BackendEvent::Changed { .. } | BackendEvent::Warning(_)
            )
        {
            self.forks.update(cx, |banner, cx| banner.refresh(cx));
        }
        match event {
            BackendEvent::Status(status) => {
                if status == Status::Revoked {
                    cx.emit(WorkbenchEvent::SignedOut);
                } else if status == Status::SignedOut {
                    cx.emit(WorkbenchEvent::SignInAgain);
                }
                self.status = status;
                cx.notify();
            }
            BackendEvent::Changed {
                ref documents,
                ref workspaces,
                account,
                ..
            } => {
                if doc_only_live {
                    // Live remote typing: pull only the changed document body right
                    // away and coalesce sidebar/title/tab-list checks so the single-
                    // threaded engine worker isn't flooded per keystroke batch.
                    self.documents_changed(documents, false, window, cx);
                    self.schedule_list_refresh(window, cx);
                } else {
                    self.list_refresh = None;
                    self.refresh_lists(cx);
                    self.documents_changed(documents, true, window, cx);
                    self.close_tabs_of_lost_workspaces(workspaces, window, cx);
                    if account {
                        self.load_core_plugins_setting(window, cx);
                        self.load_nvim_setting(window, cx);
                        self.load_appearance_setting(window, cx);
                    }
                }
                B::changed(self, &event, window, cx);
                cx.notify();
            }
            BackendEvent::Warning(message) => crate::shared::workbench::notify(window, message, cx),
            BackendEvent::Rejected(reason) => crate::shared::workbench::notify(
                window,
                tr_with("workbench.rejected", &[("reason", &reason)]),
                cx,
            ),
            BackendEvent::EnrollmentPrompts(prompts) => {
                self.enrollment_prompts(prompts, window, cx);
            }
            BackendEvent::InvitationAccepted { email, .. } => {
                crate::shared::workbench::notify(
                    window,
                    tr_with("members.invited_added", &[("email", &email)]),
                    cx,
                );
                self.refresh_lists(cx);
            }
        }
    }

    /// Coalesces sidebar and open-tab metadata checks after live document edits
    /// so remote renames or trash markers still settle without blocking typing.
    fn schedule_list_refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.list_refresh = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(500))
                .await;
            this.update_in(cx, |this, window, cx| {
                this.list_refresh = None;
                this.refresh_lists(cx);
                this.check_open_documents(window, cx);
            })
            .ok();
        }));
    }

    /// Shows the first request to join the account in a dialog, as soon as
    /// it arrives and without any action of the user, and closes the dialog
    /// once its request is no longer open (sync, section 11.2). A window in
    /// the background is brought forward, since GPUI has no system
    /// notifications.
    fn enrollment_prompts(
        &mut self,
        prompts: Vec<super::model::EnrollmentPromptItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::enrollment::{EnrollmentPromptView, PromptEvent};
        use super::theme_parts::protected_dialog;
        // The newest request is the one a person is asking with now: an
        // older one may be left by a new device that gave up and asked
        // again, and stays open until it expires (sync, section 11.2).
        let newest = prompts.into_iter().last();
        // The prompt still shown: its dialog holds its view, so a dialog the
        // user closed has let it go.
        let shown = match self.enrollment_prompt.take() {
            Some((request, view)) => match view.upgrade() {
                Some(view) => Some((request, view)),
                None => {
                    self.dismissed_prompt = Some(request);
                    None
                }
            },
            None => None,
        };
        if let Some((request, view)) = shown {
            match &newest {
                // A denial stays, with its offer to sign out everywhere.
                // Remember any newer retry request so it opens once closed.
                _ if view.read(cx).denied() => {
                    self.deferred_enrollment_prompt = newest
                        .as_ref()
                        .filter(|candidate| candidate.request != request)
                        .cloned();
                }
                Some(newest) if newest.request == request => {}
                // A newer request takes the place of the one shown.
                Some(newest) => {
                    let newest = newest.clone();
                    let request = newest.request.clone();
                    view.update(cx, |view, cx| view.show(newest, cx));
                    // The emoji of the newer request are read out.
                    let focus = view.read(cx).emoji_focus.clone();
                    window.defer(cx, move |window, cx| window.focus(&focus, cx));
                    self.enrollment_prompt = Some((request, view.downgrade()));
                    if !window.is_window_active() {
                        window.activate_window();
                    }
                    return;
                }
                // Nothing is open any more.
                None => {
                    window.close_dialog(cx);
                    return;
                }
            }
            self.enrollment_prompt = Some((request, view.downgrade()));
            return;
        }
        let Some(prompt) = newest else {
            return;
        };
        if self.dismissed_prompt.as_deref() == Some(prompt.request.as_str()) {
            return;
        }
        let backend = self.backend.clone();
        let workspaces = self.workspaces.clone();
        let emoji_focus = cx.focus_handle().tab_stop(true);
        let view =
            cx.new(|_| EnrollmentPromptView::new(backend, prompt, workspaces, emoji_focus.clone()));
        let subscription = cx.subscribe_in(&view, window, |this, _, event, window, cx| {
            this.enrollment_prompt = None;
            window.close_dialog(cx);
            if let PromptEvent::SignedOutEverywhere = event {
                cx.emit(WorkbenchEvent::SignedOut);
            } else if let Some(next) = this.deferred_enrollment_prompt.take() {
                this.enrollment_prompts(vec![next], window, cx);
            }
        });
        self.subscriptions.push(subscription);
        self.enrollment_prompt = Some((view.read(cx).request().to_owned(), view.downgrade()));
        window.open_dialog(
            cx,
            protected_dialog(move |dialog, window, _| {
                dialog
                    .title(tr("enrollment.title"))
                    .w(super::settings_view::clamp_dialog_width(px(560.), window))
                    .child(view.clone())
            }),
        );
        // Focus goes to the emoji, which a screen reader then reads out with
        // what to do with them.
        window.defer(cx, move |window, cx| window.focus(&emoji_focus, cx));
        if !window.is_window_active() {
            window.activate_window();
        }
    }

    /// Loads the saved core plugin enablement toggles, bookmarks, and layout
    /// presets for this device.
    fn load_core_plugins_setting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reply = self.backend.setting("core_plugins");
        super::backend::settle_in(self, window, cx, reply, |this, result, _window, cx| {
            if let Ok(Some(json)) = result
                && let Ok(parsed) = serde_json::from_str::<super::core_plugins::CorePlugins>(&json)
            {
                this.core_plugins = parsed;
                cx.notify();
            }
        });
        let bookmarks_reply = self.backend.setting("bookmarks");
        super::backend::settle_in(
            self,
            window,
            cx,
            bookmarks_reply,
            |this, result, _window, cx| {
                if let Ok(Some(json)) = result
                    && let Ok(parsed) =
                        serde_json::from_str::<Vec<super::core_plugins::Bookmark>>(&json)
                {
                    this.bookmarks = parsed;
                    cx.notify();
                }
            },
        );
        let presets_reply = self.backend.setting("workspace_presets");
        super::backend::settle_in(
            self,
            window,
            cx,
            presets_reply,
            |this, result, _window, cx| {
                if let Ok(Some(json)) = result
                    && let Ok(parsed) = serde_json::from_str::<
                        Vec<super::core_plugins::WorkspaceLayoutPreset>,
                    >(&json)
                {
                    this.workspace_presets = parsed;
                    cx.notify();
                }
            },
        );
        if !self.is_guest() {
            self.load_appearance_setting(window, cx);
            let language_reply = self.backend.setting("language");
            super::backend::settle_in(
                self,
                window,
                cx,
                language_reply,
                |_this, result, _window, cx| {
                    if let Ok(Some(tag)) = result {
                        let choice = if tag == "auto" {
                            None
                        } else {
                            crate::i18n::Language::from_tag(&tag)
                        };
                        if let Some(lang) = choice
                            && crate::i18n::current() != lang
                        {
                            crate::i18n::apply(Some(lang), None);
                            cx.refresh_windows();
                        }
                    }
                },
            );
        }
    }

    /// Whether `(workspace, resource)` is bookmarked.
    pub fn is_bookmarked(&self, workspace: ItemId, resource: ItemId) -> bool {
        self.bookmarks
            .iter()
            .any(|b| b.workspace == workspace && b.resource == resource)
    }

    /// Toggles the bookmark of the currently open document.
    pub fn toggle_bookmark_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.core_plugins.bookmarks {
            return;
        }
        let Some((workspace, resource, title)) = self.editor.as_ref().map(|ed| {
            let ed = ed.read(cx);
            let title = self
                .documents
                .iter()
                .find(|d| d.resource == ed.resource())
                .map(|d| d.title.clone())
                .unwrap_or_else(|| tr("workbench.untitled").to_string());
            (ed.workspace(), ed.resource(), title)
        }) else {
            return;
        };
        if let Some(pos) = self
            .bookmarks
            .iter()
            .position(|b| b.workspace == workspace && b.resource == resource)
        {
            self.bookmarks.remove(pos);
            notify(window, tr("bookmarks.removed"), cx);
        } else {
            self.bookmarks.push(super::core_plugins::Bookmark {
                workspace,
                resource,
                title,
            });
            notify(window, tr("bookmarks.added"), cx);
        }
        self.persist_bookmarks(cx);
        cx.notify();
    }

    /// Removes a specific bookmark.
    pub fn remove_bookmark(&mut self, workspace: ItemId, resource: ItemId, cx: &mut Context<Self>) {
        let before = self.bookmarks.len();
        self.bookmarks
            .retain(|b| !(b.workspace == workspace && b.resource == resource));
        if self.bookmarks.len() != before {
            self.persist_bookmarks(cx);
            cx.notify();
        }
    }

    fn persist_bookmarks(&mut self, cx: &mut Context<Self>) {
        if let Ok(json) = serde_json::to_string(&self.bookmarks) {
            let reply = self.backend.set_setting("bookmarks", json);
            super::backend::settle(self, cx, reply, |_, _, _| {});
        }
    }

    /// Saves the currently open tabs under `name`.
    pub fn save_workspace_preset(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = name.trim().to_owned();
        if name.is_empty() {
            return;
        }
        let mut documents = Vec::new();
        for pane in self.editing.layout.panes() {
            for tab in &pane.tabs {
                if let Some(doc) = tab.document()
                    && !documents.contains(&doc)
                {
                    documents.push(doc);
                }
            }
        }
        let active = self
            .editing
            .layout
            .active_tab()
            .and_then(|tab| tab.document());
        let preset = super::core_plugins::WorkspaceLayoutPreset {
            name: name.clone(),
            documents,
            active,
        };
        if let Some(existing) = self.workspace_presets.iter_mut().find(|p| p.name == name) {
            *existing = preset;
        } else {
            self.workspace_presets.push(preset);
            self.workspace_presets.sort_by(|a, b| a.name.cmp(&b.name));
        }
        self.persist_workspace_presets(cx);
        notify(
            window,
            tr_with("workspaces_preset.saved", &[("name", &name)]),
            cx,
        );
        cx.notify();
    }

    /// Restores the saved layout preset named `name`.
    pub fn load_workspace_preset(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(preset) = self
            .workspace_presets
            .iter()
            .find(|p| p.name == name)
            .cloned()
        else {
            return;
        };
        for (workspace, resource) in &preset.documents {
            if self.workspace == Some(*workspace) {
                self.open_document(*resource, window, cx);
            } else {
                self.open_item(*workspace, *resource, window, cx);
            }
        }
        if let Some((workspace, resource)) = preset.active {
            if self.workspace == Some(workspace) {
                self.open_document(resource, window, cx);
            } else {
                self.open_item(workspace, resource, window, cx);
            }
        }
        notify(
            window,
            tr_with("workspaces_preset.loaded", &[("name", &preset.name)]),
            cx,
        );
    }

    /// Prompts for a preset name and saves the current tab layout.
    pub fn prompt_save_workspace_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.core_plugins.workspaces {
            return;
        }
        let input = cx.new(|cx| {
            let state =
                InputState::new(window, cx).placeholder(tr("workspaces_preset.name_placeholder"));
            state.focus(window, cx);
            state
        });
        let this = cx.entity().downgrade();
        window.open_dialog(
            cx,
            dialog_part(move |dialog, _, _| {
                let this = this.clone();
                let input_ok = input.clone();
                dialog
                    .title(tr("workspaces_preset.save_title"))
                    .w(px(360.))
                    .on_ok(move |_, window, cx| {
                        let name = input_ok.read(cx).value().to_string();
                        if name.trim().is_empty() {
                            return false;
                        }
                        this.update(cx, |wb, cx| wb.save_workspace_preset(name, window, cx))
                            .ok();
                        true
                    })
                    .child(
                        Input::new(&input)
                            .id("workspace-preset-name")
                            .aria_label(tr("workspaces_preset.name_placeholder")),
                    )
                    .footer(
                        DialogFooter::new()
                            .child(
                                DialogClose::new()
                                    .trigger(|button| button.label(tr("common.cancel"))),
                            )
                            .child(
                                DialogAction::new().child(
                                    Button::new("save-workspace-preset")
                                        .primary()
                                        .label(tr("common.save")),
                                ),
                            ),
                    )
            }),
        );
    }

    /// Opens a picker to switch to any saved workspace layout preset.
    pub fn open_workspace_presets_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.core_plugins.workspaces {
            return;
        }
        if self.workspace_presets.is_empty() {
            notify(window, tr("workspaces_preset.none"), cx);
            return;
        }
        let entries = self
            .workspace_presets
            .iter()
            .map(|p| {
                (
                    SharedString::from(p.name.clone()),
                    SharedString::from(format!("{} docs", p.documents.len())),
                    p.name.clone(),
                )
            })
            .collect();
        self.show_choice_picker(
            tr("workspaces_preset.load_title"),
            tr("workspaces_preset.load_placeholder"),
            entries,
            Rc::new(|this, name, window, cx| this.load_workspace_preset(&name, window, cx)),
            window,
            cx,
        );
    }

    fn persist_workspace_presets(&mut self, cx: &mut Context<Self>) {
        if let Ok(json) = serde_json::to_string(&self.workspace_presets) {
            let reply = self.backend.set_setting("workspace_presets", json);
            super::backend::settle(self, cx, reply, |_, _, _| {});
        }
    }

    /// Replaces the first unlinked mention of `title` in the active document
    /// with a Markdown link to `(workspace, target)`.
    pub fn link_unlinked_mention(
        &mut self,
        workspace: ItemId,
        target: ItemId,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        let current_text = editor.read(cx).body().read(cx).value().to_string();
        let link = super::tags::markdown_link(title, workspace, target);
        let Some(updated) = super::core_plugins::link_first_mention(&current_text, title, &link)
        else {
            return;
        };
        editor.update(cx, |ed, cx| {
            ed.body()
                .update(cx, |body, cx| body.set_value(updated.clone(), window, cx));
            ed.save_now(cx);
        });
        cx.notify();
    }

    /// Opens a template picker (`CorePluginId::Templates`), prioritizing
    /// documents inside a `Templates` / `テンプレート` folder if one exists.
    pub fn open_template_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.core_plugins.templates {
            return;
        }
        let Some(workspace) = self.workspace else {
            return;
        };
        let template_folders: Vec<ItemId> = self
            .documents
            .iter()
            .filter(|d| {
                d.is_folder()
                    && matches!(
                        d.title.trim().to_ascii_lowercase().as_str(),
                        "templates" | "template" | "テンプレート"
                    )
            })
            .map(|d| d.resource)
            .collect();
        let candidates: Vec<&DocumentItem> = if !template_folders.is_empty() {
            let in_folder: Vec<&DocumentItem> = self
                .documents
                .iter()
                .filter(|d| {
                    !d.is_folder()
                        && d.parent
                            .is_some_and(|parent| template_folders.contains(&parent))
                })
                .collect();
            if in_folder.is_empty() {
                self.documents.iter().filter(|d| !d.is_folder()).collect()
            } else {
                in_folder
            }
        } else {
            self.documents.iter().filter(|d| !d.is_folder()).collect()
        };
        if candidates.is_empty() {
            notify(window, tr("templates.none"), cx);
            return;
        }
        let entries = candidates
            .into_iter()
            .map(|d| {
                (
                    SharedString::from(super::text::display_title(&d.title)),
                    SharedString::default(),
                    d.resource,
                )
            })
            .collect();
        self.show_picker(
            tr("templates.pick_title"),
            tr("templates.pick_placeholder"),
            entries,
            Rc::new(move |this, template_id, window, cx| {
                this.insert_template(workspace, template_id, window, cx)
            }),
            window,
            cx,
        );
    }

    fn insert_template(
        &mut self,
        workspace: ItemId,
        template_id: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_title = self
            .editor
            .as_ref()
            .and_then(|ed| {
                let res = ed.read(cx).resource();
                self.documents
                    .iter()
                    .find(|d| d.resource == res)
                    .map(|d| d.title.clone())
            })
            .unwrap_or_default();
        let target_doc = self.focused_document();
        let reply = self.backend.document_text(workspace, template_id);
        super::backend::settle_in(self, window, cx, reply, move |this, result, window, cx| {
            if this.focused_document() != target_doc {
                return;
            }
            let Ok(raw) = result else {
                return;
            };
            let now_ms = super::text::now_millis() as i64;
            let date = super::plugins::template::format_local(now_ms, "%Y-%m-%d");
            let time = super::plugins::template::format_local(now_ms, "%H:%M");
            let expanded = super::core_plugins::expand_template(&raw, &current_title, &date, &time);
            this.insert_text_at_caret(&expanded, 0, window, cx);
        });
    }

    /// Opens today's daily note (`YYYY-MM-DD`), creating it (with a matching
    /// daily template if present) when it does not exist yet (`CorePluginId::DailyNotes`).
    pub fn open_daily_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.core_plugins.daily_notes {
            return;
        }
        let Some(workspace) = self.workspace else {
            return;
        };
        let now_ms = super::text::now_millis() as i64;
        let today = super::plugins::template::format_local(now_ms, "%Y-%m-%d");
        let time = super::plugins::template::format_local(now_ms, "%H:%M");
        if let Some(existing) = super::core_plugins::find_daily_note(&self.documents, &today) {
            self.open_document(existing, window, cx);
            return;
        }
        if self.is_guest() || !self.can_edit_in(workspace) {
            return;
        }
        let parent = super::core_plugins::find_daily_folder(&self.documents);
        if let Some(template_id) = super::core_plugins::find_daily_template(&self.documents) {
            let reply = self.backend.document_text(workspace, template_id);
            super::backend::settle_in(self, window, cx, reply, move |this, result, window, cx| {
                let body = match result {
                    Ok(raw) if !raw.trim().is_empty() => {
                        super::core_plugins::expand_template(&raw, &today, &today, &time)
                    }
                    _ => format!("# {today}\n\n"),
                };
                this.create_daily_note(workspace, parent, today, body, window, cx);
            });
        } else {
            let body = format!("# {today}\n\n");
            self.create_daily_note(workspace, parent, today, body, window, cx);
        }
    }

    fn create_daily_note(
        &mut self,
        workspace: ItemId,
        parent: Option<ItemId>,
        title: String,
        body: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let create = self.backend.create_document(
            workspace,
            title,
            refmd_web_api::KIND_MARKDOWN.into(),
            parent,
        );
        super::backend::settle_in(self, window, cx, create, move |this, result, window, cx| {
            let Ok(new_id) = result else {
                return;
            };
            let write = this.backend.set_text(workspace, new_id, body);
            super::backend::settle_in(this, window, cx, write, move |this, _, window, cx| {
                this.open_item(workspace, new_id, window, cx);
            });
        });
    }

    /// Prompts for a title and extracts the current selection (or active block)
    /// into a new document, replacing it with a link (`CorePluginId::NoteComposer`).
    pub fn prompt_extract_to_new_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.core_plugins.note_composer {
            return;
        }
        let Some((workspace, current_res, selected_text, range)) = self.selected_extract_range(cx)
        else {
            notify(window, tr("composer.no_selection"), cx);
            return;
        };
        let default_title = super::core_plugins::default_extract_title(&selected_text);
        let input = cx.new(|cx| {
            let mut state =
                InputState::new(window, cx).placeholder(tr("composer.new_title_placeholder"));
            state.set_value(default_title, window, cx);
            state.focus(window, cx);
            state
        });
        let this = cx.entity().downgrade();
        window.open_dialog(
            cx,
            dialog_part(move |dialog, _, _| {
                let this = this.clone();
                let input_ok = input.clone();
                let extracted = selected_text.clone();
                let range = range.clone();
                dialog
                    .title(tr("composer.extract_title"))
                    .w(px(400.))
                    .on_ok(move |_, window, cx| {
                        let title = input_ok.read(cx).value().trim().to_owned();
                        if title.is_empty() {
                            return false;
                        }
                        this.update(cx, |wb, cx| {
                            wb.extract_to_new_note(
                                workspace,
                                current_res,
                                title,
                                extracted.clone(),
                                range.clone(),
                                window,
                                cx,
                            )
                        })
                        .ok();
                        true
                    })
                    .child(
                        Input::new(&input)
                            .id("composer-extract-title")
                            .aria_label(tr("composer.new_title_placeholder")),
                    )
                    .footer(
                        DialogFooter::new()
                            .child(
                                DialogClose::new()
                                    .trigger(|button| button.label(tr("common.cancel"))),
                            )
                            .child(
                                DialogAction::new().child(
                                    Button::new("composer-extract-confirm")
                                        .primary()
                                        .label(tr("composer.extract_action")),
                                ),
                            ),
                    )
            }),
        );
    }

    fn selected_extract_range(
        &self,
        cx: &App,
    ) -> Option<(ItemId, ItemId, String, std::ops::Range<usize>)> {
        let tab = self.active_tab()?;
        let ed = tab.editor.read(cx);
        let (workspace, resource) = (ed.workspace(), ed.resource());
        let body = ed.body().read(cx);
        let full = body.value().to_string();
        let range = body.selected_range();
        if !range.is_empty() && range.end <= full.len() {
            let slice = full[range.clone()].to_owned();
            if !slice.trim().is_empty() {
                return Some((workspace, resource, slice, range));
            }
        }
        if let Some(rendered) = &tab.rendered
            && let Some(active) = rendered.read(cx).active_range()
            && active.end <= full.len()
        {
            let slice = full[active.clone()].to_owned();
            if !slice.trim().is_empty() {
                return Some((workspace, resource, slice, active));
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn extract_to_new_note(
        &mut self,
        workspace: ItemId,
        current_res: ItemId,
        title: String,
        extracted: String,
        range: std::ops::Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let parent = self
            .documents
            .iter()
            .find(|d| d.resource == current_res)
            .and_then(|d| d.parent);
        let create = self.backend.create_document(
            workspace,
            title.clone(),
            refmd_web_api::KIND_MARKDOWN.into(),
            parent,
        );
        super::backend::settle_in(self, window, cx, create, move |this, result, window, cx| {
            let Ok(new_id) = result else {
                return;
            };
            let write = this.backend.set_text(workspace, new_id, extracted);
            super::backend::settle_in(this, window, cx, write, move |this, _, window, cx| {
                let link = super::tags::markdown_link(&title, workspace, new_id);
                if let Some(editor) = this.editor.clone()
                    && editor.read(cx).resource() == current_res
                {
                    let full = editor.read(cx).body().read(cx).value().to_string();
                    if range.end <= full.len() {
                        let mut updated = String::with_capacity(full.len() + link.len());
                        updated.push_str(&full[..range.start]);
                        updated.push_str(&link);
                        updated.push_str(&full[range.end..]);
                        editor.update(cx, |ed, cx| {
                            ed.body()
                                .update(cx, |body, cx| body.set_value(updated, window, cx));
                            ed.save_now(cx);
                        });
                    }
                }
                this.select_workspace(workspace, cx);
                notify(
                    window,
                    tr_with("composer.extracted", &[("title", &title)]),
                    cx,
                );
            });
        });
    }

    /// Opens a picker to merge the current document's contents into another
    /// document (`CorePluginId::NoteComposer`).
    pub fn open_merge_document_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.core_plugins.note_composer {
            return;
        }
        let Some((workspace, current_res)) = self.editor.as_ref().map(|ed| {
            let ed = ed.read(cx);
            (ed.workspace(), ed.resource())
        }) else {
            return;
        };
        let entries: Vec<_> = self
            .documents
            .iter()
            .filter(|d| !d.is_folder() && d.resource != current_res)
            .map(|d| {
                (
                    SharedString::from(super::text::display_title(&d.title)),
                    SharedString::default(),
                    d.resource,
                )
            })
            .collect();
        if entries.is_empty() {
            notify(window, tr("composer.no_target"), cx);
            return;
        }
        self.show_picker(
            tr("composer.merge_title"),
            tr("composer.merge_placeholder"),
            entries,
            Rc::new(move |this, target, window, cx| {
                this.merge_into_document(workspace, current_res, target, window, cx)
            }),
            window,
            cx,
        );
    }

    fn merge_into_document(
        &mut self,
        workspace: ItemId,
        source_res: ItemId,
        target_res: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        if editor.read(cx).resource() != source_res {
            return;
        }
        let source_text = editor.read(cx).body().read(cx).value().to_string();
        let target_title = self
            .documents
            .iter()
            .find(|d| d.resource == target_res)
            .map(|d| d.title.clone())
            .unwrap_or_default();
        let read_target = self.backend.document_text(workspace, target_res);
        super::backend::settle_in(
            self,
            window,
            cx,
            read_target,
            move |this, result, window, cx| {
                let Ok(existing) = result else {
                    return;
                };
                let merged = if existing.trim().is_empty() {
                    source_text
                } else {
                    format!("{}\n\n{}", existing.trim_end(), source_text)
                };
                let write = this.backend.set_text(workspace, target_res, merged);
                super::backend::settle_in(this, window, cx, write, move |this, _, window, cx| {
                    this.open_document(target_res, window, cx);
                    notify(
                        window,
                        tr_with("composer.merged", &[("title", &target_title)]),
                        cx,
                    );
                });
            },
        );
    }

    /// Enables or disables a built-in core plugin and persists the setting on
    /// this device.
    pub fn set_core_plugin(
        &mut self,
        id: super::core_plugins::CorePluginId,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if self.core_plugins.is_enabled(id) == enabled {
            return;
        }
        self.core_plugins.set_enabled(id, enabled);
        if let Ok(json) = serde_json::to_string(&self.core_plugins) {
            let reply = self.backend.set_setting("core_plugins", json);
            super::backend::settle(self, cx, reply, |_, _, _| {});
        }
        if id == super::core_plugins::CorePluginId::PagePreview && !enabled {
            self.link_preview = None;
        }
        cx.notify();
    }

    /// Loads the saved Neovim configuration (`init.lua`, Pure Lua plugins, and
    /// enabled toggle) for this device in order so the first boot uses them.
    fn load_appearance_setting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_guest() {
            return;
        }
        let pkg_reply = self.backend.setting("theme_package");
        let appearance_reply = self.backend.setting("appearance");
        let handle = window.window_handle();
        cx.spawn(async move |_, cx| {
            let pkg = pkg_reply.await.ok().flatten();
            let appearance = appearance_reply.await.ok().flatten();
            super::appearance::Appearance::apply_synced_package_and_json(
                pkg, appearance, handle, cx,
            )
            .await;
        })
        .detach();
    }

    fn load_nvim_setting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let init_reply = self.backend.setting("nvim_init_lua");
        super::backend::settle_in(self, window, cx, init_reply, |this, result, window, cx| {
            if let Ok(Some(code)) = result {
                this.nvim_init_lua = code;
            }
            let plugins_reply = this.backend.setting("nvim_plugins");
            super::backend::settle_in(
                this,
                window,
                cx,
                plugins_reply,
                |this, result, window, cx| {
                    if let Ok(Some(json)) = result
                        && let Ok(plugins) =
                            serde_json::from_str::<Vec<super::nvim::NvimPlugin>>(&json)
                    {
                        this.nvim_plugins = plugins;
                    }
                    let rel_reply = this.backend.setting("nvim_relative_line_numbers");
                    super::backend::settle_in(
                        this,
                        window,
                        cx,
                        rel_reply,
                        |this, result, window, cx| {
                            if matches!(result, Ok(Some(ref val)) if val == "true") {
                                this.set_nvim_relative_line_numbers(true, cx);
                            }
                            let mode_reply = this.backend.setting("nvim_mode");
                            super::backend::settle_in(
                                this,
                                window,
                                cx,
                                mode_reply,
                                |this, result, window, cx| {
                                    if matches!(result, Ok(Some(ref val)) if val == "true") {
                                        this.set_nvim_mode(true, window, cx);
                                    }
                                },
                            );
                        },
                    );
                },
            );
        });
    }

    /// Current Neovim user configuration (`init.lua` + Pure Lua plugins).
    fn nvim_config(&self) -> super::nvim::NvimConfig {
        super::nvim::NvimConfig {
            init_lua: self.nvim_init_lua.clone(),
            plugins: self.nvim_plugins.clone(),
        }
    }

    fn apply_nvim_runtime(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let runtime = self.nvim_runtime.clone();
        let rel = self.nvim_relative_line_numbers;
        for view in self.editing.open.values() {
            let rt = runtime.clone();
            view.editor.update(cx, |editor, cx| {
                editor.set_nvim(rt, window, cx);
                editor.set_relative_line_numbers(rel, cx);
            });
        }
        cx.notify();
    }

    fn launch_nvim(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reply = self.backend.start_nvim(self.nvim_config());
        settle_in(self, window, cx, reply, |this, result, window, cx| {
            if !this.nvim_enabled {
                return;
            }
            match result {
                Ok(rt) => {
                    this.nvim_runtime = Some(rt);
                }
                Err(err) => {
                    this.nvim_enabled = false;
                    let save = this.backend.set_setting("nvim_mode", "false".into());
                    super::backend::settle(this, cx, save, |_, _, _| {});
                    notify(window, err, cx);
                }
            }
            this.apply_nvim_runtime(window, cx);
        });
    }

    /// Restarts the Neovim runtime with the latest `init.lua` and Pure Lua
    /// plugins if Neovim mode is currently enabled.
    pub fn restart_nvim(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.nvim_enabled {
            return;
        }
        self.nvim_runtime = None;
        self.apply_nvim_runtime(window, cx);
        self.launch_nvim(window, cx);
    }

    /// Saves `init.lua` on this device and restarts Neovim when enabled.
    pub fn save_nvim_init_lua(
        &mut self,
        code: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.nvim_init_lua = code.clone();
        let reply = self.backend.set_setting("nvim_init_lua", code);
        super::backend::settle(self, cx, reply, |_, _, _| {});
        self.restart_nvim(window, cx);
        notify(window, tr("nvim.saved_init"), cx);
    }

    /// Adds or replaces a single-file Pure Lua plugin module on this device
    /// and restarts Neovim when enabled.
    pub fn add_nvim_plugin(
        &mut self,
        name: String,
        code: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let name = name.trim().to_owned();
        if name.is_empty() || code.trim().is_empty() {
            notify(window, tr("nvim.plugin_invalid"), cx);
            return false;
        }
        self.install_nvim_plugin(super::nvim::NvimPlugin::single(name, code), window, cx);
        true
    }

    /// Installs or updates a Pure Lua plugin package (single-file or ZIP) on
    /// this device and restarts Neovim when enabled.
    pub fn install_nvim_plugin(
        &mut self,
        plugin: super::nvim::NvimPlugin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let label = plugin.name.clone();
        let module = plugin.module.clone();
        let count = plugin.modules.len();
        if let Some(existing) = self.nvim_plugins.iter_mut().find(|p| p.name == plugin.name) {
            *existing = plugin;
        } else {
            self.nvim_plugins.push(plugin);
            self.nvim_plugins.sort_by(|a, b| a.name.cmp(&b.name));
        }
        if let Ok(json) = serde_json::to_string(&self.nvim_plugins) {
            let reply = self.backend.set_setting("nvim_plugins", json);
            super::backend::settle(self, cx, reply, |_, _, _| {});
        }
        self.restart_nvim(window, cx);
        if count > 1 {
            notify(
                window,
                tr_with(
                    "nvim.plugin_imported",
                    &[
                        ("name", &label),
                        ("module", &module),
                        ("count", &count.to_string()),
                    ],
                ),
                cx,
            );
        } else {
            notify(window, tr("nvim.plugin_added"), cx);
        }
        cx.notify();
    }

    /// Opens a file picker for a `.zip` archive of a Pure Lua Neovim plugin
    /// (such as a GitHub "Download ZIP" archive) and installs all `lua/**/*.lua`
    /// modules it contains.
    pub fn import_nvim_plugin_zip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let file = B::open_file(self, vec!["zip".into()], window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let Some((name, bytes)) = file.await else {
                return;
            };
            let parsed = super::nvim::NvimPlugin::from_zip(&name, &bytes);
            this.update_in(cx, |this, window, cx| match parsed {
                Ok(plugin) => this.install_nvim_plugin(plugin, window, cx),
                Err(err) => notify(window, err, cx),
            })
            .ok();
        })
        .detach();
    }

    /// Removes a Pure Lua plugin module by name on this device and restarts
    /// Neovim when enabled.
    pub fn remove_nvim_plugin(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.nvim_plugins.len();
        self.nvim_plugins.retain(|p| p.name != name);
        if self.nvim_plugins.len() == before {
            return;
        }
        if let Ok(json) = serde_json::to_string(&self.nvim_plugins) {
            let reply = self.backend.set_setting("nvim_plugins", json);
            super::backend::settle(self, cx, reply, |_, _, _| {});
        }
        self.restart_nvim(window, cx);
        notify(window, tr("nvim.plugin_removed"), cx);
        cx.notify();
    }

    /// Opens `init.lua` in the main editor area.
    pub fn open_nvim_init_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let initial = self.nvim_init_lua.clone();
        let view = cx.new(|cx| {
            super::nvim_config_view::NvimConfigEditor::new(
                this,
                super::nvim_config_view::NvimConfigTarget::InitLua,
                initial,
                window,
                cx,
            )
        });
        self.nvim_config_editor = Some(view);
        cx.notify();
    }

    /// Opens a Pure Lua plugin module in the main editor area (creating it on save
    /// if it does not exist yet).
    pub fn open_nvim_plugin_editor(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let name = name.trim().to_owned();
        if name.is_empty() {
            notify(window, tr("nvim.plugin_name_required"), cx);
            return false;
        }
        let initial = self
            .nvim_plugins
            .iter()
            .find(|p| p.name == name)
            .and_then(|p| p.single_code())
            .map(str::to_owned)
            .unwrap_or_default();
        let this = cx.entity().downgrade();
        let view = cx.new(|cx| {
            super::nvim_config_view::NvimConfigEditor::new(
                this,
                super::nvim_config_view::NvimConfigTarget::Plugin(name),
                initial,
                window,
                cx,
            )
        });
        self.nvim_config_editor = Some(view);
        cx.notify();
        true
    }

    /// Closes the main-area Neovim Lua editor and returns focus to the active document.
    pub fn close_nvim_config_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.nvim_config_editor = None;
        self.focus_active(window, cx);
        cx.notify();
    }

    pub(crate) fn set_import_status(
        &mut self,
        status: super::transfer::ImportStatus,
        cx: &mut Context<Self>,
    ) {
        self.import_status = status;
        if let Some(view) = self.settings_view.as_ref().and_then(|v| v.upgrade()) {
            view.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// Toggles Neovim mode on or off and persists the choice.
    pub fn toggle_nvim_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_nvim_mode(!self.nvim_enabled, window, cx);
    }

    /// Enables or disables Neovim mode, starting or stopping the WASI runtime
    /// and updating all open document editors.
    pub fn set_nvim_mode(&mut self, enabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.nvim_enabled = enabled;
        let reply = self
            .backend
            .set_setting("nvim_mode", if enabled { "true" } else { "false" }.into());
        super::backend::settle(self, cx, reply, |_, _, _| {});
        if enabled {
            if self.nvim_runtime.is_none() {
                self.launch_nvim(window, cx);
            } else {
                self.apply_nvim_runtime(window, cx);
            }
        } else {
            self.nvim_runtime = None;
            self.apply_nvim_runtime(window, cx);
        }
    }

    /// Enables or disables relative line numbers in rendered editing for Neovim
    /// mode, persisting the setting on this device.
    pub fn set_nvim_relative_line_numbers(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.nvim_relative_line_numbers = enabled;
        let reply = self.backend.set_setting(
            "nvim_relative_line_numbers",
            if enabled { "true" } else { "false" }.into(),
        );
        super::backend::settle(self, cx, reply, |_, _, _| {});
        for view in self.editing.open.values() {
            view.editor.update(cx, |editor, cx| {
                editor.set_relative_line_numbers(enabled, cx);
            });
        }
        cx.notify();
    }

    /// Handles workbench-level actions emitted from Neovim (`:w`, `<C-w>v`, `gt`, etc.).
    pub(crate) fn handle_nvim_action(
        &mut self,
        action: &super::nvim::NvimWorkbenchAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::nvim::NvimWorkbenchAction;
        match action {
            NvimWorkbenchAction::Save => {}
            NvimWorkbenchAction::Vsplit => {
                self.run_command(super::commands::Command::SplitRight, window, cx)
            }
            NvimWorkbenchAction::Hsplit => {
                self.run_command(super::commands::Command::SplitDown, window, cx)
            }
            NvimWorkbenchAction::ClosePane => {
                self.run_command(super::commands::Command::ClosePane, window, cx)
            }
            NvimWorkbenchAction::NextPane
            | NvimWorkbenchAction::FocusRight
            | NvimWorkbenchAction::FocusDown => {
                self.run_command(super::commands::Command::FocusNextPane, window, cx)
            }
            NvimWorkbenchAction::FocusLeft | NvimWorkbenchAction::FocusUp => {
                self.run_command(super::commands::Command::FocusPreviousPane, window, cx)
            }
            NvimWorkbenchAction::NextTab => {
                self.run_command(super::commands::Command::NextTab, window, cx)
            }
            NvimWorkbenchAction::PrevTab => {
                self.run_command(super::commands::Command::PreviousTab, window, cx)
            }
            NvimWorkbenchAction::QuickOpen => {
                self.run_command(super::commands::Command::ShowCommands, window, cx)
            }
            NvimWorkbenchAction::SearchAll => {
                self.run_command(super::commands::Command::SearchDocuments, window, cx)
            }
            NvimWorkbenchAction::ToggleSidebar => {
                self.run_command(super::commands::Command::ToggleLeftSidebar, window, cx)
            }
        }
    }

    /// Reads the workspace and document lists again.
    pub fn refresh_lists(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.workspaces();
        settle(self, cx, reply, |this, result, cx| {
            let Ok(workspaces) = result else {
                return;
            };
            this.workspaces = workspaces;
            this.lists_loaded = true;
            // Without a workspace, say whether one is about to come.
            if this.workspaces.is_empty() {
                let reply = this.backend.waiting_invitations();
                settle(this, cx, reply, |this, result, cx| {
                    this.waiting_invitations = result.unwrap_or(0);
                    cx.notify();
                });
            }
            // A role or a device's scope may have changed what may be edited.
            this.sync_editability(cx);
            if let Some((_, weak)) = &this.enrollment_prompt
                && let Some(view) = weak.upgrade()
            {
                let workspaces = this.workspaces.clone();
                view.update(cx, |view, cx| view.set_workspaces(workspaces, cx));
            }
            if this
                .workspace
                .is_none_or(|selected| !this.workspaces.iter().any(|w| w.workspace == selected))
            {
                this.workspace = this.workspaces.first().map(|workspace| workspace.workspace);
            }
            // Load E2EE-synced shared plugins for all known workspaces so active
            // workspace switching and new-workspace recommendations stay fresh.
            let ws_ids: Vec<ItemId> = this.workspaces.iter().map(|w| w.workspace).collect();
            for ws_id in ws_ids {
                this.load_workspace_plugins(ws_id, cx);
            }
            match this.workspace {
                Some(workspace) => {
                    let reply = this.backend.documents(workspace);
                    settle(this, cx, reply, move |this, result, cx| {
                        if this.workspace == Some(workspace) {
                            this.documents = result.unwrap_or_default();
                            cx.notify();
                        }
                    });
                }
                None => this.documents.clear(),
            }
            this.update_results(cx);
            cx.notify();
        });
    }

    fn update_results(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_owned();
        if query.is_empty() {
            self.results.clear();
            self.unindexed = 0;
            self.research = None;
            cx.notify();
            return;
        }
        let reply = self.backend.search(query);
        settle(self, cx, reply, |this, result, cx| {
            // While documents wait to be indexed, results may be incomplete;
            // the search runs again as indexing goes on.
            this.unindexed = this.backend.unindexed_documents();
            this.research = (this.unindexed > 0).then(|| {
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(1))
                        .await;
                    this.update(cx, |this, cx| this.update_results(cx)).ok();
                })
            });
            let names: BTreeMap<ItemId, SharedString> = this
                .workspaces
                .iter()
                .map(|workspace| (workspace.workspace, workspace_name(workspace)))
                .collect();
            this.results = result
                .unwrap_or_default()
                .into_iter()
                .map(|hit| {
                    let name = names.get(&hit.workspace).cloned().unwrap_or_default();
                    (hit, name)
                })
                .collect();
            cx.notify();
        });
    }

    pub fn select_workspace(&mut self, workspace: ItemId, cx: &mut Context<Self>) {
        if self.workspace != Some(workspace) {
            self.save_editor(cx);
            self.workspace = Some(workspace);
            self.folder = None;
            self.place = Place::Nothing;
        }
        self.refresh_lists(cx);
    }

    pub fn save_editor(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = &self.editor {
            editor.update(cx, |editor, cx| editor.save_now(cx));
        }
    }

    pub fn open_document(&mut self, resource: ItemId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace else {
            return;
        };
        let Some(document) = self
            .documents
            .iter()
            .find(|d| d.resource == resource)
            .cloned()
        else {
            return;
        };
        if document.is_folder() {
            self.folder = Some(resource);
            B::folder_selected(self, resource, window, cx);
            if let Some(workspace) = self.workspace {
                self.notify_folder_opened(workspace, resource, window, cx);
            }
            cx.notify();
            return;
        }
        self.save_editor(cx);
        self.place = Place::Nothing;
        self.folder = document.parent;
        self.sidebar_open = false;
        self.open_tab(workspace, resource, &document.title, window, cx);
    }

    /// Opens a document of one of the user's workspaces that a link names.
    pub fn open_item(
        &mut self,
        workspace: ItemId,
        resource: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.workspaces.iter().any(|w| w.workspace == workspace) {
            crate::shared::workbench::notify(window, tr("links.unavailable"), cx);
            return;
        }
        self.select_workspace(workspace, cx);
        let reply = self.backend.documents(workspace);
        settle_in(self, window, cx, reply, move |this, result, window, cx| {
            if this.workspace != Some(workspace) {
                return;
            }
            if let Ok(documents) = result {
                this.documents = documents;
            }
            if this.documents.iter().any(|d| d.resource == resource) {
                this.open_document(resource, window, cx);
            } else {
                crate::shared::workbench::notify(window, tr("links.unavailable"), cx);
            }
        });
    }

    pub(crate) fn open_hit(
        &mut self,
        hit: &SearchItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = hit.workspace;
        self.select_workspace(workspace, cx);
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.results.clear();
        let resource = hit.resource;
        let reply = self.backend.documents(workspace);
        settle_in(self, window, cx, reply, move |this, result, window, cx| {
            if this.workspace != Some(workspace) {
                return;
            }
            if let Ok(documents) = result {
                this.documents = documents;
            }
            this.open_document(resource, window, cx);
            if let Some(editor) = &this.editor {
                editor.update(cx, |editor, cx| {
                    editor.body().update(cx, |body, cx| body.focus(window, cx))
                });
            }
        });
    }

    pub fn new_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace else {
            crate::shared::workbench::notify(window, tr("workbench.create_workspace_first"), cx);
            return;
        };
        if !self.can_edit_in(workspace) {
            crate::shared::workbench::notify(window, tr("workbench.read_only_workspace"), cx);
            return;
        }
        let reply = self.backend.create_document(
            workspace,
            String::new(),
            KIND_MARKDOWN.to_owned(),
            self.folder,
        );
        settle_in(
            self,
            window,
            cx,
            reply,
            move |this, result, window, cx| match result {
                Ok(resource) => {
                    let reply = this.backend.documents(workspace);
                    settle_in(this, window, cx, reply, move |this, result, window, cx| {
                        if this.workspace != Some(workspace) {
                            return;
                        }
                        if let Ok(documents) = result {
                            this.documents = documents;
                        }
                        this.send_event("document.created", Some((workspace, resource)), cx);
                        // A new document opens in a new tab.
                        this.open_in_new_tab(resource, window, cx);
                        if let Some(editor) = &this.editor {
                            editor.update(cx, |editor, cx| editor.focus_title(window, cx));
                        }
                    });
                }
                Err(error) => crate::shared::workbench::notify(window, error, cx),
            },
        );
    }

    pub fn new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace else {
            crate::shared::workbench::notify(window, tr("workbench.create_workspace_first"), cx);
            return;
        };
        if !self.can_edit_in(workspace) {
            crate::shared::workbench::notify(window, tr("workbench.read_only_workspace"), cx);
            return;
        }
        self.ask_name(Creating::Folder, window, cx);
    }

    pub fn new_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_name(Creating::Workspace, window, cx);
    }

    fn ask_name(&mut self, creating: Creating, window: &mut Window, cx: &mut Context<Self>) {
        self.creating = Some(creating);
        if creating == Creating::Workspace {
            self.pending_workspace_plugins = Some(self.recommended_new_workspace_plugins());
        } else {
            self.pending_workspace_plugins = None;
        }
        self.name.update(cx, |name, cx| {
            name.set_value("", window, cx);
            name.focus(window, cx);
        });
        let (title, label, action) = match creating {
            Creating::Workspace => (
                tr("workbench.new_workspace"),
                tr("workbench.workspace_name"),
                tr("workbench.create_workspace"),
            ),
            Creating::Folder => (
                tr("workbench.new_folder"),
                tr("tree.folder_name"),
                tr("workbench.create_folder"),
            ),
        };
        let name = self.name.clone();
        let this = cx.entity().downgrade();
        window.open_dialog(
            cx,
            dialog_part(move |dialog, _, cx| {
                let this_ok = this.clone();
                let mut plugin_rows = Vec::new();
                if creating == Creating::Workspace
                    && let Some(wb) = this.upgrade()
                {
                    let (pending, installed) = {
                        let read = wb.read(cx);
                        let pending = read.pending_workspace_plugins.clone().unwrap_or_default();
                        let installed = read
                            .plugin_host()
                            .map(|h| h.installed())
                            .unwrap_or_default();
                        (pending, installed)
                    };
                    for (idx, (id, checked)) in pending.plugins.into_iter().enumerate() {
                        let title = installed
                            .iter()
                            .find(|p| p.id == id)
                            .map(|p| super::plugins::localized(&p.manifest.name))
                            .unwrap_or_else(|| id.clone());
                        let wb_toggle = this.clone();
                        let toggle_id = id.clone();
                        plugin_rows.push(
                            gpui_kit::component::checkbox::Checkbox::new(SharedString::from(
                                format!("new-workspace-plugin-{idx}"),
                            ))
                            .label(title)
                            .checked(checked)
                            .on_click(move |checked, _, cx| {
                                wb_toggle
                                    .update(cx, |wb, cx| {
                                        if let Some(cfg) = wb.pending_workspace_plugins.as_mut() {
                                            cfg.set_enabled(toggle_id.clone(), *checked);
                                            cx.notify();
                                        }
                                    })
                                    .ok();
                            })
                            .into_any_element(),
                        );
                    }
                }
                // The dialog's own confirmation runs the creation, which closes
                // the dialog once it succeeds and keeps it open with the name
                // otherwise.
                dialog
                    .title(title.clone())
                    .w(px(420.))
                    .on_ok(move |_, window, cx| {
                        this_ok
                            .update(cx, |this, cx| this.commit_name(window, cx))
                            .ok();
                        false
                    })
                    .child(
                        v_flex()
                            .gap_3()
                            .child(
                                v_flex()
                                    .gap_2()
                                    .child(Label::new(label.clone()).text_sm())
                                    .child(
                                        Input::new(&name)
                                            .id("name-input")
                                            .aria_label(label.clone()),
                                    ),
                            )
                            .when(!plugin_rows.is_empty(), |box_| {
                                box_.child(
                                    v_flex()
                                        .gap_2()
                                        .pt_1()
                                        .child(
                                            Label::new(tr("workspace.new_plugins_heading"))
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground),
                                        )
                                        .children(plugin_rows),
                                )
                            }),
                    )
                    .footer(
                        DialogFooter::new()
                            .child(
                                DialogClose::new()
                                    .trigger(|button| button.label(tr("common.cancel"))),
                            )
                            .child(DialogAction::new().child(
                                Button::new("create-named").primary().label(action.clone()),
                            )),
                    )
            }),
        );
    }

    fn commit_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(creating) = self.creating else {
            return;
        };
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            crate::shared::workbench::notify(window, tr("workbench.enter_name"), cx);
            return;
        }
        // Enter both confirms the dialog and submits its field: the second
        // finds nothing being created and does nothing.
        self.creating = None;
        let reply = match creating {
            Creating::Workspace => self.backend.create_workspace(name),
            Creating::Folder => {
                let Some(workspace) = self.workspace else {
                    return;
                };
                self.backend
                    .create_document(workspace, name, KIND_FOLDER.to_owned(), self.folder)
            }
        };
        settle_in(
            self,
            window,
            cx,
            reply,
            move |this, result, window, cx| match result {
                Ok(created) => {
                    match creating {
                        Creating::Workspace => {
                            this.workspace = Some(created);
                            this.editor = None;
                            this.folder = None;
                            this.place = Place::Nothing;
                            if let Some(config) = this.pending_workspace_plugins.take() {
                                this.save_workspace_plugins(created, config, cx);
                            }
                        }
                        Creating::Folder => this.folder = Some(created),
                    }
                    window.close_dialog(cx);
                    // Focus goes to what was created, in its tree (WCAG
                    // 2.4.3), rather than to the window.
                    let tree = match creating {
                        Creating::Workspace | Creating::Folder => this.document_tree.clone(),
                    };
                    tree.update(cx, |tree, _| tree.cursor = Some(created));
                    let focus = tree.read(cx).focus.clone();
                    window.focus(&focus, cx);
                    this.refresh_lists(cx);
                }
                Err(error) => {
                    // The dialog stays open with the name, to try again.
                    this.creating = Some(creating);
                    crate::shared::workbench::notify(window, error, cx);
                }
            },
        );
    }

    pub(crate) fn confirm_sign_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let server = self.backend.label();
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                alert
                    .title(tr_with("workbench.sign_out_title", &[("server", &server)]))
                    .description(tr("workbench.sign_out_hint"))
                    .confirm()
                    .ok_text(tr("workbench.sign_out"))
                    .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |_, cx| cx.emit(WorkbenchEvent::SignedOut))
                            .ok();
                        true
                    })
            }),
        );
    }

    pub(crate) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_left_view(super::shell::LeftView::Search, cx);
        self.sidebar_open = true;
        self.search
            .update(cx, |search, cx| search.focus(window, cx));
    }

    /// The name to show for a workspace.
    pub fn workspace_name(&self, workspace: ItemId) -> SharedString {
        self.workspaces
            .iter()
            .find(|summary| summary.workspace == workspace)
            .map(workspace_name)
            .unwrap_or_default()
    }

    /// The rows of the document tree beneath `parent`, each followed by
    /// the rows inside it: folders first, then documents.
    pub(crate) fn tree(
        &self,
        parent: Option<ItemId>,
        selected: Option<ItemId>,
        depth: usize,
        rows: &mut Vec<TreeRow>,
    ) {
        if depth > 32 {
            return;
        }
        let mut entries: Vec<&DocumentItem> = self
            .documents
            .iter()
            .filter(|document| document.parent == parent)
            .collect();
        // Folders first, then by name in the chosen order.
        let descending = self.shell.sort == super::shell::SortOrder::NameDescending;
        entries.sort_by(|a, b| {
            let by_name = display_title(&a.title)
                .to_lowercase()
                .cmp(&display_title(&b.title).to_lowercase());
            (!a.is_folder()).cmp(&!b.is_folder()).then(if descending {
                by_name.reverse()
            } else {
                by_name
            })
        });
        for document in entries {
            let folder = document.is_folder();
            let resource = document.resource;
            let decoration = self
                .workspace
                .and_then(|workspace| self.tree_decoration(workspace, resource))
                .cloned();
            if decoration.as_ref().is_some_and(|dec| dec.hidden) {
                continue;
            }
            let active = if folder {
                self.folder == Some(resource) && selected.is_none()
            } else {
                selected == Some(resource)
            };
            let part = PartName::new("tree-item")
                .attribute("kind", if folder { "folder" } else { "document" })
                .state(States::SELECTED, active);
            rows.push(TreeRow {
                id: resource,
                parent,
                title: display_title(&document.title).into(),
                folder,
                selected: active,
                theme: Some(within(&chain(&["window", "sidebar", "tree"]), part)),
                detail: decoration
                    .as_ref()
                    .and_then(|dec| dec.badge.clone())
                    .map(SharedString::from),
                icon: decoration.as_ref().and_then(|dec| dec.icon.clone()),
                color: decoration.and_then(|dec| dec.color),
            });
            if folder {
                self.tree(Some(resource), selected, depth + 1, rows);
            }
        }
    }

    /// Puts focus on a control where a person can go on: the open
    /// document's text, else the tree of documents, else the workspaces,
    /// else search, so that it is never left on the window alone (WCAG
    /// 2.4.3).
    pub fn land_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.land_pending = false;
        if self.editor.is_some() && self.editing.layout.active_tab().is_some() {
            // The open document, as it is shown.
            self.focus_active(window, cx);
        } else if !self.documents.is_empty() && self.workspace.is_some() {
            self.shell.left = super::shell::LeftView::Files;
            window.focus(&self.document_tree.read(cx).focus.clone(), cx);
        } else {
            // The empty window's action: a new workspace or document.
            window.focus(&self.empty_focus, cx);
        }
    }

    fn render_main(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some(config_editor) = &self.nvim_config_editor {
            return config_editor.clone().into_any_element();
        }
        // The panes, with a new tab at least, once a workspace is chosen.
        if self.place == Place::Nothing
            && self.workspace.is_some()
            && self.editing.layout.active_tab().is_some()
        {
            let content = B::document_content(self, self.render_panes(window, cx), cx);
            return v_flex()
                .size_full()
                .child(div().flex_1().min_h_0().child(content))
                .into_any_element();
        }
        if self.place != Place::Nothing
            && let Some(view) = B::place_view(self, cx)
        {
            return view;
        }
        let this = cx.entity().downgrade();
        let (title, description, button): (
            SharedString,
            SharedString,
            Option<(SharedString, bool)>,
        ) = if self.workspaces.is_empty() {
            (
                tr("workbench.no_workspaces"),
                if self.waiting_invitations > 0 {
                    tr("workbench.invited_hint")
                } else {
                    tr("workbench.no_workspaces_hint")
                },
                Some((tr("workbench.new_workspace"), true)),
            )
        } else if self.documents.is_empty() {
            (
                tr("workbench.no_documents"),
                tr("workbench.no_documents_hint"),
                Some((tr("workbench.new_document"), false)),
            )
        } else {
            (
                tr("workbench.select_document"),
                tr("workbench.select_document_hint"),
                None,
            )
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                Label::new(title)
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                div()
                    .id("empty-hint")
                    .role(Role::Status)
                    .aria_label(description.clone())
                    .test_support()
                    .child(Label::new(description).text_color(cx.theme().muted_foreground)),
            )
            .when_some(button, |this_element, (label, workspace)| {
                this_element.child(
                    Button::new("empty-action")
                        .track_focus(&self.empty_focus)
                        .label(label)
                        .icon(IconName::Plus)
                        .on_click(move |_, window, cx| {
                            this.update(cx, |this, cx| {
                                if workspace {
                                    this.new_workspace(window, cx)
                                } else {
                                    this.new_document(window, cx)
                                }
                            })
                            .ok();
                        }),
                )
            })
            .into_any_element()
    }
}

/// The part of a server's address to show in the status bar: its host and
/// port, without the scheme.
pub fn server_host(server: &str) -> SharedString {
    let rest = server.split_once("://").map_or(server, |(_, rest)| rest);
    rest.trim_end_matches('/').to_owned().into()
}

/// The name to show for a workspace.
pub fn workspace_name(workspace: &WorkspaceItem) -> SharedString {
    workspace
        .name
        .clone()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| tr("common.unnamed_workspace").to_string())
        .into()
}

impl<B: Hooks> Focusable for Workbench<B> {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl<B: Hooks> Render for Workbench<B> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.shell.right_open {
            B::prepare_side_views(self, window, cx);
        }
        // Plugins' own views follow their tabs and the workspace shown, and
        // what plugins opened in answer to the user shows; those that ask
        // are told when the workspace's documents change.
        self.sync_own_views(cx);
        self.sync_status_items(cx);
        self.sync_document_headers(cx);
        self.sync_plugin_previews(cx);
        self.sync_tree_decorations(cx);
        self.sync_client_calls(window, cx);
        self.apply_openings(window, cx);
        self.apply_pending_plugin_attach(window, cx);
        if let Some(resource) = self.pending_open
            && self.workspace.is_some()
            && self.documents.iter().any(|doc| doc.resource == resource)
        {
            self.pending_open = None;
            self.open_document(resource, window, cx);
        } else if self.is_guest()
            && self.workspace.is_some()
            && self.editor.is_none()
            && self
                .editing
                .layout
                .tabs()
                .iter()
                .all(|(_, _, tab)| tab.is_blank())
            && let Some(first) = self
                .documents
                .iter()
                .find(|doc| !doc.is_folder())
                .map(|doc| doc.resource)
        {
            self.pending_open = None;
            if self.documents.len() <= 1 {
                self.shell.left_open = false;
            }
            self.open_document(first, window, cx);
        }
        self.apply_pending_route(window, cx);
        self.apply_pending_position(window, cx);
        self.sync_route(cx);
        if self.lists_loaded {
            self.notice_documents_changed(cx);
        }
        // Once the lists arrive, focus moves from the window to a control
        // (WCAG 2.4.3), unless something took it meanwhile.
        if self.land_pending && self.lists_loaded {
            if self.focus.is_focused(window) {
                self.land_focus(window, cx);
            } else {
                self.land_pending = false;
            }
        }
        let language = crate::i18n::current();
        if self.language != Some(language) {
            self.language = Some(language);
            self.search.update(cx, |search, cx| {
                search.set_placeholder(tr("workbench.search"), window, cx)
            });
        }
        // The theme's own colors again, once no protected surface is shown.
        super::theme_parts::release_protected_controls(window, cx);
        self.share_around_dialogs(window, cx);
        self.end_drag(cx);
        let element = v_flex()
            .id("workbench")
            .capture_key_down(
                cx.listener(|this, event: &KeyDownEvent, _, cx| this.link_preview_key(event, cx)),
            )
            .on_action(
                cx.listener(|this, _: &super::comments_host::AddComment, window, cx| {
                    this.add_comment(window, cx)
                }),
            )
            .on_action(cx.listener(
                |this, action: &super::editor::RunPluginCommand, window, cx| {
                    let target = if let Some(link) = &action.link {
                        let document = this.editor.as_ref().map(|editor| {
                            let editor = editor.read(cx);
                            (editor.workspace(), editor.resource())
                        });
                        super::plugins::ui::CommandTarget::Link {
                            document,
                            link: link.clone(),
                        }
                    } else if let Some(tag) = &action.tag {
                        super::plugins::ui::CommandTarget::Tag(tag.clone())
                    } else {
                        super::plugins::ui::CommandTarget::Active
                    };
                    this.run_plugin_command_on(&action.plugin, &action.command, target, window, cx)
                },
            ))
            .track_focus(&self.focus)
            .key_context("Workbench")
            .on_action(
                cx.listener(|this, _: &NewDocument, window, cx| this.new_document(window, cx)),
            )
            .on_action(cx.listener(|this, _: &NewFolder, window, cx| this.new_folder(window, cx)))
            .on_action(
                cx.listener(|this, _: &NewWorkspace, window, cx| this.new_workspace(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &FocusSearch, window, cx| this.focus_search(window, cx)),
            );
        // In a window narrower than 48 rem, the sidebar's 16 and 32 for the
        // document, as at 320 CSS pixels or with text at 200%, the sidebar
        // and the document take turns (WCAG 1.4.10, 1.4.4).
        let viewport = window.viewport_size();
        let visible = window.fully_visible_bounds();
        let inset_top = visible.origin.y.max(px(0.));
        let inset_left = visible.origin.x.max(px(0.));
        let inset_bottom = (viewport.height - visible.bottom()).max(px(0.));
        let inset_right = (viewport.width - visible.right()).max(px(0.));
        let keyboard_open = inset_bottom > px(120.);
        let narrow = visible.size.width < window.rem_size() * 48.;
        self.shell.narrow = narrow;
        let main = v_flex()
            .size_full()
            .min_w_0()
            .child(announcer(cx))
            .child(div().flex_1().min_h_0().child(self.render_main(window, cx)))
            .into_any_element();
        let element = B::actions(element, cx)
            .size_full()
            .when(!narrow, |this| {
                this.pt(inset_top)
                    .pb(inset_bottom)
                    .pl(inset_left)
                    .pr(inset_right)
            })
            .when(narrow, |this| {
                this.pl(inset_left)
                    .pr(inset_right)
                    .when(keyboard_open, |this| this.pb(inset_bottom))
            })
            .relative()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .themed(&chain(&["window"]), cx)
            .children(area_layer(&chain(&["window"]), window, cx))
            // The warning that history has forked spans the window above
            // everything else, which the window's own rules cannot rearrange,
            // so that no other part can squeeze or cover it (themes section 8).
            .child(self.forks.clone())
            .children(self.render_link_preview(cx));
        if let Some(fullscreen) = self.render_fullscreen(cx) {
            return element.child(fullscreen);
        }
        if !narrow {
            return element.child(self.render_frame(main, window, cx));
        }
        // In a narrow window the files, or the right sidebar's views, take
        // the document's place, and a mobile bottom bar exposes all primary
        // navigation (Files, Search, New, Commands, Settings) within thumb reach.
        let open = self.sidebar_open;
        let right = !open && self.shell.right_open;
        let tab_switcher = (!open && !right).then(|| self.render_mobile_tab_switcher(cx));
        element.child(
            v_flex()
                .w_full()
                .flex_1()
                .min_h_0()
                .child({
                    let controls = super::shell::window_controls(window, cx);
                    let has_controls = controls.is_some();
                    h_flex()
                        .h(px(44.) + inset_top)
                        .pt(inset_top)
                        .flex_none()
                        .pl(px(8.) + super::shell::macos_header_left_inset(false))
                        .when(!has_controls, |this| this.pr_2())
                        .gap_1()
                        .bg(cx.theme().sidebar)
                        .border_b_1()
                        .border_color(cx.theme().sidebar_border)
                        .items_center()
                        .child(
                            Button::new("toggle-sidebar")
                                .ghost()
                                .icon(if open || right {
                                    IconName::ChevronLeft
                                } else {
                                    IconName::PanelLeftOpen
                                })
                                .label(if open || right {
                                    tr("workbench.back_to_document")
                                } else {
                                    tr("workbench.documents")
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if this.sidebar_open || this.shell.right_open {
                                        this.sidebar_open = false;
                                        this.shell.right_open = false;
                                    } else {
                                        this.sidebar_open = true;
                                    }
                                    cx.notify();
                                })),
                        )
                        .when_some(tab_switcher, |this, switcher| this.child(switcher))
                        .when(open || right, |this| {
                            this.child(super::shell::window_drag_area("narrow-drag"))
                        })
                        .child(self.right_toggle(cx))
                        .children(controls)
                })
                .child(if open {
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(self.render_narrow_sidebar(window, cx))
                        .into_any_element()
                } else if right {
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(self.render_narrow_right_sidebar(window, cx))
                        .into_any_element()
                } else {
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .flex()
                        .child(main)
                        .child(self.render_status(cx))
                        .into_any_element()
                })
                .when(!keyboard_open, |this| {
                    this.child(self.render_mobile_bottom_bar(inset_bottom, cx))
                }),
        )
    }
}

impl<B: Hooks> Workbench<B> {
    /// Compact centered tab switcher shown in the mobile top bar, replacing
    /// the second-row tab bar so documents keep maximum vertical height.
    fn render_mobile_tab_switcher(&self, cx: &mut Context<Self>) -> AnyElement {
        let pane_id = self.editing.layout.focused;
        let Some(pane) = self.editing.layout.pane(pane_id) else {
            return div().flex_1().into_any_element();
        };
        let active = pane.active;
        let titles: Vec<String> = if pane.tabs.is_empty() {
            vec![tr("tabs.new_tab").to_string()]
        } else {
            pane.tabs.iter().map(|tab| self.tab_title(tab)).collect()
        };
        let current_title = titles
            .get(active)
            .cloned()
            .unwrap_or_else(|| tr("tabs.new_tab").to_string());
        let this = cx.entity().downgrade();
        let tab_count = pane.tabs.len();
        let label = if tab_count > 1 {
            format!("{current_title} ({tab_count})")
        } else {
            current_title
        };
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .justify_center()
            .child(
                Button::new("mobile-tab-switcher")
                    .ghost()
                    .label(label)
                    .dropdown_caret(true)
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, _, _| {
                        let mut popup = popup;
                        for (index, title) in titles.iter().enumerate() {
                            let this = this.clone();
                            popup = popup.item(
                                PopupMenuItem::new(title.clone())
                                    .checked(index == active)
                                    .on_click(move |_, window, cx| {
                                        this.update(cx, |this, cx| {
                                            this.activate_tab(pane_id, index, window, cx)
                                        })
                                        .ok();
                                    }),
                            );
                        }
                        let this_new = this.clone();
                        popup = popup.separator().item(
                            PopupMenuItem::new(tr("tabs.new_tab")).on_click(
                                move |_, window, cx| {
                                    this_new
                                        .update(cx, |this, cx| {
                                            this.editing.layout.focus(pane_id);
                                            this.new_tab(window, cx);
                                        })
                                        .ok();
                                },
                            ),
                        );
                        if tab_count > 1 {
                            let this_close = this.clone();
                            popup = popup.item(PopupMenuItem::new(tr("tabs.close")).on_click(
                                move |_, window, cx| {
                                    this_close
                                        .update(cx, |this, cx| {
                                            this.close_tab(pane_id, active, window, cx);
                                        })
                                        .ok();
                                },
                            ));
                        }
                        popup
                    }),
            )
            .into_any_element()
    }

    /// Touch-friendly 5-item bottom navigation bar shown in narrow (mobile)
    /// viewports: Files, Search, New document, Commands, and Settings.
    fn render_mobile_bottom_bar(&self, inset_bottom: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let files_active = self.sidebar_open && self.shell.left == super::shell::LeftView::Files;
        let search_active = self.sidebar_open && self.shell.left == super::shell::LeftView::Search;

        type NavClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
        let nav_item = |id: &'static str,
                        icon: Icon,
                        label: SharedString,
                        active: bool,
                        on_click: NavClick| {
            let fg = if active {
                theme.primary
            } else {
                theme.muted_foreground
            };
            v_flex()
                .id(id)
                .flex_1()
                .h_full()
                .items_center()
                .justify_center()
                .gap(px(2.))
                .cursor_pointer()
                .text_color(fg)
                .hover(|s| s.bg(theme.sidebar_accent))
                .child(icon.small())
                .child(div().text_size(px(10.)).truncate().child(label))
                .on_click(move |ev, window, cx| on_click(ev, window, cx))
        };

        h_flex()
            .id("mobile-bottom-bar")
            .w_full()
            .h(px(52.) + inset_bottom)
            .pb(inset_bottom)
            .flex_none()
            .bg(theme.sidebar)
            .border_t_1()
            .border_color(theme.sidebar_border)
            .items_center()
            .child(nav_item(
                "mobile-nav-files",
                Icon::new(gpui_kit::assets::IconName::Files),
                tr("shell.files"),
                files_active,
                Box::new(cx.listener(|this, _, _, cx| {
                    if this.sidebar_open && this.shell.left == super::shell::LeftView::Files {
                        this.sidebar_open = false;
                    } else {
                        this.shell.right_open = false;
                        this.shell.left = super::shell::LeftView::Files;
                        this.sidebar_open = true;
                    }
                    cx.notify();
                })),
            ))
            .child(nav_item(
                "mobile-nav-search",
                Icon::new(IconName::Search),
                tr("shell.search"),
                search_active,
                Box::new(cx.listener(|this, _, window, cx| {
                    this.shell.right_open = false;
                    this.shell.left = super::shell::LeftView::Search;
                    this.sidebar_open = true;
                    this.search
                        .update(cx, |search, cx| search.focus(window, cx));
                    cx.notify();
                })),
            ))
            .child(nav_item(
                "mobile-nav-new",
                Icon::new(IconName::Plus),
                tr("workbench.new_document"),
                false,
                Box::new(cx.listener(|this, _, window, cx| {
                    this.sidebar_open = false;
                    this.shell.right_open = false;
                    this.new_document(window, cx);
                })),
            ))
            .child(nav_item(
                "mobile-nav-commands",
                Icon::new(gpui_kit::assets::IconName::SquareTerminal),
                tr("tabs.commands"),
                false,
                Box::new(cx.listener(|this, _, window, cx| {
                    this.run_command(super::commands::Command::ShowCommands, window, cx);
                })),
            ))
            .child(nav_item(
                "mobile-nav-settings",
                Icon::new(IconName::Settings),
                tr("shell.settings"),
                false,
                Box::new(cx.listener(|this, _, window, cx| {
                    this.open_settings(None, window, cx);
                })),
            ))
            .into_any_element()
    }
}

/// The message a notification showed last, and how many have been shown,
/// for the live region that announces them (WCAG 4.1.3).
#[derive(Default)]
struct Announcement(SharedString, u64);

impl Global for Announcement {}

/// Shows a message in a notification and announces it to assistive
/// technology, which GPUI Kit's notifications do not do themselves.
pub fn notify(window: &mut Window, message: impl Into<SharedString>, cx: &mut App) {
    let message = message.into();
    window.push_notification(message.clone(), cx);
    let shown = cx.try_global::<Announcement>().map_or(0, |last| last.1) + 1;
    cx.set_global(Announcement(message, shown));
}

/// Clears the last live-region announcement (on sign-out or account switch).
pub fn clear_announcement(cx: &mut App) {
    let shown = cx.try_global::<Announcement>().map_or(0, |last| last.1) + 1;
    cx.set_global(Announcement(SharedString::default(), shown));
}

/// Clears all per-session GPUI global state (appearance, language sync
/// callback, attachment/link handlers, and live-region announcement) on
/// sign-out or account switch so nothing from the previous account leaks.
pub fn clear_session_globals(window: &mut Window, cx: &mut App) {
    window.set_window_title("RefMD");
    super::appearance::Appearance::reset_to_default(Some(window), cx);
    super::tabs::reset_zoom(cx);
    super::attachments::clear_handlers(window, cx);
    super::links::clear_handlers(window, cx);
    super::links::clear_image_cache();
    super::plugins::view::clear_caches();
    clear_announcement(cx);
}

/// The live region that announces the last notification; each one has its
/// own node, so that a message shown again is announced again.
pub fn announcer(cx: &App) -> AnyElement {
    let (text, shown) = cx
        .try_global::<Announcement>()
        .map(|last| (last.0.clone(), last.1))
        .unwrap_or_default();
    // Before the first notification there is nothing to announce, and no
    // empty status for a reader to meet.
    if text.is_empty() {
        return div().into_any_element();
    }
    gpui_kit::component::live_region::LiveRegion::new(
        ElementId::NamedInteger("announcement".into(), shown),
        text,
    )
    .absolute()
    .size_0()
    .overflow_hidden()
    .into_any_element()
}

/// A row of a list the user picks from, such as search results or members:
/// a quiet full-width button whose content starts at the leading edge, with
/// an optional icon and a muted detail at the trailing edge. Its accessible
/// name carries both texts.
pub fn list_row(
    id: impl Into<ElementId>,
    icon: Option<IconName>,
    label: impl Into<SharedString>,
    detail: Option<SharedString>,
    cx: &App,
) -> Button {
    let label: SharedString = label.into();
    let name: SharedString = match &detail {
        Some(detail) => format!("{label}, {detail}").into(),
        None => label.clone(),
    };
    let muted = cx.theme().muted_foreground;
    Button::new(id)
        .ghost()
        .w_full()
        .accessibility_label(name)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .items_center()
                .when_some(icon, |this, icon| {
                    this.child(Icon::new(icon).small().text_color(muted))
                })
                .child(div().flex_1().min_w_0().truncate().child(label))
                .when_some(detail, |this, detail| {
                    this.child(div().flex_none().text_xs().text_color(muted).child(detail))
                }),
        )
}

/// A column of [`list_row`]s in a page or dialog, whose fills reach past
/// the column's edges by the rows' padding, so that the rows' text lines up
/// with the headings and fields above them.
pub fn list_rows() -> Div {
    v_flex().mx(rems(-0.625))
}

/// A segmented control: a group of mutually exclusive choices drawn as one
/// track, such as the language or the appearance, or a pane's view. Add
/// the choices with [`segment`].
/// The choice of the interface's language: a menu of the system's language
/// and each language the clients are translated into, which grows as
/// translations are added. `choose` takes `None` for the system's.
pub fn language_menu(
    current: Option<crate::i18n::Language>,
    choose: impl Fn(Option<crate::i18n::Language>, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    use crate::i18n::Language;
    use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
    let name = |choice: Option<Language>| match choice {
        Some(language) => SharedString::from(language.name()),
        None => tr("language.system"),
    };
    let choose = std::rc::Rc::new(choose);
    Button::new("language-choice")
        .small()
        .outline()
        .label(name(current))
        .dropdown_caret(true)
        .accessibility_label(tr_with("language.choice", &[("name", &name(current))]))
        .dropdown_menu(move |menu, _, _| {
            let options = std::iter::once(None).chain(Language::all().into_iter().map(Some));
            let mut menu = menu.scrollable(true).max_h(px(420.));
            for (index, choice) in options.enumerate() {
                let choose = choose.clone();
                menu = menu.item(
                    PopupMenuItem::new(name(choice))
                        .checked(choice == current)
                        .on_click(move |_, window, cx| choose(choice, window, cx)),
                );
                if index == 0 {
                    menu = menu.separator();
                }
            }
            menu
        })
}

pub fn segmented(id: impl Into<ElementId>, label: SharedString, cx: &App) -> Stateful<Div> {
    h_flex()
        .id(id)
        .role(Role::Group)
        .aria_label(label)
        .flex_wrap()
        .gap_0p5()
        .p_0p5()
        .rounded(cx.theme().radius)
        .bg(cx.theme().muted)
}

/// One choice of a [`segmented`] control: the chosen one raised on the
/// page's background, as a segmented tab is, which reads in every theme.
pub fn segment(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    cx: &App,
) -> Button {
    use gpui_kit::component::Selectable as _;
    Button::new(id)
        .ghost()
        .small()
        .label(label.into())
        .selected(selected)
        .toggled(selected)
        .when(selected, |this| {
            this.bg(cx.theme().background)
                .text_color(cx.theme().foreground)
                .shadow_xs()
        })
}

/// The heading of a section of a panel, sheet, or screen, which assistive
/// technology lists and navigates by (WCAG 1.3.1, 2.4.6).
pub fn section_heading(id: &'static str, text: SharedString) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Heading)
        .aria_level(2)
        .aria_label(text.clone())
        .font_weight(FontWeight::SEMIBOLD)
        .child(Label::new(text))
}
