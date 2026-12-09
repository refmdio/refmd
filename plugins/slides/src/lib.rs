//! The official Marp-compatible Slides plugin (`org.refmd.slides`): renders
//! Markdown documents with `marp: true` or `slides: true` front matter as
//! interactive slide decks with keyboard navigation, overview grid, presenter
//! notes, and cursor-following in split view.

pub mod deck;

use std::collections::HashMap;

use refmd_plugin_sdk::{Error, Plugin};
use serde_json::{Value, json};

use deck::Deck;

refmd_plugin_sdk::manifest!(
    r#"{"id":"org.refmd.slides","name":{"en":"Slides (Marp)","ja":"スライド (Marp)"},"version":"0.1.0","publisher":"RefMD","description":{"en":"Presents Markdown documents with marp: true or slides: true front matter as Marp-compatible slide decks.","ja":"marp: true または slides: true を持つ Markdown 文書を Marp 互換のスライドとして表示します。"},"format":1,"capabilities":[],"messages":{"en":{"prev":"Previous slide","next":"Next slide","overview":"Overview","slide_view":"Slide view","notes":"Notes","follow":"Follow cursor","theme":"Theme","no_notes":"No presenter notes on this slide.","empty":"Add slides separated by ---"},"ja":{"prev":"前のスライド","next":"次のスライド","overview":"一覧表示","slide_view":"スライド表示","notes":"発表者ノート","follow":"カーソル追従","theme":"テーマ","no_notes":"このスライドには発表者ノートがありません。","empty":"--- で区切ってスライドを追加してください"}},"contributes":{"previews":[{"id":"marp","title":{"en":"Slides","ja":"スライド"},"when":{"front_matter":{"marp":true}},"opens":true},{"id":"slides","title":{"en":"Slides","ja":"スライド"},"when":{"front_matter":{"slides":true}},"opens":true}]}}"#
);

refmd_plugin_sdk::templates! {
    "slides" => include_str!("../templates/slides.html"),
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

    fn render(&self) -> Value {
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
                    "deck_theme": "default",
                    "slide_class": "slide-card theme-default",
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

        let mut classes = vec![
            "slide-card".to_owned(),
            format!("theme-{}", deck.theme),
            if deck.size == "4:3" {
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
                "deck_theme": deck.theme,
                "slide_class": classes.join(" "),
                "body": slide.body,
                "header": slide.header,
                "footer": slide.footer,
                "paginate": slide.paginate,
                "page_label": format!("{} / {}", slide.number, total),
                "notes": slide.notes,
                "slides": slides_json,
            }
        })
    }
}

#[derive(Default)]
pub struct SlidesPlugin {
    views: HashMap<String, ViewState>,
}

impl SlidesPlugin {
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

        state.render()
    }
}

impl Plugin for SlidesPlugin {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let key = Self::view_key(&params);
        match method {
            "plugin.activate" | "plugin.deactivate" | "event" => Ok(Value::Null),
            "view.open" => {
                let state = self.views.entry(key).or_default();
                if let Some(text) = params["text"].as_str() {
                    state.set_text(text.to_owned());
                }
                state.sync_selection(&params["selection"]);
                Ok(state.render())
            }
            "view.text" => {
                let state = self.views.entry(key).or_default();
                if let Some(text) = params["text"].as_str() {
                    state.set_text(text.to_owned());
                }
                state.sync_selection(&params["selection"]);
                Ok(state.render())
            }
            "view.event" => Ok(self.handle_event(&key, &params["event"])),
            "view.theme" => {
                let state = self.views.entry(key).or_default();
                Ok(state.render())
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
}
