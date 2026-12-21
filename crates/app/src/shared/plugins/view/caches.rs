//! Thread-local LRU caches and bounded per-plugin diagnostic report store for [`super::PluginView`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::Hasher as _;
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Mutex};

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;
use sha2::{Digest as _, Sha256};

use super::helpers;
use super::{MAX_REPORT_LINE_BYTES, MAX_REPORT_LINES_PER_PLUGIN, MAX_REPORT_PLUGINS, RENDER_WIDTH};
use crate::shared::lru::BoundedLru as LruCache;
use crate::shared::plugins::Host;
use crate::shared::plugins::template::Templates;
use crate::shared::theme_style::{InlineStyle, Stylesheet, Vocabulary};

type SvgCacheEntry = Option<(Arc<Image>, f32, f32)>;

thread_local! {
    /// Stylesheets by plugin and text: the plugin's and the default for its
    /// views (bounded LRU; inline `style="..."` never enters this cache).
    static SHEETS: RefCell<LruCache<(String, u64), Rc<Stylesheet>>> =
        RefCell::new(LruCache::new(64, 16 * 1024 * 1024));
    /// Parsed inline `style="..."` declaration lists keyed by exact string
    /// (bounded LRU, preventing cross-plugin hash collisions).
    static INLINE_STYLES: RefCell<LruCache<String, Rc<InlineStyle>>> =
        RefCell::new(LruCache::new(256, 256 * 1024));
    /// Templates by plugin and a hash of its templates and messages (bounded LRU).
    static TEMPLATES: RefCell<LruCache<(String, u64), Rc<Templates>>> =
        RefCell::new(LruCache::new(64, 32 * 1024 * 1024));
    /// Compiled `marks` regular expressions for `<refmd-markdown>` (bounded LRU).
    static MARKS_REGEX: RefCell<LruCache<String, Option<Rc<regex::Regex>>>> =
        RefCell::new(LruCache::new(128, 8 * 1024 * 1024));
    /// Sanitized inline `<svg>` images keyed by SHA-256 of raw markup (bounded LRU).
    static SVG_IMAGE_CACHE: RefCell<LruCache<[u8; 32], SvgCacheEntry>> =
        RefCell::new(LruCache::new(128, 16 * 1024 * 1024));
}

/// Bounded per-plugin diagnostic reports (template failures, markup drops,
/// stylesheet issues) surfaced in the Plugins settings panel (`docs/plugins.md`).
static PLUGIN_REPORTS: LazyLock<Mutex<HashMap<String, Vec<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Records deduplicated, byte-bounded diagnostic lines for `plugin` in the
/// shared report store.
pub(crate) fn record_plugin_report(plugin: &str, lines: impl IntoIterator<Item = String>) {
    let Ok(mut reports) = PLUGIN_REPORTS.lock() else {
        return;
    };
    if !reports.contains_key(plugin) && reports.len() >= MAX_REPORT_PLUGINS {
        return;
    }
    let bucket = reports.entry(plugin.to_owned()).or_default();
    for raw in lines {
        if bucket.len() >= MAX_REPORT_LINES_PER_PLUGIN {
            break;
        }
        let line = helpers::truncate_report_line(raw, MAX_REPORT_LINE_BYTES);
        if !bucket.contains(&line) {
            bucket.push(line);
        }
    }
}

/// Returns recorded diagnostic report lines for `plugin`.
pub(crate) fn plugin_report(plugin: &str) -> Vec<String> {
    PLUGIN_REPORTS
        .lock()
        .ok()
        .and_then(|reports| reports.get(plugin).cloned())
        .unwrap_or_default()
}

/// Clears recorded diagnostic report lines for `plugin`.
pub(crate) fn clear_plugin_report(plugin: &str) {
    if let Ok(mut reports) = PLUGIN_REPORTS.lock() {
        reports.remove(plugin);
    }
}

/// Formats stylesheet report diagnostics into human-readable lines.
pub(super) fn format_style_report(report: &crate::shared::theme_style::StyleReport) -> Vec<String> {
    use crate::shared::theme_style::Issue;
    let mut lines = Vec::new();
    for name in &report.unknown_names {
        lines.push(format!("style.css: unknown part {name:?}"));
    }
    for (line, issue) in &report.issues {
        let msg = match issue {
            Issue::Selector(s) => format!("style.css:{line}: unsupported selector {s:?}"),
            Issue::Property(p) => format!("style.css:{line}: unsupported property {p:?}"),
            Issue::Value(v) => format!("style.css:{line}: unsupported value {v:?}"),
            Issue::AtRule(r) => format!("style.css:{line}: unsupported at-rule {r:?}"),
        };
        lines.push(msg);
    }
    lines
}

/// Clears cached plugin stylesheets, inline styles, templates, regexes,
/// sanitized SVGs, SVG icons, and recorded diagnostic reports (on sign-out or
/// account switch).
pub(crate) fn clear_caches() {
    SHEETS.with(|sheets| sheets.borrow_mut().clear());
    INLINE_STYLES.with(|inline| inline.borrow_mut().clear());
    TEMPLATES.with(|templates| templates.borrow_mut().clear());
    MARKS_REGEX.with(|regexes| regexes.borrow_mut().clear());
    SVG_IMAGE_CACHE.with(|svgs| svgs.borrow_mut().clear());
    crate::shared::plugins::icon::clear_svg_icons();
    if let Ok(mut reports) = PLUGIN_REPORTS.lock() {
        reports.clear();
    }
}

/// Returns a cached compiled regex for `<refmd-markdown marks="...">` with
/// bounded NFA/DFA memory limits.
pub(super) fn marks_regex(pattern: &str) -> Option<Rc<regex::Regex>> {
    MARKS_REGEX.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(entry) = cache.get(&pattern.to_owned()) {
            return entry;
        }
        let compiled = regex::RegexBuilder::new(pattern)
            .size_limit(512 * 1024)
            .dfa_size_limit(512 * 1024)
            .build()
            .ok()
            .map(Rc::new);
        cache.insert(
            pattern.to_owned(),
            compiled.clone(),
            pattern.len().saturating_add(1024),
        );
        compiled
    })
}

/// Returns a cached parsed inline `style="..."` declaration list.
pub(super) fn inline_style(text: &str) -> Rc<InlineStyle> {
    let key = text.to_owned();
    INLINE_STYLES.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(cached) = cache.get(&key) {
            return cached;
        }
        let parsed = Rc::new(InlineStyle::parse(text));
        cache.insert(key, parsed.clone(), text.len().saturating_add(64));
        parsed
    })
}

/// Returns a cached sanitized inline SVG image and its intrinsic `(width, height)`.
pub(super) fn cached_inline_svg(markup: &str) -> Option<(Arc<Image>, f32, f32)> {
    let key: [u8; 32] = Sha256::digest(markup.as_bytes()).into();
    SVG_IMAGE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(entry) = cache.get(&key) {
            return entry;
        }
        let entry = refmd_plugins::sanitize::sanitize_svg(markup)
            .ok()
            .map(|clean| {
                let (width, height) = svg_size(&clean);
                let bytes = clean.into_bytes();
                let image = Arc::new(gpui_kit::Image::from_bytes(
                    gpui_kit::ImageFormat::Svg,
                    bytes,
                ));
                (image, width, height)
            });
        let byte_len = entry.as_ref().map_or(0, |(img, _, _)| img.bytes().len());
        cache.insert(key, entry.clone(), byte_len);
        entry
    })
}

pub(super) fn hash_of(text: &impl std::hash::Hash) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// A stylesheet of `plugin`'s views, parsed once per text.
pub(super) fn sheet(plugin: &str, text: &str) -> Rc<Stylesheet> {
    let key = (plugin.to_owned(), hash_of(&text));
    SHEETS.with(|sheets| {
        let mut sheets = sheets.borrow_mut();
        if let Some(cached) = sheets.get(&key) {
            return cached;
        }
        let parsed = Rc::new(Stylesheet::parse_for_plugin(
            text,
            &Vocabulary::version(1),
            plugin,
        ));
        sheets.insert(key, parsed.clone(), text.len().saturating_add(256));
        parsed
    })
}

/// Resolves `(background, color)` declared in `plugin`'s cached stylesheet for
/// an inline `span` carrying `class` (used by `contributes.inline` chips).
pub(crate) fn resolve_inline_class_colors(
    host: &Host,
    plugin: &str,
    class: &str,
    cx: &App,
) -> (Option<Hsla>, Option<Hsla>) {
    let Some(css) = host
        .installed()
        .into_iter()
        .find(|installed| installed.id == plugin)
        .and_then(|installed| installed.manifest.style)
    else {
        return (None, None);
    };
    let parsed = sheet(plugin, &css);
    let own = [("id", plugin)];
    let attrs = [("class", class)];
    let chain = [
        crate::shared::theme_style::Part::new("window"),
        crate::shared::theme_style::Part::new("plugin-view").attributes(&own),
        crate::shared::theme_style::Part::new("span").attributes(&attrs),
    ];
    let dark = cx.theme().is_dark();
    let variables = crate::shared::appearance::Appearance::variables_rc(cx);
    let resolved = parsed.style(&chain, dark, &variables);
    let bg = resolved.background.and_then(|bg| match bg {
        crate::shared::theme_values::Background::Color(c) => Some(c),
        _ => None,
    });
    (bg, resolved.color)
}

/// A plugin's templates, read once per text.
pub(super) fn templates_of(host: &Host, plugin: &str) -> Rc<Templates> {
    let manifest = host
        .installed()
        .into_iter()
        .find(|installed| installed.id == plugin)
        .map(|installed| installed.manifest);
    let (sources, messages) = manifest
        .map(|manifest| (manifest.templates, manifest.messages))
        .unwrap_or_default();
    let approx_bytes: usize = sources
        .values()
        .map(String::len)
        .chain(messages.values().flat_map(|m| m.values().map(String::len)))
        .sum();
    let key = (plugin.to_owned(), hash_of(&(&sources, &messages)));
    TEMPLATES.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(cached) = cache.get(&key) {
            return cached;
        }
        let built = Rc::new(Templates::new(&sources, &messages));
        cache.insert(key, built.clone(), approx_bytes.saturating_add(512));
        built
    })
}

/// The intrinsic size of an SVG, from its `width` and `height` or its
/// `viewBox`, limited to the render width.
pub fn svg_size(svg: &str) -> (f32, f32) {
    let (mut width, mut height) =
        refmd_plugins::sanitize::svg_dimensions(svg).unwrap_or((RENDER_WIDTH as f32, 200.));
    let limit = RENDER_WIDTH as f32;
    if width > limit {
        height *= limit / width;
        width = limit;
    }
    (width.max(1.), height.max(1.))
}
