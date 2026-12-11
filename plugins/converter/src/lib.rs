//! Official document converter plugin powered by `weavon` (Pure Safe Rust,
//! WebAssembly sandboxed). Exports single Markdown documents to HTML, PDF,
//! DOCX, EPUB, LaTeX, Typst, ODT, reStructuredText, and plain text, and
//! imports non-Markdown formats back into Markdown.

use base64ct::{Base64, Encoding as _};
use refmd_plugin_sdk::{Error, Plugin};
use serde_json::{Value, json};
use weavon_wasm::api::{CODE_OK, convert};

const MANIFEST: &str = r#"{
  "id": "org.refmd.converter",
  "name": {"en": "Document Converter", "ja": "ドキュメント変換"},
  "version": "0.1.0",
  "publisher": "RefMD",
  "description": {
    "en": "Export documents to HTML, PDF, Word (DOCX), EPUB, LaTeX, Typst, ODT, reStructuredText, and plain text, and import those formats into Markdown.",
    "ja": "ドキュメントを HTML・PDF・Word (DOCX)・EPUB・LaTeX・Typst・ODT・reStructuredText・プレーンテキストへ書き出し、これらの形式から Markdown へ取り込みます。"
  },
  "format": 1,
  "contributes": {
    "processing": [
      {"id": "export-html", "kind": "export", "extension": "html", "title": {"en": "HTML (.html)", "ja": "HTML (.html)"}},
      {"id": "export-pdf", "kind": "export", "extension": "pdf", "title": {"en": "PDF (.pdf)", "ja": "PDF (.pdf)"}},
      {"id": "export-docx", "kind": "export", "extension": "docx", "title": {"en": "Word (.docx)", "ja": "Word (.docx)"}},
      {"id": "export-epub", "kind": "export", "extension": "epub", "title": {"en": "EPUB (.epub)", "ja": "EPUB (.epub)"}},
      {"id": "export-latex", "kind": "export", "extension": "tex", "title": {"en": "LaTeX (.tex)", "ja": "LaTeX (.tex)"}},
      {"id": "export-typst", "kind": "export", "extension": "typ", "title": {"en": "Typst (.typ)", "ja": "Typst (.typ)"}},
      {"id": "export-odt", "kind": "export", "extension": "odt", "title": {"en": "OpenDocument (.odt)", "ja": "OpenDocument (.odt)"}},
      {"id": "export-rst", "kind": "export", "extension": "rst", "title": {"en": "reStructuredText (.rst)", "ja": "reStructuredText (.rst)"}},
      {"id": "export-txt", "kind": "export", "extension": "txt", "title": {"en": "Plain text (.txt)", "ja": "プレーンテキスト (.txt)"}},
      {"id": "import-document", "kind": "import", "extensions": ["docx", "epub", "html", "htm", "tex", "latex", "odt", "rst", "org", "rtf", "typ"], "title": {"en": "Convert to Markdown", "ja": "Markdown に変換して取り込む"}}
    ]
  }
}"#;

#[derive(Default)]
pub struct Converter;

impl Plugin for Converter {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        match method {
            "plugin.activate" | "plugin.deactivate" => Ok(Value::Null),
            "process.export" => handle_export(&params),
            "process.import" => handle_import(&params),
            _ => Err(Error::new("not_found", format!("unknown method: {method}"))),
        }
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

    let mut req = json!({
        "input": text,
        "from": "gfm",
        "to": to,
        "standalone": standalone,
    });
    if !title.is_empty() {
        req["metadata"] = json!({ "title": title });
    }
    let req_bytes = serde_json::to_vec(&req)
        .map_err(|e| Error::invalid(format!("failed to encode request: {e}")))?;
    let out = convert(&req_bytes);
    if out.code != CODE_OK {
        return Err(Error::invalid(extract_error(&out.data)));
    }

    let safe_stem = sanitize_filename(if title.is_empty() { "document" } else { title });
    Ok(json!({
        "name": format!("{safe_stem}.{ext}"),
        "content": Base64::encode_string(&out.data),
    }))
}

fn handle_import(params: &Value) -> Result<Value, Error> {
    let name = params["name"].as_str().unwrap_or("imported");
    let content_b64 = params["content"]
        .as_str()
        .ok_or_else(|| Error::invalid("missing base64 content"))?;
    let from = infer_input_format(name);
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
    let title = sanitize_filename(&stem_of(name));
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

refmd_plugin_sdk::manifest!(MANIFEST);
refmd_plugin_sdk::plugin!(crate::Converter);

#[cfg(test)]
mod tests {
    use super::*;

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
