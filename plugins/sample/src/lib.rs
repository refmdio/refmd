//! A sample plugin with one contribution of each kind (docs/plugins.md,
//! section 6), which the clients' tests run; it is not bundled with them.
//!
//! - The command `greet` inserts `Hello` at the caret of the active document.
//! - Documents of the type `counter` show a count, kept in the document's
//!   collaborative state, and a button that adds one.
//! - The pane `outline` lists the headings of the active document.
//! - Decorations mark each `TODO` as a warning and headings with emphasis.
//! - The conversion `shout` turns a document's text into capitals; the
//!   import format reads `.csv` files, one document per line `title,text`
//!   in the folder `Imported`; the export format writes a `.txt` file of the
//!   title and the text.
//! - The background task `tick` counts its runs in the plugin data of the
//!   first workspace it may use, and says each in a notification where it
//!   may show one.
//! - The command `fetch` requests the address the active document's first
//!   line names, with a header and a body, and inserts the status and the
//!   response's text at the caret; `secret` keeps a credential, reads it
//!   back, and shows it in a notification; `busy` never returns, which the
//!   client's CPU time limit stops; `clock` asks for the current time 9,000
//!   times and says how long that took.
//! - The command `board` shows a board of three lanes whose cards move by
//!   dragging or with "Move to…", a menu that sorts them, and cards that
//!   are marked done when activated; its parts carry names and variants,
//!   and the manifest's stylesheet styles them.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use refmd_plugin_sdk::{Error, Plugin, call};
use serde_json::{Value, json};

refmd_plugin_sdk::manifest!(
    r#"{"id":"org.example.sample","name":{"en":"Sample","ja":"サンプル"},"version":"0.1.0","publisher":"RefMD","description":"Exercises every kind of contribution.","format":1,"capabilities":["documents:read","documents:write","network:user","credentials","notifications"],"contributes":{"commands":[{"id":"greet","title":{"en":"Insert greeting","ja":"あいさつを挿入"}},{"id":"fetch","title":{"en":"Fetch address","ja":"アドレスを取得"}},{"id":"secret","title":{"en":"Keep a secret","ja":"秘密を保存"}},{"id":"busy","title":{"en":"Run forever","ja":"終わらない処理"}},{"id":"clock","title":{"en":"Ask the time","ja":"時刻を尋ねる"}},{"id":"board","title":{"en":"Show board","ja":"ボードを表示"}},{"id":"open-dashboard","title":{"en":"Open the dashboard","ja":"ダッシュボードを開く（コマンド）"},"icon":"list-tree","ribbon":true},{"id":"stamp","title":{"en":"Stamp","ja":"スタンプ"},"menus":["file","document","editor"]},{"id":"mark-folder","title":{"en":"Mark folder","ja":"フォルダに印"},"menus":["folder"]}],"views":[{"id":"dashboard","title":{"en":"Dashboard","ja":"ダッシュボード"},"icon":"<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24'><rect x='3' y='3' width='8' height='8' rx='1' fill='currentColor'/><rect x='13' y='13' width='8' height='8' rx='1' fill='currentColor'/></svg>"},{"id":"notes","title":{"en":"Sample notes","ja":"サンプルのメモ"},"icon":"tags","place":"sidebar"}],"events":["document.opened","document.saved","documents.changed"],"document_types":[{"id":"counter","name":{"en":"Counter","ja":"カウンター"},"extension":"counter"}],"editor":{"panes":[{"id":"outline","title":{"en":"Outline","ja":"見出し"}}],"decorations":true,"insertions":true},"processing":[{"id":"shout","title":{"en":"Shout","ja":"大文字にする"}},{"id":"import-csv","kind":"import","extensions":["csv"]},{"id":"export-txt","kind":"export","extension":"txt"}],"tasks":[{"id":"tick","interval_minutes":1}]}}"#
);

refmd_plugin_sdk::style!(r#"plugin-view[id="org.example.sample"] card-title { font-weight: 600 }"#);

refmd_plugin_sdk::plugin!(crate::Sample);

/// A card of the board: identifier, title, and whether it is done.
type Card = (String, String, bool);
/// A lane of the board: identifier, title, and cards.
type Lane = (String, String, Vec<Card>);

pub struct Sample {
    board: Vec<Lane>,
    /// How many times the workspace's documents changed, as events said.
    changes: u32,
}

impl Default for Sample {
    fn default() -> Self {
        let card = |id: &str, title: &str| (id.to_owned(), title.to_owned(), false);
        Self {
            changes: 0,
            board: vec![
                (
                    "todo".into(),
                    "To do".into(),
                    vec![
                        card("plan", "Write the plan"),
                        card("review", "Review the draft"),
                    ],
                ),
                (
                    "doing".into(),
                    "Doing".into(),
                    vec![card("ship", "Ship it")],
                ),
                ("done".into(), "Done".into(), Vec::new()),
            ],
        }
    }
}

impl Sample {
    /// The board as a view.
    fn board_view(&self) -> Value {
        let lanes: Vec<Value> = self
            .board
            .iter()
            .map(|(id, title, cards)| {
                let cards: Vec<Value> = cards
                    .iter()
                    .map(|(card, title, done)| {
                        json!({
                            "type": "card", "id": card, "draggable": true,
                            "children": [
                                { "type": "text", "name": "card-title", "text": title },
                                { "type": "text", "variant": if *done { "success" } else { "badge" },
                                  "text": if *done { "Done" } else { "Open" } },
                            ],
                        })
                    })
                    .collect();
                json!({ "id": id, "title": title, "cards": cards })
            })
            .collect();
        json!({
            "type": "column",
            "children": [
                { "type": "row", "children": [
                    { "type": "heading", "text": "Board" },
                    { "type": "menu", "id": "sort", "label": "Sort",
                      "items": [{ "id": "title", "label": "By title" }, { "id": "reverse", "label": "Reversed" }] },
                ] },
                { "type": "board", "id": "board", "lanes": lanes },
            ],
        })
    }

    /// Applies an event of the board's view.
    fn board_event(&mut self, control: &str, value: &Value) -> Result<Value, Error> {
        match control {
            "board" => {
                let card = text(&value["move"])?;
                let lane = text(&value["lane"])?;
                let index = value["index"].as_u64().unwrap_or(0) as usize;
                let mut moved = None;
                for (_, _, cards) in &mut self.board {
                    if let Some(position) = cards.iter().position(|(id, _, _)| id == card) {
                        moved = Some(cards.remove(position));
                    }
                }
                let moved = moved.ok_or_else(|| Error::new("not_found", "no such card"))?;
                let (_, _, cards) = self
                    .board
                    .iter_mut()
                    .find(|(id, _, _)| id == lane)
                    .ok_or_else(|| Error::new("not_found", "no such lane"))?;
                cards.insert(index.min(cards.len()), moved);
            }
            "sort" => {
                for (_, _, cards) in &mut self.board {
                    match value.as_str() {
                        Some("reverse") => cards.reverse(),
                        _ => cards.sort_by(|a, b| a.1.cmp(&b.1)),
                    }
                }
            }
            card => {
                for (_, _, cards) in &mut self.board {
                    for (id, _, done) in cards.iter_mut() {
                        if id == card {
                            *done = !*done;
                        }
                    }
                }
            }
        }
        Ok(self.board_view())
    }
}

impl Plugin for Sample {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        match method {
            "plugin.activate" => Ok(Value::Null),
            "command.run" if params["command"] == "greet" => {
                let document = text(&params["document"])?;
                let start = params["selection"]["start"].as_u64().unwrap_or(0);
                let end = params["selection"]["end"].as_u64().unwrap_or(start);
                call::<_, Value>(
                    "document.edit",
                    &json!({ "document": document, "start": start, "end": end, "insert": "Hello" }),
                )?;
                Ok(Value::Null)
            }
            "command.run" if params["command"] == "fetch" => fetch(&params),
            "command.run" if params["command"] == "secret" => {
                call::<_, Value>(
                    "credentials.set",
                    &json!({ "name": "token", "value": "kept" }),
                )?;
                let kept: Value = call("credentials.get", &json!({ "name": "token" }))?;
                call::<_, Value>(
                    "notify",
                    &json!({ "title": "Sample", "body": format!("The secret is {}", kept.as_str().unwrap_or("missing")) }),
                )?;
                Ok(Value::Null)
            }
            "command.run" if params["command"] == "busy" => busy(),
            "command.run" if params["command"] == "clock" => {
                let first: Value = call("time.now", &json!({}))?;
                let mut last = first.clone();
                for _ in 1..9_000 {
                    last = call("time.now", &json!({}))?;
                }
                let elapsed = last.as_u64().unwrap_or(0) - first.as_u64().unwrap_or(0);
                call::<_, Value>(
                    "notify",
                    &json!({ "title": "Sample", "body": format!("Asked the time 9000 times in {elapsed} ms") }),
                )?;
                Ok(Value::Null)
            }
            "command.run" if params["command"] == "board" => Ok(self.board_view()),
            // Marks the document or folder it was chosen for in its plugin
            // data, which it may keep there without access to documents.
            "command.run" if params["command"] == "stamp" => {
                let document = text(&params["document"])?;
                call::<_, Value>(
                    "data.set",
                    &json!({ "place": { "document": document }, "value": "stamped" }),
                )?;
                Ok(Value::Null)
            }
            "command.run" if params["command"] == "mark-folder" => {
                let folder = text(&params["folder"])?;
                call::<_, Value>(
                    "data.set",
                    &json!({ "place": { "document": folder }, "value": "marked" }),
                )?;
                Ok(Value::Null)
            }
            "command.run" if params["command"] == "open-dashboard" => {
                call::<_, Value>("workspace.open", &json!({ "view": "dashboard" }))?;
                Ok(Value::Null)
            }
            "view.event" if params["view"] == "board" => self.board_event(
                params["control"].as_str().unwrap_or_default(),
                &params["value"],
            ),
            "view.theme" if params["view"] == "board" => Ok(self.board_view()),
            "view.open" | "view.event" => match params["view"].as_str() {
                Some("counter") => counter(&params),
                Some("outline") => outline(&params),
                Some("dashboard") => dashboard(&params),
                Some("notes") => Ok(json!({
                    "type": "text",
                    "text": format!("Changes: {}", self.changes),
                })),
                _ => Err(Error::new("not_found", "no such view")),
            },
            // Events: the document opened or saved is marked in its plugin
            // data, and changes to the workspace's documents are counted.
            "event" => {
                match params["event"].as_str() {
                    Some(event @ ("document.opened" | "document.saved")) => {
                        let document = text(&params["document"])?;
                        let mark = event.trim_start_matches("document.");
                        call::<_, Value>(
                            "data.set",
                            &json!({ "place": { "document": document }, "value": mark }),
                        )?;
                    }
                    Some("documents.changed") => self.changes += 1,
                    _ => {}
                }
                Ok(Value::Null)
            }
            "editor.decorate" => Ok(json!({ "decorations": decorate(text(&params["text"])?) })),
            "task.run" if params["task"] == "tick" => {
                // The workspace of the first document or folder it may use.
                let mut workspace = None;
                for method in ["documents.list", "folders.list"] {
                    let listed: Value = call(method, &json!({}))?;
                    workspace = listed
                        .as_array()
                        .and_then(|items| items.first())
                        .and_then(|item| item["workspace"].as_str())
                        .map(str::to_owned);
                    if workspace.is_some() {
                        break;
                    }
                }
                let workspace = workspace.ok_or_else(|| Error::failed("no workspace"))?;
                let place = json!({ "workspace": workspace });
                let runs = call::<_, Value>("data.get", &json!({ "place": place }))?
                    .as_u64()
                    .unwrap_or(0);
                call::<_, Value>("data.set", &json!({ "place": place, "value": runs + 1 }))?;
                // Said in a notification where the plugin may show one.
                let _ = call::<_, Value>(
                    "notify",
                    &json!({ "title": "Sample", "body": format!("Task run {}", runs + 1) }),
                );
                Ok(Value::Null)
            }
            "process.convert" => Ok(json!({ "text": text(&params["text"])?.to_uppercase() })),
            "process.import" => {
                let content = STANDARD
                    .decode(text(&params["content"])?)
                    .map_err(|error| Error::invalid(error.to_string()))?;
                let content = String::from_utf8_lossy(&content);
                let documents: Vec<Value> = content
                    .lines()
                    .filter_map(|line| line.split_once(','))
                    .map(|(title, text)| {
                        json!({ "path": format!("Imported/{}", title.trim()), "text": text.trim() })
                    })
                    .collect();
                Ok(json!({ "documents": documents }))
            }
            "process.export" => {
                let title = text(&params["title"])?;
                let body = format!("{title}\n\n{}", text(&params["text"])?);
                Ok(json!({ "name": format!("{title}.txt"), "content": STANDARD.encode(body) }))
            }
            _ => Err(Error::new("not_found", method)),
        }
    }
}

/// Requests the address on the first line of the active document and
/// inserts the status and the response at the caret.
fn fetch(params: &Value) -> Result<Value, Error> {
    let document = text(&params["document"])?;
    let got: Value = call("document.get", &json!({ "document": document }))?;
    let url = text(&got["text"])?
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned();
    let response: Value = call(
        "network.fetch",
        &json!({
            "url": url,
            "method": "POST",
            "headers": { "X-Sample": "yes" },
            "body": STANDARD.encode("ping"),
        }),
    )?;
    let body = STANDARD
        .decode(text(&response["body"])?)
        .map_err(|error| Error::invalid(error.to_string()))?;
    let insert = format!(
        "\n{} {}",
        response["status"],
        String::from_utf8_lossy(&body).trim()
    );
    let end = got["text"].as_str().unwrap_or_default().len();
    call::<_, Value>(
        "document.edit",
        &json!({ "document": document, "start": end, "end": end, "insert": insert }),
    )?;
    Ok(Value::Null)
}

/// Never returns.
fn busy() -> Result<Value, Error> {
    let mut count: u64 = 0;
    loop {
        count = std::hint::black_box(count.wrapping_add(1));
    }
}

fn text(value: &Value) -> Result<&str, Error> {
    value
        .as_str()
        .ok_or_else(|| Error::invalid("a text is missing"))
}

/// The counters of the workspace shown, which the plugin may list, create,
/// and open without access to documents, being of its own type: how many,
/// and buttons that make one and open the first in a new tab.
fn dashboard(params: &Value) -> Result<Value, Error> {
    let workspace = text(&params["workspace"])?;
    let list = || -> Result<Vec<Value>, Error> {
        Ok(
            call::<_, Value>("documents.list", &json!({ "workspace": workspace }))?
                .as_array()
                .cloned()
                .unwrap_or_default(),
        )
    };
    match params["control"].as_str() {
        Some("new-counter") => {
            call::<_, Value>(
                "document.create",
                &json!({ "workspace": workspace, "title": "Counter", "type": "counter" }),
            )?;
        }
        Some("open-first") => {
            if let Some(first) = list()?.first() {
                call::<_, Value>(
                    "workspace.open",
                    &json!({ "document": first["document"], "place": "new_tab" }),
                )?;
            }
        }
        _ => {}
    }
    let counters = list()?.len();
    Ok(json!({
        "type": "column",
        "children": [
            { "type": "heading", "text": format!("Counters: {counters}") },
            { "type": "button", "id": "new-counter", "label": "New counter" },
            { "type": "button", "id": "open-first", "label": "Open the first" },
        ],
    }))
}

/// A counter document: its count, and a button that adds one.
fn counter(params: &Value) -> Result<Value, Error> {
    let document = text(&params["document"])?;
    let place = json!({ "type_document": document });
    let mut count = call::<_, Value>("data.get", &json!({ "place": place }))?
        .as_u64()
        .unwrap_or(0);
    if params["control"] == "add" {
        count += 1;
        call::<_, Value>("data.set", &json!({ "place": place, "value": count }))?;
    }
    Ok(json!({
        "type": "column",
        "children": [
            { "type": "heading", "text": format!("Count: {count}") },
            { "type": "button", "id": "add", "label": "Add one", "primary": true },
        ],
    }))
}

/// The headings of the active document.
fn outline(params: &Value) -> Result<Value, Error> {
    let Some(document) = params["document"].as_str() else {
        return Ok(json!({ "type": "text", "text": "No document", "emphasis": "muted" }));
    };
    let found: Value = call("document.get", &json!({ "document": document }))?;
    let headings: Vec<Value> = found["text"]
        .as_str()
        .unwrap_or_default()
        .lines()
        .filter(|line| line.starts_with('#'))
        .map(|line| json!({ "type": "text", "text": line.trim_start_matches('#').trim() }))
        .collect();
    Ok(json!({ "type": "list", "items": headings }))
}

/// Each `TODO` as a warning, and each heading line with emphasis.
fn decorate(text: &str) -> Vec<Value> {
    let mut decorations: Vec<Value> = text
        .match_indices("TODO")
        .map(|(start, found)| json!({ "start": start, "end": start + found.len(), "style": "warning" }))
        .collect();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let content = line.trim_end_matches('\n');
        if content.starts_with('#') && !content.is_empty() {
            decorations.push(
                json!({ "start": offset, "end": offset + content.len(), "style": "emphasis" }),
            );
        }
        offset += line.len();
    }
    decorations
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_move_between_lanes_and_sort() {
        let mut sample = Sample::default();
        sample
            .board_event(
                "board",
                &json!({ "move": "ship", "lane": "todo", "index": 0 }),
            )
            .unwrap();
        let ids = |sample: &Sample, lane: usize| -> Vec<String> {
            sample.board[lane]
                .2
                .iter()
                .map(|(id, _, _)| id.clone())
                .collect()
        };
        assert_eq!(ids(&sample, 0), vec!["ship", "plan", "review"]);
        assert!(ids(&sample, 1).is_empty());
        sample.board_event("sort", &json!("title")).unwrap();
        assert_eq!(ids(&sample, 0), vec!["review", "ship", "plan"]);
        let view = sample.board_event("plan", &Value::Null).unwrap();
        assert!(view.to_string().contains("\"success\""));
    }

    #[test]
    fn decorates_todos_and_headings() {
        let decorations = decorate("# Plan\nTODO ship\n");
        assert!(decorations.contains(&json!({ "start": 7, "end": 11, "style": "warning" })));
        assert!(decorations.contains(&json!({ "start": 0, "end": 6, "style": "emphasis" })));
    }
}
