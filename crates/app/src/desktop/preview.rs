//! The desktop's renderings and images for the shared preview
//! (`shared::preview`): fenced code blocks rendered by any enabled plugin that
//! declares `contributes.renderers` through [`super::plugins::PluginManager`],
//! and images of attachments from the engine.

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, LazyLock, Mutex, RwLock};

use crate::i18n::tr;
use crate::shared::model::ItemId;
use crate::shared::preview::{AttachedImages, BlockRenderer, RenderCache, RenderKey, TIME_LIMIT};
pub use crate::shared::preview::{Preview, RENDER_WIDTH, Rendered};
use gpui_kit::*;
use refmd_plugins::PluginError;
use refmd_plugins::capability::Grants;
use refmd_plugins::dispatch::Services;
use refmd_plugins::native::{Instance, LoadedPlugin, Runtime};
use serde_json::{Value, json};

mod official {
    include!(concat!(env!("OUT_DIR"), "/official_plugins.rs"));
}

/// Largest SVG document accepted from a renderer plugin (4 MiB, matching Web).
const MAX_SVG: usize = 4 * 1024 * 1024;
/// Upper bound on cached desktop rendered blocks to prevent unbounded growth.
const MAX_CACHE_ENTRIES: usize = 256;

static RENDERED_LANGUAGES: LazyLock<RwLock<BTreeSet<String>>> = LazyLock::new(RwLock::default);

/// Whether any enabled renderer plugin currently handles fenced `language` blocks.
pub fn is_rendered_language(language: &str) -> bool {
    RENDERED_LANGUAGES
        .read()
        .is_ok_and(|langs| langs.contains(language))
}

pub(crate) fn set_rendered_languages(languages: impl IntoIterator<Item = String>) {
    if let Ok(mut guard) = RENDERED_LANGUAGES.write() {
        *guard = languages.into_iter().collect();
    }
}

/// The module of a preinstalled plugin: from `REFMD_PLUGIN_DIR` or embedded at
/// build time via `REFMD_BUNDLED_PLUGINS_DIR`.
pub(crate) fn module(name: &str) -> Option<Vec<u8>> {
    if let Ok(directory) = std::env::var("REFMD_PLUGIN_DIR")
        && let Ok(bytes) =
            std::fs::read(std::path::Path::new(&directory).join(format!("{name}.wasm")))
    {
        return Some(bytes);
    }
    official::EMBEDDED
        .iter()
        .find(|(embedded, _)| *embedded == name)
        .map(|(_, bytes)| bytes.to_vec())
}

type Key = RenderKey;

type RendererMap = HashMap<String, (String, Arc<Vec<u8>>)>;

#[cfg(feature = "perf-harness")]
type RenderPayload = (Key, crate::perf::track::AsyncGuard);
#[cfg(not(feature = "perf-harness"))]
type RenderPayload = Key;

enum RenderCommand {
    BindRuntime(Arc<Runtime>),
    Render(RenderPayload),
    ResetInstances,
}

/// Dynamic renderer bridge shared by every desktop preview, executing any
/// enabled plugin's `contributes.renderers` on a background thread using the
/// session [`super::plugins::PluginManager`]'s shared Wasmtime runtime.
#[derive(Clone)]
pub struct Renderers {
    cache: Arc<Mutex<RenderCache>>,
    languages: Arc<Mutex<RendererMap>>,
    jobs: Sender<RenderCommand>,
    /// Pointer identity of the currently bound `PluginManager` so session
    /// switches cleanly rebind the shared runtime.
    bound_manager: Arc<Mutex<Option<usize>>>,
    /// Increases whenever a rendering finishes or plugin enablement changes.
    generation: Arc<AtomicU64>,
}

impl Global for Renderers {}

impl Renderers {
    /// Starts the background renderer worker thread.
    pub fn start() -> Self {
        let cache: Arc<Mutex<RenderCache>> =
            Arc::new(Mutex::new(RenderCache::new(MAX_CACHE_ENTRIES)));
        let languages: Arc<Mutex<RendererMap>> = Arc::default();
        let generation = Arc::new(AtomicU64::new(0));
        let (jobs, receiver) = channel::<RenderCommand>();
        let results = cache.clone();
        let langs_for_thread = languages.clone();
        let finished = generation.clone();
        let _ = std::thread::Builder::new()
            .name("refmd-renderers".into())
            .spawn(move || {
                let mut runtime: Option<Arc<Runtime>> = None;
                let mut instances: HashMap<(String, usize), Result<Instance<NoServices>, String>> =
                    HashMap::new();
                while let Ok(cmd) = receiver.recv() {
                    match cmd {
                        RenderCommand::BindRuntime(rt) => {
                            let same = runtime.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, &rt));
                            if !same {
                                instances.clear();
                                runtime = Some(rt);
                            }
                        }
                        RenderCommand::ResetInstances => {
                            instances.clear();
                        }
                        RenderCommand::Render(payload) => {
                            #[cfg(feature = "perf-harness")]
                            let (key, _perf_guard) = payload;
                            #[cfg(not(feature = "perf-harness"))]
                            let key = payload;
                            let target = langs_for_thread
                                .lock()
                                .ok()
                                .and_then(|map| map.get(&key.language).cloned());
                            let rendered = match target {
                                None => Rendered::Failed(tr("preview.renderer_off").to_string()),
                                Some((plugin_id, module_bytes)) => {
                                    let rt = match &runtime {
                                        Some(rt) => Ok(rt.clone()),
                                        None => {
                                            let cache = super::plugins::wasmtime_cache_dir();
                                            Runtime::with_cache(cache.as_deref())
                                                .or_else(|_| Runtime::new())
                                                .map(Arc::new)
                                                .inspect(|rt| {
                                                    runtime = Some(rt.clone());
                                                })
                                        }
                                    };
                                    match rt {
                                        Ok(rt) => {
                                            let out = render_with_plugin(
                                                &rt,
                                                &mut instances,
                                                &plugin_id,
                                                &module_bytes,
                                                &key,
                                            );
                                            #[cfg(feature = "perf-harness")]
                                            if !matches!(out, Rendered::Failed(_)) {
                                                crate::perf::track::record_plugin_rendered(
                                                    &plugin_id, "renderer",
                                                );
                                            }
                                            out
                                        }
                                        Err(error) => Rendered::Failed(error.to_string()),
                                    }
                                }
                            };
                            if let Ok(mut cache) = results.lock() {
                                cache.insert(key, rendered);
                            }
                            finished.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            });
        Self {
            cache,
            languages,
            jobs,
            bound_manager: Arc::default(),
            generation,
        }
    }

    /// Binds (or refreshes) the enabled renderer map and shared runtime from
    /// `manager`. Safe to call whenever plugin enablement or scope changes.
    pub fn bind_manager(&self, manager: &Rc<super::plugins::PluginManager>, _cx: &mut App) {
        let next_languages = manager.renderer_modules();
        set_rendered_languages(next_languages.keys().cloned());
        let languages_changed = self
            .languages
            .lock()
            .map(|mut guard| {
                let same = guard.len() == next_languages.len()
                    && guard.iter().all(|(lang, (id, bytes))| {
                        next_languages
                            .get(lang)
                            .is_some_and(|(nid, nbytes)| nid == id && Arc::ptr_eq(bytes, nbytes))
                    });
                if same {
                    false
                } else {
                    *guard = next_languages;
                    true
                }
            })
            .unwrap_or(false);

        let manager_id = Rc::as_ptr(manager) as usize;
        let manager_changed = self
            .bound_manager
            .lock()
            .map(|mut guard| {
                if *guard == Some(manager_id) {
                    false
                } else {
                    *guard = Some(manager_id);
                    true
                }
            })
            .unwrap_or(false);

        if manager_changed && let Ok(rt) = manager.shared_runtime() {
            let _ = self.jobs.send(RenderCommand::BindRuntime(rt));
        }
        if languages_changed || manager_changed {
            if let Ok(mut cache) = self.cache.lock() {
                cache.clear();
            }
            self.generation.fetch_add(1, Ordering::Relaxed);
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

    /// Clears all cached rendered diagrams/math and session renderer bindings
    /// (called on sign-out or account switch).
    pub fn clear_global(cx: &mut App) {
        set_rendered_languages(std::iter::empty());
        if let Some(renderers) = cx.try_global::<Self>() {
            if let Ok(mut cache) = renderers.cache.lock() {
                cache.clear();
            }
            if let Ok(mut languages) = renderers.languages.lock() {
                languages.clear();
            }
            if let Ok(mut bound) = renderers.bound_manager.lock() {
                *bound = None;
            }
            let _ = renderers.jobs.send(RenderCommand::ResetInstances);
            renderers.generation.fetch_add(1, Ordering::Relaxed);
        }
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
        let has_renderer = self
            .languages
            .lock()
            .is_ok_and(|langs| langs.contains_key(&key.language));
        if !has_renderer {
            return Rendered::Failed(tr("preview.renderer_off").to_string());
        }
        cache.insert(key.clone(), Rendered::Pending);
        #[cfg(feature = "perf-harness")]
        let payload = (key.clone(), crate::perf::track::begin_async());
        #[cfg(not(feature = "perf-harness"))]
        let payload = key.clone();
        let _ = self.jobs.send(RenderCommand::Render(payload));
        Rendered::Pending
    }

    /// The outcome of rendering a block, once it is known: its size, or why
    /// it failed.
    #[cfg(test)]
    pub fn rendered(
        &self,
        language: &str,
        source: &str,
        dark: bool,
    ) -> Option<Result<(f32, f32), String>> {
        let cache = self.cache.lock().ok()?;
        let (_, rendered) = cache.iter().find(|(key, _)| {
            key.language == language
                && key.source == source
                && serde_json::from_str::<serde_json::Value>(&key.theme)
                    .is_ok_and(|theme| crate::shared::plugins::theme_is_dark(&theme) == dark)
        })?;
        match rendered {
            Rendered::Pending => None,
            Rendered::Image(_, width, height) => Some(Ok((*width, *height))),
            Rendered::View { .. } => Some(Ok((RENDER_WIDTH as f32, 0.))),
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

fn render_with_plugin(
    runtime: &Runtime,
    instances: &mut HashMap<(String, usize), Result<Instance<NoServices>, String>>,
    plugin_id: &str,
    module_bytes: &Arc<Vec<u8>>,
    key: &Key,
) -> Rendered {
    let instance_key = (plugin_id.to_owned(), Arc::as_ptr(module_bytes) as usize);
    let instance = instances.entry(instance_key).or_insert_with(|| {
        let plugin: LoadedPlugin = runtime
            .load(module_bytes)
            .map_err(|error| error.to_string())?;
        Instance::new(runtime, &plugin, Grants::default(), NoServices)
            .map_err(|error| error.to_string())
    });
    let instance = match instance {
        Ok(instance) => instance,
        Err(error) => return Rendered::Failed(error.clone()),
    };
    match instance.request(
        "render",
        json!({
            "language": key.language,
            "source": key.source,
            "theme": serde_json::from_str::<Value>(&key.theme).unwrap_or(Value::Null),
            "width": RENDER_WIDTH,
        }),
        Vec::new(),
        TIME_LIMIT,
    ) {
        Ok(result) => match result["svg"].as_str() {
            Some(svg) if svg.len() > MAX_SVG => {
                Rendered::Failed("the drawing is larger than 4 MiB".to_owned())
            }
            Some(svg) => Rendered::from_svg(svg),
            None if result["template"].is_string() => Rendered::View {
                plugin: plugin_id.to_owned(),
                view: key.language.clone(),
                answer: result,
            },
            None => Rendered::Failed("no svg or view".to_owned()),
        },
        Err(error) => Rendered::Failed(error.to_string()),
    }
}

/// Plugins that render receive no host services.
struct NoServices;

impl Services for NoServices {
    fn engine(&mut self, _: &str, _: &Value) -> Result<Value, PluginError> {
        Err(PluginError::denied("no host services"))
    }
    fn client(&mut self, _: &str, _: &Value, _: bool) -> Result<Value, PluginError> {
        Err(PluginError::denied("no host services"))
    }
    fn fetch(&mut self, _: &Value) -> Result<Value, PluginError> {
        Err(PluginError::denied("no network"))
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
    invalidation_epoch: Arc<AtomicU64>,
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
            invalidation_epoch: Arc::new(AtomicU64::new(0)),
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
                let image = loop {
                    let start_epoch = images.invalidation_epoch.load(Ordering::Relaxed);
                    let fetched = refmd_engine::session::run_blocking(
                        api.fetch_attachment(workspace, attachment),
                    );
                    let candidate = match fetched {
                        Ok(Ok(())) => images.load(attachment).unwrap_or_else(|| {
                            Rendered::Failed(tr("preview.attachment_unreadable").into())
                        }),
                        Ok(Err(error)) => Rendered::Failed(error.to_string()),
                        Err(error) => Rendered::Failed(error.to_string()),
                    };
                    if matches!(candidate, Rendered::Failed(_))
                        && images.invalidation_epoch.load(Ordering::Relaxed) != start_epoch
                    {
                        continue;
                    }
                    break candidate;
                };
                if let Ok(mut cache) = images.cache.lock() {
                    cache.insert(attachment, image);
                }
                images.generation.fetch_add(1, Ordering::Relaxed);
            });
        Rendered::Pending
    }

    /// Clears cached failed image lookups so attachments whose chunks or
    /// manifests just arrived from sync are fetched again.
    fn invalidate_failed(&self) {
        self.invalidation_epoch.fetch_add(1, Ordering::Relaxed);
        let removed = if let Ok(mut cache) = self.cache.lock() {
            let before = cache.len();
            cache.retain(|_, rendered| !matches!(rendered, Rendered::Failed(_)));
            cache.len() != before
        } else {
            false
        };
        if removed {
            self.generation.fetch_add(1, Ordering::Relaxed);
        }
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
        Some(crate::shared::preview::attached_image(data.to_vec()))
    }
}

impl BlockRenderer for Renderers {
    fn renders(&self, language: &str) -> bool {
        self.languages
            .lock()
            .is_ok_and(|langs| langs.contains_key(language))
    }

    fn get(&self, language: &str, source: &str, theme: &str) -> Rendered {
        Renderers::get(
            self,
            &Key {
                language: language.to_owned(),
                source: source.to_owned(),
                theme: theme.to_owned(),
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

    fn invalidate_failed(&self) {
        AttachmentImages::invalidate_failed(self);
    }

    #[cfg(test)]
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
