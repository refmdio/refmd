//! `Render` implementation and custom Markdown block parsers/renderers for
//! [`super::Preview`].

use std::collections::BTreeMap;
use std::sync::Arc;

use gpui_kit::component::label::Label;
use gpui_kit::component::text::{MarkdownNode, TextView, markdown_ast};
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::attachments::{
    EmbeddedImage, ParagraphPart, attachment_key, draw_attached_image, paragraph_parts,
    parse_embed_fragment,
};
use super::{
    AttachedImages, Block, BlockRenderer, EmbeddedViewer, FILE_NODE, IMAGE_NODE, MIXED_NODE, NODE,
    Preview, Rendered, Scrolled, VIEWER_NODE,
};
use crate::i18n::{tr, tr_with};
use crate::shared::model::ItemId;
use crate::shared::theme_parts::{PartName, Themed as _, content_chain, within};

fn parse_paragraph_image(
    image: &markdown_ast::Image,
    attachments: &BTreeMap<String, ItemId>,
    enabled_plugins: &[crate::shared::plugins::PluginInfo],
    workspace: Option<ItemId>,
    document: Option<ItemId>,
) -> Option<MarkdownNode> {
    let key = attachment_key(&image.url)?;
    let attachment = attachments.get(key).copied()?;
    let key_name = key.strip_prefix("attachments/").unwrap_or(key);
    if crate::shared::attachments::AttachmentKind::of(key_name, None)
        == crate::shared::attachments::AttachmentKind::Image
    {
        let embedded = EmbeddedImage::from_markdown(attachment, key_name, &image.alt);
        let label = if embedded.alt.is_empty() {
            tr("preview.attached_image").to_string()
        } else {
            embedded.alt.clone()
        };
        return Some(
            MarkdownNode::new(IMAGE_NODE, embedded)
                .text(image.alt.clone())
                .accessibility_label(label),
        );
    }
    let label = if image.alt.trim().is_empty() {
        key_name.to_owned()
    } else {
        image.alt.trim().to_owned()
    };
    let media = crate::shared::attachments::media_type(key_name);
    if let (Some(viewer), Some(workspace), Some(document)) = (
        crate::shared::plugins::viewer_for(enabled_plugins, media),
        workspace,
        document,
    ) {
        let doc_id = crate::shared::plugins::document_id(workspace, document);
        let att_id = format!(
            "{}.{}.{}",
            workspace.encode(),
            document.encode(),
            attachment.encode()
        );
        let (fragment, height) = parse_embed_fragment(&image.url);
        return Some(
            MarkdownNode::new(
                VIEWER_NODE,
                EmbeddedViewer {
                    plugin: viewer.plugin,
                    view: viewer.id,
                    document: doc_id,
                    attachment: att_id,
                    fragment,
                    height,
                },
            )
            .text(label.clone())
            .accessibility_label(label),
        );
    }
    let card_name = if crate::shared::attachments::media_type(&label) == "application/octet-stream"
        && media != "application/octet-stream"
    {
        key_name.to_owned()
    } else {
        label.clone()
    };
    Some(
        MarkdownNode::new(
            FILE_NODE,
            crate::shared::attachments::EmbeddedFile {
                attachment,
                name: card_name,
            },
        )
        .text(label.clone())
        .accessibility_label(label),
    )
}

fn parse_markdown_block(
    node: &markdown_ast::Node,
    node_source: Option<&str>,
    parser: &Arc<dyn BlockRenderer>,
    attachments: &BTreeMap<String, ItemId>,
    enabled_plugins: &[crate::shared::plugins::PluginInfo],
    workspace: Option<ItemId>,
    document: Option<ItemId>,
) -> Option<MarkdownNode> {
    match node {
        markdown_ast::Node::Paragraph(paragraph) => match paragraph.children.as_slice() {
            [markdown_ast::Node::Image(image)] => {
                parse_paragraph_image(image, attachments, enabled_plugins, workspace, document)
            }
            // Images among other text are drawn too, each below the text
            // before it.
            children => {
                let source = node_source?;
                let start = node.position()?.start.offset;
                let parts = paragraph_parts(children, source, start, attachments)?;
                Some(
                    MarkdownNode::new(MIXED_NODE, parts)
                        .text(source.to_owned())
                        .markdown(source.to_owned()),
                )
            }
        },
        markdown_ast::Node::Code(code) => {
            let language = code.lang.as_deref()?.to_ascii_lowercase();
            if !parser.renders(&language) {
                return None;
            }
            Some(
                MarkdownNode::new(
                    NODE,
                    Block {
                        language: language.clone(),
                        source: code.value.clone(),
                    },
                )
                .text(code.value.clone())
                .accessibility_label(format!("{language} diagram")),
            )
        }
        _ => None,
    }
}

fn render_mixed_paragraph(
    parts: &[ParagraphPart],
    key: usize,
    images: &Option<Arc<dyn AttachedImages>>,
    workspace: Option<ItemId>,
    renderer: &Arc<dyn BlockRenderer>,
    cx: &App,
) -> AnyElement {
    let image_part = within(&content_chain("preview"), PartName::new("image"));
    v_flex()
        .gap_2()
        .children(parts.iter().enumerate().map(|(index, part)| {
            match part {
                ParagraphPart::Text(text) => {
                    crate::shared::links::guard(crate::shared::late_fonts::markdown(
                        ElementId::NamedInteger("paragraph-text".into(), (key * 64 + index) as u64),
                        text.clone(),
                        cx,
                    ))
                    .markdown_extensions(
                        crate::shared::rendered_markdown::refmd_markdown_extensions_with(
                            crate::shared::rendered_markdown::RefmdMarkdownOptions {
                                block_renderer: Some(renderer.clone()),
                                render_math_blocks: false,
                                ..Default::default()
                            },
                        ),
                    )
                    .selectable(true)
                    .into_any_element()
                }
                ParagraphPart::Image(embedded) => {
                    let img_key = (key * 64 + index) as u64;
                    div()
                        .id(ElementId::NamedInteger("paragraph-image".into(), img_key))
                        .themed(&image_part, cx)
                        .role(Role::Image)
                        .test_support()
                        .aria_label(if embedded.alt.is_empty() {
                            tr("preview.attached_image").to_string()
                        } else {
                            embedded.alt.clone()
                        })
                        .child(draw_attached_image(
                            images, workspace, embedded, img_key, cx,
                        ))
                        .into_any_element()
                }
            }
        }))
        .into_any_element()
}

fn render_viewer_block(
    embedded: &EmbeddedViewer,
    preview_entity: &WeakEntity<Preview>,
    cx: &mut App,
) -> AnyElement {
    let entity = preview_entity
        .update(cx, |this, cx| this.attachment_viewer_view(embedded, cx))
        .ok()
        .flatten();
    match entity {
        Some(entity) => {
            let mut wrap = div().w_full().my_2();
            if let Some(height) = embedded.height {
                wrap = wrap.max_h(px(height as f32 + 39.)).overflow_hidden();
            }
            wrap.child(entity).into_any_element()
        }
        None => div().into_any_element(),
    }
}

fn render_plugin_block(
    block: &Block,
    renderer: &Arc<dyn BlockRenderer>,
    theme: &str,
    preview_entity: &WeakEntity<Preview>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let formula = matches!(block.language.as_str(), "math" | "latex" | "tex" | "katex");
    let part = within(
        &content_chain("preview"),
        PartName::new(if formula { "formula" } else { "diagram" }),
    );
    let drawn = match renderer.get(&block.language, &block.source, theme) {
        Rendered::Image(image, width, height) => {
            img(image).w(px(width)).h(px(height)).into_any_element()
        }
        Rendered::View {
            plugin,
            view,
            answer,
        } => {
            let entity = preview_entity
                .update(cx, |this, cx| {
                    this.block_view(&plugin, &view, &block.source, &answer, window, cx)
                })
                .ok()
                .flatten();
            match entity {
                Some(entity) => div().w_full().child(entity).into_any_element(),
                None => div().into_any_element(),
            }
        }
        Rendered::Pending => Label::new(tr("preview.rendering"))
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .into_any_element(),
        Rendered::Failed(error) => v_flex()
            .p_2()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .gap_1()
            .child(
                Label::new(tr_with(
                    "preview.render_failed",
                    &[("language", &block.language)],
                ))
                .text_sm()
                .text_color(cx.theme().danger),
            )
            .child(
                Label::new(error)
                    .text_xs()
                    .text_color(cx.theme().muted_foreground),
            )
            .into_any_element(),
    };
    div().themed(&part, cx).child(drawn).into_any_element()
}

impl Preview {
    fn schedule_poll_if_needed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.poll(cx);
        if self._poll.is_none() {
            cx.defer_in(window, |this, _, cx| this.check_poll(cx));
        }
    }

    fn build_markdown_view(
        &mut self,
        state: &Entity<gpui_kit::component::text::TextViewState>,
        cx: &mut Context<Self>,
    ) -> TextView {
        let scroll = self.scroll.clone();
        let renderer = self.renderer.clone();
        let mixed_renderer = self.renderer.clone();
        let parser = self.renderer.clone();
        let images = self.images.clone();
        if let Some(images) = &images {
            images.watch(cx.entity_id());
        }
        let mixed_images = self.images.clone();
        let files = self.files.clone();
        // Blocks are drawn with the theme in use, and again when it changes.
        let theme: Arc<str> = crate::shared::plugins::view_theme(cx).to_string().into();
        let attachments_for_parser = self.attachments.clone();
        let enabled_plugins = self
            .plugin_host
            .as_ref()
            .map(|host| crate::shared::plugins::enabled(host.as_ref()))
            .unwrap_or_default();
        let workspace_for_parser = self.files.as_ref().map(|files| files.workspace());
        let document_for_parser = self.document;
        let image_workspace = workspace_for_parser;
        let mixed_image_workspace = image_workspace;
        let preview_entity = cx.entity().downgrade();
        let preview_entity_viewer = cx.entity().downgrade();

        crate::shared::theme_parts::text_view(
            crate::shared::links::guard(TextView::new(state)),
            &content_chain("preview"),
            cx,
        )
        .selectable(true)
        .code_block_actions(|block, _, _| {
            let code = block.code();
            let key = block.span.as_ref().map_or(0, |s| s.start as u64);
            div()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    gpui_kit::component::clipboard::Clipboard::new(ElementId::NamedInteger(
                        "preview-code-copy".into(),
                        key,
                    ))
                    .value(code)
                    .accessibility_label(tr("common.copy")),
                )
        })
        // A revealed range scrolls the page until it shows, a third of the
        // way down.
        .on_reveal(move |bounds, _, _| {
            let viewport = scroll.bounds();
            let target = viewport.top() + viewport.size.height / 3.;
            let offset = scroll.offset();
            let y = (offset.y - (bounds.top() - target)).min(px(0.));
            scroll.set_offset(point(offset.x, y.max(-scroll.max_offset().y)));
        })
        .markdown_extensions(
            crate::shared::rendered_markdown::refmd_markdown_extensions_with(
                crate::shared::rendered_markdown::RefmdMarkdownOptions {
                    block_renderer: Some(self.renderer.clone()),
                    render_math_blocks: false,
                    ..Default::default()
                },
            ),
        )
        .markdown_block_parser(move |node, context| {
            parse_markdown_block(
                node,
                context.node_source(node),
                &parser,
                &attachments_for_parser,
                &enabled_plugins,
                workspace_for_parser,
                document_for_parser,
            )
        })
        .markdown_block_renderer(IMAGE_NODE, move |node, _, cx| {
            let Some(embedded) = node.data::<EmbeddedImage>() else {
                return div().into_any_element();
            };
            let part = within(&content_chain("preview"), PartName::new("image"));
            let key = node.source_range().map_or(0, |range| range.start as u64);
            let image = draw_attached_image(&images, image_workspace, embedded, key, cx);
            div().themed(&part, cx).child(image).into_any_element()
        })
        .markdown_block_renderer(FILE_NODE, move |node, _, cx| {
            let Some(file) = node.data::<crate::shared::attachments::EmbeddedFile>() else {
                return div().into_any_element();
            };
            let key = node.source_range().map_or(0, |range| range.start);
            crate::shared::attachments::file_card(&files, file, key, cx)
        })
        .markdown_block_renderer(MIXED_NODE, move |node, _, cx| {
            let Some(parts) = node.data::<Vec<ParagraphPart>>() else {
                return div().into_any_element();
            };
            let key = node.source_range().map_or(0, |range| range.start);
            render_mixed_paragraph(
                parts,
                key,
                &mixed_images,
                mixed_image_workspace,
                &mixed_renderer,
                cx,
            )
        })
        .markdown_block_renderer(VIEWER_NODE, move |node, _, cx| {
            let Some(embedded) = node.data::<EmbeddedViewer>() else {
                return div().into_any_element();
            };
            render_viewer_block(embedded, &preview_entity_viewer, cx)
        })
        .markdown_block_renderer(NODE, move |node, window, cx| {
            let Some(block) = node.data::<Block>() else {
                return div().into_any_element();
            };
            render_plugin_block(block, &renderer, &theme, &preview_entity, window, cx)
        })
    }
}

impl Render for Preview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.text_state(cx);
        self.place_marks(&state, cx);
        let view = self.build_markdown_view(&state, cx);
        // One view for the whole document, so that a selection can cross
        // blocks; rules reach the parts the Markdown view offers places for
        // (themes section 5).
        if self.inline {
            self.schedule_poll_if_needed(window, cx);
            return div()
                .id("preview-content")
                .test_support()
                .w_full()
                .themed(&content_chain("preview"), cx)
                .child(view)
                .into_any_element();
        }
        // The text in a column of a readable width, in the middle of the
        // pane, which scrolls at its edge.
        let element = div()
            .id("preview")
            .test_support()
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            // Once the page has moved, after the event, it says so.
            .on_scroll(cx.listener(|_, _, window, cx| {
                cx.defer_in(window, |_, _, cx| cx.emit(Scrolled));
            }))
            .flex()
            .flex_col()
            .items_center()
            .themed(&crate::shared::theme_parts::editor_chain("preview"), cx)
            .child(
                div()
                    .id("preview-content")
                    .test_support()
                    .w_full()
                    .max_w(rems(crate::shared::panes::READABLE_WITH_MARGINS))
                    .when(window.viewport_size().width < px(640.), |this| {
                        this.px_6().pt_2()
                    })
                    .when(window.viewport_size().width >= px(640.), |this| this.px_8())
                    .pb_8()
                    .themed(&content_chain("preview"), cx)
                    .children(crate::shared::properties::render(&self.text, false, cx))
                    .child(view),
            );
        self.schedule_poll_if_needed(window, cx);
        element.into_any_element()
    }
}
