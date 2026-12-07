//! The official journal (docs/plugins/journal.md): short entries, each with
//! the time it was written, in documents of the type `journal`. Its view,
//! the templates in `templates/` and `style.css`, is a quick-capture
//! timeline: a search field, a box to write in, and the entries newest
//! first in cards, with how much has been written and the activity on the
//! left, and a month's calendar and the tags on the right.
//!
//! The entries are the document's Markdown (`entries`), which the plugin
//! reads and edits in place, so that entries written at once by several
//! people merge as text does. It needs no capability: a plugin reads and
//! edits the documents of its own types it is given (docs/plugins.md,
//! sections 2.4 and 6.11), and asks the client for the time and the local
//! time zone.

pub mod clock;
pub mod entries;
pub mod view;

use std::collections::HashMap;

use refmd_plugin_sdk::{Error, Plugin, call};
use serde_json::{Value, json};

use view::{PAGE, State};

refmd_plugin_sdk::manifest!(
    r#"{"id":"org.refmd.journal","name":{"en":"Journal","ja":"ジャーナル"},"version":"0.1.0","publisher":"RefMD","description":{"en":"Short entries with the time they were written, in a timeline, with tags and the activity of the last weeks.","ja":"日時付きの短いメモをタイムラインに書き留めます。タグで絞り込め、書いた日を一覧できます。"},"format":1,"contributes":{"document_types":[{"id":"journal","name":{"en":"Journal","ja":"ジャーナル"},"icon":"notebook-pen"}]},"messages":{"en":{"entries":"Entries","tags":"Tags","days":"Days","today":"Today","activity":"Activity","search":"Search entries","placeholder":"What's on your mind?","new-entry":"New entry","insert-tag":"Insert a tag","insert-task":"Insert a task","save":"Save","clear":"Clear","more":"Show more","previous-month":"Previous month","next-month":"Next month","frequent-tags":"Tags","actions":"Actions","edit":"Edit","delete":"Delete","cancel":"Cancel","empty":"No entries yet. Write the first one above.","no-matches":"No entries match.","write-first":"Write something to add first.","cannot-empty":"An entry needs some text. Delete it from its menu instead.","changed-elsewhere":"The entry was changed elsewhere meanwhile. It shows as it is now."},"ja":{"entries":"メモ","tags":"タグ","days":"日数","today":"今日","activity":"アクティビティ","search":"メモを検索","placeholder":"いま考えていること","new-entry":"新しいメモ","insert-tag":"タグを挿入","insert-task":"タスクを挿入","save":"保存","clear":"解除","more":"さらに表示","previous-month":"前の月","next-month":"次の月","frequent-tags":"よく使うタグ","actions":"操作","edit":"編集","delete":"削除","cancel":"キャンセル","empty":"まだメモはありません。上の欄に書き留めてみましょう。","no-matches":"一致するメモはありません。","write-first":"書き留める内容を入力してください。","cannot-empty":"メモは空にできません。消すときはメニューから削除してください。","changed-elsewhere":"このメモは他の場所で変更されていました。今の内容を表示しています。"}}}"#
);

refmd_plugin_sdk::templates! {
    "journal" => include_str!("../templates/journal.html"),
    "entry" => include_str!("../templates/entry.html"),
}

refmd_plugin_sdk::style!(include_str!("../style.css"));

refmd_plugin_sdk::plugin!(crate::Journal);

/// The view of each journal shown, by document.
#[derive(Default)]
pub struct Journal {
    views: HashMap<String, State>,
    /// The interface language, which the view's data is written in.
    language: String,
}

fn text_of(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

/// The document's text.
fn read(document: &str) -> Result<String, Error> {
    let got: Value = call("document.get", &json!({ "document": document }))?;
    Ok(text_of(&got["text"]))
}

/// Applies an edit of the document's text.
fn apply(document: &str, edit: entries::Edit) -> Result<(), Error> {
    call::<_, Value>(
        "document.edit",
        &json!({
            "document": document,
            "start": edit.range.start,
            "end": edit.range.end,
            "insert": edit.insert,
        }),
    )?;
    Ok(())
}

/// The local time now, from the client's clock and time zone.
fn now() -> Result<clock::Local, Error> {
    let milliseconds: i64 = call("time.now", &Value::Null)?;
    let offset: i64 = call("time.offset", &Value::Null).unwrap_or(0);
    Ok(clock::Local::at(milliseconds, offset))
}

impl Journal {
    /// Acts on what the user did in the view of `document` (docs/plugins.md,
    /// section 5.4).
    fn event(&mut self, document: &str, event: &Value) -> Result<(), Error> {
        let state = self.views.entry(document.to_owned()).or_default();
        // The fields as the user left them.
        if let Some(fields) = event["fields"].as_object() {
            for (field, value) in fields {
                match field.as_str() {
                    "draft" => state.draft = text_of(value),
                    "search" => state.search = text_of(value),
                    "edit-text" => state.edit_text = text_of(value),
                    _ => {}
                }
            }
        }
        let target = event["target"].as_str().unwrap_or_default();
        let value = &event["value"];
        match (target, event["type"].as_str().unwrap_or_default()) {
            ("search", "input" | "change") => state.search = text_of(value),
            ("draft", "change") => state.draft = text_of(value),
            ("edit-text", "change") => state.edit_text = text_of(value),
            ("add", "click") | ("composer", "submit" | "key") => {
                let local = now()?;
                let text = read(document)?;
                match entries::add(&text, &local.date(), &local.time(), &state.draft) {
                    Some(edit) => {
                        apply(document, edit)?;
                        state.draft.clear();
                        state.message = None;
                        state.day = None;
                    }
                    None => state.message = Some(("write-first", true)),
                }
            }
            ("insert-tag", _) => {
                if !state.draft.is_empty() && !state.draft.ends_with([' ', '\n']) {
                    state.draft.push(' ');
                }
                state.draft.push('#');
            }
            ("insert-task", _) => {
                if !state.draft.is_empty() && !state.draft.ends_with('\n') {
                    state.draft.push('\n');
                }
                state.draft.push_str("- [ ] ");
            }
            ("clear", _) => {
                state.tag = None;
                state.day = None;
                state.search.clear();
            }
            ("more", _) => state.limit += PAGE,
            ("month-prev", _) => state.month -= 1,
            ("month-next", _) => state.month += 1,
            ("cancel-edit", _) => state.editing = None,
            ("save-edit", _) => {
                let Some(id) = state.editing.clone() else {
                    return Ok(());
                };
                let text = read(document)?;
                match entries::replace(&text, &id, &state.edit_text) {
                    Some(edit) => {
                        apply(document, edit)?;
                        state.editing = None;
                        state.message = None;
                    }
                    // Empty, or changed elsewhere meanwhile.
                    None if state.edit_text.trim().is_empty() => {
                        state.message = Some(("cannot-empty", true))
                    }
                    None => {
                        state.editing = None;
                        state.message = Some(("changed-elsewhere", true));
                    }
                }
            }
            (target, _) => {
                if let Some(tag) = target.strip_prefix("tag:") {
                    let tag = tag.to_owned();
                    state.tag = (state.tag.as_ref() != Some(&tag)).then_some(tag);
                } else if let Some(day) = target.strip_prefix("day:") {
                    let day = day.to_owned();
                    state.day = (state.day.as_ref() != Some(&day)).then_some(day);
                } else if target.starts_with("text:") {
                    // A tag clicked in an entry's text.
                    let tag = text_of(value).trim_start_matches('#').to_owned();
                    if !tag.is_empty() {
                        state.tag = Some(tag);
                    }
                } else if let Some(id) = target.strip_prefix("edit:") {
                    let text = read(document)?;
                    let found = entries::parse(&text)
                        .into_iter()
                        .flat_map(|day| day.entries)
                        .find(|entry| entry.id == id);
                    if let Some(entry) = found {
                        state.edit_text = entry.text;
                        state.editing = Some(entry.id);
                        state.message = None;
                    }
                } else if let Some(id) = target.strip_prefix("delete:") {
                    let text = read(document)?;
                    if let Some(edit) = entries::remove(&text, id) {
                        apply(document, edit)?;
                        state.message = None;
                    }
                }
            }
        }
        Ok(())
    }

    /// The view of `document` as it is now.
    fn view(&self, document: &str, theme: &Value) -> Result<Value, Error> {
        let text = read(document)?;
        let today = now()?.days;
        let state = self.views.get(document).cloned().unwrap_or_default();
        Ok(json!({
            "template": "journal",
            "data": view::data(&text, &state, today, theme, &self.language),
        }))
    }
}

impl Plugin for Journal {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let document = text_of(&params["document"]);
        match method {
            "plugin.activate" => {
                self.language = text_of(&params["language"]);
                Ok(Value::Null)
            }
            "view.open" | "view.theme" if params["view"] == "journal" => {
                if let Some(language) = params["language"].as_str() {
                    self.language = language.to_owned();
                }
                self.view(&document, &params["theme"])
            }
            "view.event" if params["view"] == "journal" => {
                self.event(&document, &params["event"])?;
                self.view(&document, &params["theme"])
            }
            "view.close" => Ok(Value::Null),
            other => Err(Error::new("not_found", other)),
        }
    }
}
