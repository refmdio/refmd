//! What plugins add to the workbench (docs/plugins.md, section 6): their
//! commands and processors in the command palette and the document menu,
//! documents of their types in tabs, panes beside the editor, decorations
//! over its text, and the caret after text they insert.

use crate::shared::theme_parts::{SafeTone, dialog_part, protected_alert, safe_text};
use futures::future::LocalBoxFuture;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::json;

use super::decorations::{self, Decoration};
use super::processing;
use super::view::{PluginView, PluginViewEvent};
use super::{
    DocumentType, EditorPane, Host, PluginCommand, PluginInfo, Processor, ProcessorKind, commands,
    document_id, document_types, enabled, inserts, panes, parse_kind, processors,
};
use crate::i18n::{count, tr, tr_with};
use crate::shared::model::ItemId;
use crate::shared::workbench::{Hooks, Workbench};
use gpui_kit::assets::IconName as Lucide;

/// What a plugin's command is run on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandTarget {
    /// The open document and its selection, from the palette, the ribbon,
    /// the document menu, the editor's menu, selection bar, toolbar, or pane.
    Active,
    /// A document of the file tree, from its menu.
    Document(ItemId),
    /// A folder of the file tree, from its menu.
    Folder(ItemId),
    /// A tab's document, from the tab's menu.
    Tab(ItemId, ItemId),
    /// A tag, from its menu.
    Tag(String),
    /// A link in an editor, with its address and the document it is in.
    Link {
        document: Option<(ItemId, ItemId)>,
        link: String,
    },
    /// An attachment invoked from its menu (`commands[].menus: ["attachment"]`).
    Attachment {
        workspace: ItemId,
        attachment: ItemId,
        name: String,
    },
}

/// Something a plugin contributes that the user can do.
#[derive(Clone, Debug)]
pub enum PluginAction {
    Command(PluginCommand),
    NewDocument(DocumentType),
    /// Opens a view of the plugin's own.
    OpenView(super::OwnView),
    /// Shows or, when shown, hides a pane beside the editor.
    TogglePane(EditorPane, bool),
    Convert(Processor),
    Export(Processor),
    Import(Processor),
}

impl PluginAction {
    pub fn title(&self) -> String {
        match self {
            Self::Command(command) if command.title.is_empty() => command.id.clone(),
            Self::Command(command) => command.title.clone(),
            Self::NewDocument(kind) => {
                tr_with("plugins.new_typed", &[("type", &kind.name)]).to_string()
            }
            Self::OpenView(view) => {
                tr_with("plugins.open_view", &[("view", &view.title)]).to_string()
            }
            Self::TogglePane(pane, shown) => tr_with(
                if *shown {
                    "plugins.hide_pane"
                } else {
                    "plugins.show_pane"
                },
                &[("pane", &pane.title)],
            )
            .to_string(),
            Self::Convert(processor) | Self::Export(processor) | Self::Import(processor) => {
                processor.title.clone()
            }
        }
    }
}

/// The state of what plugins show in a workbench.
#[derive(Default)]
pub struct PluginUi {
    /// The panes shown beside the editor.
    pub panes: Vec<(EditorPane, Entity<PluginView>)>,
    /// The plugins' own views shown in tabs, by pane, plugin, and view, and
    /// the one the right sidebar shows.
    pub tab_views: std::collections::HashMap<
        (crate::shared::layout::PaneId, String, String),
        Entity<PluginView>,
    >,
    pub side_view: Option<((String, String), Entity<PluginView>)>,
    /// The plugin view shown in the left sidebar (section 6.10).
    pub left_view: Option<((String, String), Entity<PluginView>)>,
    /// A view shown full screen over the window, dismissed with Escape (6.18).
    pub fullscreen: Option<Entity<PluginView>>,
    /// Whether the plugin editor toolbar above the editor is shown (6.1).
    pub toolbar_open: bool,
    /// The document last said to be opened, the workspace last said to be
    /// opened, and the last document snapshot of the workspace shown (6.17).
    opened: Option<(ItemId, ItemId)>,
    opened_workspace: Option<ItemId>,
    listed: Option<(ItemId, u64)>,
    #[allow(clippy::type_complexity)]
    doc_snapshot: Option<(
        ItemId,
        std::collections::HashMap<ItemId, (String, Option<ItemId>, bool)>,
    )>,
    /// The view a plugin's command showed last, in a dialog.
    pub dialog: Option<Entity<PluginView>>,
    /// Plugin settings views mounted inside open settings dialogs, kept as
    /// weak handles so granting permissions reloads them in place.
    pub settings_views: Vec<WeakEntity<PluginView>>,
    /// The decorations of the active document, with the text they are for.
    pub decorations: Option<((ItemId, ItemId), String, Vec<Decoration>)>,
    decorating: Option<Task<()>>,
    /// The inline part renders of the active document, with the text they are for (section 6.4).
    #[allow(clippy::type_complexity)]
    pub inline_renders: Option<(
        (ItemId, ItemId),
        String,
        Vec<(std::ops::Range<usize>, super::editor_ext::InlineRender)>,
    )>,
    pub(super) inline_rendering: Option<Task<()>>,
    /// Guards against re-entering `editor.key` while replaying an unhandled keystroke.
    pub(super) replaying_plugin_key: bool,
    /// Where a plugin opened a document, once it shows.
    pub pending_position: Option<((ItemId, ItemId), super::Position)>,
    /// Applies what plugins ask of the interface as soon as they ask.
    pub client_calls: Option<Task<()>>,
    /// Status bar items contributed by enabled plugins (section 6.13).
    pub status_items: Vec<(super::StatusBarItem, Entity<PluginView>)>,
    /// Document headers above open Markdown documents (section 6.14).
    #[allow(clippy::type_complexity)]
    pub doc_headers:
        std::collections::HashMap<(ItemId, ItemId), Vec<(String, String, Entity<PluginView>)>>,
    /// File tree and tab decorations by document or folder id (section 6.15).
    pub tree_decorations: std::collections::HashMap<String, super::chrome::TreeDecoration>,
    pub tree_decorations_key: u64,
    _subscriptions: Vec<Subscription>,
}

/// What a client does with files that plugins read and write.
pub type FileReply = LocalBoxFuture<'static, Option<(String, Vec<u8>)>>;

impl<B: Hooks> Workbench<B> {
    /// The plugins of this client, if it runs them.
    pub fn plugin_host(&self) -> Option<Host> {
        self.backend.plugin_host()
    }

    /// The open document, as plugins name it (excluding device-local temporary notes).
    fn active_document(&self, cx: &App) -> Option<((ItemId, ItemId), String)> {
        let editor = self.editor.as_ref()?.read(cx);
        if editor.is_scratch() {
            return None;
        }
        let document = (editor.workspace(), editor.resource());
        Some((document, document_id(document.0, document.1)))
    }

    /// The type of a document of the selected workspace.
    fn kind_of(&self, document: (ItemId, ItemId)) -> Option<&str> {
        (Some(document.0) == self.workspace)
            .then(|| {
                self.documents
                    .iter()
                    .find(|item| item.resource == document.1)
                    .map(|item| item.kind.as_str())
            })
            .flatten()
    }

    /// The document types of the plugins turned on, which New followed by
    /// a type's name creates, in the file tree's and the empty tab's offers.
    pub fn document_types(&self) -> Vec<DocumentType> {
        self.plugin_host()
            .map(|host| document_types(&enabled(host.as_ref())))
            .unwrap_or_default()
    }

    /// What plugins offer now, for the command palette.
    pub fn plugin_actions(&self, cx: &App) -> Vec<PluginAction> {
        let Some(host) = self.plugin_host() else {
            return Vec::new();
        };
        let plugins = enabled(host.as_ref());
        let mut actions: Vec<PluginAction> = commands(&plugins)
            .into_iter()
            .map(PluginAction::Command)
            .collect();
        actions.extend(
            super::own_views(&plugins)
                .into_iter()
                .map(PluginAction::OpenView),
        );
        if self.workspace.is_some() {
            actions.extend(
                document_types(&plugins)
                    .into_iter()
                    .map(PluginAction::NewDocument),
            );
        }
        actions.extend(panes(&plugins).into_iter().map(|pane| {
            let shown = self
                .plugins
                .panes
                .iter()
                .any(|(open, _)| open.plugin == pane.plugin && open.id == pane.id);
            PluginAction::TogglePane(pane, shown)
        }));
        let markdown = self.active_document(cx).is_some_and(|(document, _)| {
            self.kind_of(document)
                .is_none_or(|kind| parse_kind(kind).is_none())
        });
        let can_export = self.workspace.is_some_and(|ws| self.can_export_in(ws));
        for processor in processors(&plugins) {
            match &processor.kind {
                ProcessorKind::Convert if markdown => {
                    actions.push(PluginAction::Convert(processor))
                }
                ProcessorKind::Export { .. } if markdown && can_export => {
                    actions.push(PluginAction::Export(processor))
                }
                ProcessorKind::Import { .. } if self.workspace.is_some() => {
                    actions.push(PluginAction::Import(processor))
                }
                _ => {}
            }
        }
        actions
    }

    pub fn run_plugin_action(
        &mut self,
        action: PluginAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            PluginAction::Command(command) => {
                self.run_plugin_command(&command.plugin, &command.id, window, cx)
            }
            PluginAction::NewDocument(kind) => self.new_typed_document(kind, window, cx),
            PluginAction::OpenView(view) => self.open_own_view(&view, window, cx),
            PluginAction::TogglePane(pane, _) => self.toggle_plugin_pane(pane, cx),
            PluginAction::Convert(processor) => self.convert_document(processor, window, cx),
            PluginAction::Export(processor) => self.export_document(processor, window, cx),
            PluginAction::Import(processor) => self.import_with(processor, window, cx),
        }
    }

    /// The commands of the plugins turned on.
    pub fn plugin_commands(&self) -> Vec<PluginCommand> {
        self.plugin_host()
            .map(|host| commands(&enabled(host.as_ref())))
            .unwrap_or_default()
    }

    /// Runs a plugin's command with the selected workspace, and the open
    /// document and selection, which the plugin may use for this request;
    /// shows the view it returns in a dialog.
    pub fn run_plugin_command(
        &mut self,
        plugin: &str,
        command: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_plugin_command_on(plugin, command, CommandTarget::Active, window, cx);
    }

    /// Runs a plugin's command on what it was chosen for: the open document
    /// and its selection, or a document or folder of the file tree. If the
    /// command is denied due to missing capabilities in the active workspace,
    /// opens a client-protected permission confirmation dialog and retries the
    /// command right after approval.
    pub fn run_plugin_command_on(
        &mut self,
        plugin: &str,
        command: &str,
        target: CommandTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_plugin_command_now(plugin, command, target, true, window, cx);
    }

    fn run_plugin_command_now(
        &mut self,
        plugin: &str,
        command: &str,
        target: CommandTarget,
        allow_grant_prompt: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.plugin_host() else {
            return;
        };
        self.save_editor(cx);
        let retry_target = target.clone();
        let mut params = json!({ "command": command });
        // The workspace shown, in which the plugin may use the documents of
        // its own types.
        let mut documents = Vec::new();
        if let Some(workspace) = self.workspace {
            params["workspace"] = workspace.encode().into();
            documents.push(workspace.encode());
        }
        match (target, self.workspace) {
            (CommandTarget::Active, _) => {
                if let Some((_, document)) = self.active_document(cx)
                    && let Some(editor) = &self.editor
                {
                    let range = editor.read(cx).body().read(cx).selected_range();
                    params["document"] = document.clone().into();
                    params["selection"] = json!({ "start": range.start, "end": range.end });
                    documents.push(document);
                }
            }
            (CommandTarget::Document(resource), Some(workspace)) => {
                let document = document_id(workspace, resource);
                params["document"] = document.clone().into();
                documents.push(document);
            }
            (CommandTarget::Folder(resource), Some(workspace)) => {
                let folder = document_id(workspace, resource);
                params["folder"] = folder.clone().into();
                documents.push(folder);
            }
            (CommandTarget::Tab(workspace, resource), _) => {
                let document = document_id(workspace, resource);
                params["document"] = document.clone().into();
                documents.push(document);
            }
            (CommandTarget::Tag(tag), _) => {
                params["tag"] = tag.into();
            }
            (CommandTarget::Link { document, link }, _) => {
                params["link"] = link.into();
                if let Some((workspace, resource)) = document {
                    let doc = document_id(workspace, resource);
                    params["document"] = doc.clone().into();
                    documents.push(doc);
                }
            }
            (
                CommandTarget::Attachment {
                    workspace,
                    attachment,
                    name,
                },
                _,
            ) => {
                let att = document_id(workspace, attachment);
                params["attachment"] = att.clone().into();
                params["name"] = name.into();
                documents.push(att);
                if let Some((_, document)) = self.active_document(cx) {
                    params["document"] = document.clone().into();
                    documents.push(document);
                }
            }
            _ => {}
        }
        let title = commands(&enabled(host.as_ref()))
            .into_iter()
            .find(|found| found.plugin == plugin && found.id == command)
            .map(|found| PluginAction::Command(found).title())
            .unwrap_or_else(|| command.to_owned());
        let reply = host.request(plugin, "command.run", params, documents.clone(), cx);
        let (plugin, command) = (plugin.to_owned(), command.to_owned());
        cx.spawn_in(window, async move |this, cx| {
            let result = reply.await;
            this.update_in(cx, |this, window, cx| {
                this.after_plugin_request(window, cx);
                match result {
                    Ok(answer) => this.handle_command_answer(
                        host, plugin, command, title, answer, documents, window, cx,
                    ),
                    Err(error)
                        if allow_grant_prompt
                            && error.code == "denied"
                            && this.pending_grants_for(&plugin).is_some() =>
                    {
                        if let Some((info, _)) = this.pending_grants_for(&plugin) {
                            this.open_plugin_grants_dialog(
                                vec![info],
                                Some((plugin, command, retry_target)),
                                window,
                                cx,
                            );
                        }
                    }
                    Err(error) => crate::shared::workbench::notify(
                        window,
                        tr_with(
                            "plugins.request_failed",
                            &[("title", &title), ("error", &error.message)],
                        ),
                        cx,
                    ),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Shows what a command or choice returned: a choice dialog (section 6.2),
    /// a view in a dialog, or nothing.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn handle_command_answer(
        &mut self,
        host: Host,
        plugin: String,
        view_id: String,
        title: String,
        answer: serde_json::Value,
        documents: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(choice) = super::choice::Choice::parse(&answer) {
            self.show_choice(host, plugin, title, choice, documents, window, cx);
            return;
        }
        if answer.is_object() {
            let shown = cx.new(|cx| {
                PluginView::new(host.clone(), plugin.clone(), view_id, answer, window, cx)
            });
            self.watch_view(&shown, cx);
            self.plugins.dialog = Some(shown.clone());
            let (plugin_id, plugin_name, fallback_title) = {
                let read = shown.read(cx);
                let fallback = super::view::sanitize_chrome_text(&title, 120);
                (
                    read.plugin().to_owned(),
                    read.plugin_display_name().to_owned(),
                    fallback,
                )
            };
            window.open_dialog(
                cx,
                dialog_part(move |dialog, window, cx| {
                    let dialog_title = shown
                        .read(cx)
                        .title()
                        .filter(|t| !t.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| fallback_title.clone());
                    let attribution = Some(Self::render_third_party_attribution(
                        &plugin_id,
                        &plugin_name,
                        cx,
                    ));
                    let actions_header = Self::render_plugin_view_header(&shown, false, None, cx);
                    let clipped_view = div().w_full().overflow_hidden().child(shown.clone());
                    let content = if attribution.is_some() || actions_header.is_some() {
                        v_flex()
                            .w_full()
                            .gap_2()
                            .children(attribution)
                            .children(actions_header)
                            .child(clipped_view)
                            .into_any_element()
                    } else {
                        clipped_view.into_any_element()
                    };
                    dialog
                        .title(dialog_title)
                        .w(crate::shared::settings_view::clamp_dialog_width(
                            px(520.),
                            window,
                        ))
                        .child(content)
                }),
            );
        }
    }

    /// Handles an event emitted by [`super::panel::PluginsPanel`] consistently
    /// across both desktop and web clients.
    pub fn handle_plugins_event(
        &mut self,
        event: &super::panel::PluginsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::panel::PluginsEvent;
        match event {
            PluginsEvent::RunCommand { plugin, command } => {
                self.run_plugin_command(plugin, command, window, cx);
            }
            PluginsEvent::OpenSettings { plugin, workspace } => {
                window.close_dialog(cx);
                let page = format!("plugin:{plugin}");
                if workspace.is_some() {
                    self.open_workspace_dialog(Some(&page), window, cx);
                } else {
                    self.open_settings(Some(&page), window, cx);
                }
            }
            PluginsEvent::OpenSharedPlugins => {
                window.close_dialog(cx);
                self.open_workspace_dialog(Some("shared-plugins"), window, cx);
            }
            PluginsEvent::OpenPersonalPlugins => {
                window.close_dialog(cx);
                self.open_settings(Some("plugins"), window, cx);
            }
            PluginsEvent::SetWorkspaceEnabled {
                workspace,
                plugin,
                enabled,
            } => {
                if *enabled {
                    self.dismissed_pending_grants.remove(workspace);
                }
                self.set_shared_plugin_enabled(*workspace, plugin, *enabled, cx);
            }
            PluginsEvent::AddWorkspacePlugin {
                workspace,
                plugin,
                source,
            } => {
                self.dismissed_pending_grants.remove(workspace);
                self.add_workspace_plugin(*workspace, plugin, source.clone(), cx);
            }
            PluginsEvent::RemoveWorkspacePlugin { workspace, plugin } => {
                self.remove_workspace_plugin(*workspace, plugin, cx);
            }
            PluginsEvent::Installed {
                plugin,
                workspace,
                source,
            } => {
                if let Some(workspace) = *workspace {
                    self.dismissed_pending_grants.remove(&workspace);
                }
                if let Some(workspace) = *workspace
                    && self.can_manage_in(workspace)
                {
                    let mut config = self.shared_plugins_for(workspace);
                    config.plugins.entry(plugin.clone()).or_insert(true);
                    if let Some(source) = source.clone() {
                        config.set_source(plugin.clone(), source);
                    }
                    self.save_workspace_plugins(workspace, config, cx);
                } else {
                    self.apply_active_workspace_plugins(cx);
                    cx.notify();
                }
            }
            PluginsEvent::GrantsChanged { plugin } => {
                self.reopen_plugin_views(plugin, cx);
            }
        }
    }

    /// Synchronizes a personal-scope [`super::panel::PluginsPanel`] with the
    /// account's permitted workspaces and refreshes its contents.
    pub fn sync_plugins_panel(
        &self,
        panel: &Entity<super::panel::PluginsPanel>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let allowed_workspaces: std::collections::BTreeSet<String> = self
            .workspaces
            .iter()
            .filter(|ws| {
                !self.is_guest() && ws.has_permission(refmd_model::Permission::PersonalPlugins)
            })
            .map(|ws| ws.workspace.encode())
            .collect();
        let has_workspace = self.selected_workspace().is_some() && !self.is_guest();
        panel.update(cx, |panel, cx| {
            panel.set_personal_scope(allowed_workspaces, has_workspace, cx);
            panel.refresh(window, cx);
        });
    }

    /// Synchronizes an open workspace-scope [`super::panel::PluginsPanel`] if
    /// it is displaying `workspace`.
    fn sync_open_workspace_plugins_panel(&self, workspace: ItemId, cx: &mut Context<Self>) {
        if let Some((panel_ws, weak)) = &self.workspace_plugins_panel
            && *panel_ws == workspace
            && let Some(panel) = weak.upgrade()
        {
            let config = self.shared_plugins_for(workspace);
            let can_manage = self.can_manage_in(workspace);
            panel.update(cx, |panel, cx| {
                panel.set_workspace_config(config, can_manage, cx);
            });
        }
    }

    /// Returns the shared plugins configuration for `workspace` (falling back
    /// to defaults when not yet stored).
    pub fn shared_plugins_for(&self, workspace: ItemId) -> super::WorkspacePlugins {
        self.workspace_plugins
            .get(&workspace)
            .cloned()
            .unwrap_or_default()
    }

    /// Returns the shared plugins configuration for the active workspace, if any.
    pub fn active_shared_plugins(&self) -> super::WorkspacePlugins {
        self.workspace
            .map(|ws| self.shared_plugins_for(ws))
            .unwrap_or_default()
    }

    /// Loads `workspace`'s E2EE-synced shared plugins and updates the plugin host
    /// if `workspace` is currently active.
    pub fn load_workspace_plugins(&mut self, workspace: ItemId, cx: &mut Context<Self>) {
        let version = {
            let entry = self.workspace_plugins_gen.entry(workspace).or_insert(0);
            *entry = entry.wrapping_add(1);
            *entry
        };
        let reply = self.backend.workspace_plugins(workspace);
        crate::shared::backend::settle(self, cx, reply, move |this, result, cx| {
            if this.workspace_plugins_gen.get(&workspace).copied() != Some(version) {
                return;
            }
            let Ok(raw) = result else {
                return;
            };
            let parsed = super::WorkspacePlugins::from_json(raw.as_deref());
            this.workspace_plugins.insert(workspace, parsed);
            this.sync_open_workspace_plugins_panel(workspace, cx);
            if this.workspace == Some(workspace) {
                this.apply_active_workspace_plugins(cx);
            }
            cx.notify();
        });
    }

    /// Clears workspace-scoped plugin views, panes, overlays, and caches when
    /// switching to `next` so nothing from the previous workspace lingers.
    pub(crate) fn clear_plugin_workspace_state(&mut self, next: Option<ItemId>) {
        self.plugins.panes.clear();
        self.plugins.tab_views.clear();
        self.plugins.side_view = None;
        self.plugins.left_view = None;
        self.plugins.fullscreen = None;
        self.plugins.dialog = None;
        self.plugins.opened = None;
        self.plugins.decorations = None;
        self.plugins.decorating = None;
        self.plugins.inline_renders = None;
        self.plugins.inline_rendering = None;
        self.plugins.status_items.clear();
        self.plugins.doc_headers.clear();
        self.plugins.tree_decorations.clear();
        self.plugins.tree_decorations_key = 0;
        if self
            .plugins
            .pending_position
            .as_ref()
            .is_some_and(|((ws, _), _)| Some(*ws) != next)
        {
            self.plugins.pending_position = None;
        }
    }

    /// Applies the active workspace's shared plugins and permission scope to
    /// the plugin host (`Workspace > Personal` precedence) so the ribbon,
    /// new-document menu, renderers, previews, and per-workspace grants follow
    /// workspace changes.
    pub fn apply_active_workspace_plugins(&mut self, cx: &mut Context<Self>) {
        let plugins = self.active_shared_plugins().plugins;
        let active_ws = self.workspace.map(|ws| ws.encode());
        let allows_personal = self
            .workspace
            .is_some_and(|ws| self.can_personal_plugins_in(ws));
        if let Some(host) = self.plugin_host() {
            host.set_active_workspace(active_ws, plugins, allows_personal);
        }
        self.sync_plugin_previews(cx);
        for view in self.all_plugin_views() {
            view.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// Saves a workspace's shared plugins configuration to E2EE-synced storage.
    pub fn save_workspace_plugins(
        &mut self,
        workspace: ItemId,
        config: super::WorkspacePlugins,
        cx: &mut Context<Self>,
    ) {
        let entry = self.workspace_plugins_gen.entry(workspace).or_insert(0);
        *entry = entry.wrapping_add(1);
        self.workspace_plugins.insert(workspace, config.clone());
        self.sync_open_workspace_plugins_panel(workspace, cx);
        if self.workspace == Some(workspace) {
            self.apply_active_workspace_plugins(cx);
        }
        let reply = self
            .backend
            .set_workspace_plugins(workspace, config.to_json());
        crate::shared::backend::settle(self, cx, reply, |_, _, _| {});
        cx.notify();
    }

    /// Toggles a plugin in `workspace`'s shared plugins scope (requires
    /// `Permission::ManageWorkspace`).
    pub fn set_shared_plugin_enabled(
        &mut self,
        workspace: ItemId,
        plugin_id: &str,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.can_manage_in(workspace) {
            return;
        }
        let mut config = self.shared_plugins_for(workspace);
        config.set_enabled(plugin_id.to_owned(), enabled);
        self.save_workspace_plugins(workspace, config, cx);
    }

    /// Adds a plugin to `workspace`'s shared plugins scope (requires
    /// `Permission::ManageWorkspace`).
    pub fn add_workspace_plugin(
        &mut self,
        workspace: ItemId,
        plugin_id: &str,
        source: Option<super::SharedPluginSource>,
        cx: &mut Context<Self>,
    ) {
        if !self.can_manage_in(workspace) {
            return;
        }
        let mut config = self.shared_plugins_for(workspace);
        config.set_enabled(plugin_id.to_owned(), true);
        if let Some(source) = source {
            config.set_source(plugin_id.to_owned(), source);
        }
        self.save_workspace_plugins(workspace, config, cx);
    }

    /// Removes a plugin from `workspace`'s shared plugins scope (requires
    /// `Permission::ManageWorkspace`).
    pub fn remove_workspace_plugin(
        &mut self,
        workspace: ItemId,
        plugin_id: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.can_manage_in(workspace) {
            return;
        }
        let mut config = self.shared_plugins_for(workspace);
        config.remove(plugin_id);
        self.save_workspace_plugins(workspace, config, cx);
    }

    /// Downloads and offers to install a shared third-party plugin verified
    /// against its expected SHA-384 `hash`.
    pub fn install_shared_plugin(
        &mut self,
        url: String,
        hash: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        B::install_shared_plugin(self, url, hash, window, cx);
    }

    /// Returns enabled shared plugins in the active workspace that are not yet
    /// installed on this device (excluding workspaces where the banner was
    /// dismissed).
    pub fn missing_shared_plugins(&self) -> Vec<(String, super::SharedPluginSource)> {
        if self.is_guest() {
            return Vec::new();
        }
        let Some(workspace) = self.workspace else {
            return Vec::new();
        };
        if self.dismissed_missing_plugins.contains(&workspace) {
            return Vec::new();
        }
        let Some(host) = self.plugin_host() else {
            return Vec::new();
        };
        if !host.is_loaded() {
            return Vec::new();
        }
        let installed: std::collections::BTreeSet<String> =
            host.installed().into_iter().map(|info| info.id).collect();
        let config = self.shared_plugins_for(workspace);
        config
            .plugins
            .iter()
            .filter(|(id, enabled)| **enabled && !installed.contains(*id))
            .map(|(id, _)| {
                let source =
                    config
                        .source(id)
                        .cloned()
                        .unwrap_or_else(|| super::SharedPluginSource {
                            name: id.clone(),
                            url: String::new(),
                            hash: String::new(),
                        });
                (id.clone(), source)
            })
            .collect()
    }

    /// Dismisses the missing shared plugins banner for `workspace` in this session.
    pub fn dismiss_missing_shared_plugins(&mut self, workspace: ItemId, cx: &mut Context<Self>) {
        self.dismissed_missing_plugins.insert(workspace);
        cx.notify();
    }

    /// Returns enabled plugins (workspace shared plugins and permitted personal
    /// plugins) in the active workspace that still have missing declared
    /// capabilities on this device (excluding workspaces where the banner was
    /// dismissed).
    pub fn pending_workspace_plugin_grants(&self) -> Vec<PluginInfo> {
        if self.is_guest() {
            return Vec::new();
        }
        let Some(workspace) = self.workspace else {
            return Vec::new();
        };
        if self.dismissed_pending_grants.contains(&workspace) {
            return Vec::new();
        }
        let Some(host) = self.plugin_host() else {
            return Vec::new();
        };
        if !host.is_loaded() {
            return Vec::new();
        }
        let config = self.shared_plugins_for(workspace);
        let allow_personal = self.can_personal_plugins_in(workspace);
        host.installed()
            .into_iter()
            .filter(|info| {
                let active = (info.enabled && config.is_enabled(&info.id))
                    || (info.personal_enabled && allow_personal);
                active && !info.missing_capabilities().is_empty()
            })
            .collect()
    }

    /// Dismisses the pending plugin permissions banner for `workspace` in this session.
    pub fn dismiss_pending_plugin_grants(&mut self, workspace: ItemId, cx: &mut Context<Self>) {
        self.dismissed_pending_grants.insert(workspace);
        cx.notify();
    }

    /// Returns `(info, missing_capabilities)` if `plugin_id` is enabled in the
    /// active context and still lacks declared capabilities on this device.
    pub fn pending_grants_for(
        &self,
        plugin_id: &str,
    ) -> Option<(PluginInfo, Vec<refmd_plugins::capability::Capability>)> {
        if self.is_guest() {
            return None;
        }
        let host = self.plugin_host()?;
        if !host.is_loaded() {
            return None;
        }
        let info = host
            .installed()
            .into_iter()
            .find(|info| info.id == plugin_id)?;
        let workspace_enabled = self
            .workspace
            .is_some_and(|ws| info.enabled && self.shared_plugins_for(ws).is_enabled(&info.id));
        let personal_enabled = info.personal_enabled
            && self
                .workspace
                .is_none_or(|ws| self.can_personal_plugins_in(ws));
        if !workspace_enabled && !personal_enabled {
            return None;
        }
        let missing = info.missing_capabilities();
        (!missing.is_empty()).then_some((info, missing))
    }

    /// Returns `Some(info)` when `plugin_id` is active and declares
    /// `network:user` without any allowed server origin yet.
    pub fn pending_server_origin_for(&self, plugin_id: &str) -> Option<PluginInfo> {
        if self.is_guest() {
            return None;
        }
        let host = self.plugin_host()?;
        if !host.is_loaded() {
            return None;
        }
        let info = host
            .installed()
            .into_iter()
            .find(|info| info.id == plugin_id)?;
        let workspace_enabled = self
            .workspace
            .is_some_and(|ws| info.enabled && self.shared_plugins_for(ws).is_enabled(&info.id));
        let personal_enabled = info.personal_enabled
            && self
                .workspace
                .is_none_or(|ws| self.can_personal_plugins_in(ws));
        if !workspace_enabled && !personal_enabled {
            return None;
        }
        info.needs_user_network().then_some(info)
    }

    /// Validates and grants a user-entered `network:{origin}` capability for
    /// `plugin_id`, prompting with a protected confirmation dialog first when
    /// it would expose document plaintext (threat model, N13).
    pub fn grant_plugin_server_origin(
        &mut self,
        plugin_id: &str,
        raw_origin: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), SharedString> {
        let Some(capability) = refmd_plugins::capability::Capability::user_origin(raw_origin)
        else {
            return Err(tr("plugins.enter_server"));
        };
        let Some(host) = self.plugin_host() else {
            return Err(tr("plugins.not_installed"));
        };
        let Some(info) = host
            .installed()
            .into_iter()
            .find(|item| item.id == plugin_id)
        else {
            return Err(tr("plugins.not_installed"));
        };
        let ws_id = self.workspace.map(|ws| ws.encode());
        let exposed = info.exposed_origins_after(std::slice::from_ref(&capability));
        if !exposed.is_empty() {
            let name = info.name();
            let plugin_id = info.id.clone();
            let this = cx.entity().downgrade();
            window.open_alert_dialog(
                cx,
                protected_alert(true, move |alert, _, cx| {
                    let this = this.clone();
                    let plugin_id = plugin_id.clone();
                    let capability = capability.clone();
                    let ws_id = ws_id.clone();
                    alert
                        .title(tr("plugins.grant"))
                        .description(safe_text(
                            tr_with(
                                "plugins.exposes_hint",
                                &[("name", &name), ("origins", &exposed.join(", "))],
                            ),
                            SafeTone::Danger,
                            cx,
                        ))
                        .confirm()
                        .ok_text(tr("plugins.grant"))
                        .ok_variant(ButtonVariant::Danger)
                        .on_ok(move |_, _, cx| {
                            this.update(cx, |this, cx| {
                                this.apply_plugin_grants(
                                    &[(plugin_id.clone(), vec![capability.clone()])],
                                    ws_id.as_deref(),
                                    cx,
                                );
                            })
                            .ok();
                            true
                        })
                }),
            );
            return Ok(());
        }
        self.apply_plugin_grants(&[(info.id, vec![capability])], ws_id.as_deref(), cx);
        Ok(())
    }

    /// Grants `grants` on this device for `workspace` (encoded workspace ID),
    /// restarts affected plugins, and immediately reloads all open views of
    /// those plugins.
    pub fn apply_plugin_grants(
        &mut self,
        grants: &[(String, Vec<refmd_plugins::capability::Capability>)],
        workspace: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.plugin_host() else {
            return;
        };
        let mut updated = Vec::new();
        for (plugin_id, capabilities) in grants {
            if capabilities.is_empty() {
                continue;
            }
            if host
                .grant_capabilities(plugin_id, workspace, capabilities)
                .is_ok()
            {
                updated.push(plugin_id.clone());
            }
        }
        self.plugins
            .settings_views
            .retain(|weak| weak.upgrade().is_some());
        for plugin_id in &updated {
            self.reopen_plugin_views(plugin_id, cx);
        }
        if let Some(ws) = self.workspace {
            self.sync_open_workspace_plugins_panel(ws, cx);
        }
        if let Some(panel) = &self.panels.plugins {
            panel.update(cx, |panel, cx| panel.reload_from_registry(cx));
        }
        if let Some(settings) = self.settings_view.as_ref().and_then(WeakEntity::upgrade) {
            settings.update(cx, |_, cx| cx.notify());
        }
        self.sync_plugin_previews(cx);
        for view in self.all_plugin_views() {
            view.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// Reopens every currently displayed [`PluginView`] belonging to `plugin_id`
    /// so newly granted or revoked capabilities take effect without reopening tabs.
    pub fn reopen_plugin_views(&mut self, plugin_id: &str, cx: &mut Context<Self>) {
        for view in self.all_plugin_views() {
            if view.read(cx).plugin() == plugin_id {
                view.update(cx, |view, cx| view.reopen(cx));
            }
        }
        cx.notify();
    }

    /// Refreshes workspace plugin state, open plugin views, and permission
    /// prompts once an asynchronous plugin host finishes restoring persisted
    /// device records and grants (such as on web startup).
    #[cfg(any(target_arch = "wasm32", test))]
    pub fn plugin_state_restored(&mut self, cx: &mut Context<Self>) {
        self.apply_active_workspace_plugins(cx);
        for view in self.all_plugin_views() {
            view.update(cx, |view, cx| view.reopen(cx));
        }
        if let Some(ws) = self.workspace {
            self.sync_open_workspace_plugins_panel(ws, cx);
        }
        cx.notify();
    }

    /// Opens a client-protected alert dialog confirming capability grants for
    /// `plugins` in the active workspace. When `then_run` is provided, executes
    /// that plugin command immediately after approval.
    pub fn open_plugin_grants_dialog(
        &mut self,
        plugins: Vec<PluginInfo>,
        then_run: Option<(String, String, CommandTarget)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items: Vec<(PluginInfo, Vec<refmd_plugins::capability::Capability>)> = plugins
            .into_iter()
            .filter_map(|info| {
                let missing = info.missing_capabilities();
                (!missing.is_empty()).then_some((info, missing))
            })
            .collect();
        if items.is_empty() {
            return;
        }
        let any_workspace_scoped = items.iter().any(|(info, _)| info.workspace_scoped);
        let ws_id = self.workspace.map(|ws| ws.encode());
        if any_workspace_scoped && ws_id.is_none() {
            return;
        }
        let ws_name = self
            .workspace
            .and_then(|workspace| {
                self.workspaces
                    .iter()
                    .find(|item| item.workspace == workspace)
                    .and_then(|item| item.name.clone())
                    .filter(|name| !name.is_empty())
            })
            .or_else(|| ws_id.clone());
        let mut exposed: Vec<(String, Vec<String>)> = Vec::new();
        let mut any_user_network = false;
        let mut any_workspace_user_network = false;
        for (info, missing) in &items {
            let origins = info.exposed_origins_after(missing);
            if !origins.is_empty() {
                exposed.push((info.name(), origins));
            }
            if info.needs_user_network() {
                any_user_network = true;
                if info.workspace_scoped {
                    any_workspace_user_network = true;
                }
            }
        }
        let exposes_any = !exposed.is_empty();
        let title: SharedString = if items.len() == 1 {
            tr_with(
                "plugins.grant_dialog_title_single",
                &[("name", &items[0].0.name())],
            )
        } else {
            tr("plugins.grant_dialog_title")
        };
        let intro: SharedString = match &ws_name {
            Some(name) if any_workspace_scoped => {
                tr_with("plugins.grant_dialog_intro", &[("workspace", name)])
            }
            _ => tr("plugins.grant_dialog_intro_personal"),
        };
        let ok_label: SharedString = if any_workspace_scoped {
            tr("plugins.grant_for_workspace")
        } else {
            tr("plugins.grant")
        };
        let servers_hint: SharedString = if any_workspace_user_network {
            tr("plugins.grant_dialog_servers_hint")
        } else {
            tr("plugins.grant_dialog_servers_hint_personal")
        };
        let entries: Vec<(String, Vec<String>)> = items
            .iter()
            .map(|(info, missing)| {
                let header = format!(
                    "{} ({} · v{})",
                    info.name(),
                    info.manifest.publisher,
                    info.manifest.version
                );
                let caps = missing
                    .iter()
                    .map(super::panel::describe_capability)
                    .collect();
                (header, caps)
            })
            .collect();
        let grants_to_apply: Vec<(String, Vec<refmd_plugins::capability::Capability>)> = items
            .into_iter()
            .map(|(info, missing)| (info.id, missing))
            .collect();
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            protected_alert(exposes_any, move |alert, _, cx| {
                let this = this.clone();
                let grants_to_apply = grants_to_apply.clone();
                let ws_id = ws_id.clone();
                let then_run = then_run.clone();
                let description = v_flex()
                    .gap_3()
                    .child(safe_text(intro.clone(), SafeTone::Muted, cx))
                    .children(entries.iter().map(|(header, caps)| {
                        v_flex()
                            .gap_1()
                            .child(safe_text(header.clone(), SafeTone::Normal, cx))
                            .children(caps.iter().map(|cap| {
                                h_flex()
                                    .gap_2()
                                    .items_start()
                                    .child(safe_text("•", SafeTone::Muted, cx))
                                    .child(div().flex_1().min_w_0().child(safe_text(
                                        cap.clone(),
                                        SafeTone::Muted,
                                        cx,
                                    )))
                            }))
                    }))
                    .children(exposed.iter().map(|(name, origins)| {
                        safe_text(
                            tr_with(
                                "plugins.exposes_hint",
                                &[("name", name), ("origins", &origins.join(", "))],
                            ),
                            SafeTone::Danger,
                            cx,
                        )
                    }))
                    .when(any_user_network, |this| {
                        this.child(safe_text(servers_hint.clone(), SafeTone::Muted, cx))
                    });
                let alert = alert
                    .title(title.clone())
                    .description(description)
                    .confirm()
                    .ok_text(ok_label.clone());
                let alert = if exposes_any {
                    alert.ok_variant(ButtonVariant::Danger)
                } else {
                    alert
                };
                alert.on_ok(move |_, window, cx| {
                    this.update(cx, |this, cx| {
                        this.apply_plugin_grants(&grants_to_apply, ws_id.as_deref(), cx);
                        if let Some((plugin, command, target)) = then_run.clone() {
                            this.run_plugin_command_now(
                                &plugin, &command, target, false, window, cx,
                            );
                        }
                    })
                    .ok();
                    true
                })
            }),
        );
    }

    /// Renders a client-owned permission bar directly above an open plugin
    /// document, view, or settings page when that plugin needs capability
    /// grants in the active context.
    pub(crate) fn render_plugin_permission_bar(
        &self,
        plugin_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let ws_id = self.workspace.map(|ws| ws.encode());
        let (info, missing) = self.pending_grants_for(plugin_id)?;
        let exposes = !info.exposed_origins_after(&missing).is_empty();
        let capabilities = missing
            .iter()
            .map(super::panel::describe_capability)
            .collect::<Vec<_>>()
            .join(", ");
        let name = info.name();
        let workspace_scoped = info.workspace_scoped;
        let plugin_key = info.id.clone();
        let dialog_info = info.clone();
        let inline_grants = vec![(info.id.clone(), missing)];
        let theme = cx.theme().clone();
        Some(
            h_flex()
                .id(SharedString::from(format!(
                    "plugin-permission-bar-{plugin_key}"
                )))
                .test_support()
                .w_full()
                .px_3()
                .py_2()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(theme.muted)
                .border_b_1()
                .border_color(theme.border)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(Icon::new(Lucide::Shield).size_4().text_color(if exposes {
                            theme.danger
                        } else {
                            theme.muted_foreground
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(theme.foreground)
                                .child(tr_with(
                                    "plugins.inline_grant_prompt",
                                    &[("name", &name), ("capabilities", &capabilities)],
                                )),
                        ),
                )
                .child(
                    h_flex()
                        .flex_none()
                        .gap_1()
                        .items_center()
                        .child(
                            Button::new(SharedString::from(format!(
                                "grant-plugin-inline-{plugin_key}"
                            )))
                            .primary()
                            .small()
                            .label(if exposes {
                                tr("plugins.review_permissions_ellipsis")
                            } else if workspace_scoped {
                                tr("plugins.grant_for_workspace")
                            } else {
                                tr("plugins.grant")
                            })
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    if exposes {
                                        this.open_plugin_grants_dialog(
                                            vec![dialog_info.clone()],
                                            None,
                                            window,
                                            cx,
                                        );
                                    } else {
                                        this.apply_plugin_grants(
                                            &inline_grants,
                                            ws_id.as_deref(),
                                            cx,
                                        );
                                    }
                                },
                            )),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "open-plugin-settings-inline-{plugin_key}"
                            )))
                            .ghost()
                            .small()
                            .label(tr("plugins.show_settings"))
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    if workspace_scoped {
                                        this.open_workspace_dialog(
                                            Some("shared-plugins"),
                                            window,
                                            cx,
                                        );
                                    } else {
                                        this.open_feature_settings("plugins", window, cx);
                                    }
                                },
                            )),
                        ),
                )
                .into_any_element(),
        )
    }

    /// Builds recommended shared plugins for a newly created workspace based on
    /// plugins currently enabled in existing workspaces (falling back to defaults).
    pub fn recommended_new_workspace_plugins(&self) -> super::WorkspacePlugins {
        let mut config = super::WorkspacePlugins::default();
        if self.workspaces.is_empty() {
            return config;
        }
        let mut used_anywhere = std::collections::BTreeSet::new();
        for ws in &self.workspaces {
            let cfg = self.shared_plugins_for(ws.workspace);
            for (id, enabled) in cfg.plugins {
                if enabled {
                    used_anywhere.insert(id.clone());
                }
                config.plugins.entry(id).or_insert(false);
            }
            for (id, source) in cfg.sources {
                config.sources.entry(id).or_insert(source);
            }
        }
        for (id, enabled) in &mut config.plugins {
            *enabled = used_anywhere.contains(id);
        }
        config
    }

    /// Follows a plugin view's changes to documents and data.
    pub(crate) fn watch_view(&mut self, view: &Entity<PluginView>, cx: &mut Context<Self>) {
        let subscription = cx.subscribe(view, |this, view, event, cx| match event {
            // What the plugin opened (and any dynamic tab title) shows in the next frame.
            PluginViewEvent::Answered => {
                let dynamic = view
                    .read(cx)
                    .title()
                    .filter(|t| !t.is_empty())
                    .map(str::to_owned);
                let matched_key = this
                    .plugins
                    .tab_views
                    .iter()
                    .find(|(_, existing)| *existing == &view)
                    .map(|((pane, plugin, view_id), _)| (*pane, plugin.clone(), view_id.clone()));
                if let Some((pane_id, plugin, view_id)) = matched_key
                    && let Some(pane) = this.editing.layout.pane_mut(pane_id)
                {
                    for tab in &mut pane.tabs {
                        if let Some(pt) = tab.plugin_view.as_mut()
                            && pt.plugin == plugin
                            && pt.view == view_id
                        {
                            pt.dynamic_title = dynamic.clone();
                        }
                    }
                }
                cx.notify();
            }
            PluginViewEvent::AttachRequest { target } => {
                this.pending_plugin_attach = Some((view.clone(), target.clone()));
                cx.notify();
            }
            PluginViewEvent::WikilinkRequest {
                target,
                replace_trigger,
            } => {
                this.pending_plugin_wikilink =
                    Some((view.clone(), target.clone(), *replace_trigger));
                cx.notify();
            }
            PluginViewEvent::Wrote => {
                this.plugins_wrote(cx);
                // Other views of the same document, as in another pane,
                // show what this one changed.
                let document = view.read(cx).document().map(str::to_owned);
                let others: Vec<Entity<PluginView>> = this
                    .editing
                    .open
                    .values()
                    .filter_map(|open| open.view.clone())
                    .filter(|other| {
                        *other != view
                            && document.is_some()
                            && other.read(cx).document() == document.as_deref()
                    })
                    .collect();
                for other in others {
                    other.update(cx, |other, cx| other.reopen(cx));
                }
            }
        });
        self.plugins._subscriptions.push(subscription);
    }

    /// After a plugin's request: sends what plugins changed, shows it in the
    /// open documents, and puts the caret after text a plugin inserted.
    pub fn after_plugin_request(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.plugin_host() else {
            return;
        };
        // What the plugin opened or asked of the interface shows now.
        self.apply_client_calls(window, cx);
        self.apply_openings(window, cx);
        let insertions = host.take_insertions();
        if host.take_wrote() {
            self.plugins_wrote(cx);
            let open: Vec<(ItemId, ItemId)> = self.open_documents();
            self.documents_changed(&open, true, window, cx);
        }
        let plugins = enabled(host.as_ref());
        let Some(editor) = self.editor.clone() else {
            return;
        };
        let active = {
            let editor = editor.read(cx);
            document_id(editor.workspace(), editor.resource())
        };
        let inserted = insertions
            .iter()
            .rev()
            .find(|insertion| insertion.document == active && inserts(&plugins, &insertion.plugin));
        if let Some(insertion) = inserted {
            let end = insertion.end;
            editor.update(cx, |editor, cx| {
                editor.place_caret_after_refresh(end, window, cx)
            });
        }
    }

    /// Plugins changed documents or data, which must be sent.
    fn plugins_wrote(&mut self, cx: &mut Context<Self>) {
        self.backend.changed_locally();
        self.refresh_lists(cx);
    }

    /// Creates a document of a plugin's type and opens it.
    pub fn new_typed_document(
        &mut self,
        kind: DocumentType,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace else {
            crate::shared::workbench::notify(window, tr("workbench.create_workspace_first"), cx);
            return;
        };
        let reply =
            self.backend
                .create_document(workspace, kind.name.clone(), kind.kind(), self.folder);
        crate::shared::settle_in(self, window, cx, reply, move |this, result, window, cx| {
            match result {
                Ok(resource) => {
                    let reply = this.backend.documents(workspace);
                    crate::shared::settle_in(
                        this,
                        window,
                        cx,
                        reply,
                        move |this, result, window, cx| {
                            if this.workspace != Some(workspace) {
                                return;
                            }
                            if let Ok(documents) = result {
                                this.documents = documents;
                            }
                            this.open_document(resource, window, cx);
                        },
                    );
                }
                Err(error) => crate::shared::workbench::notify(window, error, cx),
            }
        });
    }

    /// The view of a document of a plugin-defined type, if the plugin is
    /// installed and turned on.
    pub(crate) fn type_view(
        &mut self,
        document: (ItemId, ItemId),
        kind: &str,
        cx: &mut Context<Self>,
    ) -> Option<Entity<PluginView>> {
        let (plugin, id) = parse_kind(kind)?;
        let host = self.plugin_host()?;
        let defined = document_types(&enabled(host.as_ref()))
            .iter()
            .any(|kind| kind.plugin == plugin && kind.id == id);
        if !defined {
            return None;
        }
        let (plugin, id) = (plugin.to_owned(), id.to_owned());
        let editable = self.can_edit_in(document.0);
        let view = cx.new(|cx| {
            PluginView::open_document(
                host,
                plugin,
                id,
                document_id(document.0, document.1),
                None,
                editable,
                "plugin-document-view",
                cx,
            )
        });
        let name_reply = self.backend.display_name();
        let target = view.clone();
        crate::shared::backend::settle(self, cx, name_reply, move |_, result, cx| {
            if let Ok(name) = result {
                target.update(cx, |view, _| view.set_author(name));
            }
        });
        self.refresh_plugin_view_attachments(document.0, document.1, &view, cx);
        self.watch_view(&view, cx);
        Some(view)
    }

    /// Loads decrypted image attachments for `document` into `view` so
    /// `<refmd-markdown>` can render `./attachments/...` images offline.
    pub(crate) fn refresh_plugin_view_attachments(
        &mut self,
        workspace: ItemId,
        resource: ItemId,
        view: &Entity<PluginView>,
        cx: &mut Context<Self>,
    ) {
        if !view.read(cx).can_render_document_attachments() {
            return;
        }
        let Some(source) = B::attachment_source(&self.backend) else {
            return;
        };
        let expected_doc = document_id(workspace, resource);
        let reply = self.backend.document_attachments(workspace, resource);
        let target = view.clone();
        crate::shared::backend::settle(self, cx, reply, move |this, result, cx| {
            let Ok(map) = result else {
                return;
            };
            for (key, attachment_id) in map {
                let lower = key.to_ascii_lowercase();
                let is_image = matches!(
                    lower.rsplit_once('.').map(|(_, ext)| ext),
                    Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "svg")
                );
                if !is_image {
                    continue;
                }
                let data_reply = source.data(workspace, attachment_id);
                let target = target.clone();
                let expected_doc = expected_doc.clone();
                crate::shared::backend::settle(this, cx, data_reply, move |_, bytes, cx| {
                    if let Ok(Some(bytes)) = bytes
                        && let crate::shared::preview::Rendered::Image(image, _, _) =
                            crate::shared::preview::attached_image(bytes)
                    {
                        target.update(cx, |view, cx| {
                            if view.document() == Some(expected_doc.as_str()) {
                                view.insert_attachment_image(key, image, cx);
                            }
                        });
                    }
                });
            }
        });
    }

    /// What shows in place of a document of a plugin-defined type whose
    /// plugin is not installed or is turned off (F-EXT-6), with a button
    /// that shows its text instead.
    pub(crate) fn render_missing_plugin(
        kind: &str,
        pane: crate::shared::layout::PaneId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (plugin, id) = parse_kind(kind).unwrap_or((kind, ""));
        v_flex()
            .id("plugin-missing")
            .test_support()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .p_6()
            .child(
                Label::new(tr_with(
                    "plugins.needs_plugin",
                    &[("plugin", plugin), ("type", id)],
                ))
                .text_color(cx.theme().muted_foreground),
            )
            .child(
                gpui_kit::component::button::Button::new("plugin-missing-text")
                    .small()
                    .label(tr("tabs.open_as_markdown"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.editing.layout.focus(pane);
                        this.show_as_text(pane, true, window, cx)
                    })),
            )
            .into_any_element()
    }

    /// The name of a plugin's document type, or its identifier when its
    /// plugin is missing.
    pub(crate) fn type_name(&self, kind: &str) -> String {
        self.document_types()
            .into_iter()
            .find(|known| known.kind() == kind)
            .map(|known| known.name)
            .unwrap_or_else(|| kind.to_owned())
    }

    /// Shows the focused tab's document of a plugin's type as its text, or
    /// in its plugin's view again.
    pub(crate) fn show_as_text(
        &mut self,
        pane: crate::shared::layout::PaneId,
        as_text: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((workspace, resource)) = self
            .editing
            .layout
            .pane(pane)
            .and_then(|pane| pane.active_tab())
            .and_then(|tab| tab.document())
        else {
            return;
        };
        if let Some(open) = self.editing.open.get_mut(&(pane, workspace, resource)) {
            open.as_text = as_text;
        }
        self.sync_editor(window, cx);
        cx.notify();
    }

    /// Shows a plugin's pane beside the editor, or hides it.
    pub fn toggle_plugin_pane(&mut self, pane: EditorPane, cx: &mut Context<Self>) {
        if let Some(index) = self
            .plugins
            .panes
            .iter()
            .position(|(open, _)| open.plugin == pane.plugin && open.id == pane.id)
        {
            self.plugins.panes.remove(index);
            cx.notify();
            return;
        }
        let Some(host) = self.plugin_host() else {
            return;
        };
        let workspace_id = self.workspace.map(|ws| ws.encode());
        let editable = self.workspace.is_some_and(|ws| self.can_edit_in(ws));
        let document = self.active_document(cx).map(|(_, document)| document);
        let id = format!("plugin-pane-{}-{}", pane.plugin, pane.id);
        let (plugin, view_id) = (pane.plugin.clone(), pane.id.clone());
        let view = cx.new(|cx| {
            PluginView::open_pane(
                host,
                plugin,
                view_id,
                workspace_id,
                document,
                editable,
                id,
                cx,
            )
        });
        let name_reply = self.backend.display_name();
        let target = view.clone();
        crate::shared::backend::settle(self, cx, name_reply, move |_, result, cx| {
            if let Ok(name) = result {
                target.update(cx, |view, _| view.set_author(name));
            }
        });
        self.watch_view(&view, cx);
        let pane_view = view.clone();
        self.plugins.panes.push((pane, view));
        if let Some((workspace, resource)) = self.plugin_view_document(&pane_view) {
            self.refresh_plugin_view_attachments(workspace, resource, &pane_view, cx);
        }
        cx.notify();
    }

    /// The active document changed or was saved: the panes show it, and
    /// its decorations are asked for again.
    pub(crate) fn plugins_follow_document(
        &mut self,
        saved: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The plugins that ask are told the document opened or saved.
        let active = self.active_document(cx).map(|(document, _)| document);
        if saved {
            if let Some(document) = active {
                self.send_event("document.saved", Some(document), cx);
            }
        } else if active != self.plugins.opened {
            self.plugins.opened = active;
            if let Some(document) = active {
                self.send_event("document.opened", Some(document), cx);
            }
        }
        let workspace_id = self.workspace.map(|ws| ws.encode());
        let editable = self.workspace.is_some_and(|ws| self.can_edit_in(ws));
        let document = self.active_document(cx).map(|(_, document)| document);
        let panes = self.plugins.panes.clone();
        for (_, view) in &panes {
            let changed = view.update(cx, |view, cx| {
                if saved && view.document() == document.as_deref() {
                    view.reopen(cx);
                    true
                } else {
                    let prev = view.document().map(str::to_owned);
                    view.set_pane_context(workspace_id.clone(), document.clone(), editable, cx);
                    prev != document
                }
            });
            if changed && let Some((workspace, resource)) = active {
                self.refresh_plugin_view_attachments(workspace, resource, view, cx);
            }
        }
        if saved && let Some((workspace, resource)) = active {
            let previews: Vec<Entity<PluginView>> = self
                .editing
                .open
                .iter()
                .filter(|((_, ws, res), _)| *ws == workspace && *res == resource)
                .filter_map(|(_, open)| {
                    open.plugin_preview
                        .as_ref()
                        .map(|(_, _, view)| view.clone())
                })
                .collect();
            for preview in previews {
                self.refresh_plugin_view_attachments(workspace, resource, &preview, cx);
            }
        }
        self.redecorate(window, cx);
        self.refresh_inline_parts(window, cx);
    }

    /// Sends an event to the plugins turned on that declare it (section
    /// 6.17), with the workspace shown and the document it is about, which
    /// the request gives them; what they change is sent.
    pub(crate) fn send_event(
        &mut self,
        event: &str,
        document: Option<(ItemId, ItemId)>,
        cx: &mut Context<Self>,
    ) {
        self.send_event_with(event, document, None, cx);
    }

    pub(crate) fn send_event_with(
        &mut self,
        event: &str,
        document: Option<(ItemId, ItemId)>,
        changes: Option<Vec<serde_json::Value>>,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.plugin_host() else {
            return;
        };
        let Some(workspace) = document.map(|(workspace, _)| workspace).or(self.workspace) else {
            return;
        };
        for plugin in enabled(host.as_ref()).into_iter().filter(|plugin| {
            plugin
                .manifest
                .contributes
                .events
                .iter()
                .any(|own| own == event)
        }) {
            let mut params = json!({ "event": event, "workspace": workspace.encode() });
            let mut documents = vec![workspace.encode()];
            if let Some((workspace, resource)) = document {
                let id = document_id(workspace, resource);
                params["document"] = id.clone().into();
                // Passive lifecycle events (`document.opened`, `document.saved`,
                // `document.created`) allow plugin data (`DATA_ONLY`) without
                // granting implicit plaintext `document.get` to plugins that
                // lack `documents:read` (C10).
                if matches!(
                    event,
                    "document.opened" | "document.saved" | "document.created"
                ) {
                    documents.push(format!("{}{id}", super::DATA_ONLY));
                } else {
                    documents.push(id);
                }
            }
            if let Some(changes) = &changes {
                params["changes"] = serde_json::Value::Array(changes.clone());
            }
            let reply = host.request(&plugin.id, "event", params, documents, cx);
            let host = host.clone();
            cx.spawn(async move |this, cx| {
                let _ = reply.await;
                this.update(cx, |this, cx| {
                    if host.take_wrote() {
                        this.plugins_wrote(cx);
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    /// Tells the plugins that ask when a workspace opens or changes, and
    /// when its documents change: created, renamed, moved, deleted, or
    /// restored, here or elsewhere (section 6.17).
    pub(crate) fn notice_documents_changed(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace else {
            return;
        };
        if self.plugins.opened_workspace != Some(workspace) {
            self.plugins.opened_workspace = Some(workspace);
            self.send_event("workspace.opened", None, cx);
        }
        use std::collections::HashMap;
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        let mut current: HashMap<ItemId, (String, Option<ItemId>, bool)> =
            HashMap::with_capacity(self.documents.len());
        for document in &self.documents {
            let trashed = document.trashed.is_some();
            (
                document.resource,
                &document.title,
                document.parent,
                &document.kind,
                trashed,
            )
                .hash(&mut hasher);
            current.insert(
                document.resource,
                (document.title.clone(), document.parent, trashed),
            );
        }
        let listed = (workspace, hasher.finish());
        let previous = self.plugins.doc_snapshot.replace((workspace, current));
        match self.plugins.listed.replace(listed) {
            // The first list of a workspace is no change.
            Some((before, hash)) if before == workspace && hash != listed.1 => {
                let mut changes = Vec::new();
                if let Some((prev_ws, prev)) = previous
                    && prev_ws == workspace
                    && let Some((_, now)) = &self.plugins.doc_snapshot
                {
                    for (&res, (title, parent, trashed)) in now {
                        let id = document_id(workspace, res);
                        match prev.get(&res) {
                            None => changes.push(json!({ "document": id, "change": "created" })),
                            Some((old_title, old_parent, old_trashed)) => {
                                if !old_trashed && *trashed {
                                    changes.push(json!({ "document": id, "change": "deleted" }));
                                } else if *old_trashed && !*trashed {
                                    changes.push(json!({ "document": id, "change": "restored" }));
                                } else if old_title != title {
                                    changes.push(json!({ "document": id, "change": "renamed" }));
                                } else if old_parent != parent {
                                    changes.push(json!({ "document": id, "change": "moved" }));
                                }
                            }
                        }
                    }
                    for &res in prev.keys() {
                        if !now.contains_key(&res) {
                            changes.push(json!({
                                "document": document_id(workspace, res),
                                "change": "deleted",
                            }));
                        }
                    }
                }
                self.send_event_with("documents.changed", None, Some(changes), cx);
            }
            _ => {}
        }
    }

    /// Asks the plugins that decorate the editor for the decorations of the
    /// open document, and draws them over its text.
    pub fn redecorate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.plugin_host() else {
            return;
        };
        if super::decorators(&enabled(host.as_ref())).is_empty() {
            if self.plugins.decorations.take().is_some() {
                self.apply_decorations(cx);
            }
            return;
        }
        let Some(((workspace, resource), document)) = self.active_document(cx) else {
            return;
        };
        let text = self
            .editor
            .as_ref()
            .map(|editor| editor.read(cx).body().read(cx).value().to_string())
            .unwrap_or_default();
        self.plugins.decorating = Some(cx.spawn_in(window, async move |this, cx| {
            let found = decorations::decorate(host, document, text.clone(), cx).await;
            this.update(cx, |this, cx| {
                this.plugins.decorations = Some(((workspace, resource), text, found));
                this.apply_decorations(cx);
            })
            .ok();
        }));
    }

    /// Draws the decorations over the open document's text, in the source
    /// and in the block that rendered editing edits, if the text is still
    /// the one they were made for.
    fn apply_decorations(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        let (document, body) = {
            let editor = editor.read(cx);
            (
                (editor.workspace(), editor.resource()),
                editor.body().clone(),
            )
        };
        let found = match &self.plugins.decorations {
            Some((decorated, text, found))
                if *decorated == document && body.read(cx).value().as_str() == text =>
            {
                found.clone()
            }
            _ => Vec::new(),
        };
        let styled = decorations::text_decorations(&found, cx);
        editor.update(cx, |editor, cx| editor.set_plugin_marks(styled, cx));
        if let Some(rendered) = self.active_tab().and_then(|open| open.rendered.clone()) {
            let range = rendered.read(cx).active_range();
            let styled = match range {
                Some(range) => {
                    decorations::text_decorations(&decorations::within(&found, range), cx)
                }
                None => Vec::new(),
            };
            rendered.update(cx, |rendered, cx| rendered.set_plugin_marks(styled, cx));
        }
    }

    /// The panes plugins show beside the focused pane's document.
    pub(crate) fn render_plugin_panes(&self, cx: &App) -> Option<AnyElement> {
        if self.plugins.panes.is_empty() {
            return None;
        }
        Some(
            v_flex()
                .id("plugin-panes")
                .test_support()
                // The pane gives the panes their width.
                .size_full()
                .border_l_1()
                .border_color(cx.theme().border)
                .overflow_y_scroll()
                .children(
                    self.plugins
                        .panes
                        .iter()
                        .enumerate()
                        .map(|(index, (pane, view))| {
                            // A rule separates one pane from the next, not the last
                            // from the empty space below it.
                            let title = view
                                .read(cx)
                                .title()
                                .filter(|t| !t.is_empty())
                                .unwrap_or(&pane.title)
                                .to_owned();
                            let action_buttons = Self::render_plugin_action_buttons(
                                view,
                                "plugin-pane-action",
                                true,
                                cx,
                            );
                            v_flex()
                                .p_3()
                                .gap_2()
                                .when(index > 0, |this| {
                                    this.border_t_1().border_color(cx.theme().border)
                                })
                                .child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            div().flex_1().min_w_0().overflow_hidden().child(
                                                Label::new(title)
                                                    .text_sm()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .truncate(),
                                            ),
                                        )
                                        .when(!action_buttons.is_empty(), |this| {
                                            this.child(
                                                h_flex()
                                                    .flex_shrink_0()
                                                    .items_center()
                                                    .gap_1()
                                                    .children(action_buttons),
                                            )
                                        }),
                                )
                                .child(view.clone())
                        }),
                )
                .into_any_element(),
        )
    }

    /// Replaces the open document's text with what a conversion returns.
    pub fn convert_document(
        &mut self,
        processor: Processor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(host), Some(editor)) = (self.plugin_host(), self.editor.clone()) else {
            return;
        };
        self.save_editor(cx);
        let (document, text) = {
            let editor = editor.read(cx);
            (
                document_id(editor.workspace(), editor.resource()),
                editor.body().read(cx).value().to_string(),
            )
        };
        let title = processor.title.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = processing::convert(host, processor, document, text, cx).await;
            this.update_in(cx, |this, window, cx| {
                this.after_plugin_request(window, cx);
                match result {
                    Ok(text) => editor.update(cx, |editor, cx| {
                        editor.replace_text(text, window, cx);
                        editor.save_now(cx);
                    }),
                    Err(error) => crate::shared::workbench::notify(
                        window,
                        tr_with(
                            "plugins.request_failed",
                            &[("title", &title), ("error", &error.message)],
                        ),
                        cx,
                    ),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Exports the open document with a plugin's format, and saves the file
    /// where the user chooses.
    /// Exports the open document with a plugin export format using default
    /// export options (active theme, A4, page numbers).
    pub fn export_document(
        &mut self,
        processor: Processor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.export_document_with_options(
            processor,
            crate::shared::export_context::DocumentExportOptions::default(),
            window,
            cx,
        );
    }

    /// Exports the open document with a plugin export format and explicit
    /// theme / PDF options, resolving embedded attachments and fonts on the
    /// client before invoking the plugin.
    pub fn export_document_with_options(
        &mut self,
        processor: Processor,
        export_options: crate::shared::export_context::DocumentExportOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(host), Some(editor)) = (self.plugin_host(), self.editor.clone()) else {
            return;
        };
        self.save_editor(cx);
        let (workspace, resource, document, title, text) = {
            let editor = editor.read(cx);
            (
                editor.workspace(),
                editor.resource(),
                document_id(editor.workspace(), editor.resource()),
                editor.title_input().read(cx).value().to_string(),
                editor.body().read(cx).value().to_string(),
            )
        };
        if !self.can_export_in(workspace) {
            crate::shared::workbench::notify(window, tr("transfer.export_forbidden"), cx);
            return;
        }
        let ext = match &processor.kind {
            ProcessorKind::Export { extension } => extension.to_ascii_lowercase(),
            _ => String::new(),
        };
        let is_pdf = ext == "pdf";
        let is_html = ext == "html" || ext == "htm";
        let is_text_only = matches!(ext.as_str(), "txt" | "rst");
        let skip_math_raster = matches!(ext.as_str(), "tex" | "typ");
        let prefer_svg = is_html;

        let theme_json = crate::shared::export_context::capture_theme_json(cx);
        let options_json = export_options.to_json(crate::i18n::current().tag());
        let diagram_bg =
            crate::shared::export_context::diagram_bg_rgb(export_options.theme_mode, cx);
        let plugin_theme =
            crate::shared::export_context::plugin_render_theme(export_options.theme_mode, cx);
        let fonts_fut = is_pdf.then(|| {
            let combined = format!("{title}\n{text}");
            crate::shared::export_context::collect_pdf_fonts(B::pdf_fallback_fonts(&combined, cx))
        });
        let backend = self.backend.clone();
        let attachment_source = B::attachment_source(&self.backend);
        let block_renderer = (!is_text_only)
            .then(|| B::block_renderer(&self.backend, cx))
            .flatten();
        let name = processor.title.clone();
        cx.spawn_in(window, async move |this, cx| {
            let fonts = match fonts_fut {
                Some(fut) => Some(fut.await),
                None => None,
            };
            let (rewritten_text, mut media) = crate::shared::export_context::prepare_export_media(
                workspace,
                resource,
                &text,
                &backend,
                attachment_source,
                prefer_svg,
                diagram_bg,
                cx,
            )
            .await;
            let rewritten_text = crate::shared::export_context::render_plugin_blocks_for_export(
                rewritten_text,
                block_renderer,
                plugin_theme,
                diagram_bg,
                prefer_svg,
                skip_math_raster,
                &mut media,
                cx,
            )
            .await;
            let result = processing::export_with_context(
                host,
                processor,
                document,
                title,
                rewritten_text,
                Some(options_json),
                Some(theme_json),
                fonts,
                Some(media),
                cx,
            )
            .await;
            this.update_in(cx, |this, window, cx| {
                this.after_plugin_request(window, cx);
                match result {
                    Ok(file) => B::save_file(this, file.name, file.content, window, cx),
                    Err(error) => crate::shared::workbench::notify(
                        window,
                        tr_with(
                            "plugins.request_failed",
                            &[("title", &name), ("error", &error.message)],
                        ),
                        cx,
                    ),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Imports a file the user picks with a plugin's format, into the folder
    /// shown or the top of the selected workspace.
    pub fn import_with(
        &mut self,
        processor: Processor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(host), Some(workspace)) = (self.plugin_host(), self.workspace) else {
            return;
        };
        let ProcessorKind::Import { extensions } = processor.kind.clone() else {
            return;
        };
        let parent = self.folder;
        let picked = B::open_file(self, extensions, window, cx);
        let backend = self.backend.clone();
        let title = processor.title.clone();
        cx.spawn_in(window, async move |this, cx| {
            let Some((name, content)) = picked.await else {
                return;
            };
            let result = match processing::import(host, processor, name, content, cx).await {
                Ok(documents) => {
                    processing::create_imported(backend, workspace, parent, documents).await
                }
                Err(error) => Err(error.message),
            };
            this.update_in(cx, |this, window, cx| {
                this.after_plugin_request(window, cx);
                if result.is_ok() {
                    this.backend.changed_locally();
                }
                this.refresh_lists(cx);
                let message = match result {
                    Ok(created) => count("plugins.imported", created).into(),
                    Err(error) => tr_with(
                        "plugins.request_failed",
                        &[("title", &title), ("error", &error)],
                    ),
                };
                crate::shared::workbench::notify(window, message, cx);
            })
            .ok();
        })
        .detach();
    }

    /// What plugins do with the open document: conversions and document-menu
    /// commands (export formats are offered through the single "Export…"
    /// dialog instead of cluttering the document menu).
    pub(crate) fn plugin_document_actions(&self, cx: &mut Context<Self>) -> Vec<PluginAction> {
        self.plugin_actions(cx)
            .into_iter()
            .filter(|action| match action {
                PluginAction::Convert(_) => true,
                PluginAction::Command(command) => command.in_menu("document"),
                _ => false,
            })
            .collect()
    }

    /// `menu` with `actions` after a separator and a label naming them as
    /// plugins' tools.
    pub(crate) fn with_plugin_actions(
        this: &WeakEntity<Self>,
        mut menu: PopupMenu,
        actions: &[PluginAction],
    ) -> PopupMenu {
        if actions.is_empty() {
            return menu;
        }
        menu = menu.separator().label(tr("plugins.tools"));
        for action in actions {
            let (this, action) = (this.clone(), action.clone());
            menu = menu.item(
                PopupMenuItem::new(action.title()).on_click(move |_, window, cx| {
                    this.update(cx, |this, cx| {
                        this.run_plugin_action(action.clone(), window, cx)
                    })
                    .ok();
                }),
            );
        }
        menu
    }

    /// The documents open in tabs.
    pub(crate) fn open_documents(&self) -> Vec<(ItemId, ItemId)> {
        let mut documents: Vec<(ItemId, ItemId)> = self
            .editing
            .layout
            .tabs()
            .into_iter()
            .filter_map(|(_, _, tab)| tab.document())
            .collect();
        documents.sort();
        documents.dedup();
        documents
    }

    /// Commands of enabled plugins placed in `menu` (section 6.1).
    pub(crate) fn plugin_commands_in(&self, menu: &str) -> Vec<PluginCommand> {
        let Some(host) = self.plugin_host() else {
            return Vec::new();
        };
        commands(&enabled(host.as_ref()))
            .into_iter()
            .filter(|command| command.in_menu(menu))
            .collect()
    }

    /// Appends plugin commands declared for `menu_name` to `menu`, running
    /// each on `target`.
    pub(crate) fn with_plugin_menu_commands(
        this: &WeakEntity<Self>,
        mut menu: PopupMenu,
        menu_name: &str,
        target: CommandTarget,
        cx: &App,
    ) -> PopupMenu {
        let commands = this
            .upgrade()
            .map(|wb| wb.read(cx).plugin_commands_in(menu_name))
            .unwrap_or_default();
        if commands.is_empty() {
            return menu;
        }
        menu = menu.separator().label(tr("plugins.tools"));
        for command in commands {
            let label = PluginAction::Command(command.clone()).title();
            let this = this.clone();
            let target = target.clone();
            menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.run_plugin_command_on(
                        &command.plugin,
                        &command.id,
                        target.clone(),
                        window,
                        cx,
                    );
                })
                .ok();
            }));
        }
        menu
    }

    /// Buttons in the pane header for plugin commands with `menus: ["pane"]`
    /// and a toggle for the plugin editor toolbar when any command declares
    /// `menus: ["toolbar"]` (section 6.1).
    pub(crate) fn render_plugin_pane_buttons(
        &self,
        pane: crate::shared::layout::PaneId,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        use gpui_kit::component::Selectable as _;
        use gpui_kit::component::button::{Button, ButtonVariants as _};
        let mut buttons = Vec::new();
        for (index, command) in self.plugin_commands_in("pane").into_iter().enumerate() {
            let title = PluginAction::Command(command.clone()).title();
            let (plugin, id) = (command.plugin.clone(), command.id.clone());
            buttons.push(
                Button::new(ElementId::NamedInteger(
                    format!("pane-plugin-cmd-{}-{index}", pane.0).into(),
                    index as u64,
                ))
                .ghost()
                .small()
                .icon(command.icon.icon())
                .tooltip(title.clone())
                .accessibility_label(title)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.editing.layout.focus(pane);
                    this.run_plugin_command_on(&plugin, &id, CommandTarget::Active, window, cx);
                }))
                .into_any_element(),
            );
        }
        if !self.plugin_commands_in("toolbar").is_empty() {
            let open = self.plugins.toolbar_open;
            buttons.push(
                Button::new(ElementId::NamedInteger(
                    "toggle-plugin-toolbar".into(),
                    u64::from(pane.0),
                ))
                .ghost()
                .small()
                .selected(open)
                .aria_expanded(open)
                .icon(gpui_kit::component::IconName::Settings2)
                .tooltip(tr("plugins.tools"))
                .accessibility_label(tr("plugins.tools"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.plugins.toolbar_open = !this.plugins.toolbar_open;
                    cx.notify();
                }))
                .into_any_element(),
            );
        }
        buttons
    }

    /// Plugin bars shown above a Markdown editor: the toggleable `toolbar`
    /// and, while text is selected, the `selection` bar (section 6.1).
    pub(crate) fn render_plugin_editor_bars(
        &self,
        editor: &Entity<crate::shared::editor::DocumentEditor<B>>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        use gpui_kit::component::button::{Button, ButtonVariants as _};
        use gpui_kit::component::h_flex;
        let mut bars = Vec::new();
        let toolbar = self.plugin_commands_in("toolbar");
        if self.plugins.toolbar_open && !toolbar.is_empty() {
            bars.push(
                h_flex()
                    .id("plugin-editor-toolbar")
                    .test_support()
                    .w_full()
                    .px_3()
                    .py_1()
                    .gap_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .children(toolbar.into_iter().enumerate().map(|(index, command)| {
                        let title = PluginAction::Command(command.clone()).title();
                        let (plugin, id) = (command.plugin.clone(), command.id.clone());
                        Button::new(("plugin-toolbar-cmd", index))
                            .ghost()
                            .small()
                            .icon(command.icon.icon())
                            .tooltip(title.clone())
                            .accessibility_label(title)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.run_plugin_command_on(
                                    &plugin,
                                    &id,
                                    CommandTarget::Active,
                                    window,
                                    cx,
                                );
                            }))
                    }))
                    .into_any_element(),
            );
        }
        let selection = self.plugin_commands_in("selection");
        let has_selection = !editor.read(cx).body().read(cx).selected_range().is_empty();
        if has_selection && !selection.is_empty() {
            bars.push(
                h_flex()
                    .id("plugin-selection-toolbar")
                    .test_support()
                    .w_full()
                    .px_3()
                    .py_1()
                    .gap_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().secondary)
                    .children(selection.into_iter().enumerate().map(|(index, command)| {
                        let title = PluginAction::Command(command.clone()).title();
                        let (plugin, id) = (command.plugin.clone(), command.id.clone());
                        Button::new(("plugin-selection-cmd", index))
                            .ghost()
                            .small()
                            .icon(command.icon.icon())
                            .tooltip(title.clone())
                            .accessibility_label(title)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.run_plugin_command_on(
                                    &plugin,
                                    &id,
                                    CommandTarget::Active,
                                    window,
                                    cx,
                                );
                            }))
                    }))
                    .into_any_element(),
            );
        }
        bars
    }
}
