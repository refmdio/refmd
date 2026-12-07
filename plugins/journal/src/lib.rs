//! The official journal (docs/plugins/journal.md): short entries, each with
//! the time it was written, in documents of the type `journal`. Its view
//! has a box to write an entry in, the activity of the last weeks, filters
//! by tag and text, and the entries newest first, grouped by day.
//!
//! The entries are the document's Markdown (`entries`), which the plugin
//! reads and edits in place, so that entries written at once by several
//! people merge as text does. It needs no capability: a plugin reads and
//! edits the documents of its own types it is given (docs/plugins.md,
//! sections 2.4 and 5.3), and asks the client for the time and the local
//! time zone.

pub mod clock;
pub mod entries;
pub mod view;

use std::collections::HashMap;

use refmd_plugin_sdk::{Error, Plugin, call};
use serde_json::{Value, json};

use view::{PAGE, State, t};

refmd_plugin_sdk::manifest!(
    r#"{"id":"org.refmd.journal","name":{"en":"Journal","ja":"ジャーナル"},"version":"0.1.0","publisher":"RefMD","description":{"en":"Short entries with the time they were written, in a timeline, with tags and the activity of the last weeks.","ja":"日時付きの短いメモをタイムラインに書き留めます。タグで絞り込め、書いた日を一覧できます。"},"format":1,"contributes":{"document_types":[{"id":"journal","name":{"en":"Journal","ja":"ジャーナル"},"icon":"notebook-pen"}]}}"#
);

refmd_plugin_sdk::style!(
    r#"plugin-view[id="org.refmd.journal"] journal { max-width: 720px; width: 100%; margin: 0 auto } plugin-view[id="org.refmd.journal"] journal-composer { padding: 12px; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--background); box-shadow: 0 1px 3px rgba(0, 0, 0, 0.06) } plugin-view[id="org.refmd.journal"] journal-hint { flex-grow: 1; color: var(--muted-foreground); font-size: 12px } plugin-view[id="org.refmd.journal"] journal-overview { padding: 14px 16px; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--background) } plugin-view[id="org.refmd.journal"] journal-stat { flex-grow: 1 } plugin-view[id="org.refmd.journal"] journal-stat-label { color: var(--muted-foreground); font-size: 12px } plugin-view[id="org.refmd.journal"] journal-entry { padding: 12px 16px; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--background); box-shadow: 0 1px 2px rgba(0, 0, 0, 0.05) } plugin-view[id="org.refmd.journal"] journal-entry-time { flex-grow: 1; color: var(--muted-foreground); font-size: 12px } plugin-view[id="org.refmd.journal"] journal-count { color: var(--muted-foreground); font-size: 12px } plugin-view[id="org.refmd.journal"] journal-empty { color: var(--muted-foreground); padding: 24px 0; text-align: center }"#
);

refmd_plugin_sdk::plugin!(crate::Journal);

/// The view of each journal shown, by document.
#[derive(Default)]
pub struct Journal {
    views: HashMap<String, State>,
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
    /// Acts on a control of the view of `document`.
    fn event(&mut self, document: &str, control: &str, value: &Value) -> Result<(), Error> {
        let state = self.views.entry(document.to_owned()).or_default();
        match control {
            "draft" => state.draft = text_of(value),
            "search" => state.search = text_of(value),
            "tag" => {
                let tag = text_of(value);
                state.tag = (!tag.is_empty()).then_some(tag);
            }
            "clear" => {
                state.tag = None;
                state.search.clear();
            }
            "more" => state.limit += PAGE,
            "add" => {
                let local = now()?;
                let text = read(document)?;
                match entries::add(&text, &local.date(), &local.time(), &state.draft) {
                    Some(edit) => {
                        apply(document, edit)?;
                        state.draft.clear();
                        state.message = None;
                    }
                    None => {
                        state.message = Some((
                            t(
                                "Write something to add first.",
                                "書き留める内容を入力してください。",
                            ),
                            true,
                        ))
                    }
                }
            }
            "edit-text" => state.edit_text = text_of(value),
            "cancel-edit" => state.editing = None,
            "save-edit" => {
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
                        state.message = Some((
                            t(
                                "An entry needs some text. Delete it from its menu instead.",
                                "メモは空にできません。消すときはメニューから削除してください。",
                            ),
                            true,
                        ))
                    }
                    None => {
                        state.editing = None;
                        state.message = Some((
                            t(
                                "The entry was changed elsewhere meanwhile. It shows as it is now.",
                                "このメモは他の場所で変更されていました。今の内容を表示しています。",
                            ),
                            true,
                        ))
                    }
                }
            }
            control => {
                let Some(id) = control.strip_prefix("entry:") else {
                    return Ok(());
                };
                let text = read(document)?;
                match value.as_str() {
                    Some("edit") => {
                        let found = entries::parse(&text)
                            .into_iter()
                            .flat_map(|day| day.entries)
                            .find(|entry| entry.id == id);
                        if let Some(entry) = found {
                            state.edit_text = entry.text;
                            state.editing = Some(entry.id);
                            state.message = None;
                        }
                    }
                    Some("delete") => {
                        if let Some(edit) = entries::remove(&text, id) {
                            apply(document, edit)?;
                            state.message = None;
                        }
                    }
                    _ => {}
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
        Ok(view::render(&text, &state, today, theme))
    }
}

impl Plugin for Journal {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let document = text_of(&params["document"]);
        match method {
            "plugin.activate" => Ok(Value::Null),
            "view.open" | "view.theme" if params["view"] == "journal" => {
                self.view(&document, &params["theme"])
            }
            "view.event" if params["view"] == "journal" => {
                self.event(
                    &document,
                    params["control"].as_str().unwrap_or_default(),
                    &params["value"],
                )?;
                self.view(&document, &params["theme"])
            }
            other => Err(Error::new("not_found", other)),
        }
    }
}
