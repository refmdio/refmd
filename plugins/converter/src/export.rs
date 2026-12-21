//! Markdown export pipeline (HTML, PDF, DOCX, EPUB, LaTeX, Typst, ODT, RST, plain text).

use std::collections::BTreeMap;

use base64ct::{Base64, Encoding as _};
use refmd_sdk::Error;
use serde_json::{Value, json};
use weavon::charts::{ChartOptions, expand_charts};
use weavon::diagrams::{DiagramOptions, DiagramOutput, expand_diagrams};
use weavon::formats;
use weavon::templates::Template;
use weavon_ast::{Attr, Block, Inline, Meta, MetaValue, drop_deep};
use weavon_core::{
    CompatMode, Context, Extension, HighlightMethod, HtmlMathMethod, Limits, LoadedFile, MediaItem,
    Output, Reader, ReaderOptions, Source, SourceMap, Sources, Text, WriterOptions, templates::Val,
};

use crate::assets::{
    MAX_ASSET_BYTES, MAX_OUTPUT_BYTES, MAX_TOTAL_ASSET_BYTES, MemoryHost, ParsedFonts, load_media,
    parse_fonts, sanitize_filename,
};
use crate::pdf_bg;
use crate::theme::{
    ExportOptions, ExportTheme, PaperSize, ThemeMode, build_kde_highlight_theme,
    build_latex_theme_header, build_pdf_css, build_web_css, contains_cjk,
};

pub(crate) fn handle_export(params: &Value) -> Result<Value, Error> {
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
