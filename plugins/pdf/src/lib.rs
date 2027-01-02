//! The official PDF viewer plugin (docs/plugins.md, section 6.19): reads a
//! PDF attachment with `attachment.get` and renders its pages as images
//! inside RefMD (both in dedicated viewer tabs and inline embeds).

use std::collections::HashMap;
use std::sync::Arc;

use base64ct::{Base64, Encoding as _};
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use refmd_sdk::{Error, Plugin};
use serde_json::{Value, json};

refmd_sdk::manifest!(include_str!("../manifest.json"));

refmd_sdk::locales! {
    "en" => include_str!("../locales/en.json"),
    "ja" => include_str!("../locales/ja.json"),
    "de" => include_str!("../locales/de.json"),
    "fr" => include_str!("../locales/fr.json"),
    "ko" => include_str!("../locales/ko.json"),
    "zh-CN" => include_str!("../locales/zh-CN.json"),
}

refmd_sdk::templates!(
    "viewer" => include_str!("../templates/viewer.html"),
);

refmd_sdk::style!(include_str!("../style.css"));

refmd_sdk::plugin!(crate::PdfViewer);

const ZOOM_LEVELS: [u32; 5] = [75, 100, 125, 150, 200];
const DEFAULT_ZOOM_INDEX: usize = 1;
const MAX_DISPLAY_WIDTH: f32 = 720.0;
const FIT_WIDTH_TARGET: f32 = 960.0;
const MAX_RASTER_DIM: f32 = 1400.0;
/// Sliding window of pages rendered around `start_page`, keeping per-call
/// rasterization well inside the host's 2s CPU budget and 8 MiB response limit.
const WINDOW_PAGES: usize = 3;
const MAX_CACHED_PAGES: usize = 24;
const MAX_RESPONSE_BYTES: usize = 5 * 1024 * 1024;

#[derive(Default)]
pub struct PdfViewer {
    views: HashMap<String, PdfViewState>,
    language: String,
}

struct PdfViewState {
    name: String,
    pdf: Option<Pdf>,
    page_count: usize,
    start_page: usize,
    last_rendered_count: usize,
    page_input: String,
    zoom_index: usize,
    fit_width: bool,
    page_cache: HashMap<(usize, usize, bool), Value>,
    error: Option<String>,
}

impl Default for PdfViewState {
    fn default() -> Self {
        Self {
            name: String::new(),
            pdf: None,
            page_count: 0,
            start_page: 1,
            last_rendered_count: 1,
            page_input: "1".to_owned(),
            zoom_index: DEFAULT_ZOOM_INDEX,
            fit_width: false,
            page_cache: HashMap::new(),
            error: None,
        }
    }
}

impl PdfViewState {
    fn load_bytes(&mut self, name: String, bytes: Vec<u8>, language: &str) {
        self.name = name;
        self.zoom_index = DEFAULT_ZOOM_INDEX;
        self.fit_width = false;
        self.page_cache.clear();
        let data = Arc::new(bytes);
        match Pdf::new(data) {
            Ok(pdf) if !pdf.pages().is_empty() => {
                self.page_count = pdf.pages().len();
                self.start_page = self.start_page.clamp(1, self.page_count);
                self.page_input = self.start_page.to_string();
                self.pdf = Some(pdf);
                self.error = None;
            }
            _ => {
                self.page_count = 0;
                self.start_page = 1;
                self.page_input = "1".to_owned();
                self.pdf = None;
                self.error = Some(crate::locale::t(language, "invalid"));
            }
        }
    }

    fn set_page(&mut self, page: usize) {
        if self.page_count > 0 {
            self.start_page = page.clamp(1, self.page_count);
            self.page_input = self.start_page.to_string();
        }
    }

    fn apply_fragment(&mut self, fragment: Option<&str>) {
        let Some(frag) = fragment else {
            return;
        };
        for pair in frag.trim_start_matches('#').split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && k.eq_ignore_ascii_case("page")
                && let Ok(page) = v.trim().parse::<usize>()
                && page >= 1
            {
                self.start_page = if self.page_count > 0 {
                    page.min(self.page_count)
                } else {
                    page
                };
                self.page_input = self.start_page.to_string();
            }
        }
    }

    fn render_pages(&mut self) -> Vec<Value> {
        let Some(pdf) = self.pdf.as_ref() else {
            return Vec::new();
        };
        let zoom = ZOOM_LEVELS[self.zoom_index] as f32 / 100.0;
        let target_width = if self.fit_width {
            FIT_WIDTH_TARGET
        } else {
            MAX_DISPLAY_WIDTH
        };
        let cache = RenderCache::new();
        let interpreter = InterpreterSettings::default();
        let render_settings = RenderSettings::default();
        let mut rendered = Vec::new();
        let mut payload_bytes = 0usize;
        let skip = self.start_page.saturating_sub(1);
        let total = pdf.pages().len();
        let end = (skip + WINDOW_PAGES).min(total);
        for idx in skip..end {
            let page_num = idx + 1;
            let cache_key = (page_num, self.zoom_index, self.fit_width);
            if let Some(cached) = self.page_cache.get(&cache_key) {
                let entry_bytes = cached["image"].as_str().map_or(0, str::len);
                if !rendered.is_empty() && payload_bytes + entry_bytes > MAX_RESPONSE_BYTES {
                    break;
                }
                payload_bytes += entry_bytes;
                rendered.push(cached.clone());
                continue;
            }
            let Some(page) = pdf.pages().get(idx) else {
                continue;
            };
            let (pt_w, pt_h) = page.render_dimensions();
            if pt_w <= 0.0 || pt_h <= 0.0 {
                continue;
            }
            let fit = if self.fit_width {
                (target_width / pt_w).min(2.5)
            } else {
                (target_width / pt_w).min(1.5)
            };
            let display_scale = (fit * zoom).max(0.25);
            let display_w = (pt_w * display_scale).round().max(1.0) as u32;
            let display_h = (pt_h * display_scale).round().max(1.0) as u32;

            let max_side = pt_w.max(pt_h);
            let raster_scale = (display_scale * 1.4)
                .min(MAX_RASTER_DIM / max_side)
                .max(0.25);
            let pixmap = hayro::render(
                page,
                &cache,
                &interpreter,
                &render_settings,
                &PixmapSettings {
                    x_scale: raster_scale,
                    y_scale: raster_scale,
                    bg_color: WHITE,
                },
            );
            let Some(png_bytes) = encode_png(
                pixmap.width() as u32,
                pixmap.height() as u32,
                pixmap.data_as_u8_slice(),
            ) else {
                continue;
            };
            let data_url = format!(
                "data:image/png;base64,{}",
                Base64::encode_string(&png_bytes)
            );
            let entry_bytes = data_url.len();
            let entry = json!({
                "number": page_num,
                "image": data_url,
                "width": display_w,
                "height": display_h,
            });
            if self.page_cache.len() >= MAX_CACHED_PAGES {
                self.page_cache.clear();
            }
            self.page_cache.insert(cache_key, entry.clone());
            if !rendered.is_empty() && payload_bytes + entry_bytes > MAX_RESPONSE_BYTES {
                break;
            }
            payload_bytes += entry_bytes;
            rendered.push(entry);
        }
        self.last_rendered_count = rendered.len().max(1);
        rendered
    }

    fn view(&mut self, language: &str) -> Value {
        let pages = if self.error.is_none() {
            self.render_pages()
        } else {
            Vec::new()
        };
        let current = if self.page_count > 0 {
            self.start_page.clamp(1, self.page_count).to_string()
        } else {
            "0".to_owned()
        };
        let total = self.page_count.to_string();
        let counter = crate::locale::t_with(
            language,
            "page_counter",
            &[("current", &current), ("total", &total)],
        );
        let multi_page = self.page_count > 1;
        json!({
            "template": "viewer",
            "title": if self.name.is_empty() { "PDF".to_owned() } else { self.name.clone() },
            "data": {
                "name": if self.name.is_empty() { "PDF".to_owned() } else { self.name.clone() },
                "page_counter": counter,
                "page_input": self.page_input,
                "fit_width": self.fit_width,
                "multi_page": multi_page,
                "has_prev": self.start_page > 1,
                "has_next": self.start_page < self.page_count,
                "can_zoom_out": self.zoom_index > 0,
                "can_zoom_in": self.zoom_index + 1 < ZOOM_LEVELS.len(),
                "pages": pages,
                "error": self.error.as_deref(),
            }
        })
    }
}

impl Plugin for PdfViewer {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        if let Some(language) = params["language"].as_str() {
            self.language = language.to_owned();
        }
        let key = refmd_sdk::view_key(&params);
        match method {
            "plugin.activate" => Ok(Value::Null),
            "view.close" => {
                self.views.remove(&key);
                Ok(Value::Null)
            }
            "view.open" => {
                let state = self.views.entry(key).or_default();
                state.start_page = 1;
                state.apply_fragment(params["fragment"].as_str());
                if let Some(attachment) = params["attachment"].as_str() {
                    let reply = refmd_sdk::host::attachment_get(attachment)?;
                    let name = if reply.name.is_empty() {
                        "document.pdf".to_owned()
                    } else {
                        reply.name
                    };
                    let bytes = Base64::decode_vec(&reply.content)
                        .map_err(|_| Error::invalid("attachment content is not base64"))?;
                    state.load_bytes(name, bytes, &self.language);
                }
                Ok(state.view(&self.language))
            }
            "view.event" => {
                let state = self.views.entry(key).or_default();
                if let Some(fields) = params["event"]["fields"].as_object()
                    && let Some(val) = fields.get("jump-page").and_then(Value::as_str)
                {
                    state.page_input = val.to_owned();
                }
                let target = params["event"]["target"]
                    .as_str()
                    .or_else(|| params["action"].as_str());
                let kind = params["event"]["type"].as_str().unwrap_or_default();
                match (target, kind) {
                    (Some("jump-page"), "input" | "change") => {
                        if let Some(val) = params["event"]["value"].as_str() {
                            state.page_input = val.to_owned();
                        }
                    }
                    (Some("jump-page-form" | "jump-page-btn"), _) => {
                        if let Ok(page) = state.page_input.trim().parse::<usize>()
                            && page >= 1
                        {
                            state.set_page(page);
                        }
                    }
                    (Some("prev-window"), _) if state.start_page > 1 => {
                        let next = state.start_page.saturating_sub(WINDOW_PAGES).max(1);
                        state.set_page(next);
                    }
                    (Some("next-window"), _) if state.start_page < state.page_count => {
                        let step = state.last_rendered_count.max(1);
                        let next = (state.start_page + step).min(state.page_count);
                        state.set_page(next);
                    }
                    (Some("prev-page" | "prev_page"), _) if state.start_page > 1 => {
                        state.set_page(state.start_page - 1);
                    }
                    (Some("next-page" | "next_page"), _) if state.start_page < state.page_count => {
                        state.set_page(state.start_page + 1);
                    }
                    (Some("fit-width"), _) => {
                        state.fit_width = !state.fit_width;
                    }
                    (Some("zoom-out" | "zoom_out"), _) => {
                        state.zoom_index = state.zoom_index.saturating_sub(1);
                    }
                    (Some("zoom-in" | "zoom_in"), _)
                        if state.zoom_index + 1 < ZOOM_LEVELS.len() =>
                    {
                        state.zoom_index += 1;
                    }
                    _ => {}
                }
                Ok(state.view(&self.language))
            }
            _ => Err(Error::new(
                "not_found",
                format!("unknown method `{method}`"),
            )),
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
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes(),
        );
        for off in &offsets[1..] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                offsets.len()
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn renders_pdf_pages_to_png_data_urls() {
        let mut state = PdfViewState::default();
        state.load_bytes("demo.pdf".into(), minimal_pdf(), "en");
        assert_eq!(state.page_count, 1);
        assert!(state.error.is_none());
        let view = state.view("en");
        assert_eq!(view["data"]["page_counter"].as_str(), Some("1 of 1"));
        let pages = view["data"]["pages"].as_array().expect("pages array");
        assert_eq!(pages.len(), 1);
        let url = pages[0]["image"].as_str().expect("rendered png");
        assert!(url.starts_with("data:image/png;base64,"));
        assert!(pages[0]["width"].as_u64().unwrap() > 0);
        assert!(pages[0]["height"].as_u64().unwrap() > 0);
    }

    #[test]
    fn rejects_invalid_pdf() {
        let mut state = PdfViewState::default();
        state.load_bytes("bad.pdf".into(), b"not a pdf".to_vec(), "ja");
        assert_eq!(
            state.error.as_deref(),
            Some("有効な PDF ファイルではありません。")
        );
        assert!(
            state.view("ja")["data"]["pages"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn applies_page_fragment_and_clamps() {
        let mut state = PdfViewState::default();
        state.apply_fragment(Some("page=3&height=400"));
        assert_eq!(state.start_page, 3);
        state.load_bytes("demo.pdf".into(), minimal_pdf(), "en");
        assert_eq!(state.start_page, 1);
    }

    #[test]
    fn view_event_handles_runtime_target_format_and_isolates_instances() {
        let mut viewer = PdfViewer::default();
        let mut state_a = PdfViewState::default();
        state_a.load_bytes("a.pdf".into(), minimal_pdf(), "en");
        let mut state_b = PdfViewState::default();
        state_b.load_bytes("b.pdf".into(), minimal_pdf(), "en");
        viewer.views.insert("inst-a".into(), state_a);
        viewer.views.insert("inst-b".into(), state_b);

        let before = viewer.views["inst-a"].zoom_index;
        viewer
            .handle(
                "view.event",
                json!({ "instance": "inst-a", "event": { "type": "click", "target": "zoom-in" } }),
            )
            .expect("zoom-in");
        assert_eq!(viewer.views["inst-a"].zoom_index, before + 1);
        assert_eq!(viewer.views["inst-b"].zoom_index, before);

        viewer
            .handle(
                "view.event",
                json!({ "instance": "inst-a", "event": { "type": "click", "target": "zoom-out" } }),
            )
            .expect("zoom-out");
        assert_eq!(viewer.views["inst-a"].zoom_index, before);

        viewer
            .handle("view.close", json!({ "instance": "inst-a" }))
            .expect("close");
        assert!(!viewer.views.contains_key("inst-a"));
        assert!(viewer.views.contains_key("inst-b"));

        let err = viewer.handle("unknown.method", json!({})).unwrap_err();
        assert_eq!(err.code, "not_found");
    }
}
