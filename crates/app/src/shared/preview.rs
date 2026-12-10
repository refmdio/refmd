//! The preview of a document's text: Markdown with fenced blocks that
//! renderer plugins draw, such as ```mermaid and ```math (docs/plugins.md,
//! section 5.2), and images embedded from attachments. Each client provides
//! the renderings and the images: the desktop from Wasmtime and its engine,
//! the web client from its plugin workers. Plugin output is sanitized SVG.
//! The Markdown view may draw on other threads, so both are shared there.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::label::Label;
use gpui_kit::component::text::{
    MarkdownNode, RangeHighlight, TextView, TextViewState, markdown_ast,
};
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::*;
use refmd_plugins::sanitize::sanitize_svg;

use super::comments::Mark;
use super::model::ItemId;
use super::theme_parts::{PartName, Themed as _, content_chain, within};
use crate::i18n::{tr, tr_with};

/// The width that diagrams are rendered for.
pub const RENDER_WIDTH: u32 = 720;
/// How long a plugin may take to render one block.
pub const TIME_LIMIT: Duration = Duration::from_secs(5);
/// The name of the custom Markdown node of a rendered block.
const NODE: &str = "refmd-rendered-block";
/// The name of the custom Markdown node of an attached image.
const IMAGE_NODE: &str = "refmd-attached-image";
/// The name of the custom Markdown node of a paragraph that has attached
/// images among its text.
const MIXED_NODE: &str = "refmd-paragraph-with-images";
/// The name of the custom Markdown node of an attached file that isn't an
/// image, given as a link alone in its paragraph.
const FILE_NODE: &str = "refmd-attached-file";
/// The name of the custom Markdown node of a non-image attachment rendered
/// inline by an enabled plugin attachment viewer.
const VIEWER_NODE: &str = "refmd-attachment-viewer";

pub use crate::shared::plugins::view::svg_size;

/// A block or an image as the preview draws it.
#[derive(Clone)]
pub enum Rendered {
    Pending,
    /// The image and its size; a size of zero draws a raster image at its
    /// own size, up to the render width.
    Image(Arc<Image>, f32, f32),
    /// An interactive view returned by a code block renderer (section 6.3).
    View {
        plugin: String,
        view: String,
        answer: serde_json::Value,
    },
    Failed(String),
}

impl Rendered {
    /// A plugin's SVG, sanitized, or why it could not be drawn.
    pub fn from_svg(svg: &str) -> Self {
        match sanitize_svg(svg) {
            Ok(svg) => {
                let (width, height) = svg_size(&svg);
                Self::Image(
                    Arc::new(Image::from_bytes(ImageFormat::Svg, svg.into_bytes())),
                    width,
                    height,
                )
            }
            Err(error) => Self::Failed(error.to_string()),
        }
    }
}

/// The renderings of fenced blocks, which arrive while the preview shows.
pub trait BlockRenderer: Send + Sync + 'static {
    /// Whether blocks of `language` are rendered.
    fn renders(&self, language: &str) -> bool;
    /// The rendering of a block with a theme, the JSON text of
    /// [`crate::shared::plugins::view_theme`], starting it if needed.
    fn get(&self, language: &str, source: &str, theme: &str) -> Rendered;
    /// Increases whenever a rendering finishes.
    fn generation(&self) -> u64;
    /// Whether any rendering is still under way.
    fn busy(&self) -> bool;
}

/// The images a document embeds from its attachments.
pub trait AttachedImages: Send + Sync + 'static {
    /// The image of an attachment, starting to load it if needed.
    fn get(&self, attachment: ItemId) -> Rendered;
    /// Whether an image is ready to draw.
    fn ready(&self, attachment: ItemId) -> bool;
    /// Increases whenever an image finishes loading.
    fn generation(&self) -> u64;
    /// Whether any image is still loading.
    fn busy(&self) -> bool;
}

/// A renderer that renders nothing.
pub struct NoRenderer;

impl BlockRenderer for NoRenderer {
    fn renders(&self, _: &str) -> bool {
        false
    }
    fn get(&self, _: &str, _: &str, _: &str) -> Rendered {
        Rendered::Failed(tr("preview.no_renderer").to_string())
    }
    fn generation(&self) -> u64 {
        0
    }
    fn busy(&self) -> bool {
        false
    }
}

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

/// Maximum width in CSS pixels that an embedded image fills inside the
/// readable column (`44rem` minus horizontal padding), before responsive
/// `max_w_full()` clamps it further on narrow windows.
const EMBEDDED_IMAGE_MAX_WIDTH: f32 = 640.;

/// An image a document embeds from an attachment.
#[derive(Clone, Debug, PartialEq)]
struct EmbeddedImage {
    attachment: ItemId,
    alt: String,
    width: Option<u32>,
    height: Option<u32>,
}

impl EmbeddedImage {
    fn from_markdown(attachment: ItemId, raw_alt: &str) -> Self {
        let (alt, width, height) = refmd_markdown::references::split_alt_size(raw_alt);
        Self {
            attachment,
            alt,
            width,
            height,
        }
    }
}

/// Computes the rendered `(width, height)` for an image of natural dimensions
/// `(natural_w, natural_h)`, respecting optional `|WIDTH` / `|WIDTHxHEIGHT`
/// overrides while clamping to `max_w` with aspect ratio preserved.
fn fit_image_size(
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
enum ParagraphPart {
    Text(String),
    Image(EmbeddedImage),
}

/// The parts of a paragraph, given its children and source, if it embeds an
/// attached image along with other content; `None` for a paragraph without
/// one, or with only one image, which is drawn as an image on its own.
/// `start` is the paragraph's offset in the source its children's positions
/// count from.
fn paragraph_parts(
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
        let Some(attachment) = resolve_attachment(&image.url, attachments) else {
            continue;
        };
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
            attachment, &image.alt,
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

/// A fenced block that a renderer draws.
#[derive(Clone, Debug)]
struct Block {
    language: String,
    source: String,
}

/// A non-image attachment rendered inline by an enabled plugin attachment viewer.
#[derive(Clone, Debug)]
struct EmbeddedViewer {
    plugin: String,
    view: String,
    document: String,
    attachment: String,
    fragment: Option<String>,
    height: Option<u32>,
}

/// The preview of a document's text.
pub struct Preview {
    text: SharedString,
    renderer: Arc<dyn BlockRenderer>,
    images: Option<Arc<dyn AttachedImages>>,
    files: Option<Arc<super::attachments::AttachedFiles>>,
    /// Relative attachment paths (`attachments/<name>`) mapped to their
    /// encrypted attachment identifiers for the current document.
    attachments: std::collections::BTreeMap<String, ItemId>,
    /// The document currently shown, used to open inline attachment viewers.
    document: Option<ItemId>,
    /// Drawn as one block among others, in rendered editing: without the
    /// page's padding and scrolling, so that it lines up with the blocks
    /// around it.
    inline: bool,
    seen: u64,
    _poll: Option<Task<()>>,
    /// The page's scrolling, which a split view keeps in step with the
    /// plain Markdown beside it.
    scroll: ScrollHandle,
    /// The text as the Markdown view holds it, made anew when fonts are
    /// added (`late_fonts`), with the generation of fonts it was made with.
    state: Option<(u64, Entity<TextViewState>)>,
    /// The commented ranges to mark, and what was marked last: the source
    /// text the marks were placed on, and the marks.
    marks: Vec<Mark>,
    marked: Option<(SharedString, Vec<Mark>)>,
    /// Plugin host and cached interactive views for code block renderers (6.3).
    plugin_host: Option<super::plugins::Host>,
    block_views: std::rc::Rc<
        std::cell::RefCell<
            std::collections::HashMap<String, Entity<super::plugins::view::PluginView>>,
        >,
    >,
}

/// The view was scrolled by the user.
pub struct Scrolled;

impl EventEmitter<Scrolled> for Preview {}

impl Preview {
    pub fn new(
        text: impl Into<SharedString>,
        renderer: Arc<dyn BlockRenderer>,
        _: &mut Context<Self>,
    ) -> Self {
        let seen = renderer.generation();
        Self {
            text: text.into(),
            renderer,
            images: None,
            files: None,
            attachments: std::collections::BTreeMap::new(),
            document: None,
            inline: false,
            scroll: ScrollHandle::new(),
            state: None,
            marks: Vec::new(),
            marked: None,
            plugin_host: None,
            block_views: Default::default(),
            seen,
            _poll: None,
        }
    }

    /// Gives the preview the plugin host so interactive code block renderers
    /// can show live views (section 6.3).
    pub fn with_plugin_host(mut self, host: Option<super::plugins::Host>) -> Self {
        self.plugin_host = host;
        self
    }

    fn block_view(
        &mut self,
        plugin: &str,
        view: &str,
        source: &str,
        answer: &serde_json::Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<super::plugins::view::PluginView>> {
        let host = self.plugin_host.clone()?;
        let cache_key = format!("{plugin}\0{view}\0{source}\0{answer}");
        let entity = self
            .block_views
            .borrow_mut()
            .entry(cache_key)
            .or_insert_with(|| {
                cx.new(|cx| {
                    super::plugins::view::PluginView::new(
                        host,
                        plugin.to_owned(),
                        view.to_owned(),
                        answer.clone(),
                        window,
                        cx,
                    )
                })
            })
            .clone();
        Some(entity)
    }

    fn attachment_viewer_view(
        &mut self,
        viewer: &EmbeddedViewer,
        cx: &mut Context<Self>,
    ) -> Option<Entity<super::plugins::view::PluginView>> {
        let host = self.plugin_host.clone()?;
        let cache_key = format!(
            "att\0{}\0{}\0{}\0{}\0{}",
            viewer.plugin,
            viewer.view,
            viewer.document,
            viewer.attachment,
            viewer.fragment.as_deref().unwrap_or(""),
        );
        let entity = self
            .block_views
            .borrow_mut()
            .entry(cache_key)
            .or_insert_with(|| {
                let id = format!("inline-viewer-{}-{}", viewer.view, viewer.attachment);
                cx.new(|cx| {
                    super::plugins::view::PluginView::open_attachment_with_fragment(
                        host,
                        viewer.plugin.clone(),
                        viewer.view.clone(),
                        viewer.document.clone(),
                        viewer.attachment.clone(),
                        viewer.fragment.clone(),
                        id,
                        cx,
                    )
                })
            })
            .clone();
        Some(entity)
    }

    /// Sets the active document identifier so embedded non-image attachments
    /// can open inline plugin viewers.
    pub fn set_document(&mut self, document: ItemId, cx: &mut Context<Self>) {
        if self.document != Some(document) {
            self.document = Some(document);
            self.state = None;
            cx.notify();
        }
    }

    /// Draws the preview as one block among others ([`Preview::inline`]).
    pub fn set_inline(&mut self, inline: bool, cx: &mut Context<Self>) {
        if self.inline != inline {
            self.inline = inline;
            cx.notify();
        }
    }

    /// Draws the document's attached images from `images`.
    pub fn with_images(mut self, images: Arc<dyn AttachedImages>) -> Self {
        self.images = Some(images);
        self
    }

    /// Draws the document's attached files that aren't images as cards with
    /// their actions, from `files`.
    pub fn with_files(
        mut self,
        files: Arc<super::attachments::AttachedFiles>,
        cx: &mut Context<Self>,
    ) -> Self {
        files.watch(cx.entity_id());
        self.files = Some(files);
        self
    }

    /// Whether an attached image is ready to draw.
    pub fn image_ready(&self, attachment: ItemId) -> bool {
        self.images
            .as_ref()
            .is_some_and(|images| images.ready(attachment))
    }

    fn generation(&self) -> u64 {
        self.renderer.generation()
            + self.images.as_ref().map_or(0, |images| images.generation())
            + self.files.as_ref().map_or(0, |files| files.generation())
    }

    fn busy(&self) -> bool {
        self.renderer.busy()
            || self.images.as_ref().is_some_and(|images| images.busy())
            || self.files.as_ref().is_some_and(|files| files.busy())
    }

    pub fn set_text(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        let text = text.into();
        if text != self.text {
            self.text = text.clone();
            if let Some((_, state)) = &self.state {
                // Front matter shows as properties, above the Markdown.
                let masked = super::properties::mask(&text).into_owned();
                state.update(cx, |state, cx| state.set_text(&masked, cx));
            }
            cx.notify();
        }
    }

    /// Updates the document's relative attachment map (`attachments/<name>` -> id)
    /// and re-parses the Markdown view so relative attachment links resolve.
    pub fn set_attachments(
        &mut self,
        attachments: std::collections::BTreeMap<String, ItemId>,
        cx: &mut Context<Self>,
    ) {
        if self.attachments != attachments {
            self.attachments = attachments;
            self.state = None;
            cx.notify();
        }
    }

    /// The Markdown view's state, made anew once fonts were added since.
    fn text_state(&mut self, cx: &mut Context<Self>) -> Entity<TextViewState> {
        let generation = super::late_fonts::generation(cx);
        if let Some((made, state)) = &self.state
            && *made == generation
        {
            return state.clone();
        }
        let text = super::properties::mask(&self.text).into_owned();
        let state = cx.new(|cx| TextViewState::markdown(&text, cx).selectable(true));
        self.state = Some((generation, state.clone()));
        self.marked = None;
        state
    }

    /// Marks the commented ranges of the text, in characters.
    pub fn set_marks(&mut self, marks: Vec<Mark>, cx: &mut Context<Self>) {
        if self.marks != marks {
            self.marks = marks;
            cx.notify();
        }
    }

    /// The commented ranges marked, in characters.
    pub fn marks(&self) -> &[Mark] {
        &self.marks
    }

    /// Selects all of the text, for tests.
    #[cfg(test)]
    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        if let Some((_, state)) = &self.state {
            state.update(cx, |state, cx| state.select_all(cx));
        }
    }

    /// The characters selected in the text, if any.
    pub fn selection(&self, cx: &App) -> Option<std::ops::Range<usize>> {
        let (_, state) = self.state.as_ref()?;
        let bytes = state.read(cx).selected_source_range()?;
        let range = super::comments::char_range(&self.text, &bytes);
        (!range.is_empty()).then_some(range)
    }

    /// Scrolls the characters `range` of the text into view.
    pub fn reveal(&mut self, range: std::ops::Range<usize>, cx: &mut Context<Self>) {
        let Some((_, state)) = self.state.clone() else {
            return;
        };
        let source = super::comments::byte_range(&self.text, &range);
        state.update(cx, |state, cx| {
            let Some(rendered) = state.rendered_text().range_for_source(source) else {
                return;
            };
            let _ = state.reveal_range(rendered, cx);
        });
    }

    /// Puts the marks on the text the view shows now, once its parse has
    /// landed, and again when the text or the marks change.
    fn place_marks(&mut self, state: &Entity<TextViewState>, cx: &mut Context<Self>) {
        let rendered = state.read(cx).rendered_text();
        let source = SharedString::from(rendered.source().to_owned());
        if self
            .marked
            .as_ref()
            .is_some_and(|(text, marks)| *text == source && *marks == self.marks)
        {
            return;
        }
        let warning = cx.theme().warning;
        let highlights: Vec<RangeHighlight> = self
            .marks
            .iter()
            .filter_map(|mark| {
                let bytes = super::comments::byte_range(&source, &mark.range);
                let range = rendered.range_for_source(bytes)?;
                Some(RangeHighlight::new(
                    range,
                    warning.opacity(if mark.active { 0.4 } else { 0.18 }),
                ))
            })
            .collect();
        self.marked = Some((source, self.marks.clone()));
        state.update(cx, |state, cx| {
            if highlights.is_empty() {
                state.clear_range_highlights(cx);
            } else {
                let _ = state.set_range_highlights(highlights, cx);
            }
        });
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// How far down the page is scrolled, from 0 at the top to 1 at the
    /// end; `None` when it fits without scrolling.
    pub fn scroll_fraction(&self) -> Option<f32> {
        scroll_fraction(-self.scroll.offset().y, self.scroll.max_offset().y)
    }

    /// Scrolls the page to `fraction` of the way down.
    pub fn set_scroll_fraction(&mut self, fraction: f32, cx: &mut Context<Self>) {
        let range = self.scroll.max_offset().y;
        if range > px(0.) {
            let x = self.scroll.offset().x;
            self.scroll
                .set_offset(point(x, -(range * fraction.clamp(0., 1.))));
            cx.notify();
        }
    }

    /// Draws again whenever a rendering or an image finishes, until none is
    /// under way.
    fn poll(&mut self, cx: &mut Context<Self>) {
        if self._poll.is_some() || !self.busy() {
            return;
        }
        self._poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                let Ok(done) = this.update(cx, |this, cx| {
                    let generation = this.generation();
                    if generation != this.seen {
                        this.seen = generation;
                        cx.notify();
                    }
                    !this.busy()
                }) else {
                    return;
                };
                if done {
                    this.update(cx, |this, cx| {
                        this._poll = None;
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            }
        }));
    }
}

/// How far `offset` is through a scrolling `range`, from 0 to 1; `None` when
/// there is nothing to scroll.
pub fn scroll_fraction(offset: Pixels, range: Pixels) -> Option<f32> {
    (range > px(1.)).then(|| (offset / range).clamp(0., 1.))
}

impl Render for Preview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.text_state(cx);
        self.place_marks(&state, cx);
        let scroll = self.scroll.clone();
        let renderer = self.renderer.clone();
        let parser = self.renderer.clone();
        let images = self.images.clone();
        let mixed_images = self.images.clone();
        let files = self.files.clone();
        // Blocks are drawn with the theme in use, and again when it changes.
        let theme: Arc<str> = crate::shared::plugins::view_theme(cx).to_string().into();
        let attachments_for_parser = self.attachments.clone();
        let enabled_plugins = self
            .plugin_host
            .as_ref()
            .map(|host| super::plugins::enabled(host.as_ref()))
            .unwrap_or_default();
        let workspace_for_parser = self.files.as_ref().map(|files| files.workspace());
        let document_for_parser = self.document;
        let view = super::theme_parts::text_view(
            crate::shared::links::guard(TextView::new(&state)),
            &content_chain("preview"),
            cx,
        )
        .selectable(true)
        // A revealed range scrolls the page until it shows, a third of the
        // way down.
        .on_reveal(move |bounds, _, _| {
            let viewport = scroll.bounds();
            let target = viewport.top() + viewport.size.height / 3.;
            let offset = scroll.offset();
            let y = (offset.y - (bounds.top() - target)).min(px(0.));
            scroll.set_offset(point(offset.x, y.max(-scroll.max_offset().y)));
        })
        .markdown_block_parser(move |node, context| match node {
            markdown_ast::Node::Paragraph(paragraph) => match paragraph.children.as_slice() {
                [markdown_ast::Node::Image(image)] => {
                    let key = attachment_key(&image.url)?;
                    let attachment = attachments_for_parser.get(key).copied()?;
                    let key_name = key.strip_prefix("attachments/").unwrap_or(key);
                    if super::attachments::AttachmentKind::of(key_name, None)
                        == super::attachments::AttachmentKind::Image
                    {
                        let embedded = EmbeddedImage::from_markdown(attachment, &image.alt);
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
                    let media = super::attachments::media_type(key_name);
                    if let (Some(viewer), Some(workspace), Some(document)) = (
                        super::plugins::viewer_for(&enabled_plugins, media),
                        workspace_for_parser,
                        document_for_parser,
                    ) {
                        let doc_id = super::plugins::document_id(workspace, document);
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
                    let card_name = if super::attachments::media_type(&label)
                        == "application/octet-stream"
                        && media != "application/octet-stream"
                    {
                        key_name.to_owned()
                    } else {
                        label.clone()
                    };
                    Some(
                        MarkdownNode::new(
                            FILE_NODE,
                            super::attachments::EmbeddedFile {
                                attachment,
                                name: card_name,
                            },
                        )
                        .text(label.clone())
                        .accessibility_label(label),
                    )
                }
                // Images among other text are drawn too, each below the text
                // before it.
                children => {
                    let source = context.node_source(node)?;
                    let start = node.position()?.start.offset;
                    let parts = paragraph_parts(children, source, start, &attachments_for_parser)?;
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
        })
        .markdown_block_renderer(IMAGE_NODE, move |node, _, cx| {
            let Some(embedded) = node.data::<EmbeddedImage>() else {
                return div().into_any_element();
            };
            let part = within(&content_chain("preview"), PartName::new("image"));
            let image = draw_image(&images, embedded, cx);
            div().themed(&part, cx).child(image).into_any_element()
        })
        .markdown_block_renderer(FILE_NODE, move |node, _, cx| {
            let Some(file) = node.data::<super::attachments::EmbeddedFile>() else {
                return div().into_any_element();
            };
            let key = node.source_range().map_or(0, |range| range.start);
            super::attachments::file_card(&files, file, key, cx)
        })
        .markdown_block_renderer(MIXED_NODE, move |node, _, cx| {
            let Some(parts) = node.data::<Vec<ParagraphPart>>() else {
                return div().into_any_element();
            };
            let key = node.source_range().map_or(0, |range| range.start);
            let image_part = within(&content_chain("preview"), PartName::new("image"));
            v_flex()
                .gap_2()
                .children(parts.iter().enumerate().map(|(index, part)| {
                    match part {
                        ParagraphPart::Text(text) => {
                            crate::shared::links::guard(super::late_fonts::markdown(
                                ElementId::NamedInteger(
                                    "paragraph-text".into(),
                                    (key * 64 + index) as u64,
                                ),
                                text.clone(),
                                cx,
                            ))
                            .selectable(true)
                            .into_any_element()
                        }
                        ParagraphPart::Image(embedded) => div()
                            .id(ElementId::NamedInteger(
                                "paragraph-image".into(),
                                (key * 64 + index) as u64,
                            ))
                            .themed(&image_part, cx)
                            .role(Role::Image)
                            .test_support()
                            .aria_label(if embedded.alt.is_empty() {
                                tr("preview.attached_image").to_string()
                            } else {
                                embedded.alt.clone()
                            })
                            .child(draw_image(&mixed_images, embedded, cx))
                            .into_any_element(),
                    }
                }))
                .into_any_element()
        });
        let preview_entity = cx.entity().downgrade();
        let preview_entity_viewer = cx.entity().downgrade();
        let view = view
            .markdown_block_renderer(VIEWER_NODE, move |node, _, cx| {
                let Some(embedded) = node.data::<EmbeddedViewer>() else {
                    return div().into_any_element();
                };
                let entity = preview_entity_viewer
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
            })
            .markdown_block_renderer(NODE, move |node, window, cx| {
                let Some(block) = node.data::<Block>() else {
                    return div().into_any_element();
                };
                let formula = matches!(block.language.as_str(), "math" | "latex" | "tex" | "katex");
                let part = within(
                    &content_chain("preview"),
                    PartName::new(if formula { "formula" } else { "diagram" }),
                );
                let drawn = match renderer.get(&block.language, &block.source, &theme) {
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
            });
        // One view for the whole document, so that a selection can cross
        // blocks; rules reach the parts the Markdown view offers places for
        // (themes section 5).
        if self.inline {
            self.poll(cx);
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
            .themed(&super::theme_parts::editor_chain("preview"), cx)
            .child(
                div()
                    .id("preview-content")
                    .test_support()
                    .w_full()
                    .max_w(rems(super::panes::READABLE))
                    .px_8()
                    .pb_8()
                    .themed(&content_chain("preview"), cx)
                    .children(super::properties::render(&self.text, false, cx))
                    .child(view),
            );
        self.poll(cx);
        element.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{NoRenderer, Preview, RENDER_WIDTH, fenced_language, svg_size};

    /// Links in a document's preview follow the client's link policy rather
    /// than opening whatever the text names.
    #[gpui_kit::test]
    fn preview_links_do_not_open_scripts_or_unconfirmed_addresses(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::AppContext as _;
        use gpui_kit::test::TestWindowExt as _;
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        struct Probe(gpui_kit::Entity<Preview>);
        impl gpui_kit::Render for Probe {
            fn render(
                &mut self,
                _: &mut gpui_kit::Window,
                _: &mut gpui_kit::Context<Self>,
            ) -> impl gpui_kit::IntoElement {
                use gpui_kit::base::TestSupportExt as _;
                use gpui_kit::{InteractiveElement as _, ParentElement as _, Styled as _};
                gpui_kit::div()
                    .id("probe")
                    .test_support()
                    .size_full()
                    .child(self.0.clone())
            }
        }
        let click = |cx: &mut gpui_kit::TestAppContext, text: &'static str| {
            let (handle, _) = crate::shared::open_test_window(Default::default(), cx, |_, cx| {
                let preview = cx.new(|cx| Preview::new(text, Arc::new(NoRenderer), cx));
                cx.new(|_| Probe(preview))
            })
            .expect("open test window");
            // The text starts inside the column's padding.
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.click_at(
                    "preview-content",
                    gpui_kit::point(gpui_kit::px(38.), gpui_kit::px(10.)),
                    cx,
                );
            })
            .unwrap();
            cx.run_until_parked();
            handle
        };
        click(cx, "[run](javascript:alert(1))");
        assert_eq!(cx.opened_url(), None);
        let handle = click(cx, "[site](https://example.com/page)");
        assert_eq!(cx.opened_url(), None, "opened without asking");
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("ok", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.opened_url().as_deref(), Some("https://example.com/page"));
    }

    #[test]
    fn reads_svg_sizes() {
        assert_eq!(
            svg_size(r#"<svg width="100" height="50px" viewBox="0 0 10 5">"#),
            (100., 50.)
        );
        assert_eq!(
            svg_size(r#"<svg viewBox="0 0 1440 300">"#),
            (RENDER_WIDTH as f32, 150.)
        );
        assert_eq!(svg_size("<svg>"), (RENDER_WIDTH as f32, 200.));
    }

    #[test]
    fn links_attachments_as_images_or_files() {
        let id = crate::shared::model::ItemId([1; 16]);
        let mut map = std::collections::BTreeMap::new();
        map.insert("attachments/Photo.PNG".to_owned(), id);
        assert_eq!(
            super::attachment_link("Photo.PNG", "./attachments/Photo.PNG"),
            "![Photo.PNG](./attachments/Photo.PNG)"
        );
        assert_eq!(
            super::attachment_link("notes [v2].pdf", "./attachments/notes-v2.pdf"),
            "[notes v2.pdf](./attachments/notes-v2.pdf)"
        );
        assert_eq!(
            super::resolve_attachment("./attachments/Photo.PNG", &map),
            Some(id)
        );
        assert_eq!(
            super::resolve_attachment("attachments/Photo.PNG", &map),
            Some(id)
        );
        assert_eq!(
            super::image_format(b"GIF89a"),
            Some(gpui_kit::ImageFormat::Gif)
        );
        assert_eq!(super::image_format(b"plain"), None);
    }

    #[test]
    fn finds_the_language_of_fenced_blocks() {
        assert_eq!(
            fenced_language("```Mermaid\ngraph TD"),
            Some("mermaid".into())
        );
        assert_eq!(fenced_language("~~~ math\nx"), Some("math".into()));
        assert_eq!(fenced_language("# Title"), None);
    }

    #[test]
    fn fit_image_size_clamps_large_images_and_honors_explicit_dimensions() {
        // 4K screenshot scales down to readable column width preserving 16:9.
        let (w, h) = super::fit_image_size(3840., 2160., 640., None, None);
        assert_eq!((w, h), (640., 360.));

        // Small image stays at natural size.
        let (w, h) = super::fit_image_size(200., 100., 640., None, None);
        assert_eq!((w, h), (200., 100.));

        // Explicit width scales height proportionally.
        let (w, h) = super::fit_image_size(1200., 600., 640., Some(300), None);
        assert_eq!((w, h), (300., 150.));

        // Explicit WxH clamps if width exceeds column width.
        let (w, h) = super::fit_image_size(1200., 600., 640., Some(1280), Some(640));
        assert_eq!((w, h), (640., 320.));

        // Explicit WxH within column width is preserved.
        let (w, h) = super::fit_image_size(1200., 600., 640., Some(400), Some(250));
        assert_eq!((w, h), (400., 250.));
    }

    #[test]
    fn parses_embed_fragments() {
        assert_eq!(
            super::parse_embed_fragment("./attachments/doc.pdf#page=3&height=420"),
            (Some("page=3&height=420".into()), Some(420))
        );
        assert_eq!(
            super::parse_embed_fragment("./attachments/doc.pdf#height=50"),
            (Some("height=50".into()), None)
        );
        assert_eq!(
            super::parse_embed_fragment("./attachments/doc.pdf"),
            (None, None)
        );
    }
}
