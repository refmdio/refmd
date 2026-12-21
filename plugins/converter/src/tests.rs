use base64ct::{Base64, Encoding as _};
use refmd_sdk::Plugin;
use serde_json::{Value, json};
use weavon::formats;
use weavon_ast::drop_deep;
use weavon_core::{CompatMode, Context, Extension, Reader, ReaderOptions, Source, Sources, Text};

use crate::Converter;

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
        let bytes =
            Base64::decode_vec(result["content"].as_str().expect("content")).expect("valid base64");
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
fn exports_dark_theme_pdf_with_incremental_background() {
    let mut plugin = Converter;
    let sample = "# Dark Theme Heading\n\nThis is a **RefMD** dark-theme PDF export test.\n\n```rust\nfn greet() -> &'static str { \"hello\" }\n```\n";

    let res = plugin
        .handle(
            "process.export",
            json!({
                "processor": "export-pdf",
                "document": "doc-dark",
                "title": "Dark Document",
                "text": sample,
                "options": {
                    "theme_mode": "app",
                    "page_size": "a4",
                    "toc": true,
                    "page_numbers": true
                },
                "theme": sample_dark_theme(),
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
    // parses cleanly back through `weavon_pdf::read_pdf`.
    let mut ctx = Context::new(Box::new(weavon_core::PureHost::sandboxed()));
    let parsed = weavon_pdf::read_pdf(&pdf_bytes, &ReaderOptions::default(), &mut ctx)
        .expect("modified dark PDF parses cleanly");
    let extracted = format!("{parsed:?}");
    assert!(
        extracted.contains("Heading") && extracted.contains("RefMD"),
        "expected heading and body text to survive PDF round-trip, got: {extracted}"
    );
}

#[test]
fn exports_math_svg_diagrams_and_embedded_images_in_html_and_pdf() {
    let mut plugin = Converter;
    // Minimal valid 1x1 red PNG.
    let png_1x1: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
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
    let tex = String::from_utf8(Base64::decode_vec(tex_res["content"].as_str().unwrap()).unwrap())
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
    let typ = String::from_utf8(Base64::decode_vec(typ_res["content"].as_str().unwrap()).unwrap())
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
        debug.contains("LineAlpha") && debug.contains("LineBeta") && debug.contains("LineGamma"),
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
