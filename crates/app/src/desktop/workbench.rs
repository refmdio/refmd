//! The desktop's additions to the shared workbench: members, sharing,
//! comments, history, attachments, the preview, the account, and the views of
//! folders and the trash.

use crate::shared::theme_parts::{dialog_sheet, focus_sheet, protected_sheet, sheet_part};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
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
    pub history: Option<Entity<crate::shared::history::HistoryPanel<Backend>>>,
    /// The comments beside the open document, while they are shown.
    pub comments: Option<Entity<crate::shared::comments::CommentsPanel<Backend>>>,
    pub account: Option<Entity<AccountPanel<Backend>>>,
    pub members: Option<Entity<MembersPanel<Backend>>>,
    /// The trash of the selected workspace, while it is shown.
    pub trash: Option<Entity<TrashView<Backend>>>,
    /// The plugins the workspace of the members sheet recommends.
    pub recommendations:
        Option<Entity<crate::shared::plugins::recommend::RecommendationsPanel<Backend>>>,
    pub plugins: Option<Entity<crate::shared::plugins::panel::PluginsPanel>>,
    /// When the unread notifications were last counted, and how many.
    pub unread: std::cell::Cell<(Option<std::time::Instant>, usize)>,
    pub folder_name: Entity<InputState>,
    /// Plugins' background tasks and notifications.
    _plugin_tasks: Task<()>,
}

impl Hooks for Backend {
    type Extra = Panels;

    fn extra(window: &mut Window, cx: &mut Context<Workbench>) -> Panels {
        // Copies opened in other applications don't outlive an hour.
        super::attachments::start_cleanup(cx);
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
                                crate::shared::workbench::notify(
                                    window,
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
            let mut schedule = crate::shared::plugins::manager::TaskSchedule::default();
            // The executor's clock, which tests advance.
            let start = cx.background_executor().now();
            loop {
                cx.background_executor()
                    .timer(crate::shared::plugins::manager::TASK_CHECK)
                    .await;
                let now = cx.background_executor().now().duration_since(start);
                for (plugin, task) in schedule.due(now, &manager.tasks()) {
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
        let files = Self::attachment_source(backend)
            .map(|source| crate::shared::attachments::AttachedFiles::new(source, workspace, cx));
        Some(
            cx.new(|cx| {
                let renderers = std::sync::Arc::new(super::preview::Renderers::global(cx));
                let preview =
                    Preview::new(text, renderers, cx).with_images(std::sync::Arc::new(images));
                match files {
                    Some(files) => preview.with_files(files, cx),
                    None => preview,
                }
            })
            .into(),
        )
    }

    fn attachment_source(
        backend: &std::rc::Rc<Self>,
    ) -> Option<std::rc::Rc<dyn crate::shared::attachments::AttachmentSource>> {
        Some(std::rc::Rc::new(
            super::attachments::DesktopAttachments::new(backend.shared_engine(), backend.api()),
        ))
    }

    /// Saves an attachment where the user chooses.
    fn save_attachment(
        _: &mut Workbench,
        name: String,
        content: Vec<u8>,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        let name = super::attachments::safe_file_name(&name);
        let path = cx.prompt_for_new_path(&dirs_home(), Some(&name));
        cx.spawn_in(window, async move |_, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            let result = std::fs::write(&path, &content);
            cx.update(|window, cx| {
                let message = match result {
                    Ok(()) => tr_with(
                        "attachments.saved",
                        &[("name", &path.display().to_string())],
                    ),
                    Err(error) => tr_with("plugins.save_failed", &[("error", &error.to_string())]),
                };
                crate::shared::workbench::notify(window, message, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Opens an attachment with the system's application, from a private
    /// copy kept for an hour.
    fn open_attachment(
        _: &mut Workbench,
        name: String,
        content: Vec<u8>,
        _: &mut Window,
        cx: &mut Context<Workbench>,
    ) -> Result<(), String> {
        super::attachments::open(&name, &content, cx)
    }

    fn opening_keeps_copy() -> bool {
        true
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
            || crate::shared::preview::embeds_attachment(source)
    }

    fn document_commands(workbench: &Workbench, cx: &mut Context<Workbench>) -> Vec<AnyElement> {
        workbench.document_commands(cx)
    }

    fn document_menu(
        this: &WeakEntity<Workbench>,
        menu: PopupMenu,
        _: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let editable = this
            .upgrade()
            .is_none_or(|workbench| workbench.read(cx).can_edit_open(cx));
        Workbench::document_menu(this, menu, editable)
    }

    /// Saves a file a plugin exported where the user chooses.
    fn save_file(
        _: &mut Workbench,
        name: String,
        content: Vec<u8>,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        let directory = dirs_home();
        let path = cx.prompt_for_new_path(&directory, Some(&name));
        cx.spawn_in(window, async move |_, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            let result = std::fs::write(&path, &content);
            cx.update(|window, cx| {
                let message = match result {
                    Ok(()) => tr_with("plugins.exported", &[("name", &path.display().to_string())]),
                    Err(error) => tr_with("plugins.save_failed", &[("error", &error.to_string())]),
                };
                crate::shared::workbench::notify(window, message, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Reads a file the user picks to import with a plugin's format.
    fn open_file(
        _: &mut Workbench,
        _extensions: Vec<String>,
        _: &mut Window,
        cx: &mut Context<Workbench>,
    ) -> crate::shared::plugins::ui::FileReply {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("plugins.import_prompt")),
        });
        Box::pin(async move {
            let path = paths.await.ok()?.ok()??.into_iter().next()?;
            let name = path.file_name()?.to_string_lossy().into_owned();
            let content = std::fs::read(&path).ok()?;
            Some((name, content))
        })
    }

    fn prepare_side_views(
        workbench: &mut Workbench,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        crate::shared::tags::side_details(workbench, window, cx);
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
            (workspace, resource) == (comments.workspace(), comments.resource())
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

    fn workspace_menu(
        this: &WeakEntity<Workbench>,
        menu: PopupMenu,
        _: &mut Window,
        _: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let (members, trash) = (this.clone(), this.clone());
        menu.item(
            PopupMenuItem::new(tr("members.menu")).on_click(move |_, window, cx| {
                members
                    .update(cx, |this, cx| this.open_members(window, cx))
                    .ok();
            }),
        )
        .item(crate::shared::audit::audit_menu_item(this))
        .separator()
        .item(crate::shared::transfer::import_menu_item(this))
        .item(crate::shared::transfer::export_menu_item(this))
        .separator()
        .item(
            PopupMenuItem::new(tr("tree.trash")).on_click(move |_, _, cx| {
                trash.update(cx, |this, cx| this.show_trash(cx)).ok();
            }),
        )
    }

    fn palette_commands(
        workbench: &Workbench,
        cx: &App,
    ) -> Vec<crate::shared::workbench::ClientCommand<Backend>> {
        super::palette::commands(workbench, cx)
    }

    fn status_actions(workbench: &Workbench, cx: &mut Context<Workbench>) -> Vec<AnyElement> {
        let unread = workbench.unread_notifications();
        vec![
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
                    this.open_notifications(window, cx);
                }))
                .into_any_element(),
        ]
    }

    fn account_menu(
        this: &WeakEntity<Workbench>,
        menu: PopupMenu,
        _: &mut Window,
        _: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let (account, preferences, plugins) = (this.clone(), this.clone(), this.clone());
        menu.item(
            PopupMenuItem::new(tr("account.menu")).on_click(move |_, window, cx| {
                account
                    .update(cx, |this, cx| this.open_account(window, cx))
                    .ok();
            }),
        )
        .item(
            PopupMenuItem::new(tr("preferences.menu")).on_click(move |_, window, cx| {
                preferences
                    .update(cx, |this, cx| this.open_preferences(window, cx))
                    .ok();
            }),
        )
        .item(
            PopupMenuItem::new(tr("plugins.menu")).on_click(move |_, window, cx| {
                plugins
                    .update(cx, |this, cx| this.open_plugins(window, cx))
                    .ok();
            }),
        )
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
        // The sheet is a dialog named by its title, and takes focus.
        let sheet_focus = cx.focus_handle();
        let content_focus = sheet_focus.clone();
        window.open_sheet(
            cx,
            sheet_part(move |sheet, _, _| {
                dialog_sheet(
                    sheet,
                    tr("preferences.title"),
                    px(400.),
                    &content_focus,
                    shown.clone(),
                )
            }),
        );
        focus_sheet(&sheet_focus, window, cx);
        panel
    }

    /// The plugins sheet, once opened.
    pub fn plugins_panel(&self) -> Option<&Entity<crate::shared::plugins::panel::PluginsPanel>> {
        self.extra.plugins.as_ref()
    }

    /// Opens the plugins sheet.
    pub fn open_plugins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.extra.plugins.is_none() {
            let admin = std::rc::Rc::new(super::plugins::DesktopAdmin {
                backend: self.backend.clone(),
                manager: self.backend.plugins(),
            });
            let panel =
                cx.new(|cx| crate::shared::plugins::panel::PluginsPanel::new(admin, window, cx));
            let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
                let crate::shared::plugins::panel::PluginsEvent::RunCommand { plugin, command } =
                    event;
                this.run_plugin_command(plugin, command, window, cx);
            });
            self.subscriptions.push(subscription);
            self.extra.plugins = Some(panel);
        }
        let Some(panel) = self.extra.plugins.clone() else {
            return;
        };
        panel.update(cx, |panel, cx| panel.refresh(window, cx));
        // The sheet is a dialog named by its title, and takes focus.
        let sheet_focus = cx.focus_handle();
        let content_focus = sheet_focus.clone();
        window.open_sheet(
            cx,
            protected_sheet(move |sheet, _, _| {
                dialog_sheet(
                    sheet,
                    tr("plugins.title"),
                    px(480.),
                    &content_focus,
                    panel.clone(),
                )
            }),
        );
        focus_sheet(&sheet_focus, window, cx);
    }

    /// The selected workspace, as the engine names it.
    pub fn engine_workspace(&self) -> Option<Id> {
        self.workspace.map(Id::from)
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
                let admin: std::rc::Rc<dyn crate::shared::plugins::panel::PluginAdmin> =
                    std::rc::Rc::new(super::plugins::DesktopAdmin {
                        backend: backend.clone(),
                        manager: backend.plugins(),
                    });
                let recommendations = cx.new(|cx| {
                    crate::shared::plugins::recommend::RecommendationsPanel::new(
                        backend,
                        Some(admin),
                        workspace,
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
        // The sheet is a dialog named by its title, and takes focus.
        let sheet_focus = cx.focus_handle();
        let content_focus = sheet_focus.clone();
        window.open_sheet(
            cx,
            protected_sheet(move |sheet, _, _| {
                dialog_sheet(sheet, name.clone(), px(440.), &content_focus, panel.clone())
            }),
        );
        focus_sheet(&sheet_focus, window, cx);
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
        let host = crate::shared::workbench::server_host(self.backend.label());
        let title = tr_with("account.sheet_title", &[("server", &host)]);
        // The sheet is a dialog named by its title, and takes focus.
        let sheet_focus = cx.focus_handle();
        let content_focus = sheet_focus.clone();
        window.open_sheet(
            cx,
            protected_sheet(move |sheet, _, _| {
                dialog_sheet(
                    sheet,
                    title.clone(),
                    px(420.),
                    &content_focus,
                    panel.clone(),
                )
            }),
        );
        focus_sheet(&sheet_focus, window, cx);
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
    pub fn comments_panel(
        &self,
    ) -> Option<&Entity<crate::shared::comments::CommentsPanel<Backend>>> {
        self.extra.comments.as_ref()
    }

    /// Shows or hides the comments beside the open document.
    pub fn toggle_comments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        // The comments show in the right sidebar.
        if self.extra.comments.take().is_none() {
            let backend = self.backend.clone();
            self.extra.comments = Some(cx.new(|cx| {
                crate::shared::comments::CommentsPanel::new(backend, &editor, window, cx)
            }));
            self.show_right_view(crate::shared::shell::RightView::Client, cx);
        } else if self.shell.right == crate::shared::shell::RightView::Client {
            self.shell.right = crate::shared::shell::RightView::Outline;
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
                crate::shared::workbench::notify(
                    window,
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
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let link = crate::shared::preview::attachment_link(&name, attachment.into());
                editor.update(cx, |editor, cx| {
                    editor.insert_attachment_link(&link, window, cx)
                });
                self.backend.changed();
            }
            Err(refmd_engine::Error::Refused("too_large")) => {
                crate::shared::workbench::notify(window, tr("attach.too_large"), cx)
            }
            Err(error) => crate::shared::workbench::notify(window, describe(&error), cx),
        }
    }

    /// The history panel, once opened.
    pub fn history_panel(&self) -> Option<&Entity<crate::shared::history::HistoryPanel<Backend>>> {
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
        let panel = cx
            .new(|cx| crate::shared::history::HistoryPanel::new(backend, workspace, resource, cx));
        let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
            let crate::shared::history::HistoryEvent::Restored = event;
            if let Some(editor) = &this.editor {
                editor.update(cx, |editor, cx| editor.refresh(window, cx));
            }
            window.close_sheet(cx);
        });
        self.subscriptions.push(subscription);
        self.extra.history = Some(panel.clone());
        // The sheet is a dialog named by its title, and takes focus.
        let sheet_focus = cx.focus_handle();
        let content_focus = sheet_focus.clone();
        window.open_sheet(
            cx,
            sheet_part(move |sheet, _, _| {
                dialog_sheet(
                    sheet,
                    tr("history.title"),
                    px(440.),
                    &content_focus,
                    panel.clone(),
                )
            }),
        );
        focus_sheet(&sheet_focus, window, cx);
    }

    /// Switches the open document between its text and its preview.
    pub fn toggle_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_preview_mode(window, cx);
    }
}

/// Where the user's files are, for saving a file.
fn dirs_home() -> std::path::PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}
