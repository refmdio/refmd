//! Host document, metadata, clock, and workspace storage helpers for Journal.

use refmd_sdk::Error;
use refmd_sdk::host::{self, DataPlace, EditDocument};
use serde_json::Value;

use crate::{clock, entries, view};

pub(crate) fn text_of(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

pub(crate) fn read(document: &str) -> Result<String, Error> {
    Ok(host::document_get(document)?.text)
}

pub(crate) fn apply(document: &str, edit: entries::Edit) -> Result<(), Error> {
    host::document_edit(&EditDocument::replace_range(
        document,
        edit.range.start,
        edit.range.end,
        edit.insert,
    ))
}

pub(crate) fn read_meta(document: &str) -> view::Meta {
    host::data_get::<Value>(&DataPlace::TypeDocument(document.to_owned()))
        .ok()
        .flatten()
        .map(|value| view::Meta::from_json(&value))
        .unwrap_or_default()
}

pub(crate) fn write_meta(document: &str, meta: &view::Meta) {
    let _ = host::data_set(
        &DataPlace::TypeDocument(document.to_owned()),
        &meta.to_json(),
    );
}

pub(crate) fn now() -> Result<clock::Local, Error> {
    let milliseconds = host::time_now()? as i64;
    let offset = host::time_offset().unwrap_or(0);
    Ok(clock::Local::at(milliseconds, offset))
}

pub(crate) fn workspace_from_params(params: &Value) -> Option<String> {
    if let Some(ws) = params["workspace"].as_str().filter(|s| !s.is_empty()) {
        return Some(ws.to_owned());
    }
    if let Some(doc) = params["document"].as_str()
        && let Some((ws, _)) = doc.split_once('.').or_else(|| doc.split_once('/'))
        && !ws.is_empty()
    {
        return Some(ws.to_owned());
    }
    None
}

pub(crate) fn list_workspace_journals(workspace: &str) -> Vec<(String, String)> {
    host::documents_list(Some(workspace))
        .ok()
        .map(|items| {
            items
                .into_iter()
                .filter(|item| item.kind == "org.refmd.journal/journal" || item.kind == "journal")
                .map(|item| (item.document, item.title))
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn find_or_create_journal(
    workspace: &str,
    title: &str,
    create_if_missing: bool,
) -> Option<String> {
    let existing = host::documents_list(Some(workspace))
        .ok()
        .and_then(|items| {
            items.into_iter().find_map(|item| {
                (item.kind == "org.refmd.journal/journal" || item.kind == "journal")
                    .then_some(item.document)
            })
        });
    if existing.is_some() || !create_if_missing {
        return existing;
    }
    host::document_create(&host::CreateDocument {
        workspace: workspace.to_owned(),
        title: title.to_owned(),
        kind: Some("journal".to_owned()),
        parent: None,
        text: None,
    })
    .ok()
    .map(|created| created.document)
}

/// Finds the entry in `text` whose starting byte range matches `offset`
/// (accurate even when multiple entries share the same date/time/text).
pub(crate) fn entry_id_at_offset(text: &str, offset: usize) -> Option<String> {
    entries::parse(text)
        .into_iter()
        .flat_map(|day| day.entries)
        .find(|entry| entry.range.start == offset)
        .map(|entry| entry.id)
}

pub(crate) fn insert_tag_into_draft(draft: &mut String, tag: &str) {
    if !draft.is_empty() && !draft.ends_with([' ', '\n']) {
        draft.push(' ');
    }
    draft.push('#');
    draft.push_str(tag);
    draft.push(' ');
}
