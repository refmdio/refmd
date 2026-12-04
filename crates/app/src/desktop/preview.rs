//! The rendered preview of a document: Markdown drawn by GPUI Kit, with
//! ```mermaid and ```math blocks rendered by the official plugins in
//! Wasmtime (docs/plugins.md, section 5.2). Plugin output is sanitized SVG.
//!
//! Plugins run on a thread of their own. A block that has not been rendered
//! yet shows a placeholder while its rendering is queued, and the preview
//! draws again when it is ready. Renderings are cached by language, source,
//! theme, and width.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::component::label::Label;
use gpui_kit::component::text::{MarkdownNode, TextView, markdown_ast};
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::*;
use refmd_plugins::PluginError;
use refmd_plugins::capability::Grants;
use refmd_plugins::dispatch::Services;
use refmd_plugins::native::{Instance, LoadedPlugin, Runtime};
use refmd_plugins::sanitize::sanitize_svg;
use serde_json::{Value, json};

mod official {
    include!(concat!(env!("OUT_DIR"), "/official_plugins.rs"));
}

/// The width that diagrams are rendered for.
const RENDER_WIDTH: u32 = 720;
/// How long a plugin may take to render one block.
const TIME_LIMIT: Duration = Duration::from_secs(5);
/// The name of the custom Markdown node of a rendered block.
const NODE: &str = "refmd-rendered-block";

/// The official renderers: the plugin module of each language.
fn plugin_of(language: &str) -> Option<&'static str> {
    match language {
        "mermaid" => Some("refmd_plugin_mermaid"),
        "math" | "latex" => Some("refmd_plugin_math"),
        _ => None,
    }
}

/// The module of an official plugin: from `REFMD_PLUGIN_DIR`, embedded at
/// build time, or for development builds from the plugins' build directory.
fn module(name: &str) -> Option<Vec<u8>> {
    if let Ok(directory) = std::env::var("REFMD_PLUGIN_DIR")
        && let Ok(bytes) =
            std::fs::read(std::path::Path::new(&directory).join(format!("{name}.wasm")))
    {
        return Some(bytes);
    }
    if let Some((_, bytes)) = official::EMBEDDED
        .iter()
        .find(|(embedded, _)| *embedded == name)
    {
        return Some(bytes.to_vec());
    }
    std::fs::read(format!(
        "{}/../../plugins/target/wasm32-unknown-unknown/release/{name}.wasm",
        env!("CARGO_MANIFEST_DIR")
    ))
    .ok()
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    language: String,
    source: String,
    dark: bool,
}

#[derive(Clone)]
enum Rendered {
    Pending,
    Image(Arc<Image>, f32, f32),
    Failed(String),
}

/// The renderer plugins, shared by every preview.
#[derive(Clone)]
pub struct Renderers {
    cache: Arc<Mutex<HashMap<Key, Rendered>>>,
    jobs: Sender<Key>,
    /// Increases whenever a rendering finishes.
    generation: Arc<AtomicU64>,
}

impl Global for Renderers {}

impl Renderers {
    /// Starts the renderer thread.
    pub fn start() -> Self {
        let cache: Arc<Mutex<HashMap<Key, Rendered>>> = Arc::default();
        let generation = Arc::new(AtomicU64::new(0));
        let (jobs, receiver) = channel::<Key>();
        let results = cache.clone();
        let finished = generation.clone();
        let _ = std::thread::Builder::new()
            .name("refmd-renderers".into())
            .spawn(move || {
                let runtime = Runtime::new();
                let mut plugins: HashMap<&'static str, Result<Instance<NoServices>, String>> =
                    HashMap::new();
                while let Ok(key) = receiver.recv() {
                    let rendered = match &runtime {
                        Ok(runtime) => render(runtime, &mut plugins, &key),
                        Err(error) => Rendered::Failed(error.to_string()),
                    };
                    if let Ok(mut cache) = results.lock() {
                        cache.insert(key, rendered);
                    }
                    finished.fetch_add(1, Ordering::Relaxed);
                }
            });
        Self {
            cache,
            jobs,
            generation,
        }
    }

    /// The renderers of the application, started on first use.
    pub fn global(cx: &mut App) -> Self {
        if !cx.has_global::<Self>() {
            cx.set_global(Self::start());
        }
        cx.global::<Self>().clone()
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// The rendering of a block, queuing it if it is not cached.
    fn get(&self, key: &Key) -> Rendered {
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(rendered) = cache.get(key) {
            return rendered.clone();
        }
        cache.insert(key.clone(), Rendered::Pending);
        let _ = self.jobs.send(key.clone());
        Rendered::Pending
    }

    /// The outcome of rendering a block, once it is known: its size, or why
    /// it failed.
    pub fn rendered(
        &self,
        language: &str,
        source: &str,
        dark: bool,
    ) -> Option<Result<(f32, f32), String>> {
        let key = Key {
            language: language.to_owned(),
            source: source.to_owned(),
            dark,
        };
        match self.cache.lock().ok()?.get(&key)? {
            Rendered::Pending => None,
            Rendered::Image(_, width, height) => Some(Ok((*width, *height))),
            Rendered::Failed(error) => Some(Err(error.clone())),
        }
    }

    /// Whether any rendering is still queued.
    pub fn busy(&self) -> bool {
        self.cache
            .lock()
            .map(|cache| {
                cache
                    .values()
                    .any(|rendered| matches!(rendered, Rendered::Pending))
            })
            .unwrap_or(false)
    }
}

fn render(
    runtime: &Runtime,
    plugins: &mut HashMap<&'static str, Result<Instance<NoServices>, String>>,
    key: &Key,
) -> Rendered {
    let Some(name) = plugin_of(&key.language) else {
        return Rendered::Failed("no renderer for this language".into());
    };
    let instance = plugins.entry(name).or_insert_with(|| {
        let module = module(name).ok_or_else(|| {
            "this build doesn't include the renderer; build the official plugins in plugins/ \
             with `cargo build --release --target wasm32-unknown-unknown`"
                .to_owned()
        })?;
        let plugin: LoadedPlugin = runtime.load(&module).map_err(|error| error.to_string())?;
        Instance::new(runtime, &plugin, Grants::default(), NoServices)
            .map_err(|error| error.to_string())
    });
    let instance = match instance {
        Ok(instance) => instance,
        Err(error) => return Rendered::Failed(error.clone()),
    };
    let result = instance
        .request(
            "render",
            json!({
                "language": key.language,
                "source": key.source,
                "theme": if key.dark { "dark" } else { "light" },
                "width": RENDER_WIDTH,
            }),
            vec![],
            TIME_LIMIT,
        )
        .and_then(|result| {
            result["svg"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| PluginError::invalid("no svg"))
        })
        .and_then(|svg| sanitize_svg(&svg));
    match result {
        Ok(svg) => {
            let (width, height) = svg_size(&svg);
            Rendered::Image(
                Arc::new(Image::from_bytes(ImageFormat::Svg, svg.into_bytes())),
                width,
                height,
            )
        }
        Err(error) => Rendered::Failed(error.to_string()),
    }
}

/// The intrinsic size of an SVG, from its `width` and `height` or its
/// `viewBox`, limited to the render width.
pub fn svg_size(svg: &str) -> (f32, f32) {
    let head = &svg[..svg.find('>').unwrap_or(svg.len())];
    let attribute = |name: &str| -> Option<&str> {
        let start = head.find(&format!(" {name}=\""))? + name.len() + 3;
        let end = head[start..].find('"')? + start;
        Some(&head[start..end])
    };
    let number = |text: &str| -> Option<f32> {
        text.trim_end_matches("px")
            .trim()
            .parse::<f32>()
            .ok()
            .filter(|value| *value > 0.)
    };
    let view_box = attribute("viewBox").and_then(|text| {
        let parts: Vec<f32> = text
            .split([' ', ','])
            .filter(|part| !part.is_empty())
            .filter_map(|part| part.parse().ok())
            .collect();
        (parts.len() == 4).then(|| (parts[2], parts[3]))
    });
    let (mut width, mut height) = match (
        attribute("width").and_then(number),
        attribute("height").and_then(number),
    ) {
        (Some(width), Some(height)) => (width, height),
        _ => view_box.unwrap_or((RENDER_WIDTH as f32, 200.)),
    };
    let limit = RENDER_WIDTH as f32;
    if width > limit {
        height *= limit / width;
        width = limit;
    }
    (width.max(1.), height.max(1.))
}

/// Plugins that render receive no host services.
struct NoServices;

impl Services for NoServices {
    fn documents_list(&mut self, _: Option<&str>) -> Result<Value, PluginError> {
        Err(PluginError::denied("no documents"))
    }
    fn document_get(&mut self, _: &str) -> Result<Value, PluginError> {
        Err(PluginError::denied("no documents"))
    }
    fn document_create(&mut self, _: &Value) -> Result<Value, PluginError> {
        Err(PluginError::denied("no documents"))
    }
    fn document_edit(&mut self, _: &str, _: &Value) -> Result<Value, PluginError> {
        Err(PluginError::denied("no documents"))
    }
    fn data_get(&mut self, _: &str, _: &Value) -> Result<Value, PluginError> {
        Err(PluginError::denied("no data"))
    }
    fn data_set(&mut self, _: &str, _: &Value, _: &Value) -> Result<Value, PluginError> {
        Err(PluginError::denied("no data"))
    }
    fn fetch(&mut self, _: &Value) -> Result<Value, PluginError> {
        Err(PluginError::denied("no network"))
    }
    fn credential_get(&mut self, _: &str, _: &str) -> Result<Value, PluginError> {
        Err(PluginError::denied("no credentials"))
    }
    fn credential_set(&mut self, _: &str, _: &str, _: Option<&str>) -> Result<Value, PluginError> {
        Err(PluginError::denied("no credentials"))
    }
    fn notify(&mut self, _: &str, _: &Value) -> Result<Value, PluginError> {
        Err(PluginError::denied("no notifications"))
    }
}

/// A fenced block that a renderer draws.
#[derive(Clone, Debug)]
struct Block {
    language: String,
    source: String,
}

/// The preview of a document's text.
pub struct Preview {
    text: SharedString,
    renderers: Renderers,
    seen: u64,
    _poll: Option<Task<()>>,
}

impl Preview {
    pub fn new(text: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        let renderers = Renderers::global(cx);
        let seen = renderers.generation();
        Self {
            text: text.into(),
            renderers,
            seen,
            _poll: None,
        }
    }

    pub fn set_text(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.text = text.into();
        cx.notify();
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Draws again whenever a queued rendering finishes, until none is
    /// queued.
    fn poll(&mut self, cx: &mut Context<Self>) {
        if self._poll.is_some() || !self.renderers.busy() {
            return;
        }
        self._poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                let Ok(done) = this.update(cx, |this, cx| {
                    let generation = this.renderers.generation();
                    if generation != this.seen {
                        this.seen = generation;
                        cx.notify();
                    }
                    !this.renderers.busy()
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

impl Render for Preview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let renderers = self.renderers.clone();
        let dark = cx.theme().mode.is_dark();
        let view = TextView::markdown("document-preview", self.text.clone())
            .selectable(true)
            .markdown_block_parser(|node, _| match node {
                markdown_ast::Node::Code(code) => {
                    let language = code.lang.as_deref()?.to_ascii_lowercase();
                    plugin_of(&language)?;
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
            .markdown_block_renderer(NODE, move |node, _, cx| {
                let Some(block) = node.data::<Block>() else {
                    return div().into_any_element();
                };
                let key = Key {
                    language: block.language.clone(),
                    source: block.source.clone(),
                    dark,
                };
                match renderers.get(&key) {
                    Rendered::Image(image, width, height) => {
                        img(image).w(px(width)).h(px(height)).into_any_element()
                    }
                    Rendered::Pending => Label::new("Rendering…")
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
                            Label::new(format!("Couldn't render this {} block", key.language))
                                .text_sm()
                                .text_color(cx.theme().danger),
                        )
                        .child(
                            Label::new(error)
                                .text_xs()
                                .text_color(cx.theme().muted_foreground),
                        )
                        .into_any_element(),
                }
            });
        let element = div()
            .id("preview")
            .size_full()
            .overflow_y_scroll()
            .px_6()
            .py_4()
            .child(view);
        self.poll(cx);
        element
    }
}

#[cfg(test)]
mod tests {
    use super::{RENDER_WIDTH, svg_size};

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
}
