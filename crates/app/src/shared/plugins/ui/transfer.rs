//! Plugin document conversion, export, and import workflows.

use gpui_kit::*;

use crate::i18n::{count, tr, tr_with};
use crate::shared::plugins::{Processor, ProcessorKind, document_id, processing};
use crate::shared::workbench::{Hooks, Workbench};

impl<B: Hooks> Workbench<B> {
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
}
