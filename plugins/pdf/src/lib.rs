//! The official PDF viewer plugin (docs/plugins.md, section 6.19): reads a
//! PDF attachment with `attachment.get` and renders its pages as images
//! inside RefMD (both in dedicated viewer tabs and inline embeds).

use std::sync::Arc;

use base64ct::{Base64, Encoding as _};
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use refmd_plugin_sdk::{Error, Plugin, call};
use serde_json::{Value, json};

refmd_plugin_sdk::manifest!(
    r#"{"id":"org.refmd.pdf","name":{"en":"PDF Viewer","ja":"PDF ビューア"},"version":"0.2.0","publisher":"RefMD","description":{"en":"Renders and views PDF attachments inside RefMD.","ja":"添付された PDF ファイルをページ画像として RefMD 内で表示します。"},"format":1,"capabilities":[],"messages":{"en":{"prev":"Previous","next":"Next","no_text":"This page could not be rendered.","invalid":"This file is not a valid PDF document."},"ja":{"prev":"前へ","next":"次へ","no_text":"このページを描画できませんでした。","invalid":"有効な PDF ファイルではありません。"}},"contributes":{"viewers":[{"id":"pdf","title":{"en":"PDF","ja":"PDF"},"types":["application/pdf"]}]}}"#
);

refmd_plugin_sdk::templates!(
    "viewer" => include_str!("../templates/viewer.html"),
);

refmd_plugin_sdk::style!(include_str!("../style.css"));

refmd_plugin_sdk::plugin!(crate::PdfViewer);

const ZOOM_LEVELS: [u32; 5] = [75, 100, 125, 150, 200];
const DEFAULT_ZOOM_INDEX: usize = 1;
const MAX_DISPLAY_WIDTH: f32 = 760.0;
const MAX_RASTER_DIM: f32 = 1600.0;

pub struct PdfViewer {
    name: String,
    size: usize,
    raw: Option<Arc<Vec<u8>>>,
    page_count: usize,
    page: usize,
    zoom_index: usize,
    error: Option<String>,
}

impl Default for PdfViewer {
    fn default() -> Self {
        Self {
            name: String::new(),
            size: 0,
            raw: None,
            page_count: 0,
            page: 0,
            zoom_index: DEFAULT_ZOOM_INDEX,
            error: None,
        }
    }
}

impl PdfViewer {
    fn load_bytes(&mut self, name: String, bytes: Vec<u8>) {
        self.name = name;
        self.size = bytes.len();
        self.page = 0;
        self.zoom_index = DEFAULT_ZOOM_INDEX;
        let data = Arc::new(bytes);
        match Pdf::new(data.clone()) {
            Ok(pdf) if !pdf.pages().is_empty() => {
                self.page_count = pdf.pages().len();
                self.raw = Some(data);
                self.error = None;
            }
            _ => {
                self.page_count = 0;
                self.raw = None;
                self.error = Some("This file is not a valid PDF document.".to_owned());
            }
        }
    }

    fn render_current_page(&self) -> Option<(String, u32, u32)> {
        let data = self.raw.as_ref()?.clone();
        let pdf = Pdf::new(data).ok()?;
        let pages = pdf.pages();
        let page = pages.get(self.page)?;
        let (pt_w, pt_h) = page.render_dimensions();
        if pt_w <= 0.0 || pt_h <= 0.0 {
            return None;
        }
        let zoom = ZOOM_LEVELS[self.zoom_index] as f32 / 100.0;
        let fit = (MAX_DISPLAY_WIDTH / pt_w).min(1.5);
        let display_scale = (fit * zoom).max(0.25);
        let display_w = (pt_w * display_scale).round().max(1.0) as u32;
        let display_h = (pt_h * display_scale).round().max(1.0) as u32;

        // Render at up to 1.5x display resolution while capping raster dimensions
        // so memory and CPU stay well within plugin limits.
        let max_side = pt_w.max(pt_h);
        let raster_scale = (display_scale * 1.5).min(MAX_RASTER_DIM / max_side).max(0.25);
        let cache = RenderCache::new();
        let pixmap = hayro::render(
            page,
            &cache,
            &InterpreterSettings::default(),
            &RenderSettings::default(),
            &PixmapSettings {
                x_scale: raster_scale,
                y_scale: raster_scale,
                bg_color: WHITE,
            },
        );
        let png_bytes = encode_png(
            pixmap.width() as u32,
            pixmap.height() as u32,
            pixmap.data_as_u8_slice(),
        )?;
        let data_url = format!("data:image/png;base64,{}", Base64::encode_string(&png_bytes));
        Some((data_url, display_w, display_h))
    }

    fn view(&self) -> Value {
        let total = self.page_count.max(1);
        let current = self.page.min(total - 1);
        let zoom = ZOOM_LEVELS[self.zoom_index];
        let info = format_size(self.size);
        let (page_image, page_width, page_height) = if self.error.is_none() {
            match self.render_current_page() {
                Some((url, w, h)) => (Some(url), Some(w), Some(h)),
                None => (None, None, None),
            }
        } else {
            (None, None, None)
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
                "zoom_label": format!("{zoom}%"),
                "can_zoom_out": self.zoom_index > 0,
                "can_zoom_in": self.zoom_index + 1 < ZOOM_LEVELS.len(),
                "page_image": page_image,
                "page_width": page_width,
                "page_height": page_height,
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
                    self.load_bytes(name, bytes);
                }
                Ok(self.view())
            }
            "view.event" => {
                match params["action"].as_str() {
                    Some("prev") => self.page = self.page.saturating_sub(1),
                    Some("next") if self.page + 1 < self.page_count => self.page += 1,
                    Some("zoom_out") => self.zoom_index = self.zoom_index.saturating_sub(1),
                    Some("zoom_in") if self.zoom_index + 1 < ZOOM_LEVELS.len() => {
                        self.zoom_index += 1;
                    }
                    _ => {}
                }
                Ok(self.view())
            }
            _ => Err(Error::invalid(format!("unknown method `{method}`"))),
        }
    }
}

fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 {
        return None;
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(rgba).ok()?;
    }
    Some(out)
}

fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_pdf() -> Vec<u8> {
        let objs = [
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".as_slice(),
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".as_slice(),
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R >>\nendobj\n".as_slice(),
            b"4 0 obj\n<< /Length 26 >>\nstream\n0.2 0.4 0.8 rg 10 10 80 40 re f\nendstream\nendobj\n".as_slice(),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![0usize];
        for obj in objs {
            offsets.push(out.len());
            out.extend_from_slice(obj);
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
        for off in &offsets[1..] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len())
                .as_bytes(),
        );
        out
    }

    #[test]
    fn renders_pdf_page_to_png_data_url() {
        let mut viewer = PdfViewer::default();
        viewer.load_bytes("demo.pdf".into(), minimal_pdf());
        assert_eq!(viewer.page_count, 1);
        assert!(viewer.error.is_none());
        let view = viewer.view();
        let url = view["data"]["page_image"].as_str().expect("rendered png");
        assert!(url.starts_with("data:image/png;base64,"));
        assert!(view["data"]["page_width"].as_u64().unwrap() > 0);
        assert!(view["data"]["page_height"].as_u64().unwrap() > 0);
    }

    #[test]
    fn rejects_invalid_pdf() {
        let mut viewer = PdfViewer::default();
        viewer.load_bytes("bad.pdf".into(), b"not a pdf".to_vec());
        assert!(viewer.error.is_some());
        assert!(viewer.view()["data"]["page_image"].is_null());
    }
}
