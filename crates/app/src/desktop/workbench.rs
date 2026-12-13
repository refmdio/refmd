//! The desktop's additions to the shared workbench: members, sharing,
//! comments, history, attachments, the preview, the account, and the views of
//! folders and the trash.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::component::{IconName, Sizable as _, WindowExt as _};
use gpui_kit::*;
#[cfg(test)]
use refmd_engine::Changes;
use refmd_engine::Id;

use super::backend::{Backend, describe, now};
use super::preview::Preview;
use crate::i18n::{tr, tr_with};
use crate::shared::panels::devices::{AccountEvent, AccountPanel};
use crate::shared::panels::members::{MembersEvent, MembersPanel};
use crate::shared::panels::trash::TrashView;
use crate::shared::workbench::Hooks;
use crate::shared::{BackendEvent, ItemId};

mod tree_views;

pub use crate::shared::workbench::{Place, WorkbenchEvent};

/// The workbench of the desktop client.
pub type Workbench = crate::shared::workbench::Workbench<Backend>;

/// The state of the desktop's panels.
pub struct Panels {
    pub share: Option<Entity<crate::shared::panels::sharing::SharingPanel<Backend>>>,
    pub history: Option<Entity<crate::shared::history::HistoryPanel<Backend>>>,
    /// The comments beside the open document, while they are shown.
    pub account: Option<Entity<AccountPanel<Backend>>>,
    pub general: Option<Entity<crate::shared::panels::general::WorkspaceGeneralPanel<Backend>>>,
    pub members: Option<Entity<MembersPanel<Backend>>>,
    /// The trash of the selected workspace, while it is shown.
    pub trash: Option<Entity<TrashView<Backend>>>,
    pub plugins: Option<Entity<crate::shared::plugins::panel::PluginsPanel>>,
    /// The preferences of the settings last opened.
    pub preferences: Option<Entity<super::preferences::PreferencesPanel>>,
    /// Latest update detected by the background check, if any.
    pub available_update: Option<super::updater::UpdateInfo>,
    /// When the unread notifications were last counted, and how many.
    pub unread: std::cell::Cell<(Option<std::time::Instant>, usize)>,
    pub folder_name: Entity<InputState>,
    /// Plugins' background tasks and notifications.
    _plugin_tasks: Task<()>,
}

impl Hooks for Backend {
    type Extra = Panels;

    fn apply_synced_language(&self, choice: Option<crate::i18n::Language>, cx: &mut App) {
        match cx
            .try_global::<super::preferences::PlatformGlobal>()
            .cloned()
        {
            Some(platform) => super::choose_language(&platform.0, choice),
            None => {
                crate::i18n::apply(choice, crate::i18n::system_language().as_deref());
            }
        }
    }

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
        #[cfg(not(test))]
        cx.spawn_in(window, async move |this, cx| {
            let rx = super::updater::check_async(super::updater::default_include_prerelease());
            if let Ok(Ok(Some(info))) = rx.await {
                let tag = info.tag.clone();
                let _ = this.update_in(cx, |this, window, cx| {
                    this.extra.available_update = Some(info);
                    crate::shared::workbench::notify(
                        window,
                        crate::i18n::tr_with("updater.startup_notice", &[("version", &tag)]),
                        cx,
                    );
                });
            }
        })
        .detach();
        Panels {
            share: None,
            history: None,
            account: None,
            general: None,
            members: None,
            trash: None,
            plugins: None,
            preferences: None,
            available_update: None,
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
        let host: Option<crate::shared::plugins::Host> = Some(backend.plugins());
        Some(
            cx.new(|cx| {
                let renderers = std::sync::Arc::new(super::preview::Renderers::global(cx));
                let preview = Preview::new(text, renderers, cx)
                    .with_images(std::sync::Arc::new(images))
                    .with_plugin_host(host);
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

    fn block_renderer(
        _backend: &std::rc::Rc<Self>,
        cx: &mut App,
    ) -> Option<std::sync::Arc<dyn crate::shared::preview::BlockRenderer>> {
        Some(std::sync::Arc::new(super::preview::Renderers::global(cx)))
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

    fn set_markdown_attachments(
        view: &AnyView,
        attachments: std::collections::BTreeMap<String, ItemId>,
        cx: &mut App,
    ) {
        if let Ok(preview) = view.clone().downcast::<Preview>() {
            preview.update(cx, |preview, cx| preview.set_attachments(attachments, cx));
        }
    }

    fn set_markdown_document(view: &AnyView, document: ItemId, cx: &mut App) {
        if let Ok(preview) = view.clone().downcast::<Preview>() {
            preview.update(cx, |preview, cx| preview.set_document(document, cx));
        }
    }

    /// Rendered editing draws diagrams, formulas, and attached images as the
    /// preview does.
    fn renders_block(source: &str) -> bool {
        crate::shared::preview::fenced_language(source)
            .is_some_and(|language| matches!(language.as_str(), "mermaid" | "math" | "latex"))
            || crate::shared::preview::embeds_attachment(source)
    }

    fn pdf_fallback_fonts(
        text: &str,
        _cx: &mut App,
    ) -> futures::future::LocalBoxFuture<'static, Vec<serde_json::Value>> {
        Box::pin(futures::future::ready(super::fonts::pdf_fallback_fonts(
            text,
        )))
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
        let (editable, exportable) = this
            .upgrade()
            .map(|workbench| {
                let wb = workbench.read(cx);
                let editable = wb.can_edit_open(cx);
                let exportable = wb
                    .selected_workspace()
                    .is_some_and(|ws| wb.can_export_in(ws));
                (editable, exportable)
            })
            .unwrap_or((true, true));
        Workbench::document_menu(this, menu, editable, exportable)
    }

    fn start_nvim(
        &self,
        config: crate::shared::nvim::NvimConfig,
    ) -> crate::shared::backend::Reply<std::rc::Rc<dyn crate::shared::nvim::NvimRuntime>> {
        let root = super::nvim::cache_root(&dirs_home());
        let server = self.label().to_owned();
        let (sender, receiver) = futures::channel::oneshot::channel();
        let started = std::thread::Builder::new()
            .name("refmd-nvim-setup".into())
            .spawn(move || {
                let result = (|| -> Result<super::nvim::DesktopNvim, String> {
                    let dir = super::nvim::ensure_assets(Some(&server), &root)?;
                    super::nvim::extract_runtime(&dir.join("nvim-runtime-min.tar.gz"), &root)?;
                    super::nvim::DesktopNvim::start_with_config(
                        &dir.join("nvim-opt.wasm"),
                        &root,
                        config,
                    )
                })();
                let _ = sender.send(result);
            });
        if let Err(error) = started {
            return Box::pin(futures::future::ready(Err(error.to_string())));
        }
        Box::pin(async move {
            let nvim = receiver
                .await
                .map_err(|_| "Neovim setup thread stopped".to_owned())??;
            Ok(std::rc::Rc::new(nvim) as std::rc::Rc<dyn crate::shared::nvim::NvimRuntime>)
        })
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

    fn place_view(workbench: &Workbench, cx: &mut Context<Workbench>) -> Option<AnyElement> {
        match workbench.place {
            Place::Folder(folder) if workbench.documents.iter().any(|d| d.resource == folder) => {
                Some(workbench.render_folder(folder, cx))
            }
            _ => None,
        }
    }

    fn workspace_pages(
        workbench: &mut Workbench,
        workspace: ItemId,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) -> Vec<crate::shared::settings_view::SettingsPage> {
        use crate::shared::settings_view::SettingsPage;
        use gpui_kit::assets::IconName as Lucide;
        let general = workbench.general_entity(workspace, window, cx);
        let members = workbench.members_entity(workspace, window, cx);
        let roles = cx.new(|cx| {
            crate::shared::panels::roles::RolesPanel::new(
                workbench.backend.clone(),
                workspace,
                window,
                cx,
            )
        });
        let sharing = cx.new(|cx| {
            crate::shared::panels::workspace_sharing::WorkspaceSharingPanel::new(
                workbench.backend.clone(),
                workspace,
                cx,
            )
        });
        let trash = workbench.trash_entity(workspace, cx);
        let this = cx.entity().downgrade();
        vec![
            SettingsPage::view(
                "general",
                gpui_kit::component::Icon::new(Lucide::Settings),
                tr("workspace_general.page"),
                general,
            )
            .protected(),
            // The members' safety numbers make the page a protected part
            // (themes section 8).
            SettingsPage::view(
                "members",
                gpui_kit::component::Icon::new(Lucide::Users),
                tr("members.page"),
                members,
            )
            .protected(),
            SettingsPage::view(
                "roles",
                gpui_kit::component::Icon::new(Lucide::Shield),
                tr("roles.page"),
                roles,
            )
            .protected(),
            SettingsPage::view(
                "sharing",
                gpui_kit::component::Icon::new(Lucide::Globe),
                tr("workspace_sharing.page"),
                sharing,
            )
            .protected(),
            crate::shared::audit::audit_page(workbench.backend.clone(), workspace, window, cx),
            SettingsPage::view(
                "trash",
                gpui_kit::component::Icon::new(Lucide::Trash),
                tr("tree.trash"),
                trash,
            ),
            crate::shared::transfer::transfer_page(&this),
        ]
    }

    fn attach_dropped(
        workbench: &mut Workbench,
        paths: Vec<std::path::PathBuf>,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        if workbench.active_plugin_view().is_none() && workbench.editor.is_some() {
            for path in paths.iter().filter(|path| path.is_file()) {
                workbench.attach_path(path, window, cx);
            }
            return;
        }
        let mut files = Vec::new();
        for path in paths.iter().filter(|path| path.is_file()) {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            match std::fs::read(path) {
                Ok(data) => files.push((name, data)),
                Err(error) => crate::shared::workbench::notify(
                    window,
                    tr_with("attach.read_failed", &[("error", &error.to_string())]),
                    cx,
                ),
            }
        }
        workbench.attach_dropped_bytes(files, window, cx);
    }

    fn import_dropped(
        workbench: &mut Workbench,
        parent: Option<ItemId>,
        paths: Vec<std::path::PathBuf>,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        crate::shared::transfer::import_dropped(workbench, parent, paths, window, cx);
    }

    fn sharing_view(
        workbench: &mut Workbench,
        document: (ItemId, ItemId),
        cx: &mut Context<Workbench>,
    ) -> Option<AnyView> {
        Some(workbench.sharing_entity(document, cx).into())
    }

    fn ribbon_actions(_: &Workbench, cx: &mut Context<Workbench>) -> Vec<AnyElement> {
        vec![
            crate::shared::shell::ribbon_button(
                "ribbon-members",
                gpui_kit::assets::IconName::Users,
                tr("members.menu"),
                cx.listener(|this, _, window, cx| this.open_members(window, cx)),
            ),
            crate::shared::shell::ribbon_button(
                "ribbon-trash",
                gpui_kit::assets::IconName::Trash,
                tr("tree.trash"),
                cx.listener(|this, _, window, cx| this.show_trash(window, cx)),
            ),
        ]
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

    fn settings_pages(
        workbench: &mut Workbench,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) -> Vec<crate::shared::settings_view::SettingsPage> {
        use crate::shared::settings_view::SettingsPage;
        use gpui_kit::assets::IconName as Lucide;
        let account = workbench.account_entity(window, cx);
        let preferences = cx.new(super::preferences::PreferencesPanel::new);
        workbench.extra.preferences = Some(preferences.clone());
        let plugins = workbench.plugins_entity(window, cx);
        let initial_update = workbench.extra.available_update.clone();
        let updater = cx.new(|cx| super::updater::UpdaterPanel::new(initial_update, cx));
        vec![
            SettingsPage::view(
                "account",
                gpui_kit::component::Icon::new(Lucide::CircleUser),
                tr("account.title"),
                account,
            )
            .protected(),
            SettingsPage::view(
                "appearance",
                gpui_kit::component::Icon::new(Lucide::Palette),
                tr("settings.appearance"),
                preferences,
            ),
            SettingsPage::view(
                "plugins",
                gpui_kit::component::Icon::new(Lucide::Puzzle),
                tr("plugins.personal_title"),
                plugins,
            )
            .protected(),
            SettingsPage::view(
                "updates",
                gpui_kit::component::Icon::new(Lucide::Download),
                tr("updater.title"),
                updater,
            ),
        ]
    }

    fn folder_selected(
        workbench: &mut Workbench,
        folder: ItemId,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        workbench.show_folder(folder, window, cx);
    }

    fn install_shared_plugin(
        workbench: &mut Workbench,
        url: String,
        hash: String,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        let Some(workspace) = workbench.selected_workspace() else {
            return;
        };
        let panel = workbench.plugins_entity(window, cx);
        let expected = (!hash.is_empty()).then_some(hash);
        panel.update(cx, |panel, cx| {
            panel.download_for_workspace(workspace, &url, expected, window, cx);
        });
    }

    fn plugin_admin(
        workbench: &mut Workbench,
        _: &mut Context<Workbench>,
    ) -> Option<std::rc::Rc<dyn crate::shared::plugins::panel::PluginAdmin>> {
        Some(std::rc::Rc::new(super::plugins::DesktopAdmin {
            backend: workbench.backend.clone(),
            manager: workbench.backend.plugins(),
        }))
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
        workbench.comments_changed(documents, cx);
    }
}

impl Workbench {
    /// Refreshes what changes in the engine affect, as the session reports
    /// them.
    #[cfg(test)]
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
        self.open_settings(Some("appearance"), window, cx);
        self.extra
            .preferences
            .clone()
            .expect("the settings made the preferences")
    }

    /// The plugins sheet, once opened.
    #[cfg(test)]
    pub fn plugins_panel(&self) -> Option<&Entity<crate::shared::plugins::panel::PluginsPanel>> {
        self.extra.plugins.as_ref()
    }

    /// The plugins panel, made once.
    fn plugins_entity(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<crate::shared::plugins::panel::PluginsPanel> {
        if self.extra.plugins.is_none() {
            let admin = std::rc::Rc::new(super::plugins::DesktopAdmin {
                backend: self.backend.clone(),
                manager: self.backend.plugins(),
            });
            let panel =
                cx.new(|cx| crate::shared::plugins::panel::PluginsPanel::new(admin, window, cx));
            let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
                this.handle_plugins_event(event, window, cx);
            });
            self.subscriptions.push(subscription);
            self.extra.plugins = Some(panel);
        }
        let panel = self.extra.plugins.clone().expect("made above");
        self.sync_plugins_panel(&panel, window, cx);
        panel
    }

    /// Opens the plugins in the settings.
    pub fn open_plugins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(Some("plugins"), window, cx);
    }

    /// The members panel, once opened.
    #[cfg(test)]
    pub fn general_panel(
        &self,
    ) -> Option<&Entity<crate::shared::panels::general::WorkspaceGeneralPanel<Backend>>> {
        self.extra.general.as_ref()
    }

    fn general_entity(
        &mut self,
        workspace: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<crate::shared::panels::general::WorkspaceGeneralPanel<Backend>> {
        use crate::shared::panels::general::{WorkspaceGeneralEvent, WorkspaceGeneralPanel};
        let reuse = self
            .extra
            .general
            .as_ref()
            .filter(|panel| panel.read(cx).workspace() == workspace)
            .cloned();
        let panel = match reuse {
            Some(panel) => panel,
            None => {
                let backend = self.backend.clone();
                let panel = cx.new(|cx| WorkspaceGeneralPanel::new(backend, workspace, window, cx));
                let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
                    let WorkspaceGeneralEvent::Deleted = event;
                    window.close_dialog(cx);
                    this.extra.general = None;
                    this.extra.members = None;
                    this.refresh_lists(cx);
                });
                self.subscriptions.push(subscription);
                self.extra.general = Some(panel.clone());
                panel
            }
        };
        panel.update(cx, |panel, cx| panel.refresh(window, cx));
        panel
    }

    #[cfg(test)]
    pub fn members_panel(&self) -> Option<&Entity<MembersPanel<Backend>>> {
        self.extra.members.as_ref()
    }

    /// The members panel of a workspace, made once for it.
    fn members_entity(
        &mut self,
        workspace: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<MembersPanel<Backend>> {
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
                let panel = cx.new(|cx| MembersPanel::new(backend, workspace, window, cx));
                let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
                    let MembersEvent::Left = event;
                    window.close_dialog(cx);
                    this.extra.members = None;
                    this.refresh_lists(cx);
                });
                self.subscriptions.push(subscription);
                self.extra.members = Some(panel.clone());
                panel
            }
        };
        panel.update(cx, |panel, cx| panel.refresh(cx));
        panel
    }

    /// Opens the selected workspace's dialog at its members.
    pub fn open_members(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_workspace_dialog(Some("members"), window, cx);
    }

    /// The account panel, once opened.
    #[cfg(test)]
    pub fn account_panel(&self) -> Option<&Entity<AccountPanel<Backend>>> {
        self.extra.account.as_ref()
    }

    /// The account panel, made once.
    fn account_entity(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<AccountPanel<Backend>> {
        if self.extra.account.is_none() {
            let backend = self.backend.clone();
            let panel = cx.new(|cx| AccountPanel::new(backend, window, cx));
            let subscription = cx.subscribe_in(&panel, window, |_, _, event, window, cx| {
                window.close_all_dialogs(cx);
                match event {
                    AccountEvent::SignedOutEverywhere => cx.emit(WorkbenchEvent::SignedOut),
                    AccountEvent::ResetAccount(name) => {
                        cx.emit(WorkbenchEvent::ResetAccount(name.clone()))
                    }
                }
            });
            self.subscriptions.push(subscription);
            self.extra.account = Some(panel);
        }
        let panel = self.extra.account.clone().expect("made above");
        panel.update(cx, |panel, cx| panel.refresh(cx));
        panel
    }

    /// Opens the account in the settings: devices and adding a device.
    pub fn open_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(Some("account"), window, cx);
    }

    /// The read-only rendered view of the open document, while View mode is shown.
    #[cfg(test)]
    pub fn preview(&self) -> Option<Entity<crate::shared::rendered::RenderedEditor<Backend>>> {
        if self.mode() != Some(crate::shared::layout::Mode::Preview) {
            return None;
        }
        self.active_tab()?.rendered.clone()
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
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let attached = self.backend.engine().add_named_attachment(
            Id::from(workspace),
            Id::from(resource),
            &name,
            &data,
            now(),
        );
        match attached {
            Ok((_, relative_path)) => {
                let link = crate::shared::preview::attachment_link(&name, &relative_path);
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
    #[cfg(test)]
    pub fn history_panel(&self) -> Option<&Entity<crate::shared::history::HistoryPanel<Backend>>> {
        self.extra.history.as_ref()
    }

    /// The history panel of a document.
    fn history_entity(
        &mut self,
        (workspace, resource): (ItemId, ItemId),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<crate::shared::history::HistoryPanel<Backend>> {
        self.save_editor(cx);
        let backend = self.backend.clone();
        let panel = cx
            .new(|cx| crate::shared::history::HistoryPanel::new(backend, workspace, resource, cx));
        let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
            let crate::shared::history::HistoryEvent::Restored = event;
            if let Some(editor) = &this.editor {
                editor.update(cx, |editor, cx| editor.refresh(window, cx));
            }
            window.close_dialog(cx);
        });
        self.subscriptions.push(subscription);
        self.extra.history = Some(panel.clone());
        panel
    }

    /// Opens the open document's history in a dialog of its own.
    pub fn open_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        let document = {
            let editor = editor.read(cx);
            (editor.workspace(), editor.resource())
        };
        let title = self
            .documents
            .iter()
            .find(|item| item.resource == document.1)
            .map(|item| crate::shared::text::display_title(&item.title))
            .unwrap_or_default();
        let panel = self.history_entity(document, window, cx);
        crate::shared::theme_parts::open_panel_dialog(
            tr_with("history.of", &[("title", &title)]),
            panel.into(),
            window,
            cx,
        );
    }
}

/// Where the user's files are, for saving a file.
fn dirs_home() -> std::path::PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

/// Clears per-session Neovim WASI user directories (`home/.config/nvim`,
/// `home/.local/share`, `home/.local/state`, `tmp`) on sign-out or account
/// switch so no previous account's `init.lua`, plugins, or shada state remain.
pub(crate) fn clear_nvim_home() {
    let root = super::nvim::cache_root(&dirs_home());
    for rel in [
        "home/.config/nvim",
        "home/.local/share",
        "home/.local/state",
        "tmp",
    ] {
        let dir = root.join(rel);
        if dir.exists() {
            let _ = std::fs::remove_dir_all(&dir);
            let _ = std::fs::create_dir_all(&dir);
        }
    }
}
