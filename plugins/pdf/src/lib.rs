//! The official PDF viewer plugin (docs/plugins.md, section 6.19): reads a
//! PDF attachment with `attachment.get` and displays its pages and extracted
//! text inside a RefMD tab.

use base64ct::{Base64, Encoding as _};
use refmd_plugin_sdk::{Error, Plugin, call};
use serde_json::{Value, json};

refmd_plugin_sdk::manifest!(
    r#"{"id":"org.refmd.pdf","name":{"en":"PDF Viewer","ja":"PDF ビューア"},"version":"0.1.0","publisher":"RefMD","description":{"en":"Views PDF attachments inside RefMD.","ja":"添付された PDF ファイルを RefMD 内で表示します。"},"format":1,"capabilities":[],"messages":{"en":{"prev":"Previous","next":"Next","no_text":"This page contains no extractable text.","invalid":"This file is not a valid PDF document."},"ja":{"prev":"前へ","next":"次へ","no_text":"このページには抽出できるテキストがありません。","invalid":"有効な PDF ファイルではありません。"}},"contributes":{"viewers":[{"id":"pdf","title":{"en":"PDF","ja":"PDF"},"types":["application/pdf"]}]}}"#
);

refmd_plugin_sdk::templates!(
    "viewer" => include_str!("../templates/viewer.html"),
);

refmd_plugin_sdk::style!(include_str!("../style.css"));

refmd_plugin_sdk::plugin!(crate::PdfViewer);

#[derive(Default)]
pub struct PdfViewer {
    name: String,
    version: String,
    size: usize,
    pages: Vec<String>,
    page: usize,
    error: Option<String>,
}

impl PdfViewer {
    fn load_bytes(&mut self, name: String, bytes: &[u8]) {
        self.name = name;
        self.size = bytes.len();
        self.page = 0;
        match parse_pdf(bytes) {
            Some((version, pages)) => {
                self.version = version;
                self.pages = if pages.is_empty() {
                    vec![String::new()]
                } else {
                    pages
                };
                self.error = None;
            }
            None => {
                self.version.clear();
                self.pages.clear();
                self.error = Some("invalid".to_owned());
            }
        }
    }

    fn view(&self) -> Value {
        let total = self.pages.len().max(1);
        let current = self.page.min(total - 1);
        let page_text = self.pages.get(current).cloned().unwrap_or_default();
        let info = if self.version.is_empty() {
            format!("{} B", self.size)
        } else {
            format!("PDF {} · {} B", self.version, self.size)
        };
        json!({
            "template": "viewer",
            "title": if self.name.is_empty() { "PDF".to_owned() } else { self.name.clone() },
            "data": {
                "name": if self.name.is_empty() { "PDF".to_owned() } else { self.name.clone() },
                "info": info,
                "page_label": format!("{} / {}", current + 1, total),
                "has_prev": current > 0,
                "has_next": current + 1 < total,
                "page_text": page_text,
                "error": self.error.as_deref(),
            }
        })
    }
}

impl Plugin for PdfViewer {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        match method {
            "plugin.activate" | "view.close" => Ok(Value::Null),
            "view.open" => {
                if let Some(attachment) = params["attachment"].as_str() {
                    let reply: Value =
                        call("attachment.get", &json!({ "attachment": attachment }))?;
                    let encoded = reply["content"].as_str().unwrap_or_default();
                    let name = reply["name"].as_str().unwrap_or("document.pdf").to_owned();
                    let bytes = Base64::decode_vec(encoded)
                        .map_err(|_| Error::invalid("attachment content is not base64"))?;
                    self.load_bytes(name, &bytes);
                }
                Ok(self.view())
            }
            "view.theme" => Ok(self.view()),
            "view.event" => {
                match params["event"]["target"].as_str() {
                    Some("prev") => self.page = self.page.saturating_sub(1),
                    Some("next") if self.page + 1 < self.pages.len() => self.page += 1,
                    _ => {}
                }
                Ok(self.view())
            }
            other => Err(Error::new("not_found", other)),
        }
    }
}

/// Reads the PDF version and extracts uncompressed text operators per page
/// (or a single page when `/Type /Page` markers are absent).
fn parse_pdf(bytes: &[u8]) -> Option<(String, Vec<String>)> {
    if !bytes.starts_with(b"%PDF-") {
        return None;
    }
    let header_end = bytes
        .iter()
        .position(|&b| b == b'\n' || b == b'\r')
        .unwrap_or(bytes.len().min(16));
    let version = String::from_utf8_lossy(&bytes[5..header_end])
        .trim()
        .to_owned();
    let raw = String::from_utf8_lossy(bytes);
    let mut pages = Vec::new();
    let mut scan = raw.as_ref();
    while let Some(bt) = scan.find("BT") {
        let rest = &scan[bt + 2..];
        let Some(et) = rest.find("ET") else {
            break;
        };
        let block = &rest[..et];
        let extracted = extract_pdf_text(block);
        if !extracted.is_empty() {
            pages.push(extracted);
        }
        scan = &rest[et + 2..];
    }
    if pages.is_empty() {
        let count = raw.matches("/Type /Page").count().saturating_sub(raw.matches("/Type /Pages").count());
        pages = vec![String::new(); count.max(1)];
    }
    Some((version, pages))
}

/// Extracts literal string operands `(...)` from a PDF text block.
fn extract_pdf_text(block: &str) -> String {
    let mut out = String::new();
    let bytes = block.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'(' {
            i += 1;
            let mut depth = 1usize;
            let mut buf = String::new();
            while i < bytes.len() && depth > 0 {
                match bytes[i] {
                    b'\\' if i + 1 < bytes.len() => {
                        i += 1;
                        match bytes[i] {
                            b'n' => buf.push('\n'),
                            b'r' => buf.push('\r'),
                            b't' => buf.push('\t'),
                            other => buf.push(other as char),
                        }
                    }
                    b'(' => {
                        depth += 1;
                        buf.push('(');
                    }
                    b')' => {
                        depth -= 1;
                        if depth > 0 {
                            buf.push(')');
                        }
                    }
                    other => buf.push(other as char),
                }
                i += 1;
            }
            if !buf.is_empty() {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push(' ');
                }
                out.push_str(&buf);
            }
        } else {
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pdf_header_and_text_blocks() {
        let sample = b"%PDF-1.7\n1 0 obj\n<< /Type /Page >>\nstream\nBT (Hello RefMD) Tj ET\nendstream\nendobj\n";
        let (version, pages) = parse_pdf(sample).unwrap();
        assert_eq!(version, "1.7");
        assert_eq!(pages, vec!["Hello RefMD"]);
        assert!(parse_pdf(b"not a pdf").is_none());
    }

    #[test]
    fn viewer_navigates_pages() {
        let sample = b"%PDF-1.4\nBT (Page 1) Tj ET\nBT (Page 2) Tj ET\n";
        let mut viewer = PdfViewer::default();
        viewer.load_bytes("spec.pdf".into(), sample);
        let first = viewer.view();
        assert_eq!(first["data"]["page_label"], "1 / 2");
        assert_eq!(first["data"]["page_text"], "Page 1");
        let second = viewer
            .handle("view.event", json!({ "event": { "target": "next" } }))
            .unwrap();
        assert_eq!(second["data"]["page_label"], "2 / 2");
        assert_eq!(second["data"]["page_text"], "Page 2");
    }
}
