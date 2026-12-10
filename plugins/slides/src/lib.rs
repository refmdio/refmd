//! The official Slides plugin (`org.refmd.slides`): renders Markdown documents
//! with `slides: true` (or `marp: true`) front matter as interactive slide
//! decks with keyboard navigation, overview grid, presenter notes, and
//! cursor-following in split view.

pub mod deck;

use std::collections::HashMap;

use refmd_plugin_sdk::{Error, Plugin, call};
use serde_json::{Value, json};

use deck::Deck;

refmd_plugin_sdk::manifest!(
    r#"{"id":"org.refmd.slides","name":{"en":"Slides","ja":"スライド"},"version":"0.1.0","publisher":"RefMD","description":{"en":"Presents Markdown documents with slides: true front matter as slide decks.","ja":"slides: true のフロントマターを持つ Markdown 文書をスライドとして表示します。"},"format":1,"capabilities":[],"messages":{"en":{"prev":"Previous slide","next":"Next slide","overview":"Overview","slide_view":"Slide view","notes":"Notes","follow":"Follow cursor","theme":"Theme","no_notes":"No presenter notes on this slide.","empty":"Add slides separated by ---","settings_hint":"Defaults applied when a slide deck does not specify them in front matter.","default_theme":"Default theme","default_size":"Default aspect ratio","default_paginate":"Show page numbers by default","default_follow":"Follow editor cursor by default","on":"On","off":"Off"},"ja":{"prev":"前のスライド","next":"次のスライド","overview":"一覧表示","slide_view":"スライド表示","notes":"発表者ノート","follow":"カーソル追従","theme":"テーマ","no_notes":"このスライドには発表者ノートがありません。","empty":"--- で区切ってスライドを追加してください","settings_hint":"フロントマターで指定されていないスライドに適用する既定設定です。","default_theme":"既定のテーマ","default_size":"既定の比率","default_paginate":"ページ番号を既定で表示","default_follow":"エディタのカーソル追従を既定で有効","on":"オン","off":"オフ"}},"contributes":{"settings":true,"previews":[{"id":"slides","title":{"en":"Slides","ja":"スライド"},"when":{"front_matter":{"slides":true}},"opens":true},{"id":"marp","title":{"en":"Slides","ja":"スライド"},"when":{"front_matter":{"marp":true}},"opens":true}]}}"#
);

refmd_plugin_sdk::templates! {
    "slides" => include_str!("../templates/slides.html"),
    "settings" => include_str!("../templates/settings.html"),
}

refmd_plugin_sdk::style!(include_str!("../style.css"));

refmd_plugin_sdk::plugin!(crate::SlidesPlugin);

struct ViewState {
    text: String,
    deck: Option<Deck>,
    current: usize,
    overview: bool,
    show_notes: bool,
    follow_cursor: bool,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            text: String::new(),
            deck: None,
            current: 0,
            overview: false,
            show_notes: false,
            follow_cursor: true,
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
        }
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

    fn render(&self, defaults: &SlidesSettings) -> Value {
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
                    "has_notes": false,
                    "deck_theme": defaults.default_theme,
                    "slide_class": format!("slide-card theme-{}", defaults.default_theme),
                    "body": "",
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
        let slide = &deck.slides[idx];

        let effective_theme = if deck.theme == "default" {
            &defaults.default_theme
        } else {
            &deck.theme
        };
        let effective_size = if deck.size == "16:9" {
            &defaults.default_size
        } else {
            &deck.size
        };
        let effective_paginate = slide.paginate || defaults.default_paginate;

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
                "has_notes": !slide.notes.is_empty(),
                "deck_theme": effective_theme,
                "slide_class": classes.join(" "),
                "body": slide.body,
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
        let _ = call::<_, Value>(
            "settings.set",
            &json!({ "value": self.settings.to_value() }),
        );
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
    fn view_key(params: &Value) -> String {
        params["instance"]
            .as_str()
            .or_else(|| params["document"].as_str())
            .unwrap_or("default")
            .to_owned()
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
        let key = Self::view_key(&params);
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
                if let Some(text) = params["text"].as_str() {
                    state.set_text(text.to_owned());
                }
                state.sync_selection(&params["selection"]);
                Ok(state.render(&self.settings))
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
            "view.theme" => {
                let state = self.views.entry(key).or_default();
                Ok(state.render(&self.settings))
            }
            "view.close" => {
                self.views.remove(&key);
                Ok(Value::Null)
            }
            _ => Err(Error::new("not_found", method)),
        }
    }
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
}
