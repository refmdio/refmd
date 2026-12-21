//! Attachment URL parsing, image decoding/sizing, and inline attached-image
//! rendering for [`super::Preview`].

use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::text::markdown_ast;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::*;

use super::lightbox::open_image_lightbox;
use super::{AttachedImages, Rendered};
use crate::i18n::{tr, tr_with};
use crate::shared::model::ItemId;

/// Maximum width in CSS pixels that an embedded image fills inside the
/// readable column (`44rem` minus horizontal padding), before responsive
/// `max_w_full()` clamps it further on narrow windows.
const EMBEDDED_IMAGE_MAX_WIDTH: f32 = 640.;

/// The language of a fenced block given as its Markdown, if it is one.
pub fn fenced_language(source: &str) -> Option<String> {
    let first = source.lines().next().unwrap_or("").trim_start();
    (first.starts_with("```") || first.starts_with("~~~")).then(|| {
        first
            .trim_start_matches(['`', '~'])
            .trim()
            .to_ascii_lowercase()
    })
}

/// Whether a block of Markdown embeds an attachment (`![...](./attachments/...)`),
/// which rendered editing draws as the preview does.
pub fn embeds_attachment(source: &str) -> bool {
    source.contains("![")
        && (source.contains("](./attachments/") || source.contains("](attachments/"))
}

/// The normalized attachment map key (`attachments/<name>`) for a relative
/// attachment URL (`./attachments/<name>` or `attachments/<name>`).
pub fn attachment_key(url: &str) -> Option<&str> {
    let trimmed = url.trim().split(['#', '?']).next()?;
    let key = trimmed.strip_prefix("./").unwrap_or(trimmed);
    let rest = key.strip_prefix("attachments/")?;
    if rest.is_empty() || rest.contains('/') || rest.contains('\\') || rest == ".." || rest == "." {
        return None;
    }
    Some(key)
}

/// Parses `#page=N&height=H` fragment parameters from an attachment embed URL.
pub fn parse_embed_fragment(url: &str) -> (Option<String>, Option<u32>) {
    let Some((_, raw)) = url.trim().split_once('#') else {
        return (None, None);
    };
    let frag = raw.trim();
    if frag.is_empty() {
        return (None, None);
    }
    let mut height = None;
    for pair in frag.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k.eq_ignore_ascii_case("height")
            && let Ok(n) = v.trim().parse::<u32>()
            && (160..=1600).contains(&n)
        {
            height = Some(n);
        }
    }
    (Some(frag.to_owned()), height)
}

/// Resolves a relative attachment URL (`./attachments/<name>`) against the
/// document's attachment map.
#[cfg(test)]
pub fn resolve_attachment(
    url: &str,
    attachments: &std::collections::BTreeMap<String, ItemId>,
) -> Option<ItemId> {
    let key = attachment_key(url)?;
    attachments.get(key).copied()
}

/// The link that embeds an attachment in Markdown using its relative path
/// (`./attachments/<name>`): an image for image files, a link otherwise.
pub fn attachment_link(name: &str, relative_path: &str) -> String {
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase());
    let image = matches!(
        extension.as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "svg")
    );
    let name = if name.is_empty() { "attachment" } else { name }.replace(['[', ']'], "");
    let prefix = if image { "!" } else { "" };
    format!("{prefix}[{name}]({relative_path})")
}

/// The image format of a file's contents, from its first bytes.
pub fn image_format(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.starts_with(b"\x89PNG") {
        Some(ImageFormat::Png)
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        Some(ImageFormat::Jpeg)
    } else if bytes.starts_with(b"GIF8") {
        Some(ImageFormat::Gif)
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(ImageFormat::Webp)
    } else {
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]).to_ascii_lowercase();
        head.contains("<svg").then_some(ImageFormat::Svg)
    }
}

/// An attached image as the preview draws it: SVG sanitized, and raster
/// images at their own size, up to the render width, only when their header
/// shows a size small enough to decode.
pub fn attached_image(data: Vec<u8>) -> Rendered {
    match image_format(&data) {
        Some(ImageFormat::Svg) => Rendered::from_svg(&String::from_utf8_lossy(&data)),
        Some(_) => match crate::shared::links::raster_image(data) {
            Some(image) => Rendered::Image(image, 0., 0.),
            None => Rendered::Failed(tr("preview.image_too_large").to_string()),
        },
        None => Rendered::Failed(tr("preview.not_an_image").to_string()),
    }
}

/// An image a document embeds from an attachment.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct EmbeddedImage {
    attachment: ItemId,
    name: String,
    pub(super) alt: String,
    width: Option<u32>,
    height: Option<u32>,
}

impl EmbeddedImage {
    pub(super) fn from_markdown(attachment: ItemId, name: &str, raw_alt: &str) -> Self {
        let (alt, width, height) = refmd_markdown::references::split_alt_size(raw_alt);
        Self {
            attachment,
            name: name.to_owned(),
            alt,
            width,
            height,
        }
    }

    fn download_name(&self) -> String {
        if !self.name.trim().is_empty() {
            self.name.clone()
        } else if !self.alt.trim().is_empty() {
            self.alt.clone()
        } else {
            tr("attachments.unnamed").to_string()
        }
    }
}

/// Computes the rendered `(width, height)` for an image of natural dimensions
/// `(natural_w, natural_h)`, respecting optional `|WIDTH` / `|WIDTHxHEIGHT`
/// overrides while clamping to `max_w` with aspect ratio preserved.
pub(super) fn fit_image_size(
    natural_w: f32,
    natural_h: f32,
    max_w: f32,
    requested_w: Option<u32>,
    requested_h: Option<u32>,
) -> (f32, f32) {
    let aspect = if natural_w > 0. && natural_h > 0. {
        natural_h / natural_w
    } else {
        1.
    };
    let (w, h) = match (requested_w, requested_h) {
        (Some(rw), Some(rh)) => (rw as f32, rh as f32),
        (Some(rw), None) => {
            let w = rw as f32;
            (w, w * aspect)
        }
        (None, Some(rh)) => {
            let h = rh as f32;
            (h / aspect, h)
        }
        (None, None) => (natural_w, natural_h),
    };
    if w > max_w && max_w > 0. {
        let scale = max_w / w;
        (max_w, h * scale)
    } else {
        (w, h)
    }
}

/// A part of a paragraph that has attached images among its text: a run of
/// its Markdown, or an image, drawn below the text before it.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum ParagraphPart {
    Text(String),
    Image(EmbeddedImage),
}

/// The parts of a paragraph, given its children and source, if it embeds an
/// attached image along with other content; `None` for a paragraph without
/// one, or with only one image, which is drawn as an image on its own.
/// `start` is the paragraph's offset in the source its children's positions
/// count from.
pub(super) fn paragraph_parts(
    children: &[markdown_ast::Node],
    source: &str,
    start: usize,
    attachments: &std::collections::BTreeMap<String, ItemId>,
) -> Option<Vec<ParagraphPart>> {
    let mut parts = Vec::new();
    let mut from = 0;
    let mut images = 0;
    for child in children {
        let markdown_ast::Node::Image(image) = child else {
            continue;
        };
        let Some(key) = attachment_key(&image.url) else {
            continue;
        };
        let Some(&attachment) = attachments.get(key) else {
            continue;
        };
        let key_name = key.strip_prefix("attachments/").unwrap_or(key);
        let position = child.position()?;
        let (begin, end) = (
            position.start.offset.checked_sub(start)?,
            position.end.offset.checked_sub(start)?,
        );
        let text = source.get(from..begin)?.trim();
        if !text.is_empty() {
            parts.push(ParagraphPart::Text(text.to_owned()));
        }
        parts.push(ParagraphPart::Image(EmbeddedImage::from_markdown(
            attachment, key_name, &image.alt,
        )));
        images += 1;
        from = end;
    }
    let rest = source.get(from..)?.trim();
    if !rest.is_empty() {
        parts.push(ParagraphPart::Text(rest.to_owned()));
    }
    (images > 0 && parts.len() > 1).then_some(parts)
}

/// An attached image as the preview draws it, or its state while it loads or
/// after it failed.
fn draw_image(
    images: &Option<Arc<dyn AttachedImages>>,
    embedded: &EmbeddedImage,
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    match images
        .as_ref()
        .map(|images| images.get(embedded.attachment))
    {
        Some(Rendered::Image(image, width, height)) if width > 0. => {
            let (w, h) = fit_image_size(
                width,
                height,
                EMBEDDED_IMAGE_MAX_WIDTH,
                embedded.width,
                embedded.height,
            );
            img(image)
                .w(px(w))
                .h(px(h))
                .max_w_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        }
        Some(Rendered::Image(image, _, _)) => {
            let mut el = img(image)
                .max_w(px(EMBEDDED_IMAGE_MAX_WIDTH))
                .max_w_full()
                .object_fit(ObjectFit::Contain);
            if let Some(w) = embedded.width {
                el = el.w(px((w as f32).min(EMBEDDED_IMAGE_MAX_WIDTH)));
            }
            if let Some(h) = embedded.height {
                el = el.h(px(h as f32));
            }
            el.into_any_element()
        }
        Some(Rendered::Pending) => {
            Label::new(tr_with("preview.loading", &[("name", &embedded.alt)]))
                .text_sm()
                .text_color(muted)
                .into_any_element()
        }
        Some(Rendered::Failed(error)) => Label::new(tr_with(
            "preview.show_failed",
            &[("name", &embedded.alt), ("error", &error.to_string())],
        ))
        .text_sm()
        .text_color(cx.theme().danger)
        .into_any_element(),
        Some(Rendered::View { .. }) | None => div().into_any_element(),
    }
}

/// Draws an attached image alongside a quiet preview/expand trigger and a
/// download button so attached images can always be inspected at full size and
/// saved in Live Preview, Preview, and active edit views.
pub(super) fn draw_attached_image(
    images: &Option<Arc<dyn AttachedImages>>,
    workspace: Option<ItemId>,
    embedded: &EmbeddedImage,
    key: u64,
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let file_name = embedded.download_name();
    let caption = if !embedded.alt.is_empty() {
        embedded.alt.clone()
    } else {
        file_name.clone()
    };
    let attachment = embedded.attachment;
    let save_label = tr("attachments.save_as");
    let download_name = file_name.clone();
    let loaded_image = match images.as_ref().map(|imgs| imgs.get(embedded.attachment)) {
        Some(Rendered::Image(image, width, height)) => Some((image, width, height)),
        _ => None,
    };

    let image_el: AnyElement = if let Some((image, width, height)) = loaded_image.clone() {
        let lb_title = caption.clone();
        let lb_download = Some((workspace, attachment, file_name.clone()));
        div()
            .id(ElementId::NamedInteger("attached-image-open".into(), key))
            .test_support()
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                open_image_lightbox(
                    image.clone(),
                    (width > 0.0 && height > 0.0).then_some((width, height)),
                    lb_title.clone(),
                    lb_download.clone(),
                    window,
                    cx,
                );
            })
            .child(draw_image(images, embedded, cx))
            .into_any_element()
    } else {
        draw_image(images, embedded, cx)
    };

    let expand_btn = loaded_image.map(|(image, width, height)| {
        let lb_title = caption.clone();
        let lb_download = Some((workspace, attachment, file_name.clone()));
        div()
            .flex_shrink_0()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                Button::new(ElementId::NamedInteger("attached-image-expand".into(), key))
                    .xsmall()
                    .ghost()
                    .icon(gpui_kit::assets::IconName::Maximize2)
                    .accessibility_label(tr("command.zoom_in"))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        open_image_lightbox(
                            image.clone(),
                            (width > 0.0 && height > 0.0).then_some((width, height)),
                            lb_title.clone(),
                            lb_download.clone(),
                            window,
                            cx,
                        );
                    }),
            )
    });

    let download_btn = div()
        .flex_shrink_0()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            Button::new(ElementId::NamedInteger(
                "attached-image-download".into(),
                key,
            ))
            .xsmall()
            .ghost()
            .icon(gpui_kit::assets::IconName::Download)
            .label(save_label.clone())
            .accessibility_label(format!("{save_label} {file_name}"))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                crate::shared::attachments::activate(
                    workspace,
                    attachment,
                    Some(download_name.clone()),
                    crate::shared::attachments::Request::Save,
                    window,
                    cx,
                );
            }),
        );

    v_flex()
        .gap_1()
        .max_w_full()
        .child(image_el)
        .child(
            h_flex()
                .gap_1()
                .items_center()
                .max_w(px(EMBEDDED_IMAGE_MAX_WIDTH))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(muted)
                        .child(caption),
                )
                .children(expand_btn)
                .child(download_btn),
        )
        .into_any_element()
}
