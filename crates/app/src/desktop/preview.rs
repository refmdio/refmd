//! The desktop's renderings and images for the shared preview
//! (`shared::preview`): ```mermaid and ```math blocks rendered by the official
//! plugins in Wasmtime (docs/plugins.md, section 5.2), and images of
//! attachments from the engine.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

use crate::i18n::tr;
use crate::shared::model::ItemId;
use crate::shared::preview::{AttachedImages, BlockRenderer, TIME_LIMIT};
pub use crate::shared::preview::{Preview, RENDER_WIDTH, Rendered, svg_size};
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
pub(crate) fn module(name: &str) -> Option<Vec<u8>> {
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

/// The renderer plugins, shared by every preview.
#[derive(Clone)]
pub struct Renderers {
    cache: Arc<Mutex<HashMap<Key, Rendered>>>,
    jobs: Sender<Key>,
    /// Increases whenever a rendering finishes.
    generation: Arc<AtomicU64>,
    /// Languages whose renderer plugin is turned off.
    disabled: Arc<Mutex<std::collections::BTreeSet<String>>>,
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
            disabled: Arc::default(),
        }
    }

    /// Turns the renderer of a language on or off, and draws its blocks
    /// again.
    pub fn set_enabled(&self, language: &str, enabled: bool) {
        let aliases: Vec<String> = match plugin_of(language) {
            Some(plugin) => ["mermaid", "math", "latex"]
                .into_iter()
                .filter(|other| plugin_of(other) == Some(plugin))
                .map(str::to_owned)
                .collect(),
            None => vec![language.to_owned()],
        };
        if let Ok(mut disabled) = self.disabled.lock() {
            for alias in &aliases {
                if enabled {
                    disabled.remove(alias);
                } else {
                    disabled.insert(alias.clone());
                }
            }
        }
        if let Ok(mut cache) = self.cache.lock() {
            cache.retain(|key, _| !aliases.contains(&key.language));
        }
        self.generation.fetch_add(1, Ordering::Relaxed);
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
        if self
            .disabled
            .lock()
            .is_ok_and(|disabled| disabled.contains(&key.language))
        {
            return Rendered::Failed(tr("preview.renderer_off").to_string());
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
        return Rendered::Failed(tr("preview.no_renderer").to_string());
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
        });
    match result {
        Ok(svg) => Rendered::from_svg(&svg),
        Err(error) => Rendered::Failed(error.to_string()),
    }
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

/// The images a document embeds as attachments, loaded from the engine and,
/// for attachments uploaded by others, downloaded on demand.
#[derive(Clone)]
pub struct AttachmentImages {
    engine: Arc<Mutex<refmd_engine::Engine>>,
    api: Option<refmd_engine::session::api::Api>,
    workspace: refmd_engine::Id,
    cache: Arc<Mutex<HashMap<refmd_engine::Id, Rendered>>>,
    generation: Arc<AtomicU64>,
}

impl AttachmentImages {
    pub fn new(
        engine: Arc<Mutex<refmd_engine::Engine>>,
        api: Option<refmd_engine::session::api::Api>,
        workspace: refmd_engine::Id,
    ) -> Self {
        Self {
            engine,
            api,
            workspace,
            cache: Arc::default(),
            generation: Arc::new(AtomicU64::new(0)),
        }
    }

    fn busy(&self) -> bool {
        self.cache
            .lock()
            .map(|cache| {
                cache
                    .values()
                    .any(|image| matches!(image, Rendered::Pending))
            })
            .unwrap_or(false)
    }

    /// The image of an attachment, starting to load it if needed.
    fn get(&self, attachment: refmd_engine::Id) -> Rendered {
        if let Some(image) = self
            .cache
            .lock()
            .ok()
            .and_then(|cache| cache.get(&attachment).cloned())
        {
            return image;
        }
        if let Some(image) = self.load(attachment) {
            if let Ok(mut cache) = self.cache.lock() {
                cache.insert(attachment, image.clone());
            }
            return image;
        }
        let Some(api) = self.api.clone() else {
            return Rendered::Failed(tr("preview.attachment_missing").into());
        };
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(attachment, Rendered::Pending);
        }
        let images = self.clone();
        let workspace = self.workspace;
        let _ = std::thread::Builder::new()
            .name("refmd-attachment".into())
            .spawn(move || {
                let fetched = refmd_engine::session::run_blocking(
                    api.fetch_attachment(workspace, attachment),
                );
                let image = match fetched {
                    Ok(Ok(())) => images.load(attachment).unwrap_or_else(|| {
                        Rendered::Failed(tr("preview.attachment_unreadable").into())
                    }),
                    Ok(Err(error)) => Rendered::Failed(error.to_string()),
                    Err(error) => Rendered::Failed(error.to_string()),
                };
                if let Ok(mut cache) = images.cache.lock() {
                    cache.insert(attachment, image);
                }
                images.generation.fetch_add(1, Ordering::Relaxed);
            });
        Rendered::Pending
    }

    /// The image from the attachment's local chunks, once they are all here.
    fn load(&self, attachment: refmd_engine::Id) -> Option<Rendered> {
        let data = self
            .engine
            .lock()
            .ok()?
            .attachment_data(self.workspace, attachment);
        let data = match data {
            Ok(Some(data)) => data,
            Ok(None) => return None,
            Err(error) => return Some(Rendered::Failed(error.to_string())),
        };
        let Some(format) = super::attach::image_format(&data) else {
            return Some(Rendered::Failed(tr("preview.not_an_image").into()));
        };
        if format == ImageFormat::Svg {
            let text = String::from_utf8_lossy(&data);
            return Some(match sanitize_svg(&text) {
                Ok(svg) => {
                    let (width, height) = svg_size(&svg);
                    Rendered::Image(
                        Arc::new(Image::from_bytes(ImageFormat::Svg, svg.into_bytes())),
                        width,
                        height,
                    )
                }
                Err(error) => Rendered::Failed(error.to_string()),
            });
        }
        // Raster images draw at their own size, up to the render width, and
        // only when their header shows a size small enough to decode.
        Some(match crate::shared::links::raster_image(data.to_vec()) {
            Some(image) => Rendered::Image(image, 0., 0.),
            None => Rendered::Failed(tr("preview.image_too_large").into()),
        })
    }
}

impl BlockRenderer for Renderers {
    fn renders(&self, language: &str) -> bool {
        plugin_of(language).is_some()
    }

    fn get(&self, language: &str, source: &str, dark: bool) -> Rendered {
        Renderers::get(
            self,
            &Key {
                language: language.to_owned(),
                source: source.to_owned(),
                dark,
            },
        )
    }

    fn generation(&self) -> u64 {
        Renderers::generation(self)
    }

    fn busy(&self) -> bool {
        Renderers::busy(self)
    }
}

impl AttachedImages for AttachmentImages {
    fn get(&self, attachment: ItemId) -> Rendered {
        AttachmentImages::get(self, attachment.into())
    }

    fn ready(&self, attachment: ItemId) -> bool {
        self.cache
            .lock()
            .map(|cache| matches!(cache.get(&attachment.into()), Some(Rendered::Image(..))))
            .unwrap_or(false)
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    fn busy(&self) -> bool {
        AttachmentImages::busy(self)
    }
}
