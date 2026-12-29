//! The main window of a signed-in account, shared by both clients:
//! workspaces and their documents in the sidebar, the open document beside
//! them, search across documents, and the connection's state. Each client
//! adds its own panels through [`Hooks`].

use std::collections::BTreeMap;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::editor::DocumentEditor;
use super::model::{DocumentItem, ItemId, SearchItem, Status, WorkspaceItem};
use super::sidebar_tree::TreeState;
use super::theme_parts::{Themed as _, area_layer, chain};
use crate::i18n::{tr, tr_with};

pub mod commands;
pub mod dragging;
pub mod graph;
pub mod icons;
pub mod layout;
pub mod lists;
pub mod lru;
pub mod moving;
pub mod notifications;
pub mod open_mode_picker;
pub mod opening;
pub mod palette;
pub mod panes;
pub mod presence;
pub mod quick_open;
pub mod scratch;
pub mod shell;
pub mod shortcuts;
pub mod sidebar_tree;
pub mod tabs;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;

mod attachments;
mod create;
mod hooks;
mod mobile;
mod notes;
mod nvim;
mod panels;
mod render;
mod route;
mod routing;
mod settings;
mod sync;
mod widgets;
mod workspace_names;

pub use hooks::{ClientCommand, Hooks};
pub use panels::SharedPanels;
pub use route::AppRoute;
pub use widgets::{
    announcer, clear_session_globals, language_menu, list_row, list_rows, notify, section_heading,
    segment, segmented,
};
pub(crate) use workspace_names::default_workspace;
pub use workspace_names::{server_host, workspace_display_name};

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
    pub(crate) search_gen: u64,
    pub(crate) results_gen: u64,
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
    /// True once the remote sync session reported `BackendEvent::CaughtUp`
    /// (or immediately true for local-only backends without a sync stream).
    sync_caught_up: bool,
    pub(crate) documents_loaded: bool,
    features_loaded: bool,
    startup_daily_note_pending: bool,
    /// How many invitations wait for this account, shown while it has no
    /// workspace or before full invitation items are fetched.
    waiting_invitations: u32,
    /// Unread notification count cached from `Backend::notifications`.
    pub(crate) unread_notification_count: usize,
    /// Pending Stage-1 federated workspace invitations.
    pub(crate) federated_invites: Vec<refmd_model::FederatedInviteItem>,
    /// Pending email workspace invitations received by this account.
    pub(crate) received_invitations: Vec<refmd_model::ReceivedInvitationItem>,
    /// Invitation ID currently being accepted or declined.
    pub(crate) invitation_busy: Option<String>,
    /// Workspace accepted via Stage-1 federated invitation, awaiting initial sync.
    pub(crate) pending_accepted_workspace: Option<ItemId>,
    pub(crate) seen_notification_ids: std::collections::BTreeSet<String>,
    pub(crate) seen_invitation_keys: std::collections::BTreeSet<String>,
    pub(crate) seen_waiting_invitations: u32,
    pub(crate) notifications_initialized: bool,
    pub(crate) online_invitations_initialized: bool,
    pub(crate) waiting_invitations_initialized: bool,
    pub(crate) notifications_panel: Option<WeakEntity<notifications::NotificationsPanel<B>>>,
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
    /// E2EE-synced personal plugin catalog for this account.
    pub personal_plugins: super::plugins::PersonalPlugins,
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
    /// A deep-linked or cross-workspace `(workspace, resource, new_tab)` item
    /// waiting for an in-flight `load_workspace_documents` fetch to settle.
    pub(crate) pending_item_open: Option<(ItemId, ItemId, bool)>,
    /// The currently open settings dialog view, if any (used for URL sync).
    pub(crate) settings_view: Option<WeakEntity<super::settings_view::PagedView>>,
    /// The currently open workspace settings dialog view, if any.
    pub(crate) workspace_dialog_view: Option<WeakEntity<super::settings_view::PagedView>>,
    /// The currently open mobile/narrow Share dialog host view, if any.
    pub(crate) share_dialog_view: Option<WeakEntity<super::share_popover::ShareDialogHost>>,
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
    /// Monotonic counter incremented on every remote [`super::model::BackendEvent::Changed`],
    /// allowing open settings views (e.g. Git sync) to reload synced state live.
    pub(crate) sync_revision: u64,
    /// Window handle for flushing deferred layout checks after async document loads.
    pub(crate) window_handle: AnyWindowHandle,
    pub(crate) documents_load_gen: u64,
    pub(crate) documents_load_in_flight: Option<(ItemId, u64)>,
    pub(crate) pending_open_docs_check: bool,
    pub(crate) tree_decorations_gen: u64,
    #[allow(clippy::type_complexity)]
    pub(crate) status_items_sent:
        std::collections::HashMap<(String, String), (String, SharedString, (usize, usize), bool)>,
    pub(crate) doc_headers_tags_cache:
        std::collections::HashMap<(ItemId, ItemId), (SharedString, Vec<String>)>,
    pub(crate) requested_workspace_page: Option<String>,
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
        let has_sync_stream = events.is_some();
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
            search_gen: 0,
            results_gen: 0,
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
            sync_caught_up: !has_sync_stream,
            documents_loaded: false,
            features_loaded: false,
            startup_daily_note_pending: true,
            waiting_invitations: 0,
            unread_notification_count: 0,
            federated_invites: Vec::new(),
            received_invitations: Vec::new(),
            invitation_busy: None,
            pending_accepted_workspace: None,
            seen_notification_ids: std::collections::BTreeSet::new(),
            seen_invitation_keys: std::collections::BTreeSet::new(),
            seen_waiting_invitations: 0,
            notifications_initialized: false,
            online_invitations_initialized: false,
            waiting_invitations_initialized: false,
            notifications_panel: None,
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
            personal_plugins: super::plugins::PersonalPlugins::default(),
            pending_workspace_plugins: None,
            dismissed_missing_plugins: std::collections::BTreeSet::new(),
            dismissed_pending_grants: std::collections::BTreeSet::new(),
            nvim: nvim::NvimWorkbenchState::default(),
            list_refresh: None,
            pending_open: None,
            pending_route: None,
            pending_item_open: None,
            settings_view: None,
            workspace_dialog_view: None,
            share_dialog_view: None,
            workspace_plugins_panel: None,
            import_status: super::transfer::ImportStatus::Idle,
            last_emitted_route: None,
            pending_plugin_attach: None,
            pending_plugin_wikilink: None,
            uploading_attachment: None,
            plugin_progress: None,
            sync_revision: 0,
            window_handle: window.window_handle(),
            documents_load_gen: 0,
            documents_load_in_flight: None,
            pending_open_docs_check: false,
            tree_decorations_gen: 0,
            status_items_sent: std::collections::HashMap::new(),
            doc_headers_tags_cache: std::collections::HashMap::new(),
            requested_workspace_page: None,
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
            workbench.refresh_notifications(cx);
            workbench.refresh_invitations(cx);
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

    pub fn backend(&self) -> &Rc<B> {
        &self.backend
    }

    pub(crate) fn sync_route_now(&mut self, cx: &mut Context<Self>) {
        self.sync_route(cx);
    }

    pub(crate) fn set_documents(&mut self, documents: Vec<DocumentItem>) {
        self.documents = documents;
    }

    pub(crate) fn clear_documents(&mut self) {
        self.documents.clear();
    }

    /// Allocation-free content hash of `self.documents` for O(N) change and
    /// cache-invalidation checks without building a `HashMap` or cloning titles.
    pub(crate) fn documents_hash(&self) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.documents.len().hash(&mut hasher);
        for document in &self.documents {
            (
                document.resource,
                &document.title,
                document.parent,
                &document.kind,
                document.trashed.is_some(),
            )
                .hash(&mut hasher);
        }
        hasher.finish()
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

    #[cfg(any(test, feature = "perf-harness"))]
    pub fn workspaces(&self) -> &[WorkspaceItem] {
        &self.workspaces
    }

    pub fn selected_workspace(&self) -> Option<ItemId> {
        self.workspace
    }

    #[cfg(any(test, feature = "perf-harness"))]
    pub fn documents(&self) -> &[DocumentItem] {
        &self.documents
    }

    #[cfg(feature = "perf-harness")]
    pub(crate) fn perf_backend(&self) -> &Rc<B> {
        &self.backend
    }

    #[cfg(feature = "perf-harness")]
    pub(crate) fn perf_documents_loaded(&self) -> bool {
        self.documents_loaded
    }

    #[cfg(feature = "perf-harness")]
    pub(crate) fn perf_is_online(&self) -> bool {
        self.status == crate::shared::model::Status::Online
    }

    #[cfg(feature = "perf-harness")]
    pub(crate) fn perf_results_len(&self) -> usize {
        self.results.len()
    }

    #[cfg(feature = "perf-harness")]
    pub(crate) fn perf_settings_open(&self) -> bool {
        self.settings_view
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .is_some()
    }

    #[cfg(feature = "perf-harness")]
    pub(crate) fn perf_settings_view(&self) -> Option<Entity<super::settings_view::PagedView>> {
        self.settings_view.as_ref().and_then(WeakEntity::upgrade)
    }

    #[cfg(feature = "perf-harness")]
    pub(crate) fn perf_workspace_dialog_open(&self) -> bool {
        self.workspace_dialog_view
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .is_some()
    }

    #[cfg(feature = "perf-harness")]
    pub(crate) fn perf_workspace_dialog_view(
        &self,
    ) -> Option<Entity<super::settings_view::PagedView>> {
        self.workspace_dialog_view
            .as_ref()
            .and_then(WeakEntity::upgrade)
    }

    /// Expands EVERY folder in the currently loaded workspace inside
    /// `document_tree` so `KeyboardTree::render()` draws all nested rows.
    #[cfg(feature = "perf-harness")]
    pub(crate) fn perf_expand_all_folders(&mut self, cx: &mut Context<Self>) -> usize {
        let folder_ids: Vec<ItemId> = self
            .documents
            .iter()
            .filter(|d| d.is_folder())
            .map(|d| d.resource)
            .collect();
        let count = folder_ids.len();
        self.document_tree.update(cx, |tree, cx| {
            for id in folder_ids {
                tree.open.insert(id);
            }
            cx.notify();
        });
        self.shell.left_open = true;
        self.show_left_view(super::shell::LeftView::Files, cx);
        cx.notify();
        count
    }

    /// Enables built-in configurable features (daily_notes, templates, git_sync)
    /// and persists them to device settings so Settings genuinely mounts their
    /// pages (`feature:daily-notes`, `feature:templates`, `feature:git-sync`)
    /// even across `cold_boot` restarts.
    #[cfg(feature = "perf-harness")]
    pub(crate) fn perf_enable_features_for_seed(
        &mut self,
        cx: &mut Context<Self>,
    ) -> super::backend::Reply<()> {
        self.features.daily_notes = true;
        self.features.templates = true;
        self.features.git_sync = true;
        self.features_loaded = true;
        cx.notify();
        let json = serde_json::to_string(&self.features).unwrap_or_else(|_| "{}".into());
        self.backend.set_setting("features", json)
    }

    #[cfg(feature = "perf-harness")]
    pub(crate) fn perf_enabled_plugins_info(&self) -> Vec<String> {
        self.plugin_host()
            .map(|host| {
                host.installed()
                    .into_iter()
                    .filter(|info| info.enabled)
                    .map(|info| info.id)
                    .collect()
            })
            .unwrap_or_default()
    }

    #[cfg(feature = "perf-harness")]
    pub(crate) fn perf_unindexed_count(&self) -> u64 {
        self.backend.unindexed_documents()
    }

    #[cfg(feature = "perf-harness")]
    pub(crate) fn perf_close_graph(&mut self, cx: &mut Context<Self>) {
        self.place = Place::Nothing;
        cx.notify();
    }

    #[cfg(feature = "perf-harness")]
    pub(crate) fn perf_left_files_visible(&self) -> bool {
        self.shell.left_open && self.shell.left == super::shell::LeftView::Files
    }

    /// Drops cached panel entities (`AccountPanel`, `PluginsPanel`,
    /// `WorkspaceGeneralPanel`, `MembersPanel`, `TrashView`) so cold open
    /// benchmarks genuinely measure initial panel construction + RPC fan-out.
    #[cfg(feature = "perf-harness")]
    pub(crate) fn perf_clear_cached_panels(&mut self) {
        self.panels.account = None;
        self.panels.plugins = None;
        self.panels.general = None;
        self.panels.members = None;
        self.panels.trash = None;
    }

    #[cfg(feature = "perf-harness")]
    pub(crate) fn perf_close_all_tabs(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.editing.layout = super::layout::Layout::default();
        self.editing.open.clear();
        self.editor = None;
        cx.notify();
    }

    #[cfg(feature = "perf-harness")]
    pub(crate) fn perf_save_layout_replies(
        &mut self,
    ) -> (super::backend::Reply<()>, super::backend::Reply<()>) {
        if let Some(ws) = self.workspace {
            let mut current = self.editing.layout.clone();
            current.retain_workspace(ws);
            if current.is_empty() {
                self.editing.workspace_layouts.remove(&ws);
            } else {
                self.editing.workspace_layouts.insert(ws, current);
            }
        }
        self.editing.save_layout = None;
        let layout_json = self.editing.layout.to_json();
        let ws_json = super::layout::workspace_layouts_to_json(&self.editing.workspace_layouts);
        self.editing.last_saved_layout = Some(layout_json.clone());
        self.editing.last_saved_workspace_layouts = Some(ws_json.clone());
        let r1 = self
            .backend
            .set_setting(super::layout::SETTING, layout_json);
        let r2 = self
            .backend
            .set_setting(super::layout::WORKSPACE_LAYOUTS_SETTING, ws_json);
        (r1, r2)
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

    /// The name to show for a workspace.
    pub fn workspace_name(&self, workspace: ItemId) -> SharedString {
        self.workspaces
            .iter()
            .find(|summary| summary.workspace == workspace)
            .map(|summary| workspace_display_name(summary, &self.workspaces))
            .unwrap_or_default()
    }

    /// Whether the remote session is still catching up on initial account and
    /// workspace sync (before `BackendEvent::CaughtUp` arrives).
    pub(crate) fn is_syncing(&self) -> bool {
        !self.is_guest()
            && !self.sync_caught_up
            && matches!(self.status, Status::Connecting | Status::Online)
    }

    /// Whether the workbench has no workspaces yet because initial remote sync
    /// is still in progress.
    pub(crate) fn is_syncing_workspaces(&self) -> bool {
        self.is_syncing() && self.workspaces.is_empty()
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
        let pending_invites = self.pending_invitations_count();
        let syncing_workspaces = self.is_syncing_workspaces();
        let syncing_documents = !self.workspaces.is_empty()
            && self.documents.is_empty()
            && (self.is_syncing() || !self.documents_loaded);
        let syncing_empty = syncing_workspaces || syncing_documents;
        let (title, description, button): (
            SharedString,
            SharedString,
            Option<(SharedString, bool)>,
        ) = if self.workspaces.is_empty() {
            if syncing_workspaces {
                (
                    tr("workbench.syncing_workspaces"),
                    tr("workbench.syncing_workspaces_hint"),
                    Some((tr("workbench.new_workspace"), true)),
                )
            } else {
                (
                    tr("workbench.no_workspaces"),
                    if pending_invites > 0 {
                        tr("workbench.invited_hint")
                    } else {
                        tr("workbench.no_workspaces_hint")
                    },
                    Some((tr("workbench.new_workspace"), true)),
                )
            }
        } else if self.documents.is_empty() {
            if syncing_documents {
                (
                    tr("workbench.syncing_documents"),
                    tr("workbench.syncing_documents_hint"),
                    Some((tr("workbench.new_document"), false)),
                )
            } else {
                (
                    tr("workbench.no_documents"),
                    tr("workbench.no_documents_hint"),
                    Some((tr("workbench.new_document"), false)),
                )
            }
        } else {
            (
                tr("workbench.select_document"),
                tr("workbench.select_document_hint"),
                None,
            )
        };
        let empty_invites = (self.workspaces.is_empty() && !self.is_guest())
            .then(|| self.render_empty_invitations(cx))
            .flatten();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .when(syncing_empty, |this_element| {
                this_element.child(
                    gpui_kit::component::spinner::Spinner::new().color(cx.theme().muted_foreground),
                )
            })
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
            .when_some(empty_invites, |this_element, cards| {
                this_element.child(cards)
            })
            .when_some(button, |this_element, (label, workspace)| {
                let mut action = Button::new("empty-action")
                    .track_focus(&self.empty_focus)
                    .label(label)
                    .icon(IconName::Plus);
                if syncing_empty {
                    action = action.outline();
                }
                this_element.child(action.on_click(move |_, window, cx| {
                    this.update(cx, |this, cx| {
                        if workspace {
                            this.new_workspace(window, cx)
                        } else {
                            this.new_document(window, cx)
                        }
                    })
                    .ok();
                }))
            })
            .into_any_element()
    }

    /// Number of pending workspace invitations (Stage-1 federated + email).
    pub fn pending_invitations_count(&self) -> usize {
        if self.is_guest() {
            return 0;
        }
        self.federated_invites.len()
            + self
                .received_invitations
                .len()
                .max(self.waiting_invitations as usize)
    }

    /// Total unread notifications, including pending incoming workspace invitations.
    pub fn unread_notifications(&self) -> usize {
        if self.is_guest() {
            return 0;
        }
        self.unread_notification_count + self.pending_invitations_count()
    }

    /// Opens the shared notifications dialog and returns its panel entity.
    pub fn open_shared_notifications(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<notifications::NotificationsPanel<B>> {
        notifications::open_notifications_dialog(
            self,
            |_| {},
            |this, window, cx| this.open_account(window, cx),
            window,
            cx,
        )
    }

    /// Shared status/footer Bell button showing the live unread count on both
    /// Desktop and Web.
    pub fn notifications_status_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let unread = self.unread_notifications();
        Button::new("open-notifications")
            .ghost()
            .small()
            .icon(IconName::Bell)
            .label(if unread == 0 {
                tr("notifications.title").to_string()
            } else {
                tr_with(
                    "notifications.button_unread",
                    &[("count", &unread.to_string())],
                )
                .to_string()
            })
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_shared_notifications(window, cx);
            }))
            .into_any_element()
    }

    fn render_empty_invitations(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.federated_invites.is_empty() && self.received_invitations.is_empty() {
            return None;
        }
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let connected = self.backend.connected();
        let busy = self.invitation_busy.is_some();

        let mut rows: Vec<AnyElement> = Vec::new();
        for inv in &self.federated_invites {
            let ws_name = notifications::invitation_workspace_label(
                &inv.workspace,
                inv.preview_name.as_deref(),
                &self.workspaces,
            );
            let subtitle = tr_with(
                "invitations.from_server",
                &[("server", &inv.inviter_server)],
            );
            let id_accept = inv.id.clone();
            let id_decline = inv.id.clone();
            let raw = inv.invite.clone();
            rows.push(
                h_flex()
                    .id(ElementId::Name(
                        format!("empty-federated-invite-{}", inv.id).into(),
                    ))
                    .w_full()
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(border)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                Label::new(ws_name)
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .child(Label::new(subtitle).text_xs().text_color(muted)),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new(ElementId::Name(
                                    format!("empty-accept-invite-{}", inv.id).into(),
                                ))
                                .primary()
                                .small()
                                .label(tr("invitations.accept"))
                                .disabled(!connected || busy)
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.accept_federated_invitation(
                                            id_accept.clone(),
                                            raw.clone(),
                                            window,
                                            cx,
                                        )
                                    },
                                )),
                            )
                            .child(
                                Button::new(ElementId::Name(
                                    format!("empty-decline-invite-{}", inv.id).into(),
                                ))
                                .ghost()
                                .small()
                                .label(tr("invitations.decline"))
                                .disabled(!connected || busy)
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.decline_federated_invitation(
                                            id_decline.clone(),
                                            window,
                                            cx,
                                        )
                                    },
                                )),
                            ),
                    )
                    .into_any_element(),
            );
        }
        for inv in &self.received_invitations {
            let ws_name =
                notifications::invitation_workspace_label(&inv.workspace, None, &self.workspaces);
            let status = if inv.accepted {
                tr("invitations.waiting_for_member")
            } else {
                tr("invitations.pending")
            };
            let id_decline = inv.id.clone();
            rows.push(
                h_flex()
                    .id(ElementId::Name(
                        format!("empty-received-invite-{}", inv.id).into(),
                    ))
                    .w_full()
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(border)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                Label::new(ws_name)
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .child(Label::new(status).text_xs().text_color(muted)),
                    )
                    .child(
                        Button::new(ElementId::Name(
                            format!("empty-decline-email-invite-{}", inv.id).into(),
                        ))
                        .ghost()
                        .small()
                        .label(tr("invitations.decline"))
                        .disabled(!connected || busy)
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.decline_received_invitation(id_decline.clone(), window, cx)
                            },
                        )),
                    )
                    .into_any_element(),
            );
        }
        Some(
            v_flex()
                .w(rems(24.))
                .max_w_full()
                .gap_2()
                .children(rows)
                .into_any_element(),
        )
    }
}
