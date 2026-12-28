//! The preview of a document's text: Markdown with fenced blocks that
//! renderer plugins draw, such as ```mermaid and ```math (docs/plugins.md,
//! section 5.2), and images embedded from attachments. Each client provides
//! the renderings and the images: the desktop from Wasmtime and its engine,
//! the web client from its plugin workers. Plugin output is sanitized SVG.
//! The Markdown view may draw on other threads, so both are shared there.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::text::{RangeHighlight, TextViewState};
use gpui_kit::*;
use refmd_plugins::sanitize::sanitize_svg;

#[cfg(any(target_arch = "wasm32", test))]
use crate::i18n::tr;
use crate::shared::comments::Mark;
use crate::shared::model::ItemId;

mod attachments;
mod lightbox;
mod render;
#[cfg(test)]
mod tests;

pub use crate::shared::plugins::view::svg_size;
pub use attachments::{
    attached_image, attachment_key, attachment_link, embeds_attachment, fenced_language,
    image_format,
};
#[cfg(test)]
pub use attachments::{parse_embed_fragment, resolve_attachment};
pub(crate) use lightbox::open_image_lightbox;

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

/// Cache key shared by both Desktop and Web block renderers.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RenderKey {
    pub language: String,
    pub source: String,
    /// The theme, as the JSON text of `shared::plugins::view_theme`.
    pub theme: String,
}

/// Bounded cache for rendered plugin blocks shared by Desktop and Web.
pub(crate) struct RenderCache(crate::shared::lru::BoundedLru<RenderKey, Rendered>);

impl RenderCache {
    pub(crate) fn new(capacity: usize) -> Self {
        Self(crate::shared::lru::BoundedLru::new(capacity, usize::MAX))
    }

    pub(crate) fn get(&self, key: &RenderKey) -> Option<&Rendered> {
        self.0.get_ref(key)
    }

    pub(crate) fn insert(&mut self, key: RenderKey, value: Rendered) {
        self.0.insert(key, value, 0);
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    #[cfg(test)]
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&RenderKey, &Rendered)> {
        self.0.iter()
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = &Rendered> {
        self.0.values()
    }
}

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
    /// Registers `view` to be notified when an image finishes loading.
    fn watch(&self, _view: EntityId) {}
    /// Clears cached failed lookups so attachments whose chunks or manifests
    /// just arrived from sync are fetched again.
    fn invalidate_failed(&self) {}
    /// Whether an image is ready to draw.
    #[cfg(test)]
    fn ready(&self, attachment: ItemId) -> bool;
    /// Increases whenever an image finishes loading.
    fn generation(&self) -> u64;
    /// Whether any image is still loading.
    fn busy(&self) -> bool;
}

/// A renderer that renders nothing.
#[cfg(any(target_arch = "wasm32", test))]
pub struct NoRenderer;

#[cfg(any(target_arch = "wasm32", test))]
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
    files: Option<Arc<crate::shared::attachments::AttachedFiles>>,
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
    /// Preprocessed RefMD extended syntax (`#tag`, `==highlight==`, etc.) for
    /// the current preview text.
    prepared: crate::shared::rendered_markdown::PreparedMarkdown,
    /// The commented ranges to mark, and what was marked last: the source
    /// text the marks were placed on, and the marks.
    marks: Vec<Mark>,
    marked: Option<(SharedString, Vec<Mark>)>,
    /// Plugin host and cached interactive views for code block renderers (6.3).
    plugin_host: Option<crate::shared::plugins::Host>,
    block_views: std::rc::Rc<
        std::cell::RefCell<
            std::collections::HashMap<String, Entity<crate::shared::plugins::view::PluginView>>,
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
            prepared: crate::shared::rendered_markdown::PreparedMarkdown::default(),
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
    pub fn with_plugin_host(mut self, host: Option<crate::shared::plugins::Host>) -> Self {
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
    ) -> Option<Entity<crate::shared::plugins::view::PluginView>> {
        let host = self.plugin_host.clone()?;
        let cache_key = format!("{plugin}\0{view}\0{source}\0{answer}");
        let entity = self
            .block_views
            .borrow_mut()
            .entry(cache_key)
            .or_insert_with(|| {
                cx.new(|cx| {
                    crate::shared::plugins::view::PluginView::new(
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
    ) -> Option<Entity<crate::shared::plugins::view::PluginView>> {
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
                    crate::shared::plugins::view::PluginView::open_attachment_with_fragment(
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
        files: Arc<crate::shared::attachments::AttachedFiles>,
        cx: &mut Context<Self>,
    ) -> Self {
        files.watch(cx.entity_id());
        self.files = Some(files);
        self
    }

    /// Whether an attached image is ready to draw.
    #[cfg(test)]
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

    /// Retries any embedded images, files, or inline attachment viewers that
    /// previously failed or were missing before their chunks/manifests synced.
    pub fn retry_missing_attachments(&mut self, cx: &mut Context<Self>) {
        if let Some(images) = &self.images {
            images.invalidate_failed();
        }
        if let Some(files) = &self.files {
            files.invalidate_missing(cx);
        }
        let viewers: Vec<Entity<crate::shared::plugins::view::PluginView>> = self
            .block_views
            .borrow()
            .iter()
            .filter(|(k, _)| k.starts_with("att\0"))
            .map(|(_, v)| v.clone())
            .collect();
        for viewer in viewers {
            viewer.update(cx, |view, cx| view.reopen(cx));
        }
        self.poll(cx);
        cx.notify();
    }

    /// The Markdown view's state, made anew once fonts were added since.
    fn text_state(&mut self, cx: &mut Context<Self>) -> Entity<TextViewState> {
        let generation = crate::shared::late_fonts::generation(cx);
        if let Some((made, state)) = &self.state
            && *made == generation
        {
            return state.clone();
        }
        let text = crate::shared::properties::mask(&self.text).into_owned();
        let prepared =
            crate::shared::rendered_markdown::prepare_markdown_for_text_view(&text, true);
        let state = cx.new(|cx| TextViewState::markdown(&prepared.markdown, cx).selectable(true));
        self.prepared = prepared;
        self.state = Some((generation, state.clone()));
        self.marked = None;
        state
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
        let primary = cx.theme().primary;
        let mut highlights: Vec<RangeHighlight> = self
            .prepared
            .highlight_ranges
            .iter()
            .filter_map(|r| {
                Some(RangeHighlight::new(
                    rendered.range_for_source(r.clone())?,
                    warning.opacity(0.28),
                ))
            })
            .collect();
        highlights.extend(self.prepared.tag_ranges.iter().filter_map(|r| {
            Some(RangeHighlight::new(
                rendered.range_for_source(r.clone())?,
                primary.opacity(0.14),
            ))
        }));
        let masked_orig = crate::shared::properties::mask(&self.text);
        highlights.extend(self.marks.iter().filter_map(|mark| {
            let orig_bytes = crate::shared::comments::byte_range(&masked_orig, &mark.range);
            let prep_bytes = self.prepared.map_byte_range(orig_bytes);
            let range = rendered.range_for_source(prep_bytes)?;
            Some(RangeHighlight::new(
                range,
                warning.opacity(if mark.active { 0.4 } else { 0.18 }),
            ))
        }));
        self.marked = Some((source, self.marks.clone()));
        state.update(cx, |state, cx| {
            if highlights.is_empty() {
                state.clear_range_highlights(cx);
            } else {
                let _ = state.set_range_highlights(highlights, cx);
            }
        });
    }

    /// Checks after the current frame's paint whether an attachment or block
    /// renderer started loading (or already finished) during `TextView` prepaint.
    fn check_poll(&mut self, cx: &mut Context<Self>) {
        let generation = self.generation();
        if generation != self.seen {
            self.seen = generation;
            cx.notify();
        }
        self.poll(cx);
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
