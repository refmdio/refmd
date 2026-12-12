//! Export context preparation: active RefMD theme palette extraction, CJK/Latin
//! font gathering for embedded PDF generation (on-demand subsets on Web, system
//! CJK font discovery on Desktop), and embedded attachment image resolution.

use std::collections::BTreeMap;
use std::rc::Rc;

use base64ct::{Base64, Encoding as _};
use futures::future::LocalBoxFuture;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{App, Hsla, Rgba};
use serde_json::{Value, json};

use super::attachments::{AttachmentKind, AttachmentSource};
use super::backend::Backend;
use super::model::ItemId;
use super::preview::attachment_key;

/// Maximum total decoded bytes of attached images embedded into a single export (24 MiB).
const MAX_EXPORT_MEDIA_BYTES: usize = 24 * 1024 * 1024;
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
    let rgba = Rgba::from(color);
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!(
        "#{:02x}{:02x}{:02x}",
        byte(rgba.r),
        byte(rgba.g),
        byte(rgba.b)
    )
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

/// Resolves attached image references in `text` (`![...](./attachments/...)` or
/// `![...](attachments/...)`), normalizing their Markdown paths to
/// `attachments/<name>` and returning the base64-encoded image map for `media`.
pub async fn prepare_export_media<B: Backend>(
    workspace: ItemId,
    resource: ItemId,
    text: &str,
    backend: &Rc<B>,
    attachment_source: Option<Rc<dyn AttachmentSource>>,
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
    let rewritten = rewrite_attachment_images(text, |url| {
        let key = attachment_key(url)?;
        let id = *attachments.get(key)?;
        let file_name = key.strip_prefix("attachments/").unwrap_or(key);
        if AttachmentKind::of(file_name, None) != AttachmentKind::Image {
            return None;
        }
        referenced.insert(key.to_owned(), id);
        Some(key.to_owned())
    });

    let mut media = BTreeMap::new();
    let mut total_bytes = 0usize;
    for (key, id) in referenced {
        if let Ok(Some(bytes)) = source.data(workspace, id).await {
            if bytes.is_empty() || total_bytes.saturating_add(bytes.len()) > MAX_EXPORT_MEDIA_BYTES
            {
                continue;
            }
            total_bytes += bytes.len();
            media.insert(key, Base64::encode_string(&bytes));
        }
    }
    (rewritten, media)
}

/// Rewrites Markdown image URLs (`![alt](url ...)`), skipping fenced code
/// blocks and inline code spans, when `map_url` returns a replacement URL.
fn rewrite_attachment_images(
    text: &str,
    mut map_url: impl FnMut(&str) -> Option<String>,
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
                b'!' if bytes.get(i + 1) == Some(&b'[') => {
                    if let Some((alt_end, url_start, url_end, close)) = parse_image_span(line, i) {
                        let raw_url = &line[url_start..url_end];
                        let clean_url = raw_url
                            .strip_prefix('<')
                            .and_then(|s| s.strip_suffix('>'))
                            .unwrap_or(raw_url);
                        if let Some(replacement) = map_url(clean_url) {
                            out.push_str(&line[copied..i]);
                            out.push_str(&line[i..=alt_end]);
                            out.push('(');
                            out.push_str(&replacement);
                            out.push_str(&line[url_end..=close]);
                            copied = close + 1;
                            i = close + 1;
                            continue;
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
