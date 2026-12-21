//! Document import pipeline (DOCX, EPUB, HTML, LaTeX, ODT, RST, Org, RTF, Typst -> GFM)
//! with embedded media extraction into RefMD attachment placeholders.

use std::collections::BTreeMap;

use base64ct::{Base64, Encoding as _};
use refmd_sdk::Error;
use serde_json::{Value, json};
use weavon::formats;
use weavon_ast::{Block, Inline, drop_deep};
use weavon_core::{
    CompatMode, Context, Limits, Output, Reader, ReaderOptions, Source, SourceMap, Sources, Text,
    WriterOptions,
};
use weavon_wasm::api::{CODE_OK, convert};

use crate::assets::{
    MAX_ASSET_BYTES, MAX_OUTPUT_BYTES, MAX_TOTAL_ASSET_BYTES, MemoryHost, decode_data_uri,
    extension_for_mime, guess_mime, normalize_media_key, sanitize_filename, stem_of,
};

pub(crate) fn handle_import(params: &Value) -> Result<Value, Error> {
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

fn extract_error(data: &[u8]) -> String {
    serde_json::from_slice::<Value>(data)
        .ok()
        .and_then(|v| v["error"].as_str().map(str::to_owned))
        .unwrap_or_else(|| String::from_utf8_lossy(data).into_owned())
}
