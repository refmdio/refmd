//! A sample plugin with one contribution of each kind (docs/plugins.md,
//! section 5), which the clients' tests run; it is not bundled with them.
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
//!   first workspace it may use.
//! - The command `fetch` requests the address the active document's first
//!   line names, with a header and a body, and inserts the status and the
//!   response's text at the caret; `secret` keeps a credential, reads it
//!   back, and shows it in a notification; `busy` never returns, which the
//!   client's CPU time limit stops; `clock` asks for the current time 9,000
//!   times and says how long that took.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use refmd_plugin_sdk::{Error, Plugin, call};
use serde_json::{Value, json};

refmd_plugin_sdk::manifest!(
    r#"{"id":"org.example.sample","name":{"en":"Sample","ja":"サンプル"},"version":"0.1.0","publisher":"RefMD","description":"Exercises every kind of contribution.","capabilities":["documents:read","documents:write","network:user","credentials","notifications"],"contributes":{"commands":[{"id":"greet","title":{"en":"Insert greeting","ja":"あいさつを挿入"}},{"id":"fetch","title":{"en":"Fetch address","ja":"アドレスを取得"}},{"id":"secret","title":{"en":"Keep a secret","ja":"秘密を保存"}},{"id":"busy","title":{"en":"Run forever","ja":"終わらない処理"}},{"id":"clock","title":{"en":"Ask the time","ja":"時刻を尋ねる"}}],"document_types":[{"id":"counter","name":{"en":"Counter","ja":"カウンター"},"extension":"counter"}],"editor":{"panes":[{"id":"outline","title":{"en":"Outline","ja":"見出し"}}],"decorations":true,"insertions":true},"processing":[{"id":"shout","title":{"en":"Shout","ja":"大文字にする"}},{"id":"import-csv","kind":"import","extensions":["csv"]},{"id":"export-txt","kind":"export","extension":"txt"}],"tasks":[{"id":"tick","interval_minutes":1}]}}"#
);

refmd_plugin_sdk::plugin!(crate::Sample);

#[derive(Default)]
pub struct Sample;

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
            "view.open" | "view.event" => match params["view"].as_str() {
                Some("counter") => counter(&params),
                Some("outline") => outline(&params),
                _ => Err(Error::new("not_found", "no such view")),
            },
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
    fn decorates_todos_and_headings() {
        let decorations = decorate("# Plan\nTODO ship\n");
        assert!(decorations.contains(&json!({ "start": 7, "end": 11, "style": "warning" })));
        assert!(decorations.contains(&json!({ "start": 0, "end": 6, "style": "emphasis" })));
    }
}
