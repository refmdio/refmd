//! Web block renderers (`WebRenderers`) and plugin administration (`WebAdmin`).

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui_kit::App;
use js_sys::Uint8Array;
use serde_json::{Value, json};
use wasm_bindgen::{JsCast, JsValue};

use super::worker::window;
use super::{MAX_RENDER_CACHE, MAX_SVG, WebPlugins};
use crate::shared::plugins::manager::{Installed, Registry};
use crate::shared::preview::{
    BlockRenderer, RENDER_WIDTH, RenderCache, RenderKey, Rendered, TIME_LIMIT,
};

type Key = RenderKey;

#[cfg(feature = "perf-harness")]
type RenderJob = (Key, crate::perf::track::AsyncGuard);
#[cfg(not(feature = "perf-harness"))]
type RenderJob = Key;

/// preview's Markdown view reads them on any thread; the page renders.
pub struct WebRenderers {
    /// The languages rendered, and the plugin of each, which follow the
    /// plugins turned on and off.
    languages: Arc<Mutex<BTreeMap<String, String>>>,
    cache: Arc<Mutex<RenderCache>>,
    generation: Arc<AtomicU64>,
    jobs: mpsc::UnboundedSender<RenderJob>,
}

impl WebRenderers {
    /// Starts rendering with `plugins` as blocks ask for it.
    pub fn start(plugins: &Rc<WebPlugins>, cx: &mut App) -> Arc<Self> {
        let app = cx.to_async();
        let (jobs, mut queued) = mpsc::unbounded::<RenderJob>();
        let renderers = Arc::new(Self {
            languages: Arc::new(Mutex::new(plugins.renderers())),
            cache: Arc::new(Mutex::new(RenderCache::new(MAX_RENDER_CACHE))),
            generation: Arc::new(AtomicU64::new(0)),
            jobs,
        });
        let (plugins, cache, generation, languages) = (
            plugins.clone(),
            renderers.cache.clone(),
            renderers.generation.clone(),
            renderers.languages.clone(),
        );
        wasm_bindgen_futures::spawn_local(async move {
            // One sequential task per plugin so a slow renderer never stalls
            // other plugins, and `self.cache` deduplicates pending keys without
            // permanently failing documents that contain >32 code blocks.
            let mut per_plugin: HashMap<String, mpsc::UnboundedSender<RenderJob>> = HashMap::new();
            while let Some(job) = queued.next().await {
                #[cfg(feature = "perf-harness")]
                let key_ref = &job.0;
                #[cfg(not(feature = "perf-harness"))]
                let key_ref = &job;
                let plugin = languages
                    .lock()
                    .ok()
                    .and_then(|languages| languages.get(&key_ref.language).cloned());
                let Some(plugin) = plugin else {
                    continue;
                };
                let sender = per_plugin.entry(plugin.clone()).or_insert_with(|| {
                    let (tx, mut rx) = mpsc::unbounded::<RenderJob>();
                    let (plugins, cache, generation, app, plugin_id) = (
                        plugins.clone(),
                        cache.clone(),
                        generation.clone(),
                        app.clone(),
                        plugin.clone(),
                    );
                    wasm_bindgen_futures::spawn_local(async move {
                        while let Some(job) = rx.next().await {
                            #[cfg(feature = "perf-harness")]
                            let (key, _perf_guard) = job;
                            #[cfg(not(feature = "perf-harness"))]
                            let key = job;
                            let result = plugins
                                .send(
                                    &plugin_id,
                                    "render",
                                    json!({
                                        "language": key.language,
                                        "source": key.source,
                                        "theme": serde_json::from_str::<Value>(&key.theme)
                                            .unwrap_or(Value::Null),
                                        "width": RENDER_WIDTH,
                                    }),
                                    Vec::new(),
                                    TIME_LIMIT.as_millis() as f64,
                                )
                                .await;
                            let rendered = match result {
                                Ok(result) => match result["svg"].as_str() {
                                    Some(svg) if svg.len() > MAX_SVG => Rendered::Failed(
                                        "the drawing is larger than 4 MiB".to_owned(),
                                    ),
                                    // Text beyond the bundled font is drawn with the
                                    // subsets that cover it, as outlines.
                                    Some(svg) if !svg.is_ascii() => {
                                        let loaded =
                                            app.update(|cx| crate::web::fonts::ensure(svg, cx));
                                        loaded.await;
                                        let svg = app
                                            .update(|cx| crate::web::fonts::outline_text(svg, cx));
                                        Rendered::from_svg(&svg)
                                    }
                                    Some(svg) => Rendered::from_svg(svg),
                                    None if result["template"].is_string() => Rendered::View {
                                        plugin: plugin_id.clone(),
                                        view: key.language.clone(),
                                        answer: result,
                                    },
                                    None => Rendered::Failed(
                                        "the plugin returned no drawing".to_owned(),
                                    ),
                                },
                                Err(error) => Rendered::Failed(error.to_string()),
                            };
                            if !matches!(rendered, Rendered::Failed(_)) {
                                #[cfg(feature = "perf-harness")]
                                crate::perf::track::record_plugin_rendered(&plugin_id, "renderer");
                            }
                            if let Ok(mut cache) = cache.lock() {
                                cache.insert(key, rendered);
                            }
                            generation.fetch_add(1, Ordering::Relaxed);
                        }
                    });
                    tx
                });
                let _ = sender.unbounded_send(job);
            }
        });
        renderers
    }

    /// The languages that are rendered.
    pub fn languages(&self) -> Vec<String> {
        self.languages
            .lock()
            .map(|languages| languages.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Renders the languages of the plugins that are turned on now, drawing
    /// their blocks again.
    pub fn follow(&self, plugins: &WebPlugins) {
        if let Ok(mut languages) = self.languages.lock() {
            *languages = plugins.renderers();
        }
        if let Ok(mut cache) = self.cache.lock() {
            cache.clear();
        }
        self.generation.fetch_add(1, Ordering::Relaxed);
    }
}

impl BlockRenderer for WebRenderers {
    fn renders(&self, language: &str) -> bool {
        self.languages
            .lock()
            .is_ok_and(|languages| languages.contains_key(language))
    }

    fn get(&self, language: &str, source: &str, theme: &str) -> Rendered {
        let key = Key {
            language: language.to_owned(),
            source: source.to_owned(),
            theme: theme.to_owned(),
        };
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(rendered) = cache.get(&key) {
            return rendered.clone();
        }
        cache.insert(key.clone(), Rendered::Pending);
        #[cfg(feature = "perf-harness")]
        let _ = self
            .jobs
            .unbounded_send((key, crate::perf::track::begin_async()));
        #[cfg(not(feature = "perf-harness"))]
        let _ = self.jobs.unbounded_send(key);
        Rendered::Pending
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    fn busy(&self) -> bool {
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

/// The plugins sheet in the web client: the page's registry, the engine
/// worker's workspaces and recommendations, downloads with the browser, which
/// the module's server must allow, and module files the user picks.
pub struct WebAdmin {
    pub plugins: Rc<WebPlugins>,
    pub renderers: Arc<WebRenderers>,
    pub bridge: Rc<crate::web::bridge::Bridge>,
}

impl crate::shared::plugins::panel::PluginAdmin for WebAdmin {
    fn registry(&self) -> &Registry {
        self.plugins.registry()
    }

    fn workspaces(&self) -> crate::shared::Reply<Vec<(String, String)>> {
        let reply = self.bridge.call(refmd_web_api::Call::Workspaces);
        Box::pin(async move {
            match reply.await? {
                refmd_web_api::Reply::Workspaces { workspaces } => {
                    let items: Vec<crate::shared::WorkspaceItem> = workspaces
                        .into_iter()
                        .filter_map(|workspace| {
                            Some(crate::shared::WorkspaceItem {
                                workspace: crate::shared::ItemId::decode(&workspace.id)?,
                                name: workspace.name,
                                pending: workspace.pending,
                                can_edit: workspace.can_edit,
                                personal: workspace.personal,
                                permissions: workspace.permissions,
                                owned_by_other: workspace.owned_by_other,
                                owner_name: workspace.owner_name,
                            })
                        })
                        .collect();
                    Ok(items
                        .iter()
                        .map(|workspace| {
                            (
                                workspace.workspace.encode(),
                                crate::shared::workbench::workspace_display_name(workspace, &items)
                                    .to_string(),
                            )
                        })
                        .collect())
                }
                _ => Err(crate::i18n::tr("web.unexpected").to_string()),
            }
        })
    }

    fn download(&self, url: url::Url, _: &mut App) -> crate::shared::Reply<Vec<u8>> {
        Box::pin(async move { download(url.as_str()).await })
    }

    fn pick_module(
        &self,
        _: &mut gpui_kit::Window,
        _: &mut App,
    ) -> crate::shared::Reply<Option<Vec<u8>>> {
        Box::pin(async move {
            Ok(crate::web_backend::pick_file()
                .await?
                .map(|(_, module)| module))
        })
    }

    fn enabled_changed(&self, _: &Installed, _: bool, _: &mut App) {
        self.renderers.follow(&self.plugins);
        crate::web_backend::set_rendered_languages(self.renderers.languages());
    }

    fn logs(&self, plugin: &str) -> Vec<refmd_plugins::wasi::LogEntry> {
        self.plugins.logs(plugin)
    }

    fn clear_logs(&self, plugin: &str) {
        self.plugins.clear_logs(plugin);
    }
}

/// Downloads a module with the browser.
async fn download(url: &str) -> Result<Vec<u8>, String> {
    use wasm_bindgen_futures::JsFuture;
    let failed = |error: JsValue| {
        crate::i18n::tr_with(
            "plugins.download_failed",
            &[("error", &format!("{error:?}"))],
        )
        .to_string()
    };
    let response: web_sys::Response = JsFuture::from(window().fetch_with_str(url))
        .await
        .map_err(failed)?
        .dyn_into()
        .map_err(failed)?;
    if response.status() != 200 {
        return Err(crate::i18n::tr_with(
            "plugins.download_status",
            &[("status", &response.status().to_string())],
        )
        .to_string());
    }
    let buffer = JsFuture::from(response.array_buffer().map_err(failed)?)
        .await
        .map_err(failed)?;
    Ok(Uint8Array::new(&buffer).to_vec())
}
