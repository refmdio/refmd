//! CSV and JSON export helpers for Bases views.

use base64ct::{Base64, Encoding as _};
use refmd_sdk::host::{self, DataPlace};
use serde_json::{Value, json};

use crate::crdt::resolve_loaded_config;
use crate::model::build_view_data;
use crate::state::ViewState;

pub(crate) fn handle_export(params: &Value, language: &str) -> Value {
    let processor = params["processor"].as_str().unwrap_or_default();
    let title = params["title"].as_str().unwrap_or("base").trim();
    let text = params["text"].as_str().unwrap_or_default();
    let crdt = params["document"]
        .as_str()
        .filter(|d| !d.is_empty())
        .and_then(|d| host::data_get::<Value>(&DataPlace::TypeDocument(d.to_owned())).ok())
        .flatten();
    let (config, _, _, _) = resolve_loaded_config(crdt.as_ref(), text);
    let mut state = ViewState {
        workspace: params["workspace"].as_str().map(str::to_owned),
        config,
        ..ViewState::default()
    };
    if state.workspace.is_none()
        && let Some(doc) = params["document"].as_str()
        && let Some((ws, _)) = doc.split_once('.').or_else(|| doc.split_once('/'))
    {
        state.workspace = Some(ws.to_owned());
    }
    state.query_workspace(language);
    let (data, _) = build_view_data(
        &state.config,
        &state.rows,
        &state.ui,
        false,
        state.needs_grant,
        language,
    );
    let (ext, content) = match processor {
        "export-base-json" => ("json", export_view_json(&data)),
        _ => ("csv", export_view_csv(&data)),
    };
    let safe: String = if title.is_empty() {
        "base".to_owned()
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
    json!({
        "name": format!("{safe}.{ext}"),
        "content": Base64::encode_string(content.as_bytes()),
    })
}

fn csv_escape(raw: &str) -> String {
    if raw.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", raw.replace('"', "\"\""))
    } else {
        raw.to_owned()
    }
}

pub(crate) fn export_view_csv(data: &Value) -> String {
    let mut headers = vec!["title".to_owned()];
    if let Some(cols) = data["columns"].as_array() {
        for col in cols {
            if let Some(k) = col["key"].as_str() {
                headers.push(k.to_owned());
            }
        }
    }
    let mut out = headers
        .iter()
        .map(|h| csv_escape(h))
        .collect::<Vec<_>>()
        .join(",");
    out.push('\n');
    if let Some(rows) = data["rows"].as_array() {
        for row in rows {
            let mut fields = vec![csv_escape(row["title"].as_str().unwrap_or_default())];
            if let Some(cells) = row["cells"].as_array() {
                for cell in cells {
                    fields.push(csv_escape(cell["value"].as_str().unwrap_or_default()));
                }
            }
            out.push_str(&fields.join(","));
            out.push('\n');
        }
    }
    out
}

pub(crate) fn export_view_json(data: &Value) -> String {
    let mut records = Vec::new();
    if let Some(rows) = data["rows"].as_array() {
        for row in rows {
            let mut obj = serde_json::Map::new();
            obj.insert("title".into(), row["title"].clone());
            obj.insert("path".into(), row["path"].clone());
            if let Some(cells) = row["cells"].as_array() {
                for cell in cells {
                    if let Some(key) = cell["key"].as_str() {
                        obj.insert(key.to_owned(), cell["value"].clone());
                    }
                }
            }
            records.push(Value::Object(obj));
        }
    }
    serde_json::to_string_pretty(&records).unwrap_or_else(|_| "[]".to_owned())
}
