//! Official document converter plugin powered by `weavon` (Pure Safe Rust,
//! WebAssembly sandboxed). Exports single Markdown documents to HTML, PDF
//! (with Unicode/CJK font embedding and RefMD theme styling), DOCX, EPUB,
//! LaTeX, Typst, ODT, reStructuredText, and plain text, and imports
//! non-Markdown formats back into Markdown.

mod pdf_bg;
mod theme;

use std::collections::BTreeMap;
use std::io;

use base64ct::{Base64, Encoding as _};
use refmd_plugin_sdk::{Error, Plugin};
use serde_json::{Value, json};
use weavon::charts::{ChartOptions, expand_charts};
use weavon::diagrams::{DiagramOptions, DiagramOutput, expand_diagrams};
use weavon::formats;
use weavon::templates::Template;
use weavon_ast::{Attr, Block, Inline, Meta, MetaValue, drop_deep};
use weavon_core::{
    CompatMode, Context, Extension, HighlightMethod, Host, HtmlMathMethod, Limits, LoadedFile,
    MediaItem, Output, Reader, ReaderOptions, Source, SourceMap, Sources, Text, WriterOptions,
    is_safe_media_segment, templates::Val,
};
use weavon_wasm::api::{CODE_OK, convert};

use theme::{
    ExportOptions, ExportTheme, PaperSize, ThemeMode, build_kde_highlight_theme,
    build_latex_theme_header, build_pdf_css, build_web_css, contains_cjk,
};

/// Maximum decoded bytes accepted for a single font or media asset (32 MiB).
const MAX_ASSET_BYTES: usize = 32 << 20;
/// Maximum total decoded bytes across all fonts and media in one request (64 MiB).
const MAX_TOTAL_ASSET_BYTES: usize = 64 << 20;
/// Maximum output bytes returned by an export (32 MiB).
const MAX_OUTPUT_BYTES: usize = 32 << 20;
/// Maximum fallback font faces accepted in a single export request.
const MAX_FALLBACK_FONTS: usize = 64;

#[derive(Default)]
pub struct Converter;

impl Plugin for Converter {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let result = match method {
            "plugin.activate" | "plugin.deactivate" => Ok(Value::Null),
            "process.export" => handle_export(&params),
            "process.import" => handle_import(&params),
            _ => Err(Error::new("not_found", format!("unknown method: {method}"))),
        };
        if let Err(err) = &result {
            let processor = params["processor"].as_str().unwrap_or("-");
            refmd_plugin_sdk::log!(
                "[converter] {method} ({processor}) failed ({}): {}",
                err.code,
                err.message
            );
        }
        result
    }
}

/// Strictly in-memory host for `weavon` / `weavon-pdf`: serves only the fonts
/// and virtual stylesheets explicitly provided in the current export request.
/// Never reads OS files, environment variables, or the network.
#[derive(Default)]
struct MemoryHost {
    fonts: BTreeMap<String, Vec<u8>>,
    files: BTreeMap<String, Vec<u8>>,
}

impl Host for MemoryHost {
    fn is_sandboxed(&self) -> bool {
        // Keep `false` so EPUB stylesheets and embedded PDF font loaders can
        // read from our strictly bounded in-memory maps while every OS-level
        // Host method (env, read_dir, etc.) stays unsupported/no-op.
        false
    }

    fn read_file(&mut self, path: &str) -> io::Result<Vec<u8>> {
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("not found: {path}")))
    }

    fn read_font(&mut self, path: &str, max_bytes: usize) -> io::Result<Vec<u8>> {
        let Some(bytes) = self.fonts.get(path) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("font not found: {path}"),
            ));
        };
        if bytes.len() > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                format!("font larger than {max_bytes} bytes"),
            ));
        }
        Ok(bytes.clone())
    }

    fn file_exists(&mut self, path: &str) -> bool {
        self.files.contains_key(path) || self.fonts.contains_key(path)
    }
}

struct ParsedFonts {
    main: Option<String>,
    mono: Option<String>,
    fallbacks: Vec<String>,
    host_fonts: BTreeMap<String, Vec<u8>>,
}

fn parse_fonts(params: &Value, budget: &mut usize) -> Result<ParsedFonts, Error> {
    let mut parsed = ParsedFonts {
        main: None,
        mono: None,
        fallbacks: Vec::new(),
        host_fonts: BTreeMap::new(),
    };
    let fonts_val = &params["fonts"];
    if !fonts_val.is_object() {
        return Ok(parsed);
    }

    let mut add_font = |slot: &Value, prefix: &str| -> Result<Option<String>, Error> {
        if !slot.is_object() {
            return Ok(None);
        }
        let Some(b64) = slot["content"].as_str() else {
            return Ok(None);
        };
        if b64.is_empty() {
            return Ok(None);
        }
        let raw_name = slot["name"].as_str().unwrap_or(prefix);
        let ext = font_extension(raw_name).unwrap_or("ttf");
        let face_suffix = slot["face_index"]
            .as_u64()
            .map(|i| format!("#{i}"))
            .unwrap_or_default();
        let bytes = Base64::decode_vec(b64)
            .map_err(|_| Error::invalid(format!("invalid base64 font data for {raw_name}")))?;
        if bytes.len() > MAX_ASSET_BYTES || bytes.len() > *budget {
            return Err(Error::invalid("font data exceeds size limit"));
        }
        *budget -= bytes.len();
        let virtual_path = format!("{prefix}.{ext}");
        parsed.host_fonts.insert(virtual_path.clone(), bytes);
        Ok(Some(format!("{virtual_path}{face_suffix}")))
    };

    parsed.main = add_font(&fonts_val["main"], "refmd-main")?;
    parsed.mono = add_font(&fonts_val["mono"], "refmd-mono")?;
    if let Some(arr) = fonts_val["fallbacks"].as_array() {
        for (idx, item) in arr.iter().take(MAX_FALLBACK_FONTS).enumerate() {
            if let Some(path) = add_font(item, &format!("refmd-fallback-{idx}"))? {
                parsed.fallbacks.push(path);
            }
        }
    }
    Ok(parsed)
}

fn font_extension(name: &str) -> Option<&'static str> {
    let base = name.split('#').next().unwrap_or(name);
    let ext = base.rsplit_once('.')?.1.to_ascii_lowercase();
    match ext.as_str() {
        "ttf" => Some("ttf"),
        "otf" => Some("otf"),
        "ttc" => Some("ttc"),
        "otc" => Some("otc"),
        _ => None,
    }
}

fn load_media(
    params: &Value,
    budget: &mut usize,
) -> Result<BTreeMap<String, (String, Vec<u8>)>, Error> {
    let mut out = BTreeMap::new();
    let Some(map) = params["media"].as_object() else {
        return Ok(out);
    };
    for (raw_path, val) in map {
        let Some(b64) = val.as_str() else {
            continue;
        };
        if !is_safe_media_path(raw_path) {
            continue;
        }
        let bytes = Base64::decode_vec(b64)
            .map_err(|_| Error::invalid(format!("invalid base64 media for {raw_path}")))?;
        if bytes.len() > MAX_ASSET_BYTES || bytes.len() > *budget {
            return Err(Error::invalid("embedded media exceeds size limit"));
        }
        *budget -= bytes.len();
        let mime = guess_mime(raw_path, &bytes).to_owned();
        out.insert(raw_path.clone(), (mime, bytes));
    }
    Ok(out)
}

fn is_safe_media_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && path.split('/').all(is_safe_media_segment)
}

fn guess_mime(path: &str, bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return "image/png";
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg";
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return "image/gif";
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "image/webp";
    }
    match path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        Some("avif") => "image/avif",
        _ => "application/octet-stream",
    }
}

fn handle_export(params: &Value) -> Result<Value, Error> {
    let processor = params["processor"].as_str().unwrap_or_default();
    let title = params["title"].as_str().unwrap_or("document").trim();
    let text = params["text"].as_str().unwrap_or_default();

    let (to, ext, standalone) = match processor {
        "export-html" => ("html", "html", true),
        "export-pdf" => ("pdf", "pdf", false),
        "export-docx" => ("docx", "docx", false),
        "export-epub" => ("epub", "epub", false),
        "export-latex" => ("latex", "tex", true),
        "export-typst" => ("typst", "typ", true),
        "export-odt" => ("odt", "odt", false),
        "export-rst" => ("rst", "rst", false),
        "export-txt" => ("plain", "txt", false),
        other => return Err(Error::invalid(format!("unknown export processor: {other}"))),
    };

    let parsed_theme = ExportTheme::parse(&params["theme"]);
    let options = ExportOptions::parse(params, parsed_theme.is_some());
    let theme = parsed_theme.unwrap_or_default();

    let mut budget = MAX_TOTAL_ASSET_BYTES;
    let fonts = parse_fonts(params, &mut budget)?;
    let media = load_media(params, &mut budget)?;

    let out_bytes = run_export(ExportRequest {
        to,
        standalone,
        title,
        text,
        options: &options,
        theme: &theme,
        fonts,
        media: &media,
    })?;
    if out_bytes.len() > MAX_OUTPUT_BYTES {
        return Err(Error::invalid(format!(
            "exported file exceeds the {MAX_OUTPUT_BYTES}-byte limit"
        )));
    }

    let safe_stem = sanitize_filename(if title.is_empty() { "document" } else { title });
    Ok(json!({
        "name": format!("{safe_stem}.{ext}"),
        "content": Base64::encode_string(&out_bytes),
    }))
}

struct ExportRequest<'a> {
    to: &'a str,
    standalone: bool,
    title: &'a str,
    text: &'a str,
    options: &'a ExportOptions,
    theme: &'a ExportTheme,
    fonts: ParsedFonts,
    media: &'a BTreeMap<String, (String, Vec<u8>)>,
}

fn run_export(req: ExportRequest<'_>) -> Result<Vec<u8>, Error> {
    let ExportRequest {
        to,
        standalone,
        title,
        text,
        options,
        theme,
        fonts,
        media,
    } = req;
    let mode = CompatMode::Native;
    let is_pdf = to == "pdf";
    let is_html = to == "html";
    let is_epub = to == "epub";
    let is_latex = to == "latex";
    let is_typst = to == "typst";

    let mut host = MemoryHost {
        fonts: fonts.host_fonts,
        files: BTreeMap::new(),
    };
    if is_epub && options.theme_mode != ThemeMode::Plain {
        let epub_css = build_web_css(theme, options.theme_mode);
        host.files
            .insert("refmd-theme.css".to_owned(), epub_css.into_bytes());
    }

    let mut context = Context::new(Box::new(host));
    let mut limits = Limits::restricted();
    limits.max_input_size = 16 << 20;
    limits.max_output_size = MAX_OUTPUT_BYTES as u64;
    limits.max_resource_size = MAX_ASSET_BYTES as u64;
    limits.max_embedded_size = MAX_OUTPUT_BYTES as u64;
    context.limits = limits;
    context.set_compat_mode(mode);
    context.set_deadline(None);

    for (path, (mime, bytes)) in media {
        context.media.insert(
            path.as_str(),
            MediaItem {
                mime_type: mime.clone().into(),
                contents: bytes.clone(),
            },
        );
    }

    // For HTML standalone output, inline attached images as data URIs so the
    // downloaded single `.html` file renders images completely offline. Also
    // normalize any unrendered ```math fenced blocks to `$$...$$` display math
    // so TeX math renders across PDF, HTML, EPUB, DOCX, LaTeX, and Typst.
    let normalized_math = normalize_math_code_blocks(text);
    let prepared_text: String;
    let source_text = if is_html && !media.is_empty() {
        prepared_text = inline_media_data_uris(&normalized_math, media);
        prepared_text.as_str()
    } else {
        normalized_math.as_str()
    };

    let from_spec = formats::format_spec_with_mode("gfm", mode);
    let mut reader_options = ReaderOptions::default();
    reader_options.extensions = from_spec
        .extensions_with_mode(mode)
        .map_err(|e| Error::invalid(e.to_string()))?;
    // RefMD's editor displays single newlines as line breaks; preserve them as
    // hard line breaks across PDF, HTML, and all other Weavon export formats
    // instead of collapsing consecutive lines into one line.
    reader_options.extensions.enable(Extension::HardLineBreaks);
    reader_options.extensions.enable(Extension::TexMathDollars);
    reader_options.extensions.enable(Extension::TexMathGfm);
    reader_options.standalone = standalone || is_pdf || is_epub;
    reader_options.native_features = true;

    let reader = formats::reader_with_mode(&from_spec.name, mode)
        .ok_or_else(|| Error::invalid("gfm reader unavailable"))?;
    let sources = Sources(vec![Source {
        name: Text::default(),
        text: source_text.into(),
    }]);
    *context.source_map_mut() = SourceMap::from_sources(&sources);

    let mut doc = match reader {
        Reader::Text(r) => r
            .read(&sources, &reader_options, &mut context)
            .map_err(|e| Error::invalid(e.to_string()))?,
        Reader::Binary(_) => return Err(Error::invalid("unexpected binary reader for gfm")),
    };

    if !title.is_empty() && !doc.meta.0.contains_key("title") {
        doc.meta
            .insert("title".to_owned(), MetaValue::MetaString(title.into()));
    }

    // Auto-tag language (important for Japanese CJK line wrapping & PDF/UA).
    let detected_lang = options
        .language
        .clone()
        .or_else(|| (contains_cjk(title) || contains_cjk(text)).then(|| "ja".to_owned()));
    if let Some(ref lang) = detected_lang
        && !doc.meta.0.contains_key("lang")
    {
        doc.meta.insert(
            "lang".to_owned(),
            MetaValue::MetaString(lang.as_str().into()),
        );
    }

    let mut writer_options = WriterOptions::default();
    writer_options.native_features = true;
    writer_options.table_of_contents = options.toc;
    writer_options.html_math_method = HtmlMathMethod::MathSvg;
    if !is_pdf {
        let to_spec = formats::format_spec_with_mode(to, mode);
        writer_options.extensions = to_spec
            .extensions_with_mode(mode)
            .map_err(|e| Error::invalid(e.to_string()))?;
    }

    // Expand any remaining Mermaid diagrams or charts natively via `weavon`
    // when the client's plugin renderer did not already replace them.
    if (is_pdf || is_html || is_epub || matches!(to, "docx" | "odt"))
        && let Some(output) = DiagramOutput::for_writer(to)
    {
        let diagrams = DiagramOptions {
            output,
            ..DiagramOptions::default()
        };
        let _ = expand_diagrams(&mut doc, &diagrams, &mut context);
        let charts = ChartOptions {
            output,
            ..ChartOptions::default()
        };
        let _ = expand_charts(&mut doc, &charts, &mut context);
    }

    if is_pdf || is_html || is_epub {
        let kde_theme = build_kde_highlight_theme(theme, options.theme_mode);
        writer_options.highlight_method = HighlightMethod::Style("refmd.theme".into());
        writer_options.highlight_style = Some("refmd.theme".into());
        writer_options.highlight_theme = Some(LoadedFile {
            path: "refmd.theme".into(),
            bytes: std::sync::Arc::from(kde_theme),
        });
    }

    if is_pdf {
        // `weavon-pdf`'s built-in title block hardcodes `Align::Center` and a
        // fixed heading color. Suppress it and emit the document title as a
        // left-aligned H1 so it matches RefMD's left-aligned layout and theme
        // palette (including dark themes).
        let effective_title = extract_meta_title(&doc.meta)
            .filter(|s| !s.trim().is_empty())
            .or_else(|| (!title.is_empty()).then(|| title.to_owned()));
        writer_options
            .variables
            .insert("weavon-suppress-title", Val::text("true"));
        if let Some(doc_title) = effective_title
            && !first_heading_matches(&doc.blocks, &doc_title)
        {
            let attr = Attr {
                id: Text::default(),
                classes: vec![Text::from("unlisted"), Text::from("unnumbered")],
                attributes: Vec::new(),
            };
            doc.blocks.insert(
                0,
                Block::header(1, attr, vec![Inline::Str(doc_title.into())]),
            );
        }

        if let Some(main) = fonts.main {
            writer_options.variables.insert("mainfont", Val::text(main));
        }
        if let Some(mono) = fonts.mono {
            writer_options.variables.insert("monofont", Val::text(mono));
        }
        if !fonts.fallbacks.is_empty() {
            let list: Vec<Val> = fonts.fallbacks.into_iter().map(Val::text).collect();
            writer_options.variables.insert("pdf-font", Val::List(list));
        }
        let pdf_css = build_pdf_css(theme, options);
        writer_options
            .variables
            .insert("pdf-css", Val::text(pdf_css));
        if !options.page_numbers {
            writer_options
                .variables
                .insert("pagestyle", Val::text("empty"));
        }
        if let Some(ref lang) = detected_lang {
            writer_options
                .variables
                .insert("lang", Val::text(lang.as_str()));
        }

        let pdf_res =
            weavon_pdf::write_embedded_pdf_from_writer_options(&doc, &writer_options, &mut context);
        drop_deep(doc);
        let mut pdf = pdf_res.map_err(|e| Error::invalid(e.to_string()))?;

        // Paint the RefMD theme's page background beneath every page for dark
        // or tinted themes in App mode.
        if options.theme_mode == ThemeMode::App && !theme.background.is_white() {
            pdf = pdf_bg::apply_page_background(pdf, theme.background.to_f64());
        }
        return Ok(pdf);
    }

    if is_epub && options.theme_mode != ThemeMode::Plain {
        writer_options
            .variables
            .insert("css", Val::text("refmd-theme.css"));
    }

    if is_html {
        let html_css = build_web_css(theme, options.theme_mode);
        let style_tag = format!("<style>\n{html_css}\n</style>");
        writer_options
            .variables
            .insert("header-includes", Val::text(style_tag));
        if let Some(ref lang) = detected_lang {
            writer_options
                .variables
                .insert("lang", Val::text(lang.as_str()));
        }
    }

    if is_latex {
        let has_cjk = contains_cjk(title) || contains_cjk(text);
        writer_options
            .variables
            .insert("papersize", Val::text(options.page_size.css_name()));
        if has_cjk {
            // Works seamlessly on both LuaLaTeX (`luatexja-preset=haranoaji` +
            // `luatexja-fontspec`) and XeLaTeX (`xeCJK`).
            writer_options.variables.insert(
                "luatexjapresetoptions",
                Val::List(vec![Val::text("haranoaji")]),
            );
            writer_options
                .variables
                .insert("CJKmainfont", Val::text("Noto Sans CJK JP"));
        }
        let theme_header = build_latex_theme_header(theme, options.theme_mode);
        if !theme_header.is_empty() {
            writer_options
                .variables
                .insert("header-includes", Val::text(theme_header));
            writer_options
                .variables
                .insert("colorlinks", Val::Bool(true));
            writer_options
                .variables
                .insert("linkcolor", Val::text("refmdaccent"));
            writer_options
                .variables
                .insert("urlcolor", Val::text("refmdaccent"));
        }
    }

    if is_typst {
        let has_cjk = contains_cjk(title) || contains_cjk(text);
        let typst_paper = match options.page_size {
            PaperSize::A4 => "a4",
            PaperSize::Letter => "us-letter",
            PaperSize::A5 => "a5",
        };
        writer_options
            .variables
            .insert("papersize", Val::text(typst_paper));
        if let Some(ref lang) = detected_lang {
            writer_options
                .variables
                .insert("lang", Val::text(lang.as_str()));
        }
        if has_cjk {
            writer_options
                .variables
                .insert("mainfont", Val::text("Noto Sans CJK JP"));
        }
    }

    let to_spec = formats::format_spec_with_mode(to, mode);
    if standalone {
        let renders =
            formats::writer_with_mode(&to_spec.name, mode).is_some_and(|w| w.renders_template());
        if renders {
            writer_options.template = default_template(&to_spec.name, mode)?;
            writer_options
                .variables
                .insert("pandoc-version", Val::text(weavon::PANDOC_VERSION));
        }
    }

    let writer = formats::writer_with_mode(&to_spec.name, mode)
        .ok_or_else(|| Error::invalid(format!("unknown export writer: {to}")))?;
    let write_res = writer.write(&doc, &writer_options, &mut context);
    drop_deep(doc);
    let output = write_res.map_err(|e| Error::invalid(e.to_string()))?;

    Ok(match output {
        Output::Binary(bytes) => bytes,
        Output::Text(mut text_out) => {
            if !standalone && !text_out.is_empty() && !text_out.ends_with('\n') {
                text_out.push('\n');
            }
            text_out.into_string().into_bytes()
        }
    })
}

/// Extracts plain text from `doc.meta["title"]`, if present.
fn extract_meta_title(meta: &Meta) -> Option<String> {
    match meta.0.get("title")? {
        MetaValue::MetaString(s) => Some(s.to_string()),
        MetaValue::MetaInlines(inlines) => {
            let mut out = String::new();
            collect_inline_text(inlines, &mut out);
            Some(out)
        }
        _ => None,
    }
}

fn collect_inline_text(inlines: &[Inline], out: &mut String) {
    for inline in inlines {
        match inline {
            Inline::Str(s) => out.push_str(s),
            Inline::Code(c) => out.push_str(&c.1),
            Inline::Space | Inline::SoftBreak | Inline::LineBreak => out.push(' '),
            Inline::Emph(inner)
            | Inline::Underline(inner)
            | Inline::Strong(inner)
            | Inline::Strikeout(inner)
            | Inline::Superscript(inner)
            | Inline::Subscript(inner)
            | Inline::SmallCaps(inner) => collect_inline_text(inner, out),
            Inline::Quoted(_, inner) => collect_inline_text(inner, out),
            Inline::Link(l) => collect_inline_text(&l.1, out),
            Inline::Span(s) => collect_inline_text(&s.1, out),
            _ => {}
        }
    }
}

/// Returns `true` when `blocks` already begins with a level-1 heading matching
/// `title` (ignoring leading/trailing whitespace and ASCII case), so we don't
/// render the same title twice at the top of the PDF.
fn first_heading_matches(blocks: &[Block], title: &str) -> bool {
    let Some(Block::Header(h)) = blocks.first() else {
        return false;
    };
    if h.0 != 1 {
        return false;
    }
    let mut text = String::new();
    collect_inline_text(&h.2, &mut text);
    text.trim().eq_ignore_ascii_case(title.trim())
}

fn default_template(writer: &str, mode: CompatMode) -> Result<Option<Template>, Error> {
    let Some(source) = weavon_data::default_template(writer) else {
        return Ok(None);
    };
    let owned;
    let source = if mode.is_native() && matches!(writer, "html" | "html5" | "html4") {
        owned = source.replacen(
            "<meta name=\"generator\" content=\"pandoc $pandoc-version$\" />",
            &format!(
                "<meta name=\"generator\" content=\"weavon {}\" />",
                weavon::WEAVON_VERSION
            ),
            1,
        );
        owned.as_str()
    } else {
        source
    };
    let mut load = |path: &str| -> weavon_core::Result<String> {
        let name = path.rsplit('/').next().unwrap_or(path);
        weavon_data::data_file(&format!("templates/{name}"))
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .map(str::to_owned)
            .ok_or_else(|| weavon_core::Error::Template(format!("missing partial {name}").into()))
    };
    let compiled = Template::compile(writer, source, 128, &mut load)
        .map_err(|e| Error::invalid(format!("failed to compile template: {e}")))?;
    Ok(Some(compiled))
}

/// Converts unfenced/unrendered ` ```math ` code blocks into `$$ ... $$`
/// display math so Pandoc/Weavon renders them natively in PDF, HTML, EPUB,
/// DOCX, LaTeX, and Typst even when no math plugin ran ahead of export.
fn normalize_math_code_blocks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut lines = text.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        let fence_char = if trimmed.starts_with("```") {
            Some('`')
        } else if trimmed.starts_with("~~~") {
            Some('~')
        } else {
            None
        };
        if let Some(fc) = fence_char {
            let fence_len = trimmed.chars().take_while(|&c| c == fc).count();
            let info = trimmed[fence_len..].trim();
            if info.eq_ignore_ascii_case("math") {
                let indent_len = line.len() - trimmed.len();
                let indent = &line[..indent_len];
                let mut body = String::new();
                let mut closed = false;
                for next_line in lines.by_ref() {
                    let nt = next_line.trim_start();
                    let close_len = nt.chars().take_while(|&c| c == fc).count();
                    if close_len >= fence_len && nt[close_len..].trim().is_empty() {
                        closed = true;
                        break;
                    }
                    body.push_str(next_line);
                }
                if closed {
                    out.push_str(indent);
                    out.push_str("$$\n");
                    out.push_str(&body);
                    if !body.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push_str(indent);
                    out.push_str("$$\n");
                    continue;
                } else {
                    out.push_str(line);
                    out.push_str(&body);
                    continue;
                }
            }
        }
        out.push_str(line);
    }
    out
}

/// Replaces media paths in Markdown image links (`![](path)`) with inline
/// `data:<mime>;base64,...` URIs for standalone HTML exports.
fn inline_media_data_uris(text: &str, media: &BTreeMap<String, (String, Vec<u8>)>) -> String {
    let mut out = text.to_owned();
    for (path, (mime, bytes)) in media {
        let data_uri = format!("data:{mime};base64,{}", Base64::encode_string(bytes));
        let needle_paren = format!("({path})");
        let repl_paren = format!("({data_uri})");
        out = out.replace(&needle_paren, &repl_paren);
        let needle_space = format!("({path} ");
        let repl_space = format!("({data_uri} ");
        out = out.replace(&needle_space, &repl_space);
    }
    out
}

fn handle_import(params: &Value) -> Result<Value, Error> {
    let name = params["name"].as_str().unwrap_or("imported");
    let content_b64 = params["content"]
        .as_str()
        .ok_or_else(|| Error::invalid("missing base64 content"))?;
    let input_bytes = Base64::decode_vec(content_b64)
        .map_err(|_| Error::invalid("invalid base64 input content"))?;
    if input_bytes.len() > MAX_ASSET_BYTES {
        return Err(Error::invalid("input file exceeds size limit"));
    }

    let from = infer_input_format(name);
    let title = sanitize_filename(&stem_of(name));

    if let Some(fmt) = from
        && let Some((markdown, attachments)) = import_with_media(fmt, &input_bytes)?
    {
        return Ok(json!({
            "documents": [
                {
                    "path": title,
                    "text": markdown,
                    "attachments": attachments,
                }
            ]
        }));
    }

    let mut req = json!({
        "input_base64": content_b64,
        "to": "gfm",
    });
    if let Some(fmt) = from {
        req["from"] = Value::String(fmt.to_owned());
    }
    let req_bytes = serde_json::to_vec(&req)
        .map_err(|e| Error::invalid(format!("failed to encode request: {e}")))?;
    let out = convert(&req_bytes);
    if out.code != CODE_OK {
        return Err(Error::invalid(extract_error(&out.data)));
    }
    let markdown = String::from_utf8(out.data)
        .map_err(|_| Error::invalid("converted Markdown was not valid UTF-8"))?;
    Ok(json!({
        "documents": [
            {
                "path": title,
                "text": markdown,
                "attachments": []
            }
        ]
    }))
}

/// Converts `input_bytes` from format `from` into GFM Markdown while extracting
/// embedded images/media (both archive media in `context.media` for DOCX/EPUB/ODT
/// and `data:<mime>;base64,...` URIs in HTML) into RefMD import attachments
/// referenced via `{{attachment:N}}` placeholders.
fn import_with_media(
    from: &str,
    input_bytes: &[u8],
) -> Result<Option<(String, Vec<Value>)>, Error> {
    let mode = CompatMode::Native;
    let from_spec = formats::format_spec_with_mode(from, mode);
    let Some(reader) = formats::reader_with_mode(&from_spec.name, mode) else {
        return Ok(None);
    };

    let mut context = Context::new(Box::new(MemoryHost::default()));
    let mut limits = Limits::restricted();
    limits.max_input_size = MAX_ASSET_BYTES as u64;
    limits.max_output_size = MAX_OUTPUT_BYTES as u64;
    limits.max_resource_size = MAX_ASSET_BYTES as u64;
    limits.max_embedded_size = MAX_TOTAL_ASSET_BYTES as u64;
    context.limits = limits;
    context.set_compat_mode(mode);
    context.set_deadline(None);

    let mut reader_options = ReaderOptions::default();
    reader_options.extensions = from_spec
        .extensions_with_mode(mode)
        .map_err(|e| Error::invalid(e.to_string()))?;
    reader_options.native_features = true;

    let mut doc = match reader {
        Reader::Text(r) => {
            let text = std::str::from_utf8(input_bytes)
                .map_err(|_| Error::invalid("input file is not valid UTF-8"))?;
            let sources = Sources(vec![Source {
                name: Text::default(),
                text: text.into(),
            }]);
            *context.source_map_mut() = SourceMap::from_sources(&sources);
            r.read(&sources, &reader_options, &mut context)
                .map_err(|e| Error::invalid(e.to_string()))?
        }
        Reader::Binary(r) => r
            .read(input_bytes, &reader_options, &mut context)
            .map_err(|e| Error::invalid(e.to_string()))?,
    };

    let mut extractor = MediaExtractor::new(&context.media);
    extractor.rewrite_blocks(&mut doc.blocks);

    let to_spec = formats::format_spec_with_mode("gfm", mode);
    let mut writer_options = WriterOptions::default();
    writer_options.native_features = true;
    writer_options.extensions = to_spec
        .extensions_with_mode(mode)
        .map_err(|e| Error::invalid(e.to_string()))?;
    let writer = formats::writer_with_mode(&to_spec.name, mode)
        .ok_or_else(|| Error::invalid("gfm writer unavailable"))?;
    let write_res = writer.write(&doc, &writer_options, &mut context);
    drop_deep(doc);
    let output = write_res.map_err(|e| Error::invalid(e.to_string()))?;
    let markdown = match output {
        Output::Text(text) => text.into_string(),
        Output::Binary(bytes) => String::from_utf8(bytes)
            .map_err(|_| Error::invalid("converted Markdown was not valid UTF-8"))?,
    };
    Ok(Some((markdown, extractor.attachments)))
}

struct MediaExtractor {
    by_path: BTreeMap<String, (String, Vec<u8>)>,
    assigned: BTreeMap<String, usize>,
    attachments: Vec<Value>,
    budget: usize,
}

impl MediaExtractor {
    fn new(bag: &weavon_core::MediaBag) -> Self {
        let mut by_path = BTreeMap::new();
        for (path, item) in bag.iter() {
            let key = normalize_media_key(path.as_str());
            let mime = if item.mime_type.is_empty() {
                guess_mime(path.as_str(), &item.contents).to_owned()
            } else {
                item.mime_type.to_string()
            };
            by_path.insert(key, (mime, item.contents.clone()));
        }
        Self {
            by_path,
            assigned: BTreeMap::new(),
            attachments: Vec::new(),
            budget: MAX_TOTAL_ASSET_BYTES,
        }
    }

    fn resolve_url(&mut self, url: &str) -> Option<usize> {
        if let Some(&idx) = self.assigned.get(url) {
            return Some(idx);
        }
        if let Some((mime, bytes)) = decode_data_uri(url) {
            let ext = extension_for_mime(&mime);
            let idx = self.push_attachment(
                format!("image-{}.{ext}", self.attachments.len() + 1),
                mime,
                bytes,
            )?;
            self.assigned.insert(url.to_owned(), idx);
            return Some(idx);
        }
        let key = normalize_media_key(url);
        let (mime, bytes) = self.by_path.get(&key).cloned().or_else(|| {
            let tail = key.rsplit('/').next()?;
            self.by_path
                .iter()
                .find(|(k, _)| k.rsplit('/').next() == Some(tail))
                .map(|(_, v)| v.clone())
        })?;
        let base_name = key
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .map(sanitize_filename)
            .unwrap_or_else(|| {
                format!(
                    "image-{}.{}",
                    self.attachments.len() + 1,
                    extension_for_mime(&mime)
                )
            });
        let idx = self.push_attachment(base_name, mime, bytes)?;
        self.assigned.insert(url.to_owned(), idx);
        Some(idx)
    }

    fn push_attachment(&mut self, name: String, mime: String, bytes: Vec<u8>) -> Option<usize> {
        if bytes.is_empty() || bytes.len() > MAX_ASSET_BYTES || bytes.len() > self.budget {
            return None;
        }
        self.budget -= bytes.len();
        let idx = self.attachments.len() + 1;
        self.attachments.push(json!({
            "name": name,
            "type": mime,
            "content": Base64::encode_string(&bytes),
        }));
        Some(idx)
    }

    fn rewrite_blocks(&mut self, blocks: &mut [Block]) {
        for block in blocks {
            match block {
                Block::Plain(inlines) | Block::Para(inlines) => {
                    self.rewrite_inlines(inlines);
                }
                Block::Header(b) => {
                    self.rewrite_inlines(&mut b.2);
                }
                Block::LineBlock(lines) => {
                    for line in lines {
                        self.rewrite_inlines(line);
                    }
                }
                Block::BlockQuote(inner) => self.rewrite_blocks(inner),
                Block::Div(b) => self.rewrite_blocks(&mut b.1),
                Block::BulletList(items) => {
                    for item in items {
                        self.rewrite_blocks(item);
                    }
                }
                Block::OrderedList(b) => {
                    for item in &mut b.1 {
                        self.rewrite_blocks(item);
                    }
                }
                Block::DefinitionList(items) => {
                    for (term, defs) in items {
                        self.rewrite_inlines(term);
                        for def in defs {
                            self.rewrite_blocks(def);
                        }
                    }
                }
                Block::Figure(b) => {
                    let (_, caption, inner) = &mut **b;
                    if let Some(short) = &mut caption.short {
                        self.rewrite_inlines(short);
                    }
                    self.rewrite_blocks(&mut caption.long);
                    self.rewrite_blocks(inner);
                }
                Block::Table(table) => {
                    if let Some(short) = &mut table.caption.short {
                        self.rewrite_inlines(short);
                    }
                    self.rewrite_blocks(&mut table.caption.long);
                    for row in &mut table.head.rows {
                        for cell in &mut row.cells {
                            self.rewrite_blocks(&mut cell.content);
                        }
                    }
                    for body in &mut table.bodies {
                        for row in &mut body.head {
                            for cell in &mut row.cells {
                                self.rewrite_blocks(&mut cell.content);
                            }
                        }
                        for row in &mut body.body {
                            for cell in &mut row.cells {
                                self.rewrite_blocks(&mut cell.content);
                            }
                        }
                    }
                    for row in &mut table.foot.rows {
                        for cell in &mut row.cells {
                            self.rewrite_blocks(&mut cell.content);
                        }
                    }
                }
                Block::CodeBlock(_) | Block::RawBlock(_) | Block::HorizontalRule => {}
            }
        }
    }

    fn rewrite_inlines(&mut self, inlines: &mut [Inline]) {
        for inline in inlines {
            match inline {
                Inline::Image(b) => {
                    if let Some(idx) = self.resolve_url(b.2.url.as_str()) {
                        *inline = Inline::Str(format!("{{{{attachment:{idx}}}}}").into());
                    }
                }
                Inline::Emph(inner)
                | Inline::Underline(inner)
                | Inline::Strong(inner)
                | Inline::Strikeout(inner)
                | Inline::Superscript(inner)
                | Inline::Subscript(inner)
                | Inline::SmallCaps(inner)
                | Inline::Quoted(_, inner) => self.rewrite_inlines(inner),
                Inline::Cite(b) => self.rewrite_inlines(&mut b.1),
                Inline::Link(b) => self.rewrite_inlines(&mut b.1),
                Inline::Span(b) => self.rewrite_inlines(&mut b.1),
                Inline::Note(blocks) => self.rewrite_blocks(blocks),
                _ => {}
            }
        }
    }
}

fn normalize_media_key(path: &str) -> String {
    let trimmed = path.trim().replace('\\', "/");
    trimmed
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_owned()
}

fn decode_data_uri(url: &str) -> Option<(String, Vec<u8>)> {
    let rest = url.strip_prefix("data:")?;
    let (header, data) = rest.split_once(',')?;
    if !header.ends_with(";base64") {
        return None;
    }
    let mime = header
        .strip_suffix(";base64")
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    let mime = if mime.is_empty() {
        "application/octet-stream"
    } else {
        mime
    };
    let clean: String = data.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = Base64::decode_vec(&clean).ok()?;
    Some((mime.to_owned(), bytes))
}

fn extension_for_mime(mime: &str) -> &'static str {
    match mime.to_ascii_lowercase().as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "image/bmp" => "bmp",
        "image/avif" => "avif",
        "application/pdf" => "pdf",
        _ => "bin",
    }
}

fn infer_input_format(name: &str) -> Option<&'static str> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    match ext.as_str() {
        "docx" => Some("docx"),
        "epub" => Some("epub"),
        "html" | "htm" => Some("html"),
        "tex" | "latex" => Some("latex"),
        "odt" => Some("odt"),
        "rst" => Some("rst"),
        "org" => Some("org"),
        "rtf" => Some("rtf"),
        "typ" => Some("typst"),
        _ => None,
    }
}

fn stem_of(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let stem = base.rsplit_once('.').map(|(s, _)| s).unwrap_or(base).trim();
    if stem.is_empty() {
        "Imported document".to_owned()
    } else {
        stem.to_owned()
    }
}

fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "document".to_owned()
    } else {
        trimmed.chars().take(180).collect()
    }
}

fn extract_error(data: &[u8]) -> String {
    serde_json::from_slice::<Value>(data)
        .ok()
        .and_then(|v| v["error"].as_str().map(str::to_owned))
        .unwrap_or_else(|| String::from_utf8_lossy(data).into_owned())
}

refmd_plugin_sdk::manifest!(include_str!("../manifest.json"));

refmd_plugin_sdk::locales! {
    "en" => include_str!("../locales/en.json"),
    "ja" => include_str!("../locales/ja.json"),
}
refmd_plugin_sdk::plugin!(crate::Converter);

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_dark_theme() -> Value {
        json!({
            "name": "Tokyo Night",
            "is_dark": true,
            "background": "#1a1b26",
            "surface": "#24283b",
            "foreground": "#c0caf5",
            "muted_foreground": "#565f89",
            "accent": "#7aa2f7",
            "border": "#3b4261",
            "code_background": "#16161e",
            "code_foreground": "#c0caf5",
            "font_family": "IBM Plex Sans",
            "mono_font_family": "IBM Plex Mono",
            "syntax": {
                "comment": "#565f89",
                "keyword": "#bb9af7",
                "string": "#9ece6a",
                "number": "#ff9e64",
                "function": "#7aa2f7",
                "type": "#2ac3de"
            }
        })
    }

    #[test]
    fn exports_markdown_to_html_pdf_docx_epub_and_plain() {
        let mut plugin = Converter;
        let sample = "# Hello RefMD\n\nThis is **bold** and `code`.\n\n- item 1\n- item 2\n";
        for (proc_id, expected_ext, magic) in [
            ("export-html", ".html", b"<!DOCTYPE html>" as &[u8]),
            ("export-pdf", ".pdf", b"%PDF-"),
            ("export-docx", ".docx", b"PK\x03\x04"),
            ("export-epub", ".epub", b"PK\x03\x04"),
            ("export-latex", ".tex", b"\\documentclass"),
            ("export-typst", ".typ", b""),
            ("export-odt", ".odt", b"PK\x03\x04"),
            ("export-rst", ".rst", b"Hello RefMD"),
            ("export-txt", ".txt", b"Hello RefMD"),
        ] {
            let result = plugin
                .handle(
                    "process.export",
                    json!({
                        "processor": proc_id,
                        "document": "doc-1",
                        "title": "Sample Note",
                        "text": sample,
                    }),
                )
                .unwrap_or_else(|e| panic!("{proc_id} failed: {e:?}"));
            let name = result["name"].as_str().expect("name");
            assert!(name.ends_with(expected_ext), "{proc_id}: got {name}");
            let bytes = Base64::decode_vec(result["content"].as_str().expect("content"))
                .expect("valid base64");
            assert!(!bytes.is_empty(), "{proc_id} produced empty output");
            if !magic.is_empty() {
                assert!(
                    bytes.windows(magic.len()).any(|w| w == magic),
                    "{proc_id}: expected magic {:?} in output",
                    String::from_utf8_lossy(magic)
                );
            }
        }
    }

    #[test]
    fn exports_themed_html_and_epub_with_dark_palette_and_toc() {
        let mut plugin = Converter;
        let sample = "# 日本語タイトル\n\n## セクション1\n\n```rust\nfn main() { println!(\"こんにちは\"); }\n```\n";
        let html_res = plugin
            .handle(
                "process.export",
                json!({
                    "processor": "export-html",
                    "document": "doc-ja",
                    "title": "日本語ノート",
                    "text": sample,
                    "options": { "theme_mode": "app", "toc": true },
                    "theme": sample_dark_theme(),
                }),
            )
            .expect("themed html");
        let html_bytes = Base64::decode_vec(html_res["content"].as_str().unwrap()).unwrap();
        let html = String::from_utf8(html_bytes).unwrap();
        assert!(html.contains("--refmd-bg: #1a1b26;"));
        assert!(html.contains("--refmd-accent: #7aa2f7;"));
        assert!(html.contains("日本語タイトル"));
        assert!(html.contains("id=\"TOC\"") || html.contains("TOC"));

        let epub_res = plugin
            .handle(
                "process.export",
                json!({
                    "processor": "export-epub",
                    "document": "doc-ja",
                    "title": "日本語ノート",
                    "text": sample,
                    "options": { "theme_mode": "app", "toc": true },
                    "theme": sample_dark_theme(),
                }),
            )
            .expect("themed epub");
        let epub_bytes = Base64::decode_vec(epub_res["content"].as_str().unwrap()).unwrap();
        assert!(epub_bytes.starts_with(b"PK\x03\x04"));
    }

    #[test]
    fn exports_dark_theme_pdf_with_incremental_background_and_embedded_cjk_font() {
        let mut plugin = Converter;
        let sample = "# 日本語の見出し\n\nこれは **RefMD** の日本語 PDF 出力テストです。\n\n```rust\nfn greet() -> &'static str { \"こんにちは\" }\n```\n";

        // Load all Japanese font subsets from `priv/static/fonts/web` if present
        // in the workspace so we verify real CJK CID font embedding end to end.
        let mut fallbacks = Vec::new();
        let fonts_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../priv/static/fonts/web");
        if let Ok(entries) = std::fs::read_dir(&fonts_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("otf")
                    && let Ok(bytes) = std::fs::read(&path)
                {
                    fallbacks.push(json!({
                        "name": path.file_name().unwrap().to_string_lossy(),
                        "content": Base64::encode_string(&bytes),
                    }));
                }
            }
        }
        let has_local_cjk = !fallbacks.is_empty();

        let res = plugin
            .handle(
                "process.export",
                json!({
                    "processor": "export-pdf",
                    "document": "doc-ja",
                    "title": "日本語ドキュメント",
                    "text": sample,
                    "options": {
                        "theme_mode": "app",
                        "page_size": "a4",
                        "toc": true,
                        "page_numbers": true
                    },
                    "theme": sample_dark_theme(),
                    "fonts": { "fallbacks": fallbacks },
                }),
            )
            .expect("dark pdf");
        let pdf_bytes = Base64::decode_vec(res["content"].as_str().unwrap()).unwrap();
        assert!(pdf_bytes.starts_with(b"%PDF-1.7"));
        // Verify incremental page background stream was appended for Tokyo Night `#1a1b26`.
        let pdf_lossy = String::from_utf8_lossy(&pdf_bytes);
        assert!(pdf_lossy.contains("/Prev "));
        assert!(pdf_lossy.contains("re f"));
        assert!(pdf_lossy.contains("/Contents ["));
        // Verify the resulting PDF (including incremental background update)
        // parses cleanly back through `weavon_pdf::read_pdf` and preserves
        // Japanese text via embedded CID / ToUnicode maps.
        if has_local_cjk {
            let mut ctx = Context::new(Box::new(weavon_core::PureHost::sandboxed()));
            let parsed = weavon_pdf::read_pdf(&pdf_bytes, &ReaderOptions::default(), &mut ctx)
                .expect("modified dark PDF parses cleanly");
            let extracted = format!("{parsed:?}");
            assert!(
                extracted.contains("日本語"),
                "expected Japanese text to survive PDF round-trip, got: {extracted}"
            );
        }
    }

    #[test]
    fn exports_math_svg_diagrams_and_embedded_images_in_html_and_pdf() {
        let mut plugin = Converter;
        // Minimal valid 1x1 red PNG.
        let png_1x1: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
            0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08,
            0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
            0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let sample = "# Math & Media\n\n\
            Inline math: $E = mc^2$.\n\n\
            ```math\n\\int_0^\\infty e^{-x^2}\\,dx = \\frac{\\sqrt{\\pi}}{2}\n```\n\n\
            ```mermaid\nflowchart LR\n  A[Start] --> B[Done]\n```\n\n\
            ![Pixel](attachments/pixel.png)\n";

        let media = json!({
            "attachments/pixel.png": Base64::encode_string(png_1x1),
        });

        let html_res = plugin
            .handle(
                "process.export",
                json!({
                    "processor": "export-html",
                    "document": "doc-media",
                    "title": "Math & Media",
                    "text": sample,
                    "options": { "theme_mode": "app" },
                    "theme": sample_dark_theme(),
                    "media": media,
                }),
            )
            .expect("html with math/mermaid/image");
        let html =
            String::from_utf8(Base64::decode_vec(html_res["content"].as_str().unwrap()).unwrap())
                .unwrap();
        assert!(
            html.contains("<svg"),
            "expected MathSvg / Mermaid SVG in HTML"
        );
        assert!(
            html.contains("data:image/png;base64,"),
            "expected inlined PNG data URI in standalone HTML"
        );

        let pdf_res = plugin
            .handle(
                "process.export",
                json!({
                    "processor": "export-pdf",
                    "document": "doc-media",
                    "title": "Math & Media",
                    "text": sample,
                    "options": { "theme_mode": "print", "page_size": "a4" },
                    "theme": sample_dark_theme(),
                    "media": media,
                }),
            )
            .expect("pdf with math/mermaid/image");
        let pdf_bytes = Base64::decode_vec(pdf_res["content"].as_str().unwrap()).unwrap();
        assert!(pdf_bytes.starts_with(b"%PDF-1.7"));
        let pdf_lossy = String::from_utf8_lossy(&pdf_bytes);
        assert!(
            pdf_lossy.contains("/Subtype /Image"),
            "expected embedded PNG image XObject in PDF"
        );
    }

    #[test]
    fn exports_cjk_latex_and_typst_with_theme_and_paper_size() {
        let mut plugin = Converter;
        let sample = "# 日本語レポート\n\nこれは LaTeX と Typst の CJK 出力テストです。\n";
        let tex_res = plugin
            .handle(
                "process.export",
                json!({
                    "processor": "export-latex",
                    "document": "doc-tex",
                    "title": "日本語レポート",
                    "text": sample,
                    "options": {
                        "theme_mode": "print",
                        "page_size": "a4",
                        "toc": true
                    },
                    "theme": sample_dark_theme(),
                }),
            )
            .expect("cjk latex");
        let tex =
            String::from_utf8(Base64::decode_vec(tex_res["content"].as_str().unwrap()).unwrap())
                .unwrap();
        assert!(tex.contains("a4paper"), "expected a4paper in tex");
        assert!(
            tex.contains("luatexja-preset"),
            "expected luatexja-preset in tex"
        );
        assert!(tex.contains("xeCJK"), "expected xeCJK in tex");
        assert!(
            tex.contains("Noto Sans CJK JP"),
            "expected CJKmainfont in tex"
        );
        assert!(tex.contains("refmdaccent"), "expected theme accent in tex");
        assert!(tex.contains("\\tableofcontents"), "expected TOC in tex");

        let typ_res = plugin
            .handle(
                "process.export",
                json!({
                    "processor": "export-typst",
                    "document": "doc-typ",
                    "title": "日本語レポート",
                    "text": sample,
                    "options": {
                        "page_size": "a4",
                        "toc": true
                    },
                }),
            )
            .expect("cjk typst");
        let typ =
            String::from_utf8(Base64::decode_vec(typ_res["content"].as_str().unwrap()).unwrap())
                .unwrap();
        assert!(typ.contains("paper: \"a4\""), "expected a4 paper in typst");
        assert!(typ.contains("lang: \"ja\""), "expected ja lang in typst");
        assert!(
            typ.contains("Noto Sans CJK JP"),
            "expected CJK font in typst"
        );
    }

    #[test]
    fn exports_print_theme_pdf_without_dark_page_fill() {
        let mut plugin = Converter;
        let res = plugin
            .handle(
                "process.export",
                json!({
                    "processor": "export-pdf",
                    "document": "doc-print",
                    "title": "Print Note",
                    "text": "# Heading\n\nBody paragraph.\n",
                    "options": {
                        "theme_mode": "print",
                        "page_size": "a4",
                        "page_numbers": false
                    },
                    "theme": sample_dark_theme(),
                }),
            )
            .expect("print pdf");
        let pdf_bytes = Base64::decode_vec(res["content"].as_str().unwrap()).unwrap();
        let pdf_lossy = String::from_utf8_lossy(&pdf_bytes);
        assert!(pdf_bytes.starts_with(b"%PDF-1.7"));
        // Print mode uses white paper, so no incremental background underlay is added.
        assert_eq!(pdf_lossy.matches("%%EOF").count(), 1);
        assert!(!pdf_lossy.contains("/Contents ["));
    }

    #[test]
    fn imports_html_and_docx_back_to_markdown() {
        let mut plugin = Converter;
        let html = b"<h1>Imported Title</h1><p>Hello <strong>world</strong>.</p>";
        let res = plugin
            .handle(
                "process.import",
                json!({
                    "processor": "import-document",
                    "name": "note.html",
                    "content": Base64::encode_string(html),
                }),
            )
            .expect("html import");
        let docs = res["documents"].as_array().expect("documents");
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0]["path"], "note");
        let md = docs[0]["text"].as_str().expect("text");
        assert!(md.contains("Imported Title"));
        assert!(md.contains("**world**"));

        // Round-trip: export DOCX, then import DOCX back to Markdown.
        let exported = plugin
            .handle(
                "process.export",
                json!({
                    "processor": "export-docx",
                    "document": "doc-1",
                    "title": "Round Trip",
                    "text": "# Round Trip\n\nParagraph text.\n",
                }),
            )
            .expect("docx export");
        let imported = plugin
            .handle(
                "process.import",
                json!({
                    "processor": "import-document",
                    "name": "round-trip.docx",
                    "content": exported["content"].as_str().unwrap(),
                }),
            )
            .expect("docx import");
        let md2 = imported["documents"][0]["text"].as_str().expect("text");
        assert!(md2.contains("Round Trip"));
        assert!(md2.contains("Paragraph text."));
    }

    #[test]
    fn preserves_single_line_breaks_in_pdf_and_html() {
        let mut plugin = Converter;
        let sample = "LineAlpha\nLineBeta\nLineGamma\n\n> QuoteFirst\n> QuoteSecond\n\n| ColA | ColB |\n| --- | --- |\n| Val1 | Val2 |\n";

        // 1. HTML export renders `<br />` between single-newline lines while
        //    keeping pipe tables intact.
        let html_res = plugin
            .handle(
                "process.export",
                json!({
                    "processor": "export-html",
                    "document": "doc-breaks",
                    "title": "Line Breaks",
                    "text": sample,
                }),
            )
            .expect("html with line breaks");
        let html =
            String::from_utf8(Base64::decode_vec(html_res["content"].as_str().unwrap()).unwrap())
                .unwrap();
        assert!(
            html.contains("LineAlpha<br"),
            "expected <br> after LineAlpha in HTML, got:\n{html}"
        );
        assert!(
            html.contains("LineBeta<br"),
            "expected <br> after LineBeta in HTML, got:\n{html}"
        );
        assert!(
            html.contains("QuoteFirst<br"),
            "expected <br> inside blockquote in HTML, got:\n{html}"
        );
        assert!(
            html.contains("<table") && html.contains("Val1"),
            "expected pipe table to stay intact in HTML, got:\n{html}"
        );

        // 2. PDF export places each line on a distinct baseline (never collapsed
        //    onto one line). Inspect the extracted AST/layout via `weavon_pdf::read_pdf`
        //    AND verify the PDF streams contain distinct positioning for each line.
        let pdf_res = plugin
            .handle(
                "process.export",
                json!({
                    "processor": "export-pdf",
                    "document": "doc-breaks",
                    "title": "Line Breaks",
                    "text": sample,
                    "options": {
                        "theme_mode": "print",
                        "page_size": "a4",
                        "page_numbers": false
                    },
                }),
            )
            .expect("pdf with line breaks");
        let pdf_bytes = Base64::decode_vec(pdf_res["content"].as_str().unwrap()).unwrap();
        assert!(pdf_bytes.starts_with(b"%PDF-1.7"));

        let mut ctx = Context::new(Box::new(weavon_core::PureHost::sandboxed()));
        let parsed = weavon_pdf::read_pdf(&pdf_bytes, &ReaderOptions::default(), &mut ctx)
            .expect("exported PDF parses cleanly");
        let debug = format!("{parsed:?}");
        assert!(
            debug.contains("LineAlpha")
                && debug.contains("LineBeta")
                && debug.contains("LineGamma"),
            "expected all three lines in PDF, got: {debug}"
        );
        // When collapsed to one line, the PDF reader merges adjacent words on
        // the same baseline into `Str("LineAlpha"), Space, Str("LineBeta")` or
        // `Str("LineAlpha LineBeta")`. Distinct baselines separate them via
        // `LineBreak` or separate paragraphs/lines.
        assert!(
            !debug.contains("LineAlpha LineBeta") && !debug.contains("LineBeta LineGamma"),
            "lines were unexpectedly collapsed onto one line in PDF: {debug}"
        );
        // Verify weavon's AST itself produces `Inline::LineBreak` between lines.
        let from_spec = formats::format_spec_with_mode("gfm", CompatMode::Native);
        let mut ro = ReaderOptions::default();
        ro.extensions = from_spec.extensions_with_mode(CompatMode::Native).unwrap();
        ro.extensions.enable(Extension::HardLineBreaks);
        let reader = formats::reader_with_mode(&from_spec.name, CompatMode::Native).unwrap();
        let sources = Sources(vec![Source {
            name: Text::default(),
            text: "LineAlpha\nLineBeta\nLineGamma\n".into(),
        }]);
        let doc = match reader {
            Reader::Text(r) => r.read(&sources, &ro, &mut ctx).unwrap(),
            Reader::Binary(_) => unreachable!(),
        };
        let ast_debug = format!("{doc:?}");
        assert_eq!(
            ast_debug.matches("LineBreak").count(),
            2,
            "expected two hard LineBreak nodes in AST, got: {ast_debug}"
        );
        drop_deep(doc);
        // Verify PDF title is rendered left-aligned as an H1 (not centered
        // `title_block`), and that a matching H1 in the body is not duplicated.
        let pdf_dup = plugin
            .handle(
                "process.export",
                json!({
                    "processor": "export-pdf",
                    "document": "doc-title-dedup",
                    "title": "Same Title",
                    "text": "# Same Title\n\nBody text.\n",
                    "options": {
                        "theme_mode": "print",
                        "page_size": "a4",
                        "page_numbers": false
                    },
                }),
            )
            .expect("pdf with matching h1");
        let pdf_dup_bytes = Base64::decode_vec(pdf_dup["content"].as_str().unwrap()).unwrap();
        let parsed_dup = weavon_pdf::read_pdf(&pdf_dup_bytes, &ReaderOptions::default(), &mut ctx)
            .expect("dedup PDF parses cleanly");
        let dup_debug = format!("{parsed_dup:?}");
        assert_eq!(
            dup_debug.matches("Same").count(),
            1,
            "expected matching H1 title to appear once, got: {dup_debug}"
        );
        assert!(
            html.contains("text-align: left;"),
            "expected left-aligned header CSS in HTML"
        );
    }

    #[test]
    fn imports_html_and_docx_extracting_embedded_attachments() {
        let mut plugin = Converter;
        // 1x1 transparent PNG
        let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
        let html = format!(
            "<html><body><h1>Pic</h1><p>Hello <img src=\"data:image/png;base64,{png_b64}\" alt=\"dot\" /></p></body></html>"
        );
        let imported = plugin
            .handle(
                "process.import",
                json!({
                    "processor": "import-document",
                    "name": "photo.html",
                    "content": Base64::encode_string(html.as_bytes()),
                }),
            )
            .expect("html import");
        let docs = imported["documents"].as_array().expect("documents");
        assert_eq!(docs.len(), 1);
        let text = docs[0]["text"].as_str().unwrap();
        assert!(
            text.contains("{{attachment:1}}"),
            "expected attachment placeholder in markdown, got: {text}"
        );
        let atts = docs[0]["attachments"].as_array().expect("attachments");
        assert_eq!(atts.len(), 1);
        assert_eq!(atts[0]["type"], "image/png");
        assert_eq!(atts[0]["content"], png_b64);

        // Round-trip through DOCX export -> DOCX import and verify embedded media survives.
        let exported_docx = plugin
            .handle(
                "process.export",
                json!({
                    "processor": "export-docx",
                    "document": "doc-img",
                    "title": "With Image",
                    "text": "# With Image\n\n![dot](attachments/dot.png)\n",
                    "media": {
                        "attachments/dot.png": png_b64,
                    },
                }),
            )
            .expect("docx export");
        let reimported = plugin
            .handle(
                "process.import",
                json!({
                    "processor": "import-document",
                    "name": "with-image.docx",
                    "content": exported_docx["content"].as_str().unwrap(),
                }),
            )
            .expect("docx reimport");
        let docx_docs = reimported["documents"].as_array().expect("documents");
        assert_eq!(docx_docs.len(), 1);
        assert!(
            docx_docs[0]["text"]
                .as_str()
                .unwrap()
                .contains("{{attachment:1}}"),
            "expected docx media placeholder, got: {}",
            docx_docs[0]["text"]
        );
        let docx_atts = docx_docs[0]["attachments"].as_array().expect("attachments");
        assert_eq!(docx_atts.len(), 1);
        assert_eq!(docx_atts[0]["type"], "image/png");
    }

    #[test]
    fn activates_and_deactivates_cleanly() {
        let mut plugin = Converter;
        assert_eq!(
            plugin
                .handle("plugin.activate", json!({}))
                .expect("activate"),
            Value::Null
        );
        assert_eq!(
            plugin
                .handle("plugin.deactivate", json!({}))
                .expect("deactivate"),
            Value::Null
        );
    }
}
