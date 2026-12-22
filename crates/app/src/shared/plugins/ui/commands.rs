//! Plugin commands, command answers, menu integration, and panel event handling.

use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::{WindowExt as _, v_flex};
use gpui_kit::*;
use serde_json::json;

use super::{CommandTarget, PluginAction};
use crate::i18n::{tr, tr_with};
use crate::shared::plugins::view::PluginView;
use crate::shared::plugins::{
    Host, PluginCommand, ProcessorKind, commands, document_id, document_types, enabled, panes,
    parse_kind, processors,
};
use crate::shared::theme_parts::dialog_part;
use crate::shared::workbench::{Hooks, Workbench};

impl<B: Hooks> Workbench<B> {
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
            crate::shared::plugins::own_views(&plugins)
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

    pub(super) fn run_plugin_command_now(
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
        let reply = host.request(plugin, "command.run", params.clone(), documents.clone(), cx);
        let (plugin, command) = (plugin.to_owned(), command.to_owned());
        cx.spawn_in(window, async move |this, cx| {
            const MAX_COMMAND_CONTINUATIONS: usize = 2_000;
            let mut current_reply = reply;
            let mut step = 0usize;
            loop {
                let result = current_reply.await;
                let mut next_delay_ms: Option<u64> = None;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.after_plugin_request(window, cx);
                    match result {
                        Ok(answer)
                            if answer.get("continue").and_then(serde_json::Value::as_bool)
                                == Some(true)
                                && step + 1 < MAX_COMMAND_CONTINUATIONS =>
                        {
                            let still_enabled =
                                enabled(host.as_ref()).iter().any(|info| info.id == plugin);
                            if still_enabled {
                                let delay = answer
                                    .get("delay_ms")
                                    .and_then(serde_json::Value::as_u64)
                                    .unwrap_or(100)
                                    .clamp(50, 5_000);
                                next_delay_ms = Some(delay);
                            }
                        }
                        Ok(answer)
                            if answer.get("continue").and_then(serde_json::Value::as_bool)
                                == Some(true) =>
                        {
                            // Reached continuation cap; do not open an empty dialog.
                        }
                        Ok(answer) => this.handle_command_answer(
                            host.clone(),
                            plugin.clone(),
                            command.clone(),
                            title.clone(),
                            answer,
                            documents.clone(),
                            window,
                            cx,
                        ),
                        Err(error)
                            if step == 0
                                && allow_grant_prompt
                                && error.code == "denied"
                                && this.pending_grants_for(&plugin).is_some() =>
                        {
                            if let Some((info, _)) = this.pending_grants_for(&plugin) {
                                this.open_plugin_grants_dialog(
                                    vec![info],
                                    Some((plugin.clone(), command.clone(), retry_target.clone())),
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
                });
                let Some(delay_ms) = next_delay_ms else {
                    break;
                };
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(delay_ms))
                    .await;
                step += 1;
                let next_reply = this
                    .update(cx, |_, cx| {
                        host.request(
                            &plugin,
                            "command.run",
                            params.clone(),
                            documents.clone(),
                            cx,
                        )
                    })
                    .ok();
                let Some(reply) = next_reply else {
                    break;
                };
                current_reply = reply;
            }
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
        if let Some(choice) = crate::shared::plugins::choice::Choice::parse(&answer) {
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
                let fallback = crate::shared::plugins::view::sanitize_chrome_text(&title, 120);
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

    /// Handles an event emitted by [`crate::shared::plugins::panel::PluginsPanel`]
    /// consistently across both desktop and web clients.
    pub fn handle_plugins_event(
        &mut self,
        event: &crate::shared::plugins::panel::PluginsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::shared::plugins::panel::PluginsEvent;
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
            PluginsEvent::DeviceEnabledChanged {
                workspace, enabled, ..
            } => {
                if *enabled
                    && let Some(workspace) = workspace
                {
                    self.dismissed_pending_grants.remove(workspace);
                }
                self.apply_active_workspace_plugins(cx);
                cx.notify();
            }
            PluginsEvent::AddPersonalPlugin { plugin, source } => {
                self.add_personal_plugin(plugin, source.clone(), cx);
            }
            PluginsEvent::RemovePersonalPlugin { plugin } => {
                self.remove_personal_plugin(plugin, cx);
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
                } else if workspace.is_none() {
                    self.add_personal_plugin(plugin, source.clone(), cx);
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
}
