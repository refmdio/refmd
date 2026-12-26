//! [`Hooks`] implementation for [`WebBackend`].

use std::rc::Rc;

use gpui_kit::SharedString;

#[cfg(target_arch = "wasm32")]
use crate::shared::Reply;
use crate::shared::workbench::{Hooks, Workbench};
use crate::shared::{Backend, BackendEvent, ItemId};

use super::{RENDERED, Transport, WebBackend, attachments, palette, panels, transfer};

impl<T: Transport> Hooks for WebBackend<T> {
    fn prepare_document_fonts(&self, _text: &str, _cx: &mut gpui_kit::App) {
        #[cfg(target_arch = "wasm32")]
        crate::web::fonts::prefetch(_text, _cx);
    }

    fn apply_synced_language(&self, choice: Option<crate::i18n::Language>, cx: &mut gpui_kit::App) {
        if let Some(store) = self.language.get() {
            (store.apply_synced)(choice, cx);
        } else {
            #[cfg(not(target_arch = "wasm32"))]
            let system = crate::i18n::system_language();
            #[cfg(target_arch = "wasm32")]
            let system: Option<String> = None;
            crate::i18n::apply(choice, system.as_deref());
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn start_nvim(
        &self,
        config: crate::shared::nvim::NvimConfig,
    ) -> Reply<Rc<dyn crate::shared::nvim::NvimRuntime>> {
        let result = crate::web::nvim::WebNvim::start(config)
            .map(|nvim| Rc::new(nvim) as Rc<dyn crate::shared::nvim::NvimRuntime>);
        Box::pin(futures::future::ready(result))
    }

    #[cfg(target_arch = "wasm32")]
    fn git_sync_host(&self, workspace: ItemId) -> Option<Box<dyn refmd_git_sync::Host>> {
        let transport = crate::web::git_sync::WebGitTransport::new(
            self.transport.clone(),
            workspace,
            self.git_relay.clone(),
        );
        Some(Box::new(crate::shared::git_sync::AppGitHost(transport)))
    }

    /// Offers a file a plugin exported as a download.
    fn save_file(
        _: &mut Workbench<Self>,
        name: String,
        content: Vec<u8>,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) {
        let message = match attachments::save(&name, &content) {
            Ok(()) => crate::i18n::tr_with("plugins.exported", &[("name", &name)]),
            Err(error) => crate::i18n::tr_with("plugins.save_failed", &[("error", &error)]),
        };
        crate::shared::workbench::notify(window, message, cx);
    }

    fn open_file(
        _: &mut Workbench<Self>,
        extensions: Vec<String>,
        _: &mut gpui_kit::Window,
        _: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> crate::shared::plugins::ui::FileReply {
        transfer::picker::start_pick_file(&extensions)
    }

    fn notify_scratch_saved(&self) {
        #[cfg(target_arch = "wasm32")]
        crate::web::browser::notify_scratch_saved();
    }

    /// The preview, with the blocks the renderer plugins draw.
    fn markdown_view(
        backend: &Rc<Self>,
        text: SharedString,
        workspace: ItemId,
        _window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::App,
    ) -> Option<gpui_kit::AnyView> {
        use gpui_kit::AppContext as _;
        let renderer = backend
            .renderer
            .borrow()
            .clone()
            .unwrap_or_else(|| std::sync::Arc::new(crate::shared::preview::NoRenderer));
        let images = backend.images_of(workspace, cx);
        let files = crate::shared::attachments::AttachedFiles::new(
            Rc::new(attachments::WebAttachments::new(backend)),
            workspace,
            cx,
        );
        let host = backend.plugin_host();
        Some(
            cx.new(|cx| {
                crate::shared::preview::Preview::new(text, renderer, cx)
                    .with_images(images)
                    .with_files(files, cx)
                    .with_plugin_host(host)
            })
            .into(),
        )
    }

    fn attachment_source(
        backend: &Rc<Self>,
    ) -> Option<Rc<dyn crate::shared::attachments::AttachmentSource>> {
        Some(Rc::new(attachments::WebAttachments::new(backend)))
    }

    fn block_renderer(
        backend: &Rc<Self>,
        _cx: &mut gpui_kit::App,
    ) -> Option<std::sync::Arc<dyn crate::shared::preview::BlockRenderer>> {
        backend.renderer.borrow().clone()
    }

    /// Offers an attachment as a download.
    fn save_attachment(
        _: &mut Workbench<Self>,
        name: String,
        content: Vec<u8>,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) {
        let message = match attachments::save(&name, &content) {
            Ok(()) => crate::i18n::tr_with("attachments.downloaded", &[("name", &name)]),
            Err(error) => crate::i18n::tr_with("plugins.save_failed", &[("error", &error)]),
        };
        crate::shared::workbench::notify(window, message, cx);
    }

    /// Opens an attachment in a new tab, or downloads it if the browser
    /// can't show it.
    fn open_attachment(
        _: &mut Workbench<Self>,
        name: String,
        content: Vec<u8>,
        _: &mut gpui_kit::Window,
        _: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> Result<(), String> {
        attachments::open(&name, &content)
    }

    fn set_markdown_attachments(
        view: &gpui_kit::AnyView,
        attachments: std::collections::BTreeMap<String, ItemId>,
        cx: &mut gpui_kit::App,
    ) {
        if let Ok(preview) = view.clone().downcast::<crate::shared::preview::Preview>() {
            preview.update(cx, |preview, cx| preview.set_attachments(attachments, cx));
        }
    }

    fn retry_markdown_attachments(view: &gpui_kit::AnyView, cx: &mut gpui_kit::App) {
        if let Ok(preview) = view.clone().downcast::<crate::shared::preview::Preview>() {
            preview.update(cx, |preview, cx| preview.retry_missing_attachments(cx));
        }
    }

    fn set_markdown_document(view: &gpui_kit::AnyView, document: ItemId, cx: &mut gpui_kit::App) {
        if let Ok(preview) = view.clone().downcast::<crate::shared::preview::Preview>() {
            preview.update(cx, |preview, cx| preview.set_document(document, cx));
        }
    }

    /// Rendered editing draws the blocks the renderer plugins draw, and
    /// attached images, as the preview does.
    fn renders_block(source: &str) -> bool {
        crate::shared::preview::fenced_language(source)
            .is_some_and(|language| RENDERED.with(|rendered| rendered.borrow().contains(&language)))
            || crate::shared::preview::embeds_attachment(source)
    }

    fn pdf_fallback_fonts(
        text: &str,
        cx: &mut gpui_kit::App,
    ) -> futures::future::LocalBoxFuture<'static, Vec<serde_json::Value>> {
        #[cfg(target_arch = "wasm32")]
        {
            use base64ct::{Base64, Encoding as _};
            let subsets_fut = crate::web::fonts::subset_faces_for_text(text, cx);
            Box::pin(async move {
                subsets_fut
                    .await
                    .into_iter()
                    .map(|(name, bytes)| {
                        serde_json::json!({
                            "name": name,
                            "content": Base64::encode_string(&bytes),
                        })
                    })
                    .collect()
            })
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = (text, cx);
            Box::pin(futures::future::ready(Vec::new()))
        }
    }

    type Extra = panels::WebPanels<T>;

    fn extra(
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> Self::Extra {
        panels::extra(window, cx)
    }

    /// The web client's own commands, which the command palette lists.
    fn palette_commands(
        workbench: &Workbench<Self>,
        cx: &gpui_kit::App,
    ) -> Vec<crate::shared::workbench::ClientCommand<Self>> {
        if workbench.is_guest() {
            return Vec::new();
        }
        palette::commands(workbench, cx)
    }

    fn status_actions(
        workbench: &Workbench<Self>,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> Vec<gpui_kit::AnyElement> {
        if workbench.is_guest() {
            return Vec::new();
        }
        panels::status_actions(workbench, cx)
    }

    fn ribbon_actions(
        workbench: &Workbench<Self>,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> Vec<gpui_kit::AnyElement> {
        if workbench.is_guest() {
            return Vec::new();
        }
        workbench.shared_ribbon_actions(cx)
    }

    fn document_commands(
        workbench: &Workbench<Self>,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> Vec<gpui_kit::AnyElement> {
        if workbench.is_guest() {
            return panels::guest_document_commands(workbench, cx);
        }
        workbench.shared_document_commands(cx)
    }

    fn install_shared_plugin(
        workbench: &mut Workbench<Self>,
        url: String,
        hash: String,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) {
        workbench.shared_install_shared_plugin(url, hash, window, cx);
    }

    fn plugin_admin(
        workbench: &mut Workbench<Self>,
        _: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> Option<std::rc::Rc<dyn crate::shared::plugins::panel::PluginAdmin>> {
        workbench.backend.plugin_admin()
    }

    fn workspace_tags(
        workbench: &Workbench<Self>,
        workspace: ItemId,
    ) -> crate::shared::backend::Reply<Vec<String>> {
        crate::shared::tags::References::workspace_tags(workbench.backend.as_ref(), workspace)
    }

    fn workspace_graph(
        workbench: &Workbench<Self>,
        workspace: ItemId,
    ) -> crate::shared::backend::Reply<crate::shared::graph::WorkspaceGraphData> {
        let call = workbench
            .backend
            .transport
            .call(refmd_web_api::Call::WorkspaceGraph {
                workspace: workspace.encode(),
            });
        Box::pin(async move {
            match call.await? {
                refmd_web_api::Reply::WorkspaceGraph { nodes, edges } => {
                    Ok(crate::shared::graph::WorkspaceGraphData {
                        nodes: nodes
                            .into_iter()
                            .filter_map(|n| {
                                Some(crate::shared::graph::GraphNodeItem {
                                    resource: ItemId::decode(&n.resource)?,
                                    title: n.title,
                                    tags: n.tags,
                                })
                            })
                            .collect(),
                        edges: edges
                            .into_iter()
                            .filter_map(|(a, b)| Some((ItemId::decode(&a)?, ItemId::decode(&b)?)))
                            .collect(),
                    })
                }
                _ => Ok(crate::shared::graph::WorkspaceGraphData::default()),
            }
        })
    }

    fn document_menu(
        this: &gpui_kit::WeakEntity<Workbench<Self>>,
        menu: gpui_kit::component::menu::PopupMenu,
        _: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<gpui_kit::component::menu::PopupMenu>,
    ) -> gpui_kit::component::menu::PopupMenu {
        if this
            .upgrade()
            .is_some_and(|workbench| workbench.read(cx).is_guest())
        {
            return menu;
        }
        Workbench::shared_document_menu(this, menu, cx, panels::attach_file)
    }

    fn prepare_side_views(
        workbench: &mut Workbench<Self>,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) {
        if workbench.is_guest() {
            return;
        }
        crate::shared::tags::side_details(workbench, window, cx);
    }

    fn folder_selected(
        workbench: &mut Workbench<Self>,
        folder: ItemId,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) {
        if workbench.is_guest() {
            return;
        }
        workbench.show_folder(folder, window, cx);
    }

    fn place_view(
        workbench: &Workbench<Self>,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> Option<gpui_kit::AnyElement> {
        if workbench.is_guest() {
            return None;
        }
        workbench.shared_place_view(cx)
    }

    fn workspace_pages(
        workbench: &mut Workbench<Self>,
        workspace: ItemId,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> Vec<crate::shared::settings_view::SettingsPage> {
        if workbench.is_guest() {
            return Vec::new();
        }
        workbench.shared_workspace_pages(workspace, window, cx)
    }

    fn sharing_view(
        workbench: &mut Workbench<Self>,
        document: (ItemId, ItemId),
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> Option<gpui_kit::AnyView> {
        if workbench.is_guest() {
            return None;
        }
        Some(workbench.sharing_entity(document, cx).into())
    }

    fn settings_pages(
        workbench: &mut Workbench<Self>,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> Vec<crate::shared::settings_view::SettingsPage> {
        if workbench.is_guest() {
            return Vec::new();
        }
        panels::settings_pages(workbench, window, cx)
    }

    fn changed(
        workbench: &mut Workbench<Self>,
        event: &BackendEvent,
        _: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) {
        if let BackendEvent::Changed {
            workspaces,
            documents,
            ..
        } = event
        {
            for workspace in workspaces {
                workbench.backend().invalidate_failed_images(*workspace);
            }
            for (workspace, _) in documents {
                workbench.backend().invalidate_failed_images(*workspace);
            }
        }
        if workbench.is_guest() {
            return;
        }
        workbench.refresh_panels_on_change(event, true, cx);
    }
}
