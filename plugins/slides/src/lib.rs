//! The official Slides plugin (`org.refmd.slides`): renders Markdown documents
//! with `slides: true` (or `marp: true`) front matter as interactive slide
//! decks with keyboard navigation, overview grid, presenter notes, and
//! cursor-following in split view.

pub mod deck;

use std::collections::HashMap;

use base64ct::{Base64, Encoding as _};
use refmd_sdk::{Error, Plugin};
use serde_json::{Value, json};

use deck::Deck;

refmd_sdk::manifest!(include_str!("../manifest.json"));

refmd_sdk::locales! {
    "en" => include_str!("../locales/en.json"),
    "ja" => include_str!("../locales/ja.json"),
    "de" => include_str!("../locales/de.json"),
    "fr" => include_str!("../locales/fr.json"),
    "ko" => include_str!("../locales/ko.json"),
    "zh-CN" => include_str!("../locales/zh-CN.json"),
}

refmd_sdk::templates! {
    "slides" => include_str!("../templates/slides.html"),
    "settings" => include_str!("../templates/settings.html"),
}

refmd_sdk::style!(include_str!("../style.css"));

refmd_sdk::plugin!(crate::SlidesPlugin);

struct ViewState {
    document: Option<String>,
    view_id: String,
    text: String,
    deck: Option<Deck>,
    resolved_bg: HashMap<String, Option<String>>,
    current: usize,
    overview: bool,
    show_notes: bool,
    follow_cursor: bool,
    fullscreen: bool,
    timer_start_ms: Option<u64>,
    timer_elapsed_sec: u64,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            document: None,
            view_id: "slides".to_owned(),
            text: String::new(),
            deck: None,
            resolved_bg: HashMap::new(),
            current: 0,
            overview: false,
            show_notes: false,
            follow_cursor: true,
            fullscreen: false,
            timer_start_ms: None,
            timer_elapsed_sec: 0,
        }
    }
}

impl ViewState {
    fn set_text(&mut self, text: String) {
        if self.deck.is_none() || self.text != text {
            self.text = text;
            let parsed = deck::parse(&self.text);
            let max_idx = parsed.slides.len().saturating_sub(1);
            if self.current > max_idx {
                self.current = max_idx;
            }
            self.deck = Some(parsed);
            if self.resolved_bg.len() > 32 {
                self.resolved_bg.clear();
            }
        }
    }

    fn resolve_bg(&mut self, raw: Option<&str>) -> Option<String> {
        let raw = raw?.trim();
        if raw.is_empty() {
            return None;
        }
        if let Some(cached) = self.resolved_bg.get(raw) {
            return cached.clone();
        }
        let resolved = resolve_bg_image(self.document.as_deref(), raw);
        self.resolved_bg.insert(raw.to_owned(), resolved.clone());
        resolved
    }

    fn sync_selection(&mut self, selection: &Value) {
        if !self.follow_cursor {
            return;
        }
        let Some(start) = selection["start"].as_u64() else {
            return;
        };
        if let Some(deck) = &self.deck {
            self.current = deck::slide_for_offset(deck, start as usize);
        }
    }

    fn slide_count(&self) -> usize {
        self.deck.as_ref().map_or(0, |d| d.slides.len())
    }

    fn timer_label(&self) -> String {
        let elapsed = if let Some(start) = self.timer_start_ms {
            let now = refmd_sdk::host::time_now().unwrap_or(start);
            self.timer_elapsed_sec + now.saturating_sub(start) / 1000
        } else {
            self.timer_elapsed_sec
        };
        format!("{:02}:{:02}", elapsed / 60, elapsed % 60)
    }

    fn render(&mut self, defaults: &SlidesSettings) -> Value {
        let timer_running = self.timer_start_ms.is_some();
        let timer_label = self.timer_label();
        let Some(deck) = &self.deck else {
            return json!({
                "template": "slides",
                "data": {
                    "counter": "0 / 0",
                    "can_prev": false,
                    "can_next": false,
                    "overview": false,
                    "show_notes": false,
                    "follow_cursor": self.follow_cursor,
                    "fullscreen": self.fullscreen,
                    "timer_running": timer_running,
                    "timer_label": timer_label,
                    "has_notes": false,
                    "deck_theme": defaults.default_theme,
                    "slide_class": format!("slide-card theme-{}", defaults.default_theme),
                    "body": "",
                    "bg_image": null,
                    "bg_position": "cover",
                    "header": "",
                    "footer": "",
                    "paginate": false,
                    "page_label": "",
                    "notes": "",
                    "slides": [],
                }
            });
        };

        let total = deck.slides.len();
        let idx = self.current.min(total.saturating_sub(1));
        let raw_bg = deck.slides[idx].bg_image.clone();
        let bg_image = self.resolve_bg(raw_bg.as_deref());
        let deck = self.deck.as_ref().expect("checked above");
        let slide = &deck.slides[idx];

        let effective_theme = deck.theme.as_deref().unwrap_or(&defaults.default_theme);
        let effective_size = deck.size.as_deref().unwrap_or(&defaults.default_size);
        let effective_paginate = slide.paginate.unwrap_or(defaults.default_paginate);

        let mut classes = vec![
            "slide-card".to_owned(),
            format!("theme-{effective_theme}"),
            if effective_size == "4:3" {
                "ratio-4-3".to_owned()
            } else {
                "ratio-16-9".to_owned()
            },
        ];
        for c in &slide.classes {
            match c.as_str() {
                "lead" => classes.push("slide-lead".to_owned()),
                "invert" => classes.push("slide-invert".to_owned()),
                _ => {}
            }
        }

        let slides_json: Vec<Value> = deck
            .slides
            .iter()
            .enumerate()
            .map(|(i, s)| {
                json!({
                    "index": i,
                    "number": s.number,
                    "summary": s.summary,
                    "active": i == idx,
                    "has_notes": !s.notes.is_empty(),
                })
            })
            .collect();

        json!({
            "template": "slides",
            "data": {
                "counter": format!("{} / {}", slide.number, total),
                "can_prev": idx > 0,
                "can_next": idx + 1 < total,
                "overview": self.overview,
                "show_notes": self.show_notes,
                "follow_cursor": self.follow_cursor,
                "fullscreen": self.fullscreen,
                "timer_running": timer_running,
                "timer_label": timer_label,
                "has_notes": !slide.notes.is_empty(),
                "deck_theme": effective_theme,
                "slide_class": classes.join(" "),
                "body": slide.body,
                "bg_image": bg_image,
                "bg_position": slide.bg_position,
                "header": slide.header,
                "footer": slide.footer,
                "paginate": effective_paginate,
                "page_label": format!("{} / {}", slide.number, total),
                "notes": slide.notes,
                "slides": slides_json,
            }
        })
    }
}

#[derive(Clone, Debug)]
struct SlidesSettings {
    default_theme: String,
    default_size: String,
    default_paginate: bool,
    default_follow: bool,
}

impl Default for SlidesSettings {
    fn default() -> Self {
        Self {
            default_theme: "default".to_owned(),
            default_size: "16:9".to_owned(),
            default_paginate: false,
            default_follow: true,
        }
    }
}

impl SlidesSettings {
    fn from_value(value: &Value) -> Self {
        let mut s = Self::default();
        if let Some(theme) = value["default_theme"].as_str()
            && matches!(theme, "default" | "gaia" | "uncover" | "dark")
        {
            s.default_theme = theme.to_owned();
        }
        if let Some(size) = value["default_size"].as_str()
            && matches!(size, "16:9" | "4:3")
        {
            s.default_size = size.to_owned();
        }
        if let Some(paginate) = value["default_paginate"].as_bool() {
            s.default_paginate = paginate;
        }
        if let Some(follow) = value["default_follow"].as_bool() {
            s.default_follow = follow;
        }
        s
    }

    fn to_value(&self) -> Value {
        json!({
            "default_theme": self.default_theme,
            "default_size": self.default_size,
            "default_paginate": self.default_paginate,
            "default_follow": self.default_follow,
        })
    }

    fn render(&self) -> Value {
        json!({
            "template": "settings",
            "data": {
                "theme_default": self.default_theme == "default",
                "theme_gaia": self.default_theme == "gaia",
                "theme_uncover": self.default_theme == "uncover",
                "theme_dark": self.default_theme == "dark",
                "size_16_9": self.default_size == "16:9",
                "size_4_3": self.default_size == "4:3",
                "default_paginate": self.default_paginate,
                "default_follow": self.default_follow,
            }
        })
    }
}

#[derive(Default)]
pub struct SlidesPlugin {
    views: HashMap<String, ViewState>,
    settings: SlidesSettings,
}

impl SlidesPlugin {
    fn persist_settings(&self) {
        let _ = refmd_sdk::host::settings_set(&self.settings.to_value());
    }

    fn handle_settings_event(&mut self, event: &Value) -> Value {
        let target = event["target"].as_str().unwrap_or_default();
        let kind = event["type"].as_str().unwrap_or_default();
        let mut changed = false;
        if kind == "click" {
            if let Some(theme) = target.strip_prefix("set-theme:")
                && matches!(theme, "default" | "gaia" | "uncover" | "dark")
            {
                self.settings.default_theme = theme.to_owned();
                changed = true;
            } else if let Some(size) = target.strip_prefix("set-size:")
                && matches!(size, "16:9" | "4:3")
            {
                self.settings.default_size = size.to_owned();
                changed = true;
            } else if target == "toggle-paginate" {
                self.settings.default_paginate = !self.settings.default_paginate;
                changed = true;
            } else if target == "toggle-default-follow" {
                self.settings.default_follow = !self.settings.default_follow;
                changed = true;
            }
        }
        if changed {
            self.persist_settings();
        }
        self.settings.render()
    }

    fn handle_event(&mut self, key: &str, event: &Value) -> Value {
        let state = self.views.entry(key.to_owned()).or_default();
        let total = state.slide_count();
        let target = event["target"].as_str().unwrap_or_default();
        let kind = event["type"].as_str().unwrap_or_default();

        match (target, kind) {
            ("prev", "click") => {
                state.follow_cursor = false;
                state.current = state.current.saturating_sub(1);
            }
            ("next", "click") => {
                state.follow_cursor = false;
                if state.current + 1 < total {
                    state.current += 1;
                }
            }
            ("toggle-overview", "click") => {
                state.overview = !state.overview;
            }
            ("toggle-notes", "click") => {
                state.show_notes = !state.show_notes;
            }
            ("toggle-follow", "click") => {
                state.follow_cursor = !state.follow_cursor;
            }
            ("toggle-timer", "click") => {
                let now = refmd_sdk::host::time_now().unwrap_or(0);
                if let Some(start) = state.timer_start_ms.take() {
                    state.timer_elapsed_sec += now.saturating_sub(start) / 1000;
                    let _ = refmd_sdk::host::view_timer(key, "presenter-timer", None, false);
                } else {
                    state.timer_start_ms = Some(now);
                    let _ = refmd_sdk::host::view_timer(key, "presenter-timer", Some(1000), true);
                }
            }
            ("reset-timer", "click") => {
                state.timer_elapsed_sec = 0;
                state.timer_start_ms = None;
                let _ = refmd_sdk::host::view_timer(key, "presenter-timer", None, false);
            }
            ("present", "click") => {
                if !state.fullscreen {
                    let _ = refmd_sdk::host::workspace_open(&refmd_sdk::host::OpenTarget {
                        document: state.document.clone(),
                        view: Some(state.view_id.clone()),
                        place: Some("fullscreen".to_owned()),
                        ..Default::default()
                    });
                } else {
                    state.fullscreen = false;
                }
            }
            (t, "click") if t.starts_with("jump-") => {
                if let Ok(idx) = t["jump-".len()..].parse::<usize>()
                    && idx < total
                {
                    state.current = idx;
                    state.overview = false;
                    state.follow_cursor = false;
                }
            }
            (_, "key") => {
                let key_name = event["value"].as_str().unwrap_or_default();
                match key_name {
                    "ArrowRight" | "ArrowDown" | "Space" | "PageDown" => {
                        state.follow_cursor = false;
                        if state.current + 1 < total {
                            state.current += 1;
                        }
                    }
                    "ArrowLeft" | "ArrowUp" | "PageUp" => {
                        state.follow_cursor = false;
                        state.current = state.current.saturating_sub(1);
                    }
                    "Home" => {
                        state.follow_cursor = false;
                        state.current = 0;
                    }
                    "End" => {
                        state.follow_cursor = false;
                        state.current = total.saturating_sub(1);
                    }
                    "n" | "N" => {
                        state.show_notes = !state.show_notes;
                    }
                    "g" | "G" => {
                        state.overview = !state.overview;
                    }
                    "f" | "F" => {
                        if !state.fullscreen {
                            let _ = refmd_sdk::host::workspace_open(&refmd_sdk::host::OpenTarget {
                                document: state.document.clone(),
                                view: Some(state.view_id.clone()),
                                place: Some("fullscreen".to_owned()),
                                ..Default::default()
                            });
                        } else {
                            state.fullscreen = false;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }

        state.render(&self.settings)
    }
}

impl Plugin for SlidesPlugin {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let is_settings = params["view"].as_str() == Some("settings")
            || params["place"].as_str() == Some("settings");
        let key = refmd_sdk::view_key(&params);
        match method {
            "plugin.activate" => {
                if !params["settings"].is_null() {
                    self.settings = SlidesSettings::from_value(&params["settings"]);
                }
                Ok(Value::Null)
            }
            "plugin.deactivate" | "event" => Ok(Value::Null),
            "view.open" if is_settings => Ok(self.settings.render()),
            "view.event" if is_settings => Ok(self.handle_settings_event(&params["event"])),
            "view.theme" if is_settings => Ok(self.settings.render()),
            "view.open" => {
                let default_follow = self.settings.default_follow;
                let state = self.views.entry(key).or_insert_with(|| ViewState {
                    follow_cursor: default_follow,
                    ..ViewState::default()
                });
                if let Some(doc) = params["document"].as_str() {
                    state.document = Some(doc.to_owned());
                }
                if let Some(view_id) = params["view"].as_str() {
                    state.view_id = view_id.to_owned();
                }
                if params["place"].as_str() == Some("fullscreen") {
                    state.fullscreen = true;
                }
                if let Some(text) = params["text"].as_str() {
                    state.set_text(text.to_owned());
                }
                state.sync_selection(&params["selection"]);
                Ok(state.render(&self.settings))
            }
            "process.export" => {
                let title = params["title"].as_str().unwrap_or("slides").trim();
                let text = params["text"].as_str().unwrap_or_default();
                let document = params["document"].as_str();
                let html = export_deck_html(title, text, document, &self.settings);
                let safe: String = if title.is_empty() {
                    "slides".to_owned()
                } else {
                    title
                        .chars()
                        .map(|c| {
                            if c.is_alphanumeric() || matches!(c, '-' | '_' | ' ') {
                                c
                            } else {
                                '_'
                            }
                        })
                        .collect()
                };
                Ok(json!({
                    "name": format!("{safe}.html"),
                    "content": Base64::encode_string(html.as_bytes()),
                }))
            }
            "view.text" => {
                let state = self.views.entry(key).or_default();
                if let Some(text) = params["text"].as_str() {
                    state.set_text(text.to_owned());
                }
                state.sync_selection(&params["selection"]);
                Ok(state.render(&self.settings))
            }
            "view.event" => Ok(self.handle_event(&key, &params["event"])),
            "view.timer" => {
                let state = self.views.entry(key).or_default();
                Ok(state.render(&self.settings))
            }
            "view.theme" => {
                let state = self.views.entry(key).or_default();
                Ok(state.render(&self.settings))
            }
            "view.close" => {
                let _ = refmd_sdk::host::view_timer(&key, "presenter-timer", None, false);
                self.views.remove(&key);
                Ok(Value::Null)
            }
            _ => Err(Error::new("not_found", method)),
        }
    }
}

fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
        .replace('\\', "&#92;")
        .replace('(', "&#40;")
        .replace(')', "&#41;")
}

/// Resolves a slide background image reference without making any external
/// network requests (preserving E2EE privacy). Only inline `data:image/...`
/// URIs and document-local `./attachments/...` paths are accepted.
fn resolve_bg_image(document: Option<&str>, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("data:image/") {
        if trimmed
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '\'' | '"' | '(' | ')' | '\\' | '<' | '>'))
        {
            return None;
        }
        return Some(trimmed.to_owned());
    }
    let rel = trimmed
        .strip_prefix("./attachments/")
        .or_else(|| trimmed.strip_prefix("attachments/"))
        .map(|s| s.split(['#', '?']).next().unwrap_or(s))
        .filter(|s| !s.is_empty())?;
    let doc = document?;
    let list = refmd_sdk::host::attachments_list(doc).ok()?;
    let info = list
        .into_iter()
        .find(|a| a.name == rel || a.name.rsplit('/').next().is_some_and(|base| base == rel))?;
    let content = refmd_sdk::host::attachment_get(&info.attachment).ok()?;
    if content.content.is_empty() {
        return None;
    }
    let mime = if content.media_type.starts_with("image/")
        && !content.media_type.chars().any(|c| {
            c.is_whitespace() || matches!(c, '\'' | '"' | '(' | ')' | '\\' | '<' | '>' | ';')
        }) {
        content.media_type
    } else {
        "image/png".to_owned()
    };
    let uri = format!("data:{mime};base64,{}", content.content);
    if uri
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '\'' | '"' | '(' | ')' | '\\' | '<' | '>'))
    {
        return None;
    }
    Some(uri)
}

fn export_deck_html(
    title: &str,
    text: &str,
    document: Option<&str>,
    defaults: &SlidesSettings,
) -> String {
    let deck = deck::parse(text);
    let theme = deck.theme.as_deref().unwrap_or(&defaults.default_theme);
    let size = deck.size.as_deref().unwrap_or(&defaults.default_size);
    let total = deck.slides.len();
    let (bg, fg) = if theme == "dark" {
        ("#111318", "#f4f4f5")
    } else if theme == "gaia" {
        ("#faf6ee", "#1f2328")
    } else {
        ("#ffffff", "#18181b")
    };
    let ratio = if size == "4:3" { "4 / 3" } else { "16 / 9" };
    let mut sections = String::new();
    for slide in &deck.slides {
        let paginate = slide.paginate.unwrap_or(defaults.default_paginate);
        let bg_style = slide
            .bg_image
            .as_deref()
            .and_then(|u| resolve_bg_image(document, u))
            .map(|u| {
                format!(
                    " style=\"background-image:url('{}');background-size:{};background-position:center;background-repeat:no-repeat;\"",
                    escape_html(&u),
                    if slide.bg_position == "contain" {
                        "contain"
                    } else {
                        "cover"
                    }
                )
            })
            .unwrap_or_default();
        sections.push_str(&format!(
            "<section class=\"slide\"{bg_style}>\n  <div class=\"slide-header\">{}</div>\n  <pre class=\"slide-body\">{}</pre>\n  <div class=\"slide-footer\"><span>{}</span><span>{}</span></div>\n</section>\n",
            escape_html(&slide.header),
            escape_html(&slide.body),
            escape_html(&slide.footer),
            if paginate {
                format!("{} / {total}", slide.number)
            } else {
                String::new()
            }
        ));
    }
    format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"/><title>{}</title><style>\
        html,body{{margin:0;padding:0;background:#0f1115;color:{fg};font-family:system-ui,-apple-system,sans-serif;}}\
        .deck{{display:flex;flex-direction:column;align-items:center;gap:24px;padding:24px;}}\
        .slide{{width:min(960px,94vw);aspect-ratio:{ratio};background:{bg};color:{fg};padding:48px 56px;box-sizing:border-box;border-radius:12px;display:flex;flex-direction:column;justify-content:space-between;box-shadow:0 8px 32px rgba(0,0,0,.25);}}\
        .slide-body{{white-space:pre-wrap;font-family:inherit;font-size:20px;line-height:1.55;margin:0;flex:1;overflow:auto;}}\
        .slide-header,.slide-footer{{display:flex;justify-content:space-between;font-size:13px;opacity:.7;}}\
        @media print{{body{{background:{bg};}}.deck{{padding:0;gap:0;}}.slide{{width:100vw;height:100vh;border-radius:0;box-shadow:none;page-break-after:always;}}}}\
        </style></head><body><main class=\"deck\">{sections}</main>\
        <script>let i=0;const s=[...document.querySelectorAll('.slide')];const go=n=>{{i=Math.max(0,Math.min(s.length-1,n));s[i]?.scrollIntoView({{behavior:'smooth',block:'center'}});}};addEventListener('keydown',e=>{{if(e.key==='ArrowRight'||e.key==='PageDown'||e.key===' ')go(i+1);else if(e.key==='ArrowLeft'||e.key==='PageUp')go(i-1);}});</script>\
        </body></html>",
        escape_html(if title.is_empty() { "Slides" } else { title }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_navigates_and_follows_cursor() {
        let mut plugin = SlidesPlugin::default();
        let md = "---\nmarp: true\ntheme: uncover\n---\n\n# First\n\n<!-- note 1 -->\n\n---\n\n# Second\n";
        let view = plugin
            .handle(
                "view.open",
                json!({
                    "instance": "v1",
                    "view": "marp",
                    "text": md,
                    "selection": { "start": 0, "end": 0 },
                }),
            )
            .unwrap();
        assert_eq!(view["data"]["counter"], "1 / 2");
        assert_eq!(view["data"]["deck_theme"], "uncover");
        assert_eq!(view["data"]["has_notes"], true);

        let next = plugin
            .handle(
                "view.event",
                json!({
                    "instance": "v1",
                    "event": { "target": "stage", "type": "key", "value": "ArrowRight" }
                }),
            )
            .unwrap();
        assert_eq!(next["data"]["counter"], "2 / 2");
        assert_eq!(next["data"]["follow_cursor"], false);

        // Re-enable follow cursor and move selection back to slide 1.
        let _ = plugin
            .handle(
                "view.event",
                json!({
                    "instance": "v1",
                    "event": { "target": "toggle-follow", "type": "click" }
                }),
            )
            .unwrap();
        let synced = plugin
            .handle(
                "view.text",
                json!({
                    "instance": "v1",
                    "selection": { "start": 0, "end": 0 }
                }),
            )
            .unwrap();
        assert_eq!(synced["data"]["counter"], "1 / 2");
    }

    #[test]
    fn settings_view_renders_and_updates_defaults() {
        let mut plugin = SlidesPlugin::default();
        plugin
            .handle(
                "plugin.activate",
                json!({ "settings": { "default_theme": "gaia", "default_size": "4:3" } }),
            )
            .unwrap();
        let view = plugin
            .handle(
                "view.open",
                json!({ "view": "settings", "place": "settings" }),
            )
            .unwrap();
        assert_eq!(view["template"], "settings");
        assert_eq!(view["data"]["theme_gaia"], true);
        assert_eq!(view["data"]["size_4_3"], true);
    }

    #[test]
    fn export_html_rejects_external_bg_and_allows_inline_data_uri() {
        let md = "---\nslides: true\n---\n\n![bg](https://attacker.example/track.png)\n\n# Slide 1\n\n---\n\n![bg](data:image/png;base64,AAAA)\n\n# Slide 2\n";
        let html = export_deck_html("Deck", md, None, &SlidesSettings::default());
        assert!(
            !html.contains("attacker.example"),
            "external bg leaked: {html}"
        );
        assert!(
            html.contains("data:image/png;base64,AAAA"),
            "data uri missing: {html}"
        );
    }
}
