//! The desktop's additions to the shared workbench: members, sharing,
//! comments, history, attachments, the preview, the account, and the views of
//! folders and the trash.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{IconName, Sizable as _, WindowExt as _};
use gpui_kit::*;
use refmd_engine::{Changes, Id};

use super::backend::{Backend, describe, now};
use super::preview::Preview;
use crate::TogglePreview;
use crate::i18n::{tr, tr_with};
use crate::shared::panels::devices::{AccountEvent, AccountPanel};
use crate::shared::panels::members::{MembersEvent, MembersPanel};
use crate::shared::panels::trash::TrashView;
use crate::shared::workbench::Hooks;
use crate::shared::{BackendEvent, ItemId};

mod tree_views;

pub use crate::shared::workbench::{Place, WorkbenchEvent, workspace_name};

/// The workbench of the desktop client.
pub type Workbench = crate::shared::workbench::Workbench<Backend>;

/// The state of the desktop's panels.
pub struct Panels {
    pub share: Option<Entity<crate::shared::panels::sharing::SharingPanel<Backend>>>,
    pub history: Option<Entity<super::history::HistoryPanel>>,
    /// The comments beside the open document, while they are shown.
    pub comments: Option<Entity<super::comments::CommentsPanel>>,
    pub account: Option<Entity<AccountPanel<Backend>>>,
    pub members: Option<Entity<MembersPanel<Backend>>>,
    /// The trash of the selected workspace, while it is shown.
    pub trash: Option<Entity<TrashView<Backend>>>,
    /// The plugins the workspace of the members sheet recommends.
    pub recommendations: Option<Entity<super::plugins::recommend::RecommendationsPanel>>,
    pub plugins: Option<Entity<super::plugins::panel::PluginsPanel>>,
    /// When the unread notifications were last counted, and how many.
    pub unread: std::cell::Cell<(Option<std::time::Instant>, usize)>,
    /// The view a plugin command showed last.
    pub plugin_view: Option<Entity<super::plugins::view::PluginView>>,
    pub folder_name: Entity<InputState>,
    /// Plugins' background tasks and notifications.
    _plugin_tasks: Task<()>,
}

impl Hooks for Backend {
    type Extra = Panels;

    fn extra(window: &mut Window, cx: &mut Context<Workbench>) -> Panels {
        let folder_name = cx.new(|cx| InputState::new(window, cx));
        let subscription = cx.subscribe_in(&folder_name, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.rename_folder(window, cx);
            }
        });
        // Kept for the workbench's lifetime.
        subscription.detach();
        // Once the workbench exists: the renderers follow their plugins'
        // state, plugins' notifications are shown, and background tasks run
        // at their intervals while the client runs.
        let plugin_tasks = cx.spawn_in(window, async move |this, cx| {
            let Ok((manager, notices)) = this.update(cx, |this, cx| {
                let manager = this.backend.plugins();
                let renderers = super::preview::Renderers::global(cx);
                for plugin in manager.plugins() {
                    for renderer in &plugin.manifest.contributes.renderers {
                        renderers.set_enabled(&renderer.language, plugin.record.enabled);
                    }
                }
                let notices = manager.take_notices();
                (manager, notices)
            }) else {
                return;
            };
            if let Some(mut notices) = notices {
                let this = this.clone();
                cx.spawn(async move |cx| {
                    loop {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(500))
                            .await;
                        let pending = super::plugins::pending_notices(&mut notices);
                        if pending.is_empty() {
                            continue;
                        }
                        let shown = this.update_in(cx, |this, window, cx| {
                            for notice in pending {
                                let name = this
                                    .backend
                                    .plugins()
                                    .plugin(&notice.plugin)
                                    .map(|plugin| plugin.name())
                                    .unwrap_or(notice.plugin.clone());
                                window.push_notification(
                                    format!("{name}: {}. {}", notice.title, notice.body),
                                    cx,
                                );
                            }
                        });
                        if shown.is_err() {
                            break;
                        }
                    }
                })
                .detach();
            }
            let mut last: std::collections::HashMap<(String, String), std::time::Instant> =
                std::collections::HashMap::new();
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(60))
                    .await;
                let now = std::time::Instant::now();
                for (plugin, task, interval) in manager.tasks() {
                    let started = *last.entry((plugin.clone(), task.clone())).or_insert(now);
                    if now.duration_since(started) < interval {
                        continue;
                    }
                    last.insert((plugin.clone(), task.clone()), now);
                    let reply = manager.request(
                        &plugin,
                        "task.run",
                        serde_json::json!({ "task": task }),
                        Vec::new(),
                        super::plugins::TASK_LIMIT,
                    );
                    let _ = super::plugins::wait(reply, cx.background_executor().clone()).await;
                    if manager.take_wrote()
                        && this
                            .update(cx, |this, cx| {
                                this.backend.changed();
                                this.refresh_lists(cx);
                            })
                            .is_err()
                    {
                        return;
                    }
                }
            }
        });
        Panels {
            share: None,
            history: None,
            comments: None,
            account: None,
            members: None,
            trash: None,
            recommendations: None,
            plugins: None,
            unread: Default::default(),
            plugin_view: None,
            folder_name,
            _plugin_tasks: plugin_tasks,
        }
    }

    /// The preview, with diagrams and formulas the official plugins render
    /// and attached images.
    fn markdown_view(
        backend: &std::rc::Rc<Self>,
        text: SharedString,
        workspace: ItemId,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<AnyView> {
        let images = super::preview::AttachmentImages::new(
            backend.shared_engine(),
            backend.api(),
            Id::from(workspace),
        );
        Some(
            cx.new(|cx| Preview::new(text, cx).with_images(images))
                .into(),
        )
    }

    fn update_markdown_view(view: &AnyView, text: SharedString, cx: &mut App) {
        if let Ok(preview) = view.clone().downcast::<Preview>() {
            preview.update(cx, |preview, cx| preview.set_text(text, cx));
        }
    }

    /// Rendered editing draws diagrams, formulas, and attached images as the
    /// preview does.
    fn renders_block(source: &str) -> bool {
        let first = source.lines().next().unwrap_or("").trim_start();
        let language = first
            .trim_start_matches(['`', '~'])
            .trim()
            .to_ascii_lowercase();
        (first.starts_with("```") || first.starts_with("~~~"))
            && matches!(language.as_str(), "mermaid" | "math" | "latex")
            || source.contains("](attachment:")
    }

    fn document_bar(workbench: &Workbench, cx: &mut Context<Workbench>) -> Option<AnyElement> {
        Some(workbench.render_document_bar(cx).into_any_element())
    }

    /// The comments of a document show beside the pane that has it open
    /// and has focus.
    fn pane_side(
        workbench: &Workbench,
        (workspace, resource): (ItemId, ItemId),
        focused: bool,
        cx: &mut Context<Workbench>,
    ) -> Option<AnyElement> {
        let comments = workbench.extra.comments.clone()?;
        let shown = {
            let comments = comments.read(cx);
            (Id::from(workspace), Id::from(resource)) == (comments.workspace(), comments.resource())
        };
        (focused && shown).then(|| comments.into_any_element())
    }

    fn place_view(workbench: &Workbench, cx: &mut Context<Workbench>) -> Option<AnyElement> {
        match workbench.place {
            Place::Folder(folder) if workbench.documents.iter().any(|d| d.resource == folder) => {
                Some(workbench.render_folder(folder, cx))
            }
            Place::Trash => workbench
                .extra
                .trash
                .clone()
                .map(|view| view.into_any_element()),
            _ => None,
        }
    }

    fn document_actions(this: &WeakEntity<Workbench>) -> Vec<AnyElement> {
        let (members, trash) = (this.clone(), this.clone());
        vec![
            Button::new("open-trash")
                .ghost()
                .xsmall()
                .icon(IconName::Delete)
                .tooltip(tr("tree.trash"))
                .accessibility_label(tr("tree.trash"))
                .on_click(move |_, _, cx| {
                    trash.update(cx, |this, cx| this.show_trash(cx)).ok();
                })
                .into_any_element(),
            Button::new("open-members")
                .ghost()
                .xsmall()
                .icon(IconName::User)
                .tooltip(tr("members.members"))
                .accessibility_label(tr("members.members"))
                .on_click(move |_, window, cx| {
                    members
                        .update(cx, |this, cx| this.open_members(window, cx))
                        .ok();
                })
                .into_any_element(),
            crate::shared::audit::audit_button(this),
            crate::shared::transfer::import_button(this),
            crate::shared::transfer::export_button(this),
        ]
    }

    fn status_actions(workbench: &Workbench, cx: &mut Context<Workbench>) -> Vec<AnyElement> {
        let unread = workbench.unread_notifications();
        vec![
            Button::new("open-notifications")
                .ghost()
                .xsmall()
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
                    this.open_notifications(window, cx);
                }))
                .into_any_element(),
            Button::new("open-preferences")
                .ghost()
                .xsmall()
                .label(tr("preferences.title"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_preferences(window, cx);
                }))
                .into_any_element(),
            Button::new("open-plugins")
                .ghost()
                .xsmall()
                .label(tr("plugins.title"))
                .on_click(cx.listener(|this, _, window, cx| this.open_plugins(window, cx)))
                .into_any_element(),
            Button::new("open-account")
                .ghost()
                .xsmall()
                .label(tr("account.title"))
                .on_click(cx.listener(|this, _, window, cx| this.open_account(window, cx)))
                .into_any_element(),
        ]
    }

    fn actions(element: Stateful<Div>, cx: &mut Context<Workbench>) -> Stateful<Div> {
        element.on_action(
            cx.listener(|this, _: &TogglePreview, window, cx| this.toggle_preview(window, cx)),
        )
    }

    fn folder_selected(
        workbench: &mut Workbench,
        folder: ItemId,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        workbench.show_folder(folder, window, cx);
    }

    fn document_opened(workbench: &mut Workbench, _: &mut Window, _: &mut Context<Workbench>) {
        workbench.extra.comments = None;
    }

    fn changed(
        workbench: &mut Workbench,
        event: &BackendEvent,
        _: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        let BackendEvent::Changed {
            workspaces,
            documents,
            account,
        } = event
        else {
            return;
        };
        if *account && let Some(panel) = &workbench.extra.account {
            panel.update(cx, |panel, cx| panel.refresh(cx));
        }
        if let Some(members) = &workbench.extra.members
            && workspaces.contains(&members.read(cx).workspace())
        {
            members.update(cx, |panel, cx| panel.refresh(cx));
        }
        if let Some(trash) = &workbench.extra.trash
            && workspaces.contains(&trash.read(cx).workspace())
        {
            trash.update(cx, |view, cx| view.refresh(cx));
        }
        if let Some(share) = &workbench.extra.share {
            share.update(cx, |panel, cx| panel.refresh(cx));
        }
        if let Some(editor) = &workbench.editor {
            let open = {
                let editor = editor.read(cx);
                (editor.workspace(), editor.resource())
            };
            if documents.contains(&open)
                && let Some(comments) = &workbench.extra.comments
            {
                comments.update(cx, |comments, cx| comments.refresh(cx));
            }
        }
    }

    fn invitation_accepted(
        workbench: &mut Workbench,
        email: String,
        account: ItemId,
        workspace: ItemId,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        let invitation = refmd_engine::AcceptedInvitation {
            email,
            account: account.into(),
            workspace: workspace.into(),
        };
        workbench.prompt_invitation(invitation, window, cx);
    }
}

impl Workbench {
    /// Refreshes what changes in the engine affect, as the session reports
    /// them.
    pub fn apply_changes(
        &mut self,
        changes: &Changes,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let event = BackendEvent::Changed {
            workspaces: changes
                .workspaces
                .iter()
                .map(|id| ItemId::from(*id))
                .collect(),
            documents: changes
                .documents
                .iter()
                .map(|(workspace, resource)| (ItemId::from(*workspace), ItemId::from(*resource)))
                .collect(),
            account: changes.account_messages || !changes.accounts.is_empty(),
        };
        self.on_event(event, window, cx);
    }

    /// Opens this device's preferences: the interface's language.
    pub fn open_preferences(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<super::preferences::PreferencesPanel> {
        let panel = cx.new(super::preferences::PreferencesPanel::new);
        let shown = panel.clone();
        window.open_sheet(cx, move |sheet, _, _| {
            sheet
                .title(tr("preferences.title"))
                .size(px(400.))
                .child(shown.clone())
        });
        panel
    }

    /// The plugins sheet, once opened.
    pub fn plugins_panel(&self) -> Option<&Entity<super::plugins::panel::PluginsPanel>> {
        self.extra.plugins.as_ref()
    }

    /// Opens the plugins sheet.
    pub fn open_plugins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.extra.plugins.is_none() {
            let (backend, manager) = (self.backend.clone(), self.backend.plugins());
            let panel =
                cx.new(|cx| super::plugins::panel::PluginsPanel::new(backend, manager, window, cx));
            let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
                let super::plugins::panel::PluginsEvent::RunCommand { plugin, command } = event;
                this.run_plugin_command(plugin, command, window, cx);
            });
            self.subscriptions.push(subscription);
            self.extra.plugins = Some(panel);
        }
        let Some(panel) = self.extra.plugins.clone() else {
            return;
        };
        panel.update(cx, |panel, cx| panel.refresh(window, cx));
        window.open_sheet(cx, move |sheet, _, _| {
            sheet
                .title(tr("plugins.title"))
                .size(px(480.))
                .child(panel.clone())
        });
    }

    /// The commands of the enabled plugins: plugin, command, and title.
    pub fn plugin_commands(&self) -> Vec<(String, String, String)> {
        self.backend.plugins().commands()
    }

    /// Runs a plugin's command for the selected workspace and the open
    /// document and selection, and shows the view it returns in a dialog.
    pub fn run_plugin_command(
        &mut self,
        plugin: &str,
        command: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_editor(cx);
        let manager = self.backend.plugins();
        let mut params = serde_json::json!({ "command": command });
        if let Some(workspace) = self.workspace {
            params["workspace"] =
                refmd_engine::session::auth::encode_id(&Id::from(workspace)).into();
        }
        let mut documents = Vec::new();
        if let Some(editor) = &self.editor {
            let editor = editor.read(cx);
            let document = super::plugins::host::document_id(
                editor.workspace().into(),
                editor.resource().into(),
            );
            let body = editor.body().read(cx);
            let cursor = body.cursor().min(body.value().len());
            params["document"] = document.clone().into();
            params["selection"] = serde_json::json!({ "start": cursor, "end": cursor });
            documents.push(document);
        }
        let title = manager
            .plugin(plugin)
            .and_then(|installed| {
                installed
                    .commands()
                    .into_iter()
                    .find(|(id, _)| id == command)
                    .map(|(_, title)| title)
            })
            .unwrap_or_else(|| command.to_owned());
        let reply = manager.request(
            plugin,
            "command.run",
            params,
            documents,
            super::plugins::TIME_LIMIT,
        );
        let (plugin, command) = (plugin.to_owned(), command.to_owned());
        cx.spawn_in(window, async move |this, cx| {
            let result = super::plugins::wait(reply, cx.background_executor().clone()).await;
            this.update_in(cx, |this, window, cx| {
                if manager.take_wrote() {
                    this.backend.changed();
                    this.refresh_lists(cx);
                }
                match result {
                    Ok(view) if view.is_object() => {
                        let manager = manager.clone();
                        let shown = cx.new(|cx| {
                            super::plugins::view::PluginView::new(
                                manager, plugin, command, view, window, cx,
                            )
                        });
                        let subscription = cx.subscribe(&shown, |this, _, event, cx| match event {
                            super::plugins::view::PluginViewEvent::Wrote => {
                                this.backend.changed();
                                this.refresh_lists(cx);
                            }
                        });
                        this.subscriptions.push(subscription);
                        this.extra.plugin_view = Some(shown.clone());
                        window.open_dialog(cx, move |dialog, _, _| {
                            dialog.title(title.clone()).w(px(520.)).child(shown.clone())
                        });
                    }
                    Ok(_) => {}
                    Err(error) => window
                        .push_notification(format!("{title} didn't finish: {}", error.message), cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// The view a plugin command showed last.
    pub fn plugin_view(&self) -> Option<&Entity<super::plugins::view::PluginView>> {
        self.extra.plugin_view.as_ref()
    }

    /// The selected workspace, as the engine names it.
    pub fn engine_workspace(&self) -> Option<Id> {
        self.workspace.map(Id::from)
    }

    /// Asks whether to add an invited address's new account, after the
    /// member compared its safety number; tr("common.not_now") leaves it waiting in the
    /// members sheet.
    pub fn prompt_invitation(
        &mut self,
        invitation: refmd_engine::AcceptedInvitation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let code = self
            .backend
            .engine()
            .safety_number(invitation.account)
            .unwrap_or_else(|| tr("members.unavailable").to_string());
        let workspace = self
            .workspaces
            .iter()
            .find(|summary| summary.workspace == ItemId::from(invitation.workspace))
            .map(workspace_name)
            .unwrap_or_default();
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            let invitation = invitation.clone();
            alert
                .title(tr_with(
                    "invitations.joined",
                    &[("email", &invitation.email)],
                ))
                .description(tr_with(
                    "invitations.add_prompt",
                    &[("workspace", &workspace), ("code", &code)],
                ))
                .confirm()
                .ok_text(tr("members.add_to_workspace"))
                .cancel_text(tr("common.not_now"))
                .on_ok(move |_, window, cx| {
                    let invitation = invitation.clone();
                    this.update(cx, |this, cx| {
                        let result =
                            this.backend
                                .engine()
                                .settle_invitation(&invitation, true, now());
                        match result {
                            Ok(()) => {
                                this.backend.changed();
                                this.refresh_lists(cx);
                            }
                            Err(error) => window.push_notification(describe(&error), cx),
                        }
                    })
                    .ok();
                    true
                })
        });
    }

    /// The members panel, once opened.
    pub fn members_panel(&self) -> Option<&Entity<MembersPanel<Backend>>> {
        self.extra.members.as_ref()
    }

    /// Opens the members sheet of the selected workspace.
    pub fn open_members(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace else {
            return;
        };
        let reuse = self
            .extra
            .members
            .as_ref()
            .filter(|panel| panel.read(cx).workspace() == workspace)
            .cloned();
        let panel = match reuse {
            Some(panel) => panel,
            None => {
                let backend = self.backend.clone();
                let panel = cx.new(|cx| MembersPanel::new(backend.clone(), workspace, window, cx));
                // The plugins the workspace recommends follow its settings.
                let recommendations = cx.new(|cx| {
                    super::plugins::recommend::RecommendationsPanel::new(
                        backend,
                        Id::from(workspace),
                        window,
                        cx,
                    )
                });
                self.extra.recommendations = Some(recommendations.clone());
                panel.update(cx, |panel, cx| panel.set_extra(recommendations.into(), cx));
                let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
                    let MembersEvent::Left = event;
                    window.close_sheet(cx);
                    this.extra.members = None;
                    this.refresh_lists(cx);
                });
                self.subscriptions.push(subscription);
                self.extra.members = Some(panel.clone());
                panel
            }
        };
        panel.update(cx, |panel, cx| panel.refresh(cx));
        let name = self
            .workspaces
            .iter()
            .find(|summary| summary.workspace == workspace)
            .map(workspace_name)
            .unwrap_or_default();
        window.open_sheet(cx, move |sheet, _, _| {
            sheet
                .title(name.clone())
                .size(px(440.))
                .child(panel.clone())
        });
    }

    /// The account panel, once opened.
    pub fn account_panel(&self) -> Option<&Entity<AccountPanel<Backend>>> {
        self.extra.account.as_ref()
    }

    /// Opens the account sheet: devices and adding a device.
    pub fn open_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        if self.extra.account.is_none() {
            let panel = cx.new(|cx| AccountPanel::new(backend, window, cx));
            let subscription = cx.subscribe_in(&panel, window, |_, _, event, window, cx| {
                let AccountEvent::SignedOutEverywhere = event;
                window.close_sheet(cx);
                cx.emit(WorkbenchEvent::SignInAgain);
            });
            self.subscriptions.push(subscription);
            self.extra.account = Some(panel);
        }
        let Some(panel) = self.extra.account.clone() else {
            return;
        };
        panel.update(cx, |panel, cx| panel.refresh(cx));
        let title = tr_with("account.sheet_title", &[("server", self.backend.label())]);
        window.open_sheet(cx, move |sheet, _, _| {
            sheet
                .title(title.clone())
                .size(px(420.))
                .child(panel.clone())
        });
    }

    /// The preview of the open document, while it is shown.
    pub fn preview(&self) -> Option<Entity<Preview>> {
        if self.mode() != Some(crate::shared::layout::Mode::Preview) {
            return None;
        }
        self.active_tab()?
            .preview
            .clone()?
            .downcast::<Preview>()
            .ok()
    }

    /// The comments panel, while it is shown.
    pub fn comments_panel(&self) -> Option<&Entity<super::comments::CommentsPanel>> {
        self.extra.comments.as_ref()
    }

    /// Shows or hides the comments beside the open document.
    pub fn toggle_comments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        if self.extra.comments.take().is_none() {
            let backend = self.backend.clone();
            self.extra.comments = Some(
                cx.new(|cx| super::comments::CommentsPanel::new(backend, &editor, window, cx)),
            );
        }
        cx.notify();
    }

    /// Asks for a file and attaches it to the open document at the cursor.
    pub fn attach_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.is_none() {
            return;
        }
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("attach.prompt")),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| this.attach_path(&path, window, cx))
                .ok();
        })
        .detach();
    }

    /// Attaches a file to the open document at the cursor.
    pub fn attach_path(
        &mut self,
        path: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        let data = match std::fs::read(path) {
            Ok(data) => data,
            Err(error) => {
                window.push_notification(
                    tr_with("attach.read_failed", &[("error", &error.to_string())]),
                    cx,
                );
                return;
            }
        };
        let (workspace, resource) = {
            let editor = editor.read(cx);
            (editor.workspace(), editor.resource())
        };
        let attached = self.backend.engine().add_attachment(
            Id::from(workspace),
            Id::from(resource),
            &data,
            now(),
        );
        match attached {
            Ok(attachment) => {
                let link = super::attach::markdown_link(path, attachment);
                editor.update(cx, |editor, cx| editor.insert_at_cursor(&link, window, cx));
                self.backend.changed();
            }
            Err(refmd_engine::Error::Refused("too_large")) => {
                window.push_notification(tr("attach.too_large"), cx)
            }
            Err(error) => window.push_notification(describe(&error), cx),
        }
    }

    /// The history panel, once opened.
    pub fn history_panel(&self) -> Option<&Entity<super::history::HistoryPanel>> {
        self.extra.history.as_ref()
    }

    /// Opens the history of the open document.
    pub fn open_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        self.save_editor(cx);
        let (workspace, resource) = {
            let editor = editor.read(cx);
            (editor.workspace(), editor.resource())
        };
        let backend = self.backend.clone();
        let panel = cx.new(|cx| {
            super::history::HistoryPanel::new(backend, Id::from(workspace), Id::from(resource), cx)
        });
        let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
            let super::history::HistoryEvent::Restored = event;
            if let Some(editor) = &this.editor {
                editor.update(cx, |editor, cx| editor.refresh(window, cx));
            }
            window.close_sheet(cx);
        });
        self.subscriptions.push(subscription);
        self.extra.history = Some(panel.clone());
        window.open_sheet(cx, move |sheet, _, _| {
            sheet
                .title(tr("history.title"))
                .size(px(440.))
                .child(panel.clone())
        });
    }

    /// Switches the open document between its text and its preview.
    pub fn toggle_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_preview_mode(window, cx);
    }
}
