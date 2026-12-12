//! Export context preparation: active RefMD theme palette extraction, CJK/Latin
//! font gathering for embedded PDF generation (on-demand subsets on Web, system
//! CJK font discovery on Desktop), and embedded attachment image resolution.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use base64ct::{Base64, Encoding as _};
use futures::future::LocalBoxFuture;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{App, AppContext as _, AsyncApp, Hsla, ImageFormat, Rgba};
use serde_json::{Value, json};

use super::attachments::{AttachmentKind, AttachmentSource};
use super::backend::Backend;
use super::model::ItemId;
use super::preview::{BlockRenderer, Rendered, attachment_key};
use super::publish;

/// Maximum total decoded bytes of attached images embedded into a single export (24 MiB).
const MAX_EXPORT_MEDIA_BYTES: usize = 24 * 1024 * 1024;
/// Polling interval while waiting for plugin block renderers during export.
const EXPORT_RENDER_STEP: Duration = Duration::from_millis(100);
/// Maximum polling steps (15 seconds) while waiting for plugin block renderers.
const EXPORT_RENDER_STEPS: usize = 150;
/// Maximum single system font file read on Desktop for PDF fallback embedding (24 MiB).
#[cfg(not(target_arch = "wasm32"))]
const MAX_DESKTOP_FONT_BYTES: u64 = 24 * 1024 * 1024;

/// How the active RefMD theme should be applied to an exported document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExportThemeMode {
    /// Apply the active RefMD theme colors as-is (including dark page background).
    #[default]
    App,
    /// Preserve the theme's accent and heading feel on a print-friendly white page.
    Print,
    /// Minimal unstyled output.
    Plain,
}

impl ExportThemeMode {
    pub const ALL: [Self; 3] = [Self::App, Self::Print, Self::Plain];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Print => "print",
            Self::Plain => "plain",
        }
    }
}

/// Paper size for PDF exports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExportPaperSize {
    #[default]
    A4,
    Letter,
    A5,
}

impl ExportPaperSize {
    pub const ALL: [Self; 3] = [Self::A4, Self::Letter, Self::A5];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::A4 => "a4",
            Self::Letter => "letter",
            Self::A5 => "a5",
        }
    }
}

/// User-selected export options passed alongside a plugin `process.export` request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DocumentExportOptions {
    pub theme_mode: ExportThemeMode,
    pub page_size: ExportPaperSize,
    pub toc: bool,
    pub page_numbers: bool,
}

impl Default for DocumentExportOptions {
    fn default() -> Self {
        Self {
            theme_mode: ExportThemeMode::App,
            page_size: ExportPaperSize::A4,
            toc: false,
            page_numbers: true,
        }
    }
}

impl DocumentExportOptions {
    pub fn to_json(self, language: &str) -> Value {
        json!({
            "theme_mode": self.theme_mode.as_str(),
            "page_size": self.page_size.as_str(),
            "toc": self.toc,
            "page_numbers": self.page_numbers,
            "language": language,
        })
    }
}

/// Converts a GPUI `Hsla` color to a 6-digit `#rrggbb` hex string.
fn hex_rgb(color: Hsla) -> String {
    let [r, g, b] = rgb_u8(color);
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn rgb_u8(color: Hsla) -> [u8; 3] {
    let rgba = Rgba::from(color);
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    [byte(rgba.r), byte(rgba.g), byte(rgba.b)]
}

/// Returns the background RGB `[r, g, b]` to paint behind rasterized diagrams
/// and SVG attachments for `mode`.
pub fn diagram_bg_rgb(mode: ExportThemeMode, cx: &App) -> [u8; 3] {
    match mode {
        ExportThemeMode::App => rgb_u8(cx.theme().background),
        ExportThemeMode::Print | ExportThemeMode::Plain => [255, 255, 255],
    }
}

/// Returns the JSON theme descriptor passed to plugin block renderers
/// (`mermaid`, `math`, etc.) so rendered diagrams match `mode`.
pub fn plugin_render_theme(mode: ExportThemeMode, cx: &App) -> String {
    match mode {
        ExportThemeMode::App => super::plugins::view_theme(cx).to_string(),
        ExportThemeMode::Print | ExportThemeMode::Plain => r#"{"mode":"light"}"#.to_owned(),
    }
}

/// Extracts the active RefMD theme palette (UI + syntax colors + fonts) as JSON
/// for themed PDF, HTML, and EPUB exports.
pub fn capture_theme_json(cx: &App) -> Value {
    let theme = cx.theme();
    let is_dark = theme.is_dark();
    let syntax = &theme.highlight_theme.style.syntax;
    let pick_syntax = |style: &Option<gpui_kit::component::highlighter::ThemeStyle>| {
        style.as_ref().and_then(|s| s.color).map(hex_rgb)
    };
    let mut syntax_map = serde_json::Map::new();
    for (key, color) in [
        ("comment", pick_syntax(&syntax.comment)),
        ("keyword", pick_syntax(&syntax.keyword)),
        ("string", pick_syntax(&syntax.string)),
        ("number", pick_syntax(&syntax.number)),
        ("function", pick_syntax(&syntax.function)),
        ("type", pick_syntax(&syntax.type_)),
        ("operator", pick_syntax(&syntax.operator)),
        ("variable", pick_syntax(&syntax.variable)),
        ("constant", pick_syntax(&syntax.constant)),
        ("attribute", pick_syntax(&syntax.attribute)),
        ("preproc", pick_syntax(&syntax.preproc)),
    ] {
        if let Some(hex) = color {
            syntax_map.insert(key.to_owned(), Value::String(hex));
        }
    }

    let code_bg = theme
        .highlight_theme
        .style
        .editor_background
        .unwrap_or(theme.secondary);
    let code_fg = theme
        .highlight_theme
        .style
        .editor_foreground
        .unwrap_or(theme.foreground);

    json!({
        "is_dark": is_dark,
        "background": hex_rgb(theme.background),
        "surface": hex_rgb(theme.secondary),
        "foreground": hex_rgb(theme.foreground),
        "muted_foreground": hex_rgb(theme.muted_foreground),
        "accent": hex_rgb(theme.primary),
        "border": hex_rgb(theme.border),
        "code_background": hex_rgb(code_bg),
        "code_foreground": hex_rgb(code_fg),
        "font_family": theme.font_family.as_ref(),
        "mono_font_family": theme.mono_font_family.as_ref(),
        "syntax": Value::Object(syntax_map),
    })
}

/// Collects bundled Latin/Mono fonts and platform-appropriate CJK fallback fonts
/// as a JSON payload for `export-pdf`.
pub fn collect_pdf_fonts(title: &str, text: &str, cx: &mut App) -> LocalBoxFuture<'static, Value> {
    let combined = format!("{title}\n{text}");
    let main_b64 = Base64::encode_string(crate::LATIN_FONT);
    let mono_b64 = Base64::encode_string(crate::MONO_FONT);

    #[cfg(target_arch = "wasm32")]
    {
        let subsets_fut = crate::web::fonts::subset_faces_for_text(&combined, cx);
        Box::pin(async move {
            let subsets = subsets_fut.await;
            let fallbacks: Vec<Value> = subsets
                .into_iter()
                .map(|(name, bytes)| {
                    json!({
                        "name": name,
                        "content": Base64::encode_string(&bytes),
                    })
                })
                .collect();
            json!({
                "main": { "name": "IBMPlexSans-Regular.ttf", "content": main_b64 },
                "mono": { "name": "IBMPlexMono-Regular.ttf", "content": mono_b64 },
                "fallbacks": fallbacks,
            })
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = cx;
        let fallbacks = if needs_cjk_fallback(&combined) {
            find_desktop_cjk_fonts()
        } else {
            Vec::new()
        };
        Box::pin(futures::future::ready(json!({
            "main": { "name": "IBMPlexSans-Regular.ttf", "content": main_b64 },
            "mono": { "name": "IBMPlexMono-Regular.ttf", "content": mono_b64 },
            "fallbacks": fallbacks,
        })))
    }
}

/// Renders fenced code blocks handled by enabled `render` plugins (`mermaid`,
/// `math`, `canvas`, `bases`, or any third-party block renderer) into `media`
/// entries and replaces each rendered block with a Markdown image link.
///
/// For HTML exports (`prefer_svg == true`), crisp vector SVGs are preserved;
/// for PDF / DOCX / EPUB / ODT (`prefer_svg == false`), SVGs are rasterized to
/// 2x HiDPI PNGs on `diagram_bg` so CJK labels and complex filters render
/// reliably across all viewers. When `skip_math` is true (e.g. LaTeX / Typst),
/// `math` blocks are left as text so the exporter turns them into native math.
#[allow(clippy::too_many_arguments)]
pub async fn render_plugin_blocks_for_export(
    text: String,
    renderer: Option<Arc<dyn BlockRenderer>>,
    theme_str: String,
    diagram_bg: [u8; 3],
    prefer_svg: bool,
    skip_math: bool,
    media: &mut BTreeMap<String, String>,
    cx: &AsyncApp,
) -> String {
    let Some(renderer) = renderer else {
        return text;
    };
    let blocks: Vec<publish::CodeBlock> = publish::code_blocks(&text)
        .into_iter()
        .filter(|block| {
            if skip_math && block.language.eq_ignore_ascii_case("math") {
                return false;
            }
            renderer.renders(&block.language)
        })
        .collect();
    if blocks.is_empty() {
        return text;
    }

    enum RenderedAsset {
        Svg(Vec<u8>),
        Png(Vec<u8>),
    }

    let mut drawn: Vec<Option<Result<RenderedAsset, String>>> =
        (0..blocks.len()).map(|_| None).collect();
    for step in 0..=EXPORT_RENDER_STEPS {
        let mut waiting = false;
        for (block, slot) in blocks.iter().zip(drawn.iter_mut()) {
            if slot.is_some() {
                continue;
            }
            match renderer.get(&block.language, &block.source, &theme_str) {
                Rendered::Pending if step < EXPORT_RENDER_STEPS => waiting = true,
                Rendered::Pending => *slot = Some(Err("timed out".to_owned())),
                Rendered::Failed(err) => *slot = Some(Err(err)),
                Rendered::View { .. } => *slot = Some(Err("interactive view".to_owned())),
                Rendered::Image(image, _, _) => {
                    let asset = if prefer_svg && image.format() == ImageFormat::Svg {
                        Ok(RenderedAsset::Svg(image.bytes().to_vec()))
                    } else if image.format() == ImageFormat::Png {
                        Ok(RenderedAsset::Png(image.bytes().to_vec()))
                    } else if image.format() == ImageFormat::Svg {
                        let image = image.clone();
                        cx.background_spawn(async move {
                            publish::svg_to_png_on(image.bytes(), diagram_bg)
                                .map(RenderedAsset::Png)
                        })
                        .await
                    } else {
                        Err("unsupported format".to_owned())
                    };
                    *slot = Some(asset);
                }
            }
        }
        if !waiting {
            break;
        }
        cx.background_executor().timer(EXPORT_RENDER_STEP).await;
    }

    let mut replacements: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    let mut total_added = 0usize;
    for (idx, (block, slot)) in blocks.into_iter().zip(drawn).enumerate() {
        let Some(Ok(asset)) = slot else {
            continue;
        };
        let (ext, bytes) = match asset {
            RenderedAsset::Svg(b) => ("svg", b),
            RenderedAsset::Png(b) => ("png", b),
        };
        if bytes.is_empty() || total_added.saturating_add(bytes.len()) > MAX_EXPORT_MEDIA_BYTES {
            continue;
        }
        total_added += bytes.len();
        let path = format!("rendered/block-{idx}.{ext}");
        media.insert(path.clone(), Base64::encode_string(&bytes));
        let alt = publish::alt_text(&block.language, &block.source);
        replacements.push((block.range, format!("![{alt}]({path})")));
    }

    let mut out = text;
    for (range, replacement) in replacements.into_iter().rev() {
        out.replace_range(range, &replacement);
    }
    out
}

/// Resolves attached image references in `text` — both Markdown image links
/// (`![...](./attachments/...)`) and Wiki image embeds (`![[image.png]]` /
/// `![[image.png|caption]]`) — normalizing their paths to `attachments/<name>`
/// and populating `media` with base64-encoded image bytes.
///
/// When `prefer_svg` is false (PDF / DOCX / EPUB / ODT), attached `.svg` files
/// are rasterized to 2x PNG on `diagram_bg` so Japanese `<text>` and filters
/// render accurately across all target viewers.
#[allow(clippy::too_many_arguments)]
pub async fn prepare_export_media<B: Backend>(
    workspace: ItemId,
    resource: ItemId,
    text: &str,
    backend: &Rc<B>,
    attachment_source: Option<Rc<dyn AttachmentSource>>,
    prefer_svg: bool,
    diagram_bg: [u8; 3],
    cx: &AsyncApp,
) -> (String, BTreeMap<String, String>) {
    let Some(source) = attachment_source else {
        return (text.to_owned(), BTreeMap::new());
    };
    let attachments = backend
        .document_attachments(workspace, resource)
        .await
        .unwrap_or_default();
    if attachments.is_empty() {
        return (text.to_owned(), BTreeMap::new());
    }

    let mut referenced: BTreeMap<String, ItemId> = BTreeMap::new();
    let mut rewritten = rewrite_attachment_images(text, &attachments, |key, id| {
        referenced.insert(key.to_owned(), id);
    });

    let mut media = BTreeMap::new();
    let mut total_bytes = 0usize;
    let mut svg_renames: Vec<(String, String)> = Vec::new();
    for (idx, (key, id)) in referenced.into_iter().enumerate() {
        let Ok(Some(bytes)) = source.data(workspace, id).await else {
            continue;
        };
        if bytes.is_empty() {
            continue;
        }
        let is_svg = key.to_ascii_lowercase().ends_with(".svg") || looks_like_svg(&bytes);
        let (final_key, final_bytes) = if is_svg && !prefer_svg {
            let bytes_clone = bytes.clone();
            match cx
                .background_spawn(async move { publish::svg_to_png_on(&bytes_clone, diagram_bg) })
                .await
            {
                Ok(png) => {
                    let png_key = format!("attachments/svg-{idx}.png");
                    svg_renames.push((key, png_key.clone()));
                    (png_key, png)
                }
                Err(_) => (key, bytes),
            }
        } else {
            (key, bytes)
        };
        if total_bytes.saturating_add(final_bytes.len()) > MAX_EXPORT_MEDIA_BYTES {
            continue;
        }
        total_bytes += final_bytes.len();
        media.insert(final_key, Base64::encode_string(&final_bytes));
    }

    for (old_key, new_key) in svg_renames {
        rewritten = rewritten
            .replace(&format!("({old_key})"), &format!("({new_key})"))
            .replace(&format!("({old_key} "), &format!("({new_key} "));
    }
    (rewritten, media)
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(256)];
    let Ok(s) = std::str::from_utf8(head) else {
        return false;
    };
    let trimmed = s.trim_start();
    trimmed.starts_with("<svg") || (trimmed.starts_with("<?xml") && trimmed.contains("<svg"))
}

fn resolve_attachment_target<'a>(
    target: &str,
    attachments: &'a BTreeMap<String, ItemId>,
) -> Option<(&'a str, ItemId)> {
    let clean = target.trim().trim_start_matches("./");
    if let Some(key) = attachment_key(clean)
        && let Some((stored_key, &id)) = attachments.get_key_value(key)
    {
        return Some((stored_key.as_str(), id));
    }
    let with_prefix = format!("attachments/{clean}");
    if let Some((stored_key, &id)) = attachments.get_key_value(&with_prefix) {
        return Some((stored_key.as_str(), id));
    }
    let target_base = clean.rsplit('/').next().unwrap_or(clean);
    attachments.iter().find_map(|(k, &id)| {
        let base = k.rsplit('/').next().unwrap_or(k);
        base.eq_ignore_ascii_case(target_base)
            .then_some((k.as_str(), id))
    })
}

/// Rewrites Markdown image links (`![alt](url ...)`) and Wiki image embeds
/// (`![[target]]` / `![[target|alias]]`), skipping fenced code blocks and
/// inline code spans.
fn rewrite_attachment_images(
    text: &str,
    attachments: &BTreeMap<String, ItemId>,
    mut on_match: impl FnMut(&str, ItemId),
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<(u8, usize)> = None;

    for line in text.split_inclusive('\n') {
        if let Some(marker) = refmd_markdown::syntax::fence_marker(line) {
            match fence {
                None => fence = Some(marker),
                Some((ch, len)) if marker.0 == ch && marker.1 >= len => fence = None,
                Some(_) => {}
            }
            out.push_str(line);
            continue;
        }
        if fence.is_some() {
            out.push_str(line);
            continue;
        }
        let bytes = line.as_bytes();
        let mut i = 0;
        let mut copied = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'\\' => i = (i + 2).min(bytes.len()),
                b'`' => {
                    let run = bytes[i..].iter().take_while(|b| **b == b'`').count();
                    let ticks = &line[i..i + run];
                    match line[i + run..].find(ticks) {
                        Some(end) => i += run + end + run,
                        None => i += run,
                    }
                }
                b'!' if bytes.get(i + 1) == Some(&b'[') && bytes.get(i + 2) == Some(&b'[') => {
                    if let Some(close_rel) = line[i + 3..].find("]]") {
                        let inner = &line[i + 3..i + 3 + close_rel];
                        let (target, alias) = match inner.split_once('|') {
                            Some((t, a)) => (t.trim(), Some(a.trim())),
                            None => (inner.trim(), None),
                        };
                        if let Some((key, id)) = resolve_attachment_target(target, attachments) {
                            let file_name = key.strip_prefix("attachments/").unwrap_or(key);
                            if AttachmentKind::of(file_name, None) == AttachmentKind::Image {
                                on_match(key, id);
                                let alt = alias
                                    .filter(|a| !a.is_empty() && !is_size_spec(a))
                                    .unwrap_or(file_name);
                                out.push_str(&line[copied..i]);
                                out.push_str(&format!("![{alt}]({key})"));
                                copied = i + 3 + close_rel + 2;
                                i = copied;
                                continue;
                            }
                        }
                    }
                    i += 3;
                }
                b'!' if bytes.get(i + 1) == Some(&b'[') => {
                    if let Some((alt_end, url_start, url_end, close)) = parse_image_span(line, i) {
                        let raw_url = &line[url_start..url_end];
                        let clean_url = raw_url
                            .strip_prefix('<')
                            .and_then(|s| s.strip_suffix('>'))
                            .unwrap_or(raw_url);
                        if let Some((key, id)) = resolve_attachment_target(clean_url, attachments) {
                            let file_name = key.strip_prefix("attachments/").unwrap_or(key);
                            if AttachmentKind::of(file_name, None) == AttachmentKind::Image {
                                on_match(key, id);
                                out.push_str(&line[copied..i]);
                                out.push_str(&line[i..=alt_end]);
                                out.push('(');
                                out.push_str(key);
                                out.push_str(&line[url_end..=close]);
                                copied = close + 1;
                                i = close + 1;
                                continue;
                            }
                        }
                    }
                    i += 2;
                }
                _ => i += 1,
            }
        }
        out.push_str(&line[copied..]);
    }
    out
}

/// Returns `true` for Obsidian/RefMD wiki image width hints like `300` or `300x200`.
fn is_size_spec(alias: &str) -> bool {
    !alias.is_empty()
        && alias
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'x' || b == b'X')
}

/// Parses `![alt](url ...)` starting at `start` (pointing to `!`), returning
/// `(alt_close_bracket, url_start, url_end, close_paren)`.
fn parse_image_span(line: &str, start: usize) -> Option<(usize, usize, usize, usize)> {
    let bytes = line.as_bytes();
    let mut i = start + 2;
    let mut brackets = 1usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'[' => {
                brackets += 1;
                i += 1;
            }
            b']' => {
                brackets -= 1;
                if brackets == 0 {
                    break;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    if brackets != 0 || bytes.get(i + 1) != Some(&b'(') {
        return None;
    }
    let alt_end = i;
    let mut j = i + 2;
    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
        j += 1;
    }
    let url_start = j;
    let mut parens = 0usize;
    let mut url_end = None;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' => j += 2,
            b'(' => {
                parens += 1;
                j += 1;
            }
            b')' if parens == 0 => {
                let end = url_end.unwrap_or(j);
                return (end > url_start).then_some((alt_end, url_start, end, j));
            }
            b')' => {
                parens -= 1;
                j += 1;
            }
            b if b.is_ascii_whitespace() && parens == 0 && url_end.is_none() => {
                url_end = Some(j);
                j += 1;
            }
            _ => j += 1,
        }
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn needs_cjk_fallback(text: &str) -> bool {
    text.chars().any(|c| (c as u32) > 0x024F)
}

/// Locates the best available Japanese/CJK vector font installed on the desktop OS.
#[cfg(not(target_arch = "wasm32"))]
fn find_desktop_cjk_fonts() -> Vec<Value> {
    let candidates = discover_cjk_font_candidates();
    for (path, face_index) in candidates {
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.len() == 0 || meta.len() > MAX_DESKTOP_FONT_BYTES {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&path) {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "cjk.otf".to_owned());
            let mut entry = json!({
                "name": name,
                "content": Base64::encode_string(&bytes),
            });
            if let Some(idx) = face_index {
                entry["face_index"] = json!(idx);
            }
            return vec![entry];
        }
    }
    Vec::new()
}

/// Returns prioritized `(path, optional_face_index)` candidates for CJK fonts.
#[cfg(not(target_arch = "wasm32"))]
fn discover_cjk_font_candidates() -> Vec<(std::path::PathBuf, Option<u64>)> {
    use std::path::PathBuf;

    // 1. Fast direct paths for common Japanese/CJK system fonts on macOS/Windows/Linux.
    let mut direct: Vec<(PathBuf, Option<u64>)> = Vec::new();
    #[cfg(target_os = "macos")]
    {
        for (p, idx) in [
            ("/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc", Some(0)),
            ("/System/Library/Fonts/Hiragino Sans GB.ttc", Some(0)),
            (
                "/System/Library/Fonts/Supplemental/Hiragino Kaku Gothic ProN W3.ttc",
                Some(0),
            ),
            ("/Library/Fonts/Arial Unicode.ttf", None),
        ] {
            direct.push((PathBuf::from(p), idx));
        }
    }
    #[cfg(target_os = "windows")]
    {
        for (p, idx) in [
            ("C:\\Windows\\Fonts\\BIZ-UDGothicR.ttc", Some(0)),
            ("C:\\Windows\\Fonts\\YuGothR.ttc", Some(0)),
            ("C:\\Windows\\Fonts\\meiryo.ttc", Some(0)),
            ("C:\\Windows\\Fonts\\msgothic.ttc", Some(0)),
        ] {
            direct.push((PathBuf::from(p), idx));
        }
    }
    #[cfg(target_os = "linux")]
    {
        for (p, idx) in [
            ("/usr/share/fonts/noto-cjk/NotoSansCJKjp-Regular.otf", None),
            (
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                Some(0),
            ),
            ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", Some(0)),
            (
                "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
                Some(0),
            ),
            (
                "/usr/share/fonts/google-noto-sans-jp-fonts/NotoSansJP-Regular.otf",
                None,
            ),
            ("/usr/share/fonts/TTF/NotoSansJP-Regular.ttf", None),
            ("/usr/share/fonts/OTF/IPAexGothic.ttf", None),
            ("/usr/share/fonts/ipa-ex-gothic/ipaexg.ttf", None),
            ("/usr/share/fonts/opentype/ipafont-gothic/ipag.ttf", None),
            (
                "/usr/share/fonts/truetype/takao-gothic/TakaoPGothic.ttf",
                None,
            ),
            ("/usr/share/fonts/droid/DroidSansFallbackFull.ttf", None),
        ] {
            direct.push((PathBuf::from(p), idx));
        }
    }

    let mut out: Vec<(PathBuf, Option<u64>)> =
        direct.into_iter().filter(|(p, _)| p.is_file()).collect();

    // 2. Bounded scan of OS font directories for any Japanese/CJK font by filename priority.
    let mut roots: Vec<PathBuf> = Vec::new();
    #[cfg(target_os = "linux")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(home).join(".local/share/fonts"));
        }
        roots.push(PathBuf::from("/usr/share/fonts"));
        roots.push(PathBuf::from("/usr/local/share/fonts"));
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(home).join("Library/Fonts"));
        }
        roots.push(PathBuf::from("/Library/Fonts"));
        roots.push(PathBuf::from("/System/Library/Fonts"));
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(windir) = std::env::var_os("WINDIR") {
            roots.push(PathBuf::from(windir).join("Fonts"));
        } else {
            roots.push(PathBuf::from("C:\\Windows\\Fonts"));
        }
    }

    let mut ranked: Vec<(u8, PathBuf, Option<u64>)> = Vec::new();
    let mut visited = 0usize;
    for root in roots {
        scan_font_dir(&root, 0, &mut visited, &mut ranked);
    }
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for (_, path, idx) in ranked {
        if !out.iter().any(|(existing, _)| existing == &path) {
            out.push((path, idx));
        }
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn scan_font_dir(
    dir: &std::path::Path,
    depth: usize,
    visited: &mut usize,
    out: &mut Vec<(u8, std::path::PathBuf, Option<u64>)>,
) {
    const MAX_VISITED: usize = 2048;
    if depth > 4 || *visited >= MAX_VISITED {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if *visited >= MAX_VISITED {
            return;
        }
        *visited += 1;
        let path = entry.path();
        if path.is_dir() {
            scan_font_dir(&path, depth + 1, visited, out);
            continue;
        }
        let Some(ext) = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
        else {
            continue;
        };
        if !matches!(ext.as_str(), "ttf" | "otf" | "ttc" | "otc") {
            continue;
        }
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.to_ascii_lowercase())
        else {
            continue;
        };
        if let Some(rank) = cjk_font_rank(&name) {
            let idx = matches!(ext.as_str(), "ttc" | "otc").then_some(0);
            out.push((rank, path, idx));
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn cjk_font_rank(lower_filename: &str) -> Option<u8> {
    // Skip bold/black/thin/light variants when regular exists.
    let is_regular_weight = !lower_filename.contains("bold")
        && !lower_filename.contains("black")
        && !lower_filename.contains("heavy")
        && !lower_filename.contains("thin")
        && !lower_filename.contains("light")
        && !lower_filename.contains("medium")
        && !lower_filename.contains("serif");
    let penalty = if is_regular_weight { 0 } else { 20 };

    if lower_filename.contains("notosansjp") || lower_filename.contains("notosanscjkjp") {
        return Some(1 + penalty);
    }
    if lower_filename.contains("sourcehansansjp") || lower_filename.contains("biz-udgothic") {
        return Some(2 + penalty);
    }
    if lower_filename.contains("hiragino") || lower_filename.contains("ヒラギノ") {
        return Some(3 + penalty);
    }
    if lower_filename.contains("yugoth") || lower_filename.contains("meiryo") {
        return Some(4 + penalty);
    }
    if lower_filename.contains("ipaexg")
        || lower_filename.contains("ipag")
        || lower_filename.contains("takaopgothic")
        || lower_filename.contains("vlgothic")
    {
        return Some(5 + penalty);
    }
    if lower_filename.contains("notosanscjk") || lower_filename.contains("sourcehansans") {
        return Some(6 + penalty);
    }
    if lower_filename.contains("droidsansfallback") || lower_filename.contains("unifont") {
        return Some(10 + penalty);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_markdown_and_wiki_image_embeds_outside_code_blocks() {
        let mut attachments = BTreeMap::new();
        let photo_id = ItemId([1; 16]);
        let chart_id = ItemId([2; 16]);
        attachments.insert("attachments/photo.png".to_owned(), photo_id);
        attachments.insert("attachments/chart.svg".to_owned(), chart_id);

        let src = "![Hero](./attachments/photo.png)\n\
                   ![[photo.png|300]]\n\
                   ![[chart.svg|System Diagram]]\n\
                   `![[photo.png]]`\n\
                   ```md\n![[photo.png]]\n```\n";
        let mut found = Vec::new();
        let rewritten = rewrite_attachment_images(src, &attachments, |key, id| {
            found.push((key.to_owned(), id));
        });
        assert_eq!(
            rewritten,
            "![Hero](attachments/photo.png)\n\
             ![photo.png](attachments/photo.png)\n\
             ![System Diagram](attachments/chart.svg)\n\
             `![[photo.png]]`\n\
             ```md\n![[photo.png]]\n```\n"
        );
        assert_eq!(found.len(), 3);
        assert_eq!(found[0], ("attachments/photo.png".to_owned(), photo_id));
        assert_eq!(found[2], ("attachments/chart.svg".to_owned(), chart_id));
    }
}
