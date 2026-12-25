//! The desktop's additions to the shared workbench: preview, attachments,
//! desktop file pickers, plugin background tasks, updater, and preferences.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::component::{IconName, Sizable as _};
use gpui_kit::*;
#[cfg(test)]
use refmd_engine::Changes;
use refmd_engine::Id;

use super::backend::{Backend, describe, now};
use super::preview::Preview;
use crate::i18n::{tr, tr_with};
use crate::shared::workbench::Hooks;
use crate::shared::{BackendEvent, ItemId};

pub use crate::shared::workbench::WorkbenchEvent;

/// The workbench of the desktop client.
pub type Workbench = crate::shared::workbench::Workbench<Backend>;

/// Desktop-only workbench state beyond [`crate::shared::workbench::SharedPanels`].
pub struct Panels {
    /// The preferences of the settings last opened.
    pub preferences: Option<Entity<super::preferences::PreferencesPanel>>,
    /// Latest update detected by the background check, if any.
    pub available_update: Option<super::updater::UpdateInfo>,
    /// When the unread notifications were last counted, and how many.
    pub unread: std::cell::Cell<(Option<std::time::Instant>, usize)>,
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
        // Once the workbench exists: the renderers follow their plugins'
        // state, plugins' notifications are shown, and background tasks run
        // at their intervals while the client runs.
        let plugin_tasks = cx.spawn_in(window, async move |this, cx| {
            let Ok((manager, notices)) = this.update(cx, |this, cx| {
                let manager = this.backend.plugins();
                let renderers = super::preview::Renderers::global(cx);
                renderers.bind_manager(&manager, cx);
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
                    let executor = cx.background_executor().clone();
                    let reply = manager.request(
                        &plugin,
                        "task.run",
                        serde_json::json!({ "task": task }),
                        Vec::new(),
                        super::plugins::TASK_LIMIT,
                        &executor,
                    );
                    let _ = super::plugins::wait(reply, executor).await;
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
        #[cfg(not(any(test, feature = "perf-harness")))]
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
            preferences: None,
            available_update: None,
            unread: Default::default(),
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
        let manager = backend.plugins();
        let renderers = super::preview::Renderers::global(cx);
        renderers.bind_manager(&manager, cx);
        let host: Option<crate::shared::plugins::Host> = Some(manager);
        Some(
            cx.new(|cx| {
                let renderers = std::sync::Arc::new(renderers);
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
        backend: &std::rc::Rc<Self>,
        cx: &mut App,
    ) -> Option<std::sync::Arc<dyn crate::shared::preview::BlockRenderer>> {
        let renderers = super::preview::Renderers::global(cx);
        renderers.bind_manager(&backend.plugins(), cx);
        Some(std::sync::Arc::new(renderers))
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
        save_bytes_dialog(&name, content, "attachments.saved", window, cx);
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

    fn retry_markdown_attachments(view: &AnyView, cx: &mut App) {
        if let Ok(preview) = view.clone().downcast::<Preview>() {
            preview.update(cx, |preview, cx| preview.retry_missing_attachments(cx));
        }
    }

    fn set_markdown_document(view: &AnyView, document: ItemId, cx: &mut App) {
        if let Ok(preview) = view.clone().downcast::<Preview>() {
            preview.update(cx, |preview, cx| preview.set_document(document, cx));
        }
    }

    /// Rendered editing draws blocks handled by any enabled renderer plugin
    /// (`contributes.renderers`) and attached images.
    fn renders_block(source: &str) -> bool {
        crate::shared::preview::fenced_language(source)
            .is_some_and(|language| super::preview::is_rendered_language(&language))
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
        workbench.shared_document_commands(cx)
    }

    fn document_menu(
        this: &WeakEntity<Workbench>,
        menu: PopupMenu,
        _: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        Workbench::shared_document_menu(this, menu, cx, Workbench::attach_file)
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

    fn git_sync_host(
        &self,
        workspace: crate::shared::model::ItemId,
    ) -> Option<Box<dyn refmd_git_sync::Host>> {
        Some(Backend::git_sync_host(self, workspace))
    }

    /// Saves a file a plugin exported where the user chooses.
    fn save_file(
        _: &mut Workbench,
        name: String,
        content: Vec<u8>,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        save_bytes_dialog(&name, content, "plugins.exported", window, cx);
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
        workbench.shared_place_view(cx)
    }

    fn workspace_pages(
        workbench: &mut Workbench,
        workspace: ItemId,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) -> Vec<crate::shared::settings_view::SettingsPage> {
        workbench.shared_workspace_pages(workspace, window, cx)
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

    fn ribbon_actions(workbench: &Workbench, cx: &mut Context<Workbench>) -> Vec<AnyElement> {
        workbench.shared_ribbon_actions(cx)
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
        let initial_update = workbench.extra.available_update.clone();
        let updater = cx.new(|cx| super::updater::UpdaterPanel::new(initial_update, cx));
        let mut pages = vec![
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
        ];
        if let Some(plugins) = workbench.plugins_entity(window, cx) {
            pages.push(
                SettingsPage::view(
                    "plugins",
                    gpui_kit::component::Icon::new(Lucide::Puzzle),
                    tr("plugins.personal_title"),
                    plugins,
                )
                .protected(),
            );
        }
        pages.push(SettingsPage::view(
            "updates",
            gpui_kit::component::Icon::new(Lucide::Download),
            tr("updater.title"),
            updater,
        ));
        pages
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
        workbench.shared_install_shared_plugin(url, hash, window, cx);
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

    fn workspace_tags(
        workbench: &Workbench,
        workspace: ItemId,
    ) -> crate::shared::backend::Reply<Vec<String>> {
        crate::shared::tags::References::workspace_tags(workbench.backend.as_ref(), workspace)
    }

    fn workspace_graph(
        workbench: &Workbench,
        workspace: ItemId,
    ) -> crate::shared::backend::Reply<crate::shared::graph::WorkspaceGraphData> {
        let result = workbench
            .backend
            .engine()
            .workspace_graph(workspace.into())
            .map(|graph| crate::shared::graph::WorkspaceGraphData {
                nodes: graph
                    .nodes
                    .into_iter()
                    .map(|n| crate::shared::graph::GraphNodeItem {
                        resource: n.resource.into(),
                        title: n.title,
                        tags: n.tags,
                    })
                    .collect(),
                edges: graph
                    .edges
                    .into_iter()
                    .map(|(a, b)| (a.into(), b.into()))
                    .collect(),
            })
            .map_err(|error| error.to_string());
        Box::pin(futures::future::ready(result))
    }

    fn changed(
        workbench: &mut Workbench,
        event: &BackendEvent,
        _: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        workbench.refresh_panels_on_change(event, false, cx);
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

/// Prompts for a destination path and writes `content` on a background
/// executor so disk I/O never stalls the UI thread.
fn save_bytes_dialog(
    name: &str,
    content: Vec<u8>,
    saved_key: &'static str,
    window: &mut Window,
    cx: &mut Context<Workbench>,
) {
    let path = cx.prompt_for_new_path(&dirs_home(), Some(name));
    let bg = cx.background_executor().clone();
    cx.spawn_in(window, async move |_, cx| {
        let Ok(Ok(Some(path))) = path.await else {
            return;
        };
        let write_path = path.clone();
        let result = bg
            .spawn(async move { std::fs::write(&write_path, &content) })
            .await;
        cx.update(|window, cx| {
            let message = match result {
                Ok(()) => tr_with(saved_key, &[("name", &path.display().to_string())]),
                Err(error) => tr_with("plugins.save_failed", &[("error", &error.to_string())]),
            };
            crate::shared::workbench::notify(window, message, cx);
        })
        .ok();
    })
    .detach();
}
