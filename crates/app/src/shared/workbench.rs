//! The main window of a signed-in account, shared by both clients:
//! workspaces and their documents in the sidebar, the open document beside
//! them, search across documents, and the connection's state. Each client
//! adds its own panels through [`Hooks`].

use crate::shared::theme_parts::{alert_part, dialog_part};
use std::collections::BTreeMap;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_model::{KIND_FOLDER, KIND_MARKDOWN};

use super::backend::{settle, settle_in};
use super::editor::DocumentEditor;
use super::model::{BackendEvent, DocumentItem, ItemId, SearchItem, Status, WorkspaceItem};
use super::sidebar_tree::{TreeRow, TreeState};
use super::text::display_title;
use super::theme_parts::{PartName, Themed as _, area_layer, chain, within};
use super::theme_style::States;
use crate::i18n::{tr, tr_with};

mod hooks;
mod mobile;
mod notes;
mod nvim;
mod panels;
mod settings;

pub use hooks::{ClientCommand, Hooks};
pub use panels::SharedPanels;
mod render;
mod route;
mod widgets;

pub use route::AppRoute;
pub use widgets::{
    announcer, clear_session_globals, language_menu, list_row, list_rows, notify, section_heading,
    segment, segmented, segmented_tabs,
};

pub enum WorkbenchEvent {
    /// The user signed out (or this device was revoked); local data and keys
    /// are wiped and the window returns to the sign-in screen.
    SignedOut,
    /// The user switches to another account while keeping this account's
    /// encrypted local database and keys on the device.
    SwitchAccount,
    /// The sign-in expired; the user must sign in again.
    SignInAgain,
    /// The user requested resetting their cryptographic identity from Account
    /// settings on an enrolled full device, with a new display name.
    ResetAccount(String),
    /// The active route changed; `replace` is true for initial normalization.
    #[cfg(target_arch = "wasm32")]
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
    /// Interactive Workspace / Local Link Graph view.
    Graph,
}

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
    /// Whether `workspace` was explicitly chosen by the user or restored from an
    /// open tab, so late-arriving personal workspaces during initial sync don't
    /// override a deliberate choice.
    pub(crate) workspace_chosen: bool,
    pub documents: Vec<DocumentItem>,
    /// The folder new documents go to.
    pub folder: Option<ItemId>,
    pub editor: Option<Entity<DocumentEditor<B>>>,
    /// What the main area shows when no document is open.
    pub place: Place,
    /// Interactive Graph View instance when open.
    pub(crate) graph_view: Option<Entity<super::graph::GraphView>>,
    pub(crate) graph_sub: Option<Subscription>,
    pub search: Entity<InputState>,
    pub results: Vec<(SearchItem, SharedString)>,
    /// How many changed documents wait to be indexed, as of the last search;
    /// while any do, the search runs again every second.
    pub unindexed: u64,
    research: Option<Task<()>>,
    name: Entity<InputState>,
    creating: Option<Creating>,
    pub focus: FocusHandle,
    /// Panels shared by both Desktop and Web clients.
    pub(crate) panels: SharedPanels<B>,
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
    documents_loaded: bool,
    features_loaded: bool,
    startup_daily_note_pending: bool,
    /// How many invitations wait for this account, shown while it has no
    /// workspace.
    waiting_invitations: u32,
    _events: Option<Task<()>>,
    pub subscriptions: Vec<Subscription>,
    /// Keyed subscriptions for transient dialogs/panels so reopening replaces
    /// and drops the previous subscription instead of leaking it.
    panel_subscriptions: std::collections::HashMap<&'static str, Subscription>,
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
    /// Per-device enablement of built-in features.
    pub features: super::features::Features,
    /// Pinned document bookmarks stored on this device.
    pub bookmarks: Vec<super::features::Bookmark>,
    /// Saved workspace tab layout presets stored on this device.
    pub workspace_presets: Vec<super::features::WorkspaceLayoutPreset>,
    /// E2EE-synced shared plugins configuration per workspace.
    pub workspace_plugins: BTreeMap<ItemId, super::plugins::WorkspacePlugins>,
    pub(crate) workspace_plugins_gen: BTreeMap<ItemId, u64>,
    /// Shared plugins being selected inside the "New workspace" dialog.
    pending_workspace_plugins: Option<super::plugins::WorkspacePlugins>,
    /// Workspaces for which the user dismissed the "missing shared plugins" banner.
    pub(crate) dismissed_missing_plugins: std::collections::BTreeSet<ItemId>,
    /// Workspaces for which the user dismissed the "pending plugin permissions" banner.
    pub(crate) dismissed_pending_grants: std::collections::BTreeSet<ItemId>,
    /// Embedded Neovim configuration and runtime state.
    pub nvim: nvim::NvimWorkbenchState<B>,
    /// Debounced sidebar/metadata refresh for high-frequency live document edits.
    list_refresh: Option<Task<()>>,
    /// A document to open automatically once the initial document list arrives
    /// (used to present the welcome tutorial right after account creation).
    pending_open: Option<ItemId>,
    /// A deep-linked route from the initial URL to apply once workspaces load.
    pending_route: Option<AppRoute>,
    /// The currently open settings dialog view, if any (used for URL sync).
    pub(crate) settings_view: Option<WeakEntity<super::settings_view::PagedView>>,
    /// The currently open workspace plugins panel, if any, kept in sync with
    /// E2EE workspace plugin changes.
    pub(crate) workspace_plugins_panel:
        Option<(ItemId, WeakEntity<super::plugins::panel::PluginsPanel>)>,
    /// Live status of the current or most recent import, shown in Settings.
    pub(crate) import_status: super::transfer::ImportStatus,
    /// The last route emitted via [`WorkbenchEvent::RouteChanged`].
    last_emitted_route: Option<AppRoute>,
    /// A pending file-picker attachment requested by a plugin view.
    pub(crate) pending_plugin_attach: Option<(Entity<super::plugins::view::PluginView>, String)>,
    /// A pending host wikilink picker requested by an editable document plugin view.
    pub(crate) pending_plugin_wikilink:
        Option<(Entity<super::plugins::view::PluginView>, String, usize)>,
    /// Active attachment upload progress shown as a floating indicator.
    pub(crate) uploading_attachment: Option<UploadingAttachment>,
    /// Active plugin-reported background progress shown in the same floating indicator.
    pub(crate) plugin_progress: Option<(String, super::plugins::client::PluginProgress)>,
    /// Monotonic counter incremented on every remote [`BackendEvent::Changed`],
    /// allowing open settings views (e.g. Git sync) to reload synced state live.
    pub(crate) sync_revision: u64,
    /// Federated handle localpart chosen during onboarding and awaiting server claim.
    pub(crate) pending_handle: Option<String>,
    pub(crate) pending_handle_in_flight: bool,
    pub(crate) pending_handle_retries: u8,
    pub(crate) pending_handle_retry_task: Option<Task<()>>,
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
        let panels = SharedPanels::new(window, cx);
        let extra = B::extra(window, cx);
        let forks = cx.new(|cx| super::forks::ForkBanner::new(backend.clone(), cx));
        let mut workbench = Self {
            backend,
            status: Status::Connecting,
            workspaces: Vec::new(),
            workspace: None,
            workspace_chosen: false,
            documents: Vec::new(),
            folder: None,
            editor: None,
            place: Place::Nothing,
            graph_view: None,
            graph_sub: None,
            search,
            results: Vec::new(),
            unindexed: 0,
            research: None,
            name,
            creating: None,
            focus: cx.focus_handle(),
            panels,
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
            documents_loaded: false,
            features_loaded: false,
            startup_daily_note_pending: true,
            waiting_invitations: 0,
            _events: events,
            subscriptions,
            panel_subscriptions: std::collections::HashMap::new(),
            enrollment_prompt: None,
            dismissed_prompt: None,
            deferred_enrollment_prompt: None,
            link_preview: None,
            features: super::features::Features::default(),
            bookmarks: Vec::new(),
            workspace_presets: Vec::new(),
            workspace_plugins: BTreeMap::new(),
            workspace_plugins_gen: BTreeMap::new(),
            pending_workspace_plugins: None,
            dismissed_missing_plugins: std::collections::BTreeSet::new(),
            dismissed_pending_grants: std::collections::BTreeSet::new(),
            nvim: nvim::NvimWorkbenchState::default(),
            list_refresh: None,
            pending_open: None,
            pending_route: None,
            settings_view: None,
            workspace_plugins_panel: None,
            import_status: super::transfer::ImportStatus::Idle,
            last_emitted_route: None,
            pending_plugin_attach: None,
            pending_plugin_wikilink: None,
            uploading_attachment: None,
            plugin_progress: None,
            sync_revision: 0,
            pending_handle: None,
            pending_handle_in_flight: false,
            pending_handle_retries: 0,
            pending_handle_retry_task: None,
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
        workbench.load_workspace_presets_setting(window, cx);
        workbench.load_synced_settings(window, cx);
        window.focus(&workbench.focus, cx);
        workbench.start_editing(window, cx);
        let this = cx.entity().downgrade();
        super::links::on_document_link(window, cx, move |workspace, item, window, cx| {
            this.update(cx, |this, cx| this.open_item(workspace, item, window, cx))
                .ok();
        });
        let this = cx.entity().downgrade();
        super::links::on_wikilink(window, cx, move |target, window, cx| {
            this.update(cx, |this, cx| this.open_wikilink_target(target, window, cx))
                .ok();
        });
        let this = cx.entity().downgrade();
        super::links::on_tag_click(window, cx, move |tag, window, cx| {
            this.update(cx, |this, cx| this.search_for_tag(tag, window, cx))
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

    pub fn open_wikilink_target(
        &mut self,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace else {
            return;
        };
        let title_part = target.split('#').next().unwrap_or(target).trim();
        if title_part.is_empty() {
            return;
        }
        let found = self
            .documents
            .iter()
            .find(|doc| !doc.is_folder() && doc.title == title_part)
            .or_else(|| {
                self.documents
                    .iter()
                    .find(|doc| !doc.is_folder() && doc.title.eq_ignore_ascii_case(title_part))
            });
        if let Some(doc) = found {
            self.open_item(workspace, doc.resource, window, cx);
        } else {
            window.push_notification(tr("links.unavailable"), cx);
        }
    }

    pub fn backend(&self) -> &Rc<B> {
        &self.backend
    }

    /// Replaces the subscription held under `slot`, dropping any previous
    /// subscription for the same dialog or panel.
    pub(crate) fn replace_subscription(&mut self, slot: &'static str, subscription: Subscription) {
        self.panel_subscriptions.insert(slot, subscription);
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
    #[cfg(target_arch = "wasm32")]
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
    #[cfg(target_arch = "wasm32")]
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
                    self.select_workspace_in(workspace, window, cx);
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
            .filter(|(ws, _)| !super::scratch::is_scratch_workspace(*ws))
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
                    self.select_workspace_in(workspace, window, cx);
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
        #[cfg(target_arch = "wasm32")]
        let replace = self.last_emitted_route.is_none();
        self.last_emitted_route = Some(route.clone());
        #[cfg(target_arch = "wasm32")]
        cx.emit(WorkbenchEvent::RouteChanged { route, replace });
        #[cfg(not(target_arch = "wasm32"))]
        let _ = (route, cx);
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

    pub(crate) fn plugin_view_document(
        &self,
        view: &Entity<super::plugins::view::PluginView>,
    ) -> Option<(ItemId, ItemId)> {
        if let Some(found) = self
            .editing
            .open
            .iter()
            .find(|(_, open)| open.view.as_ref() == Some(view))
            .map(|(&(_, workspace, resource), _)| (workspace, resource))
        {
            return Some(found);
        }
        // Sidebar panes whose plugin also contributes a document type attach
        // to the workspace's document of that type (generic across all plugins).
        if let Some((pane, _)) = self.plugins.panes.iter().find(|(_, v)| v == view)
            && let Some(workspace) = self.workspace
            && let Some(host) = self.plugin_host()
            && let Some(info) = host.installed().into_iter().find(|i| i.id == pane.plugin)
        {
            for dt in &info.manifest.contributes.document_types {
                let Some(dt_id) = dt["id"].as_str() else {
                    continue;
                };
                let qualified = format!("{}/{}", pane.plugin, dt_id);
                if let Some(doc) = self
                    .documents
                    .iter()
                    .find(|d| !d.is_folder() && (d.kind == qualified || d.kind == dt_id))
                {
                    return Some((workspace, doc.resource));
                }
            }
        }
        None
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
        let wb = cx.entity().downgrade();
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
                    if let Some(wb) = wb.upgrade() {
                        wb.update(cx, |wb, cx| {
                            wb.refresh_plugin_view_attachments(workspace, resource, &view, cx);
                        });
                    }
                }
                Err(error) => notify(window, error, cx),
            })
            .ok();
        })
        .detach();
    }

    fn apply_pending_plugin_wikilink(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((view, target, replace_trigger)) = self.pending_plugin_wikilink.take() else {
            return;
        };
        if !view.read(cx).can_use_document_pickers() {
            return;
        }
        let current = self
            .plugin_view_document(&view)
            .map(|(_, resource)| resource);
        let entries: Vec<(SharedString, SharedString, ItemId)> = self
            .documents
            .iter()
            .filter(|item| !item.is_folder() && Some(item.resource) != current)
            .map(|item| {
                (
                    SharedString::from(display_title(&item.title)),
                    SharedString::default(),
                    item.resource,
                )
            })
            .collect();
        self.show_picker(
            tr("doclinks.title"),
            tr("doclinks.placeholder"),
            entries,
            Rc::new(move |this, resource, window, cx| {
                let Some(title) = this
                    .documents
                    .iter()
                    .find(|item| item.resource == resource)
                    .map(|item| item.title.clone())
                else {
                    return;
                };
                view.update(cx, |view, cx| {
                    view.deliver_wikilink(&target, &title, replace_trigger, window, cx)
                });
            }),
            window,
            cx,
        );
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
        if self.active_plugin_view().is_none()
            && self.mode() == Some(super::layout::Mode::Source)
            && self.dispatch_plugin_editor_drop_bytes(files.clone(), window, cx)
        {
            return;
        }
        self.attach_dropped_bytes_direct(files, window, cx);
    }

    pub(crate) fn attach_dropped_bytes_direct(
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
                                let _ = this.update(cx, |this, cx| {
                                    this.refresh_plugin_view_attachments(
                                        workspace, resource, &view, cx,
                                    );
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
                                let _ = this.update(cx, |this, cx| {
                                    let previews: Vec<_> = this
                                        .editing
                                        .open
                                        .iter()
                                        .filter(|((_, ws, res), _)| {
                                            *ws == workspace && *res == resource
                                        })
                                        .filter_map(|(_, open)| {
                                            open.plugin_preview
                                                .as_ref()
                                                .map(|(_, _, view)| view.clone())
                                        })
                                        .collect();
                                    for preview in previews {
                                        this.refresh_plugin_view_attachments(
                                            workspace, resource, &preview, cx,
                                        );
                                    }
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

    /// Whether this account holds `Permission::ManageWorkspace` in `workspace`.
    pub fn can_manage_in(&self, workspace: ItemId) -> bool {
        !self.is_guest()
            && self
                .workspaces
                .iter()
                .find(|item| item.workspace == workspace)
                .is_some_and(|item| item.has_permission(refmd_model::Permission::ManageWorkspace))
    }

    /// Whether this account holds `Permission::Export` in `workspace`.
    pub fn can_export_in(&self, workspace: ItemId) -> bool {
        !self.is_guest()
            && self
                .workspaces
                .iter()
                .find(|item| item.workspace == workspace)
                .is_some_and(|item| item.has_permission(refmd_model::Permission::Export))
    }

    /// Whether this account holds `Permission::PersonalPlugins` in `workspace`.
    pub fn can_personal_plugins_in(&self, workspace: ItemId) -> bool {
        !self.is_guest()
            && self
                .workspaces
                .iter()
                .find(|item| item.workspace == workspace)
                .is_some_and(|item| item.has_permission(refmd_model::Permission::PersonalPlugins))
    }

    /// Whether the open document may be changed on this device.
    pub fn can_edit_open(&self, cx: &App) -> bool {
        self.editor
            .as_ref()
            .is_none_or(|editor| editor.read(cx).editable())
    }

    #[cfg(test)]
    pub fn workspaces(&self) -> &[WorkspaceItem] {
        &self.workspaces
    }

    pub fn selected_workspace(&self) -> Option<ItemId> {
        self.workspace
    }

    #[cfg(test)]
    pub fn documents(&self) -> &[DocumentItem] {
        &self.documents
    }

    pub fn editor(&self) -> Option<&Entity<DocumentEditor<B>>> {
        self.editor.as_ref()
    }

    /// The titles of the current search results.
    #[cfg(test)]
    pub fn result_titles(&self) -> Vec<String> {
        self.results
            .iter()
            .map(|(hit, _)| hit.title.clone())
            .collect()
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
                if self.status == Status::Online {
                    self.try_claim_pending_handle(window, cx);
                }
                cx.notify();
            }
            BackendEvent::Changed {
                ref documents,
                ref workspaces,
                account,
                ..
            } => {
                self.sync_revision = self.sync_revision.wrapping_add(1);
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
                        self.load_synced_settings(window, cx);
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
            let previous = this.workspace;
            let needs_default = previous
                .is_none_or(|selected| !this.workspaces.iter().any(|w| w.workspace == selected));
            let preferred = default_workspace(&this.workspaces);
            if needs_default || (!this.workspace_chosen && preferred != previous) {
                if previous.is_some() {
                    let save_previous = !needs_default;
                    this.transition_workspace(preferred, save_previous, cx);
                } else {
                    this.workspace = preferred;
                    if let Some(ws) = preferred
                        && this.editing.layout.is_empty()
                        && let Some(mut saved) = this.editing.workspace_layouts.get(&ws).cloned()
                    {
                        saved.retain_workspace(ws);
                        if !saved.is_empty() {
                            this.editing.layout = saved;
                            this.editing.pending_layout_sync = true;
                        }
                    }
                    this.apply_active_workspace_plugins(cx);
                }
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
                            this.documents_loaded = true;
                            cx.notify();
                        }
                    });
                }
                None => {
                    this.documents.clear();
                    this.documents_loaded = true;
                }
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
                .map(|workspace| {
                    (
                        workspace.workspace,
                        workspace_display_name(workspace, &this.workspaces),
                    )
                })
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

    /// Tears down open state from the previous workspace, optionally remembers
    /// its tab layout, and switches to `next` (restoring `next`'s remembered
    /// tab layout, or starting from a clean empty tab).
    pub(crate) fn transition_workspace(
        &mut self,
        next: Option<ItemId>,
        save_previous: bool,
        cx: &mut Context<Self>,
    ) {
        let previous = self.workspace;
        if previous == next {
            return;
        }
        self.switch_workspace_layout(previous, next, save_previous, cx);
        self.workspace = next;
        self.layout_changed(cx);
        self.documents.clear();
        self.documents_loaded = false;
        self.folder = None;
        self.place = Place::Nothing;
        self.link_preview = None;
        self.pending_open = None;
        self.pending_plugin_attach = None;
        self.pending_plugin_wikilink = None;
        self.nvim.config_editor = None;
        self.document_tree.update(cx, |tree, _| tree.cursor = None);
        self.shell.sharing = None;
        self.shell.share_open = false;
        self.shell.share_aside = false;
        self.panels.share = None;
        self.shell.details = None;
        self.shell.comments = None;
        self.shell.renaming = None;
        self.shell.drop = None;
        self.shell.mobile_sheet = super::shell::MobileSheet::None;
        self.clear_plugin_workspace_state(next);
        self.apply_active_workspace_plugins(cx);
        let own = self.own_views();
        if self.shell.left == super::shell::LeftView::Plugin
            && !self.shell.left_plugin.as_ref().is_some_and(|(p, v)| {
                own.iter()
                    .any(|item| item.left && item.plugin == *p && item.id == *v)
            })
        {
            self.shell.left = super::shell::LeftView::Files;
            self.shell.left_plugin = None;
        }
        if self.shell.right == super::shell::RightView::Plugin
            && !self.shell.right_plugin.as_ref().is_some_and(|(p, v)| {
                own.iter()
                    .any(|item| item.sidebar && item.plugin == *p && item.id == *v)
            })
        {
            self.shell.right = super::shell::RightView::Outline;
            self.shell.right_plugin = None;
        }
        cx.notify();
    }

    pub fn select_workspace(&mut self, workspace: ItemId, cx: &mut Context<Self>) {
        self.workspace_chosen = true;
        if self.workspace != Some(workspace) {
            self.transition_workspace(Some(workspace), true, cx);
        }
        self.refresh_lists(cx);
    }

    /// Switches to `workspace` and immediately materializes its remembered tab
    /// layout, window title, and keyboard focus.
    pub fn select_workspace_in(
        &mut self,
        workspace: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let switched = self.workspace != Some(workspace);
        self.select_workspace(workspace, cx);
        if switched {
            self.materialize_workspace_layout(window, cx);
            self.focus_active(window, cx);
        }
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
        self.materialize_workspace_layout(window, cx);
        self.save_editor(cx);
        self.place = Place::Nothing;
        self.folder = document.parent;
        self.sidebar_open = false;
        self.shell.mobile_sheet = crate::shared::shell::MobileSheet::None;
        if self.shell.narrow {
            self.shell.right_open = false;
        }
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
        self.open_item_with_mode(workspace, resource, false, window, cx);
    }

    /// Opens a document of one of the user's workspaces in a new tab (or
    /// focuses its existing tab if already open).
    pub fn open_item_in_new_tab(
        &mut self,
        workspace: ItemId,
        resource: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_item_with_mode(workspace, resource, true, window, cx);
    }

    fn open_item_with_mode(
        &mut self,
        workspace: ItemId,
        resource: ItemId,
        new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.workspaces.iter().any(|w| w.workspace == workspace) {
            crate::shared::workbench::notify(window, tr("links.unavailable"), cx);
            return;
        }
        self.select_workspace_in(workspace, window, cx);
        let reply = self.backend.documents(workspace);
        settle_in(self, window, cx, reply, move |this, result, window, cx| {
            if this.workspace != Some(workspace) {
                return;
            }
            if let Ok(documents) = result {
                this.documents = documents;
            }
            if this.documents.iter().any(|d| d.resource == resource) {
                if new_tab {
                    this.open_in_new_tab(resource, window, cx);
                } else {
                    this.open_document(resource, window, cx);
                }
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
        self.select_workspace_in(workspace, window, cx);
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
            this.open_in_new_tab(resource, window, cx);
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

    /// Opens the search view filtered to `#tag` (used when clicking inline
    /// `#tag` spans or tag chips).
    pub fn search_for_tag(&mut self, tag: &str, window: &mut Window, cx: &mut Context<Self>) {
        let clean = tag.trim().trim_start_matches('#');
        if clean.is_empty() {
            return;
        }
        let query = format!("#{clean}");
        self.show_left_view(super::shell::LeftView::Search, cx);
        self.sidebar_open = true;
        self.search.update(cx, |search, cx| {
            search.set_value(query, window, cx);
            search.focus(window, cx);
        });
        self.update_results(cx);
        cx.notify();
    }

    /// The name to show for a workspace.
    pub fn workspace_name(&self, workspace: ItemId) -> SharedString {
        self.workspaces
            .iter()
            .find(|summary| summary.workspace == workspace)
            .map(|summary| workspace_display_name(summary, &self.workspaces))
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
        if let Some(config_editor) = &self.nvim.config_editor {
            return config_editor.clone().into_any_element();
        }
        // The panes, with a new tab at least, once a workspace is chosen.
        if self.place == Place::Nothing
            && self.workspace.is_some()
            && self.editing.layout.active_tab().is_some()
        {
            let content = self.render_panes(window, cx);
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

/// Whether `name` is the default personal workspace name in English, Japanese,
/// or the active UI locale.
pub(crate) fn is_default_personal_name(name: Option<&str>) -> bool {
    let Some(trimmed) = name.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let localized_default = tr("sign_in.default_workspace");
    trimmed.eq_ignore_ascii_case("Personal")
        || trimmed == "個人用"
        || trimmed.eq_ignore_ascii_case(localized_default.as_ref())
}

fn qualified_workspace_label(workspace: &WorkspaceItem, all: &[WorkspaceItem]) -> Option<String> {
    let base = workspace_name(workspace);
    let duplicate = all
        .iter()
        .filter(|other| {
            workspace_name(other)
                .trim()
                .eq_ignore_ascii_case(base.trim())
        })
        .count()
        > 1;
    let is_others_default_personal = !workspace.personal
        && workspace.owned_by_other
        && is_default_personal_name(workspace.name.as_deref());

    if !is_others_default_personal && !(duplicate && !workspace.personal) {
        return None;
    }

    let qualifier = workspace
        .owner_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| tr("workbench.shared_workspace").to_string());
    Some(format!("{base} ({qualifier})"))
}

/// The name to show for `workspace` within the full list `all` of workspaces
/// this account belongs to.
///
/// Shared workspaces owned by someone else that still carry a default personal
/// name (such as "Personal" or "個人用"), as well as shared workspaces whose
/// name collides with another workspace in `all`, are disambiguated with their
/// owner's name (or a localized "Shared" label when the owner's name is not yet
/// known).
pub fn workspace_display_name(workspace: &WorkspaceItem, all: &[WorkspaceItem]) -> SharedString {
    let Some(candidate) = qualified_workspace_label(workspace, all) else {
        return workspace_name(workspace);
    };
    let still_ambiguous = all
        .iter()
        .filter(|other| other.workspace != workspace.workspace)
        .any(|other| {
            qualified_workspace_label(other, all)
                .is_some_and(|label| label.eq_ignore_ascii_case(&candidate))
        });
    if still_ambiguous {
        let base = workspace_name(workspace);
        let qualifier = workspace
            .owner_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| tr("workbench.shared_workspace").to_string());
        let short = crate::shared::text::short_id(&workspace.workspace.0);
        format!("{base} ({qualifier} · {short})").into()
    } else {
        candidate.into()
    }
}

/// Picks the initial workspace when a device opens without an explicit
/// selection: prefers the user's personal workspace (especially one named with
/// the default personal label) over shared workspaces.
pub(crate) fn default_workspace(workspaces: &[WorkspaceItem]) -> Option<ItemId> {
    workspaces
        .iter()
        .find(|w| w.personal && is_default_personal_name(w.name.as_deref()))
        .or_else(|| workspaces.iter().find(|w| w.personal))
        .or_else(|| workspaces.first())
        .map(|w| w.workspace)
}

#[cfg(test)]
mod default_workspace_tests {
    use super::{default_workspace, workspace_display_name};
    use crate::shared::model::{ItemId, WorkspaceItem};

    fn ws(byte: u8, name: &str, personal: bool) -> WorkspaceItem {
        WorkspaceItem {
            workspace: ItemId([byte; 16]),
            name: Some(name.to_owned()),
            pending: false,
            can_edit: true,
            personal,
            permissions: refmd_model::Permission::bits_of(&refmd_model::Permission::ALL),
            owned_by_other: !personal,
            owner_name: None,
        }
    }

    #[test]
    fn prefers_personal_workspace_over_alphabetically_earlier_shared_workspace() {
        let shared = ws(1, "Acme Team", false);
        let personal = ws(2, "Personal", true);
        let other_personal = ws(3, "Archive", true);

        assert_eq!(
            default_workspace(&[shared.clone(), other_personal.clone(), personal.clone()]),
            Some(personal.workspace)
        );
        assert_eq!(
            default_workspace(&[shared.clone(), other_personal.clone()]),
            Some(other_personal.workspace)
        );
        assert_eq!(
            default_workspace(std::slice::from_ref(&shared)),
            Some(shared.workspace)
        );
    }

    #[test]
    fn disambiguates_invited_personal_and_duplicate_shared_workspaces() {
        let own_personal = ws(1, "個人用", true);
        let mut alice_personal = ws(2, "個人用", false);
        alice_personal.owner_name = Some("Alice".to_owned());
        let mut unknown_personal = ws(3, "個人用", false);
        unknown_personal.owner_name = None;
        let mut team = ws(4, "Acme Team", false);
        team.owner_name = Some("Alice".to_owned());

        let all = vec![
            own_personal.clone(),
            alice_personal.clone(),
            unknown_personal.clone(),
            team.clone(),
        ];

        assert_eq!(workspace_display_name(&own_personal, &all), "個人用");
        assert_eq!(
            workspace_display_name(&alice_personal, &all),
            "個人用 (Alice)"
        );
        assert_eq!(
            workspace_display_name(&unknown_personal, &all),
            "個人用 (Shared)"
        );
        // A unique shared workspace keeps its clean name without noise.
        assert_eq!(workspace_display_name(&team, &all), "Acme Team");

        // Even if the invitee renamed their own personal workspace, someone
        // else's default-named personal workspace is still disambiguated.
        let own_renamed = ws(1, "マイノート", true);
        let renamed_list = vec![own_renamed.clone(), alice_personal.clone()];
        assert_eq!(
            workspace_display_name(&own_renamed, &renamed_list),
            "マイノート"
        );
        assert_eq!(
            workspace_display_name(&alice_personal, &renamed_list),
            "個人用 (Alice)"
        );

        // Two shared workspaces with the same name and unknown owner still get
        // distinct labels via their short id.
        let other_unknown = ws(5, "個人用", false);
        let double_unknown = vec![
            own_personal.clone(),
            unknown_personal.clone(),
            other_unknown.clone(),
        ];
        assert_ne!(
            workspace_display_name(&unknown_personal, &double_unknown),
            workspace_display_name(&other_unknown, &double_unknown)
        );
    }
}
