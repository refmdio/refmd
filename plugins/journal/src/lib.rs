#![recursion_limit = "256"]
//! The official Journal plugin (`org.refmd.journal`): quick-capture
//! micro-journal with Stream / Moments / Gallery / Table / Calendar / Chat
//! layouts, clickable 5-level activity heatmap, collapsible & pinnable
//! hierarchical tag tree, content-type filters, saved queries, pins, archive,
//! recycle bin (trash), daily review stage, compact sidebar pane, and
//! ```journal code block embedding.

pub mod clock;
pub mod entries;
pub mod view;

use std::collections::HashMap;

use refmd_plugin_sdk::host::{self, DataPlace, EditDocument};
use refmd_plugin_sdk::{Error, Plugin};
use serde_json::{Value, json};

use view::{
    ContentType, Layout, PAGE, ReviewScope, STREAM_PAGE, SavedQuery, SortDir, State, Tab,
    TableSort, TrashedEntry,
};

refmd_plugin_sdk::manifest!(include_str!("../manifest.json"));

refmd_plugin_sdk::locales! {
    "en" => include_str!("../locales/en.json"),
    "ja" => include_str!("../locales/ja.json"),
}

refmd_plugin_sdk::templates! {
    "journal" => include_str!("../templates/journal.html"),
    "entry" => include_str!("../templates/entry.html"),
}

refmd_plugin_sdk::style!(include_str!("../style.css"));

refmd_plugin_sdk::plugin!(crate::Journal);

/// The view of each journal shown, keyed by unique `instance_key`.
#[derive(Default)]
pub struct Journal {
    views: HashMap<String, State>,
    /// Maps `(instance_key, workspace)` to its resolved Journal document id.
    pane_documents: HashMap<(String, String), String>,
    language: String,
}

fn text_of(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn read(document: &str) -> Result<String, Error> {
    Ok(host::document_get(document)?.text)
}

fn apply(document: &str, edit: entries::Edit) -> Result<(), Error> {
    host::document_edit(&EditDocument::replace_range(
        document,
        edit.range.start,
        edit.range.end,
        edit.insert,
    ))
}

fn read_meta(document: &str) -> view::Meta {
    host::data_get::<Value>(&DataPlace::TypeDocument(document.to_owned()))
        .ok()
        .flatten()
        .map(|value| view::Meta::from_json(&value))
        .unwrap_or_default()
}

fn write_meta(document: &str, meta: &view::Meta) {
    let _ = host::data_set(
        &DataPlace::TypeDocument(document.to_owned()),
        &meta.to_json(),
    );
}

fn now() -> Result<clock::Local, Error> {
    let milliseconds = host::time_now()? as i64;
    let offset = host::time_offset().unwrap_or(0);
    Ok(clock::Local::at(milliseconds, offset))
}

fn workspace_from_params(params: &Value) -> Option<String> {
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

fn list_workspace_journals(workspace: &str) -> Vec<(String, String)> {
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

fn find_or_create_journal(workspace: &str, title: &str, create_if_missing: bool) -> Option<String> {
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
fn entry_id_at_offset(text: &str, offset: usize) -> Option<String> {
    entries::parse(text)
        .into_iter()
        .flat_map(|day| day.entries)
        .find(|entry| entry.range.start == offset)
        .map(|entry| entry.id)
}

fn insert_tag_into_draft(draft: &mut String, tag: &str) {
    if !draft.is_empty() && !draft.ends_with([' ', '\n']) {
        draft.push(' ');
    }
    draft.push('#');
    draft.push_str(tag);
    draft.push(' ');
}

impl Journal {
    fn default_title(&self) -> String {
        let localized = crate::locale::t(&self.language, "type.journal");
        if localized.trim().is_empty() {
            "Journal".to_owned()
        } else {
            localized
        }
    }

    fn event(
        &mut self,
        state_key: &str,
        document: &str,
        event: &Value,
    ) -> Result<Option<Value>, Error> {
        let state = self.views.entry(state_key.to_owned()).or_default();
        if let Some(fields) = event["fields"].as_object() {
            for (field, value) in fields {
                match field.as_str() {
                    "draft" => state.draft = text_of(value),
                    "search" => state.search = text_of(value),
                    "edit-text" => state.edit_text = text_of(value),
                    "edit-time" => state.edit_time = text_of(value),
                    "reply-text" => state.reply_text = text_of(value),
                    "query-name" | "d-query-name" => state.query_name_draft = text_of(value),
                    _ => {}
                }
            }
        }
        let raw_target = event["target"].as_str().unwrap_or_default();
        // Drawer controls prefix IDs with `d-` to guarantee globally unique DOM IDs.
        let from_drawer = raw_target.starts_with("d-");
        let target = raw_target.strip_prefix("d-").unwrap_or(raw_target);
        let kind = event["type"].as_str().unwrap_or_default();
        let value = &event["value"];

        // Any unrelated click clears pending destructive confirmations.
        let had_confirm = state.confirm_empty_trash || state.confirm_purge_trash.is_some();
        if !matches!(
            target,
            "empty-trash" | "confirm-empty-trash" | "cancel-empty-trash"
        ) && !target.starts_with("purge-trash:")
            && !target.starts_with("confirm-purge-trash:")
            && target != "cancel-purge-trash"
        {
            state.confirm_empty_trash = false;
            state.confirm_purge_trash = None;
        }

        let mut draft_only_update = false;
        let mut noop_update = false;

        match (target, kind) {
            ("search" | "mobile-search", "input" | "change") => state.search = text_of(value),
            ("toggle-mobile-search", _) => {
                state.search_open = !state.search_open;
                if !state.search_open {
                    state.search.clear();
                }
            }
            ("draft", "change") => {
                state.draft = text_of(value);
                noop_update = true;
            }
            ("edit-text", "change") => {
                state.edit_text = text_of(value);
                noop_update = true;
            }
            ("reply-text", "change") => {
                state.reply_text = text_of(value);
                noop_update = true;
            }
            ("query-name", "change" | "input") => {
                state.query_name_draft = text_of(value);
                noop_update = true;
            }
            ("add", "click") | ("composer", "submit" | "key") if state.editable => {
                let local = now()?;
                let text = read(document)?;
                let draft_to_add = if state.tab == Tab::Tasks
                    && !state.draft.trim().is_empty()
                    && view::task_counts(&state.draft).1 == 0
                {
                    format!("- [ ] {}", state.draft.trim_start())
                } else {
                    state.draft.clone()
                };
                match entries::add(&text, &local.date(), &local.time(), &draft_to_add) {
                    Some(edit) => {
                        let start_offset = edit.range.start;
                        let inserted_offset = if edit.insert.starts_with("- ") {
                            start_offset
                        } else {
                            start_offset + edit.insert.find("\n- ").map(|i| i + 1).unwrap_or(0)
                        };
                        apply(document, edit)?;
                        let auto_pin = state.tab == Tab::Pinned;
                        if state.author.is_some() || auto_pin {
                            let updated = read(document)?;
                            if let Some(added_id) = entry_id_at_offset(&updated, inserted_offset) {
                                let mut meta = read_meta(document);
                                if let Some(author) = state.author.clone() {
                                    meta.authors.insert(added_id.clone(), author);
                                }
                                if auto_pin {
                                    meta.pinned.insert(added_id);
                                }
                                write_meta(document, &meta);
                            }
                        }
                        state.draft.clear();
                        state.message = None;
                        state.day = None;
                    }
                    None => state.message = Some(("write-first", true)),
                }
            }
            ("fmt-bold", _) if state.editable => {
                state.draft.push_str("**text**");
                draft_only_update = true;
            }
            ("fmt-code", _) if state.editable => {
                state.draft.push_str("`code`");
                draft_only_update = true;
            }
            ("fmt-quote", _) if state.editable => {
                if !state.draft.is_empty() && !state.draft.ends_with('\n') {
                    state.draft.push('\n');
                }
                state.draft.push_str("> ");
                draft_only_update = true;
            }
            ("fmt-list", _) if state.editable => {
                if !state.draft.is_empty() && !state.draft.ends_with('\n') {
                    state.draft.push('\n');
                }
                state.draft.push_str("- ");
                draft_only_update = true;
            }
            ("insert-tag", _) if state.editable => {
                if !state.draft.is_empty() && !state.draft.ends_with([' ', '\n']) {
                    state.draft.push(' ');
                }
                state.draft.push('#');
                draft_only_update = true;
            }
            ("insert-link", _) if state.editable => {
                if !state.draft.is_empty() && !state.draft.ends_with([' ', '\n']) {
                    state.draft.push(' ');
                }
                state.draft.push_str("[[]]");
                draft_only_update = true;
            }
            ("insert-task", _) if state.editable => {
                if !state.draft.is_empty() && !state.draft.ends_with('\n') {
                    state.draft.push('\n');
                }
                state.draft.push_str("- [ ] ");
                draft_only_update = true;
            }
            ("attach-file" | "composer", "attached") if state.editable => {
                let link = text_of(value);
                if !link.trim().is_empty() {
                    if !state.draft.is_empty() && !state.draft.ends_with('\n') {
                        state.draft.push('\n');
                    }
                    state.draft.push_str(link.trim());
                    state.draft.push('\n');
                }
                draft_only_update = true;
            }
            ("toggle-drawer" | "toggle-compact-drawer", _) => {
                state.drawer_open = !state.drawer_open;
            }
            ("close-drawer" | "close-drawer-backdrop", _) => {
                state.drawer_open = false;
            }
            ("layout-stream" | "m-layout-stream", _) => state.layout = Layout::Stream,
            ("layout-moments" | "m-layout-moments", _) => state.layout = Layout::Moments,
            ("layout-gallery" | "m-layout-gallery", _) => state.layout = Layout::Gallery,
            ("layout-table" | "m-layout-table", _) => state.layout = Layout::Table,
            ("layout-calendar" | "m-layout-calendar", _) => state.layout = Layout::Calendar,
            ("layout-chat" | "m-layout-chat", _) => state.layout = Layout::Chat,
            ("toggle-sort", _) => state.sort_asc = !state.sort_asc,
            ("tab-all", _) => state.tab = Tab::All,
            ("tab-tasks", _) => state.tab = Tab::Tasks,
            ("tab-pinned", _) => state.tab = Tab::Pinned,
            ("tab-review", _) => {
                state.tab = Tab::Review;
                state.review_index = 0;
            }
            ("shuffle-review", _) => {
                state.review_seed = state.review_seed.wrapping_add(1);
                state.review_index = 0;
            }
            ("review-next", _) => {
                let total = state.index.review_total;
                if total > 0 {
                    state.review_index = (state.review_index + 1) % total;
                }
            }
            ("review-prev", _) => {
                let total = state.index.review_total;
                if total > 0 {
                    state.review_index = (state.review_index + total - 1) % total;
                }
            }
            ("review-scope-random", _) => {
                state.review_scope = ReviewScope::Random;
                state.review_index = 0;
            }
            ("review-scope-onthisday", _) => {
                state.review_scope = ReviewScope::OnThisDay;
                state.review_index = 0;
            }
            ("review-scope-week", _) => {
                state.review_scope = ReviewScope::RecentWeek;
                state.review_index = 0;
            }
            ("tab-archived", _) => state.tab = Tab::Archived,
            ("tab-trash", _) => state.tab = Tab::Trash,
            ("ctype-any", _) => state.content_type = ContentType::Any,
            ("ctype-today", _) => state.content_type = ContentType::Today,
            ("ctype-week", _) => state.content_type = ContentType::ThisWeek,
            ("ctype-links", _) => state.content_type = ContentType::Links,
            ("ctype-images", _) => state.content_type = ContentType::Images,
            ("ctype-code", _) => state.content_type = ContentType::Code,
            ("ctype-tagged", _) => state.content_type = ContentType::Tagged,
            ("ctype-untagged", _) => state.content_type = ContentType::Untagged,
            ("clear-tag", _) => state.tag = None,
            ("clear-day", _) => state.day = None,
            ("clear-ctype", _) => state.content_type = ContentType::Any,
            ("clear-search" | "clear-mobile-search", _) => {
                state.search.clear();
                state.search_open = false;
            }
            ("clear", _) => {
                state.tag = None;
                state.day = None;
                state.search.clear();
                state.search_open = false;
                state.content_type = ContentType::Any;
            }
            ("toggle-save-query", _) if state.editable => {
                state.show_save_query = !state.show_save_query;
            }
            ("save-query", _) | ("save-query-form", "submit") if state.editable => {
                let name = state.query_name_draft.trim().to_owned();
                if !name.is_empty() {
                    let mut meta = read_meta(document);
                    let mut n = meta.queries.len() + 1;
                    let qid = loop {
                        let candidate = format!("q-{n}");
                        if !meta.queries.iter().any(|q| q.id == candidate) {
                            break candidate;
                        }
                        n += 1;
                    };
                    meta.queries.push(SavedQuery {
                        id: qid,
                        name,
                        search: state.search.clone(),
                        tag: state.tag.clone(),
                        content_type: state.content_type,
                        tab: state.tab,
                        sort_asc: state.sort_asc,
                    });
                    write_meta(document, &meta);
                    state.query_name_draft.clear();
                    state.show_save_query = false;
                }
            }
            ("empty-trash", _) if state.editable => {
                state.confirm_empty_trash = true;
            }
            ("cancel-empty-trash", _) => {
                state.confirm_empty_trash = false;
            }
            ("confirm-empty-trash", _) if state.editable => {
                let mut meta = read_meta(document);
                if !meta.trashed.is_empty() {
                    meta.trashed.clear();
                    write_meta(document, &meta);
                }
                state.confirm_empty_trash = false;
            }
            ("cancel-purge-trash", _) => {
                state.confirm_purge_trash = None;
            }
            ("more", _) => {
                let virtual_stream = !state.embedded
                    && !state.compact
                    && state.tab != Tab::Trash
                    && state.tab != Tab::Review
                    && state.layout == Layout::Stream;
                if virtual_stream {
                    state.limit = state.limit.max(STREAM_PAGE) + STREAM_PAGE;
                } else {
                    state.limit += PAGE;
                }
            }
            ("month-prev", _) => {
                state.month -= 1;
                state.day = None;
            }
            ("month-next", _) => {
                state.month += 1;
                state.day = None;
            }
            ("month-today", _) => {
                state.month = 0;
                state.day = None;
            }
            ("cancel-edit", _) => state.editing = None,
            ("cancel-reply", _) => {
                state.replying = None;
                state.reply_text.clear();
            }
            ("reply-form", "key") if state.editable => {
                if value.as_str() == Some("Escape") {
                    state.replying = None;
                    state.reply_text.clear();
                } else {
                    self.send_active_reply(state_key, document)?;
                }
            }
            ("send-reply", "click") | ("reply-form", "submit") if state.editable => {
                self.send_active_reply(state_key, document)?;
            }
            ("save-edit", _) | ("edit-form", "submit") if state.editable => {
                self.save_active_edit(state_key, document)?;
            }
            ("edit-form", "key") if state.editable => {
                if value.as_str() == Some("Escape") {
                    state.editing = None;
                } else {
                    self.save_active_edit(state_key, document)?;
                }
            }
            (target, kind) => {
                if let Some(col_raw) = target.strip_prefix("tsort:")
                    && let Some(col) = TableSort::parse(col_raw)
                {
                    if state.table_sort == col {
                        state.table_sort_dir = state.table_sort_dir.cycle();
                    } else {
                        state.table_sort = col;
                        state.table_sort_dir = SortDir::Desc;
                    }
                } else if let Some(idx_s) = target.strip_prefix("apply-query:")
                    && let Ok(idx) = idx_s.parse::<usize>()
                {
                    let meta = read_meta(document);
                    if let Some(q) = meta.queries.get(idx) {
                        state.search = q.search.clone();
                        state.tag = q.tag.clone();
                        state.content_type = q.content_type;
                        state.tab = q.tab;
                        state.sort_asc = q.sort_asc;
                        state.day = None;
                    }
                } else if let Some(idx_s) = target.strip_prefix("delete-query:")
                    && state.editable
                    && let Ok(idx) = idx_s.parse::<usize>()
                {
                    let mut meta = read_meta(document);
                    if idx < meta.queries.len() {
                        meta.queries.remove(idx);
                        write_meta(document, &meta);
                    }
                } else if let Some(idx_s) = target.strip_prefix("restore-trash:")
                    && state.editable
                    && let Ok(idx) = idx_s.parse::<usize>()
                {
                    let mut meta = read_meta(document);
                    if idx < meta.trashed.len() {
                        let item = meta.trashed.remove(idx);
                        let text = read(document)?;
                        if let Some(edit) = entries::add(&text, &item.date, &item.time, &item.text)
                        {
                            let start_offset = edit.range.start;
                            let inserted_offset = if edit.insert.starts_with("- ") {
                                start_offset
                            } else {
                                start_offset + edit.insert.find("\n- ").map(|i| i + 1).unwrap_or(0)
                            };
                            apply(document, edit)?;
                            let updated = read(document)?;
                            if let Some(restored_id) = entry_id_at_offset(&updated, inserted_offset)
                            {
                                if let Some(author) = item.author {
                                    meta.authors.insert(restored_id.clone(), author);
                                }
                                if !item.replies.is_empty() {
                                    meta.replies.insert(restored_id, item.replies);
                                }
                            }
                            write_meta(document, &meta);
                        }
                    }
                } else if let Some(idx_s) = target.strip_prefix("purge-trash:")
                    && state.editable
                    && let Ok(idx) = idx_s.parse::<usize>()
                {
                    state.confirm_purge_trash = Some(idx);
                } else if let Some(idx_s) = target.strip_prefix("confirm-purge-trash:")
                    && state.editable
                    && let Ok(idx) = idx_s.parse::<usize>()
                {
                    let mut meta = read_meta(document);
                    if idx < meta.trashed.len() {
                        meta.trashed.remove(idx);
                        write_meta(document, &meta);
                    }
                    state.confirm_purge_trash = None;
                } else if let Some(idx_s) = target
                    .strip_prefix("pick-tag:")
                    .or_else(|| target.strip_prefix("qtag:"))
                    && state.editable
                    && let Ok(idx) = idx_s.parse::<usize>()
                    && let Some(tag) = state.index.flat_tags.get(idx).cloned()
                {
                    insert_tag_into_draft(&mut state.draft, &tag);
                    draft_only_update = true;
                } else if let Some(idx_s) = target.strip_prefix("tag:")
                    && let Ok(idx) = idx_s.parse::<usize>()
                    && let Some(tag) = state.index.flat_tags.get(idx).cloned()
                {
                    if state.tab == Tab::Trash {
                        state.tab = Tab::All;
                    }
                    state.tag = (state.tag.as_ref() != Some(&tag)).then_some(tag);
                } else if let Some(rest) = target.strip_prefix("etag:")
                    && let Some((_, idx_s)) = rest.split_once(':')
                    && let Ok(idx) = idx_s.parse::<usize>()
                    && let Some(tag) = state.index.flat_tags.get(idx).cloned()
                {
                    if state.tab == Tab::Trash {
                        state.tab = Tab::All;
                    }
                    state.tag = (state.tag.as_ref() != Some(&tag)).then_some(tag);
                } else if let Some(idx_s) = target.strip_prefix("ttag:")
                    && let Ok(idx) = idx_s.parse::<usize>()
                    && let Some(tag) = state.index.tree_tags.get(idx).cloned()
                {
                    if state.tab == Tab::Trash {
                        state.tab = Tab::All;
                    }
                    state.tag = (state.tag.as_ref() != Some(&tag)).then_some(tag);
                } else if let Some(idx_s) = target.strip_prefix("ptag:")
                    && let Ok(idx) = idx_s.parse::<usize>()
                    && let Some(tag) = state.index.pinned_tags.get(idx).cloned()
                {
                    if state.tab == Tab::Trash {
                        state.tab = Tab::All;
                    }
                    state.tag = (state.tag.as_ref() != Some(&tag)).then_some(tag);
                } else if let Some(idx_s) = target.strip_prefix("toggle-tag-dir:")
                    && let Ok(idx) = idx_s.parse::<usize>()
                    && let Some(tag) = state.index.tree_tags.get(idx).cloned()
                {
                    if !state.collapsed_tags.remove(&tag) {
                        state.collapsed_tags.insert(tag);
                    }
                } else if let Some(idx_s) = target.strip_prefix("pin-tag:")
                    && state.editable
                    && let Ok(idx) = idx_s.parse::<usize>()
                    && let Some(tag) = state.index.tree_tags.get(idx).cloned()
                {
                    let mut meta = read_meta(document);
                    if !meta.pinned_tags.remove(&tag) {
                        meta.pinned_tags.insert(tag);
                    }
                    write_meta(document, &meta);
                } else if let Some(idx_s) = target.strip_prefix("unpin-tag:")
                    && state.editable
                    && let Ok(idx) = idx_s.parse::<usize>()
                    && let Some(tag) = state.index.pinned_tags.get(idx).cloned()
                {
                    let mut meta = read_meta(document);
                    if meta.pinned_tags.remove(&tag) {
                        write_meta(document, &meta);
                    }
                } else if let Some(day) = target
                    .strip_prefix("day:")
                    .or_else(|| target.strip_prefix("hday:"))
                {
                    if state.tab == Tab::Trash {
                        state.tab = Tab::All;
                    }
                    let day = day.to_owned();
                    state.day = (state.day.as_ref() != Some(&day)).then_some(day);
                } else if let Some(rest) = target
                    .strip_prefix("eday:")
                    .or_else(|| target.strip_prefix("gday:"))
                    && let Some((_, day)) = rest.split_once(':')
                {
                    if state.tab == Tab::Trash {
                        state.tab = Tab::All;
                    }
                    let day = day.to_owned();
                    state.day = (state.day.as_ref() != Some(&day)).then_some(day);
                } else if let Some(id) = target.strip_prefix("expand:") {
                    if !state.expanded_entries.remove(id) {
                        state.expanded_entries.insert(id.to_owned());
                    }
                } else if let Some(id) = target.strip_prefix("text:") {
                    match kind {
                        "checkbox" if state.editable => {
                            if let Some(idx) = value["index"].as_u64().map(|n| n as usize) {
                                let text = read(document)?;
                                let found = entries::parse(&text)
                                    .into_iter()
                                    .flat_map(|day| day.entries)
                                    .find(|entry| entry.id == id);
                                if let Some(entry) = found
                                    && let Some(toggled) =
                                        entries::toggle_checkbox(&entry.text, idx)
                                    && let Some(edit) = entries::replace(&text, id, &toggled)
                                {
                                    let offset = edit.range.start;
                                    apply(document, edit)?;
                                    let updated = read(document)?;
                                    if let Some(new_id) = entry_id_at_offset(&updated, offset) {
                                        let mut meta = read_meta(document);
                                        meta.rename_entry(id, &new_id);
                                        write_meta(document, &meta);
                                        if state.replying.as_deref() == Some(id) {
                                            state.replying = Some(new_id.clone());
                                        }
                                        if state.expanded_entries.remove(id) {
                                            state.expanded_entries.insert(new_id);
                                        }
                                    }
                                }
                            }
                        }
                        "dblclick" if state.editable => {
                            let text = read(document)?;
                            let found = entries::parse(&text)
                                .into_iter()
                                .flat_map(|day| day.entries)
                                .find(|entry| entry.id == id);
                            if let Some(entry) = found {
                                state.edit_text = entry.text;
                                state.edit_time = entry.time;
                                state.editing = Some(entry.id);
                                state.message = None;
                            }
                        }
                        _ => {
                            let tag = text_of(value).trim_start_matches('#').to_owned();
                            if !tag.is_empty() {
                                state.tag = Some(tag);
                            }
                        }
                    }
                } else if let Some(id) = target
                    .strip_prefix("pin:")
                    .or_else(|| target.strip_prefix("qpin:"))
                    .or_else(|| target.strip_prefix("rpin:"))
                    && state.editable
                {
                    let mut meta = read_meta(document);
                    if !meta.pinned.remove(id) {
                        meta.pinned.insert(id.to_owned());
                    }
                    write_meta(document, &meta);
                } else if let Some(id) = target
                    .strip_prefix("archive:")
                    .or_else(|| target.strip_prefix("rarchive:"))
                    && state.editable
                {
                    let mut meta = read_meta(document);
                    if !meta.archived.remove(id) {
                        meta.archived.insert(id.to_owned());
                        meta.pinned.remove(id);
                    }
                    write_meta(document, &meta);
                } else if let Some(id) = target.strip_prefix("reply:")
                    && state.editable
                {
                    if state.replying.as_deref() == Some(id) {
                        state.replying = None;
                        state.reply_text.clear();
                    } else {
                        state.replying = Some(id.to_owned());
                        state.reply_text.clear();
                        state.message = None;
                    }
                } else if let Some(idx_s) = target.strip_prefix("delete-reply:")
                    && state.editable
                    && let Ok(idx) = idx_s.parse::<usize>()
                    && let Some((entry_id, reply_id)) = state.index.reply_pairs.get(idx).cloned()
                {
                    let mut meta = read_meta(document);
                    if let Some(list) = meta.replies.get_mut(&entry_id) {
                        list.retain(|reply| reply.id != reply_id);
                        if list.is_empty() {
                            meta.replies.remove(&entry_id);
                        }
                        write_meta(document, &meta);
                    }
                } else if let Some(id) = target
                    .strip_prefix("edit:")
                    .or_else(|| target.strip_prefix("qedit:"))
                    .or_else(|| target.strip_prefix("tedit:"))
                    .or_else(|| target.strip_prefix("redit:"))
                    && state.editable
                {
                    let text = read(document)?;
                    let found = entries::parse(&text)
                        .into_iter()
                        .flat_map(|day| day.entries)
                        .find(|entry| entry.id == id);
                    if let Some(entry) = found {
                        state.edit_text = entry.text;
                        state.edit_time = entry.time;
                        state.editing = Some(entry.id);
                        state.message = None;
                    }
                } else if let Some(id) = target.strip_prefix("delete:")
                    && state.editable
                {
                    let text = read(document)?;
                    let removed_entry = entries::parse(&text)
                        .into_iter()
                        .flat_map(|day| day.entries)
                        .find(|entry| entry.id == id);
                    if let Some(edit) = entries::remove(&text, id) {
                        let local = now()?;
                        apply(document, edit)?;
                        let mut meta = read_meta(document);
                        let author = meta.authors.get(id).cloned();
                        let replies = meta.replies.get(id).cloned().unwrap_or_default();
                        meta.remove_entry(id);
                        if let Some(entry) = removed_entry {
                            meta.trashed.push(TrashedEntry {
                                id: entry.id,
                                date: entry.date,
                                time: entry.time,
                                text: entry.text,
                                author,
                                replies,
                                deleted_at: format!("{} {}", local.date(), local.time()),
                            });
                            if meta.trashed.len() > 200 {
                                meta.trashed.remove(0);
                            }
                        }
                        write_meta(document, &meta);
                        if state.replying.as_deref() == Some(id) {
                            state.replying = None;
                        }
                        state.expanded_entries.remove(id);
                        state.message = None;
                    }
                }
            }
        }
        if from_drawer
            && (matches!(
                target,
                "tab-all"
                    | "tab-tasks"
                    | "tab-pinned"
                    | "tab-review"
                    | "tab-archived"
                    | "tab-trash"
            ) || target.starts_with("ttag:")
                || target.starts_with("ptag:")
                || target.starts_with("apply-query:")
                || target.starts_with("hday:"))
            && let Some(state) = self.views.get_mut(state_key)
        {
            state.drawer_open = false;
        }
        if !had_confirm {
            if draft_only_update {
                let draft = self
                    .views
                    .get(state_key)
                    .map(|state| state.draft.clone())
                    .unwrap_or_default();
                return Ok(Some(json!({
                    "updates": [
                        {
                            "action": "attributes",
                            "target": "draft",
                            "attributes": { "value": draft },
                        },
                        {
                            "action": "focus",
                            "target": "draft",
                        },
                    ]
                })));
            }
            if noop_update {
                return Ok(Some(json!({ "updates": [] })));
            }
        }
        Ok(None)
    }

    fn send_active_reply(&mut self, state_key: &str, document: &str) -> Result<(), Error> {
        let state = self.views.entry(state_key.to_owned()).or_default();
        let Some(entry_id) = state.replying.clone() else {
            return Ok(());
        };
        let body = state.reply_text.trim().to_owned();
        if body.is_empty() {
            state.message = Some(("write-reply", true));
            return Ok(());
        }
        let local = now()?;
        let mut meta = read_meta(document);
        let list = meta.replies.entry(entry_id).or_default();
        let mut seq = list.len() + 1;
        let reply_id = loop {
            let candidate = format!("r-{}-{}-{seq}", local.date(), local.time().replace(':', ""));
            if !list.iter().any(|r| r.id == candidate) {
                break candidate;
            }
            seq += 1;
        };
        list.push(view::Reply {
            id: reply_id,
            author: state.author.clone(),
            date: local.date(),
            time: local.time(),
            text: body,
        });
        write_meta(document, &meta);
        state.reply_text.clear();
        state.replying = None;
        state.message = None;
        Ok(())
    }

    fn save_active_edit(&mut self, state_key: &str, document: &str) -> Result<(), Error> {
        let state = self.views.entry(state_key.to_owned()).or_default();
        let Some(id) = state.editing.clone() else {
            return Ok(());
        };
        let text = read(document)?;
        let time_opt = (!state.edit_time.trim().is_empty()).then_some(state.edit_time.as_str());
        match entries::replace_with_time(&text, &id, time_opt, &state.edit_text) {
            Some(edit) => {
                let offset = edit.range.start;
                apply(document, edit)?;
                let updated = read(document)?;
                if let Some(new_id) = entry_id_at_offset(&updated, offset) {
                    let mut meta = read_meta(document);
                    meta.rename_entry(&id, &new_id);
                    write_meta(document, &meta);
                    if state.replying.as_deref() == Some(id.as_str()) {
                        state.replying = Some(new_id.clone());
                    }
                    if state.expanded_entries.remove(&id) {
                        state.expanded_entries.insert(new_id);
                    }
                }
                state.editing = None;
                state.edit_time.clear();
                state.message = None;
            }
            None if state.edit_text.trim().is_empty() => {
                state.message = Some(("cannot-empty", true));
            }
            None => {
                state.editing = None;
                state.edit_time.clear();
                state.message = Some(("changed-elsewhere", true));
            }
        }
        Ok(())
    }

    fn sync_user(&mut self, state_key: &str, params: &Value, compact: bool) {
        let state = self.views.entry(state_key.to_owned()).or_default();
        state.compact = compact;
        if let Some(author) = params["author"].as_str().filter(|a| !a.trim().is_empty()) {
            state.author = Some(author.to_owned());
        }
        if let Some(editable) = params["editable"].as_bool() {
            state.editable = editable;
        }
    }

    fn view(&mut self, state_key: &str, document: &str) -> Result<Value, Error> {
        let text = read(document)?;
        let mut meta = read_meta(document);
        let state_snapshot = self.views.get(state_key).cloned().unwrap_or_default();
        let parsed = entries::parse(&text);
        let flat_entries: Vec<&entries::Entry> =
            parsed.iter().flat_map(|day| &day.entries).collect();
        if meta.reconcile_for_entries(&flat_entries) && state_snapshot.editable {
            write_meta(document, &meta);
        }
        let today = now()?.days;
        let (mut data, mut index) =
            view::data_with_meta(&text, &state_snapshot, &meta, today, &self.language);
        let ws = document
            .split_once('.')
            .or_else(|| document.split_once('/'))
            .map(|(ws, _)| ws);
        let journals_raw = ws.map(list_workspace_journals).unwrap_or_default();
        let journals_json: Vec<Value> = journals_raw
            .iter()
            .enumerate()
            .map(|(i, (doc_id, title))| {
                json!({
                    "index": i,
                    "title": title,
                    "active": doc_id == document,
                })
            })
            .collect();
        index.journals = journals_raw.into_iter().map(|(d, _)| d).collect();
        self.views.entry(state_key.to_owned()).or_default().index = index;
        data["document"] = Value::String(document.to_owned());
        data["journals"] = Value::Array(journals_json);
        Ok(json!({
            "template": "journal",
            "data": data,
        }))
    }

    fn resolve_pane_journal(&mut self, instance_key: &str, params: &Value) -> Option<String> {
        let ws = workspace_from_params(params)?;
        let cache_key = (instance_key.to_owned(), ws.clone());
        if let Some(existing) = self.pane_documents.get(&cache_key) {
            return Some(existing.clone());
        }
        let title = self.default_title();
        let found = find_or_create_journal(&ws, &title, true)?;
        self.pane_documents.insert(cache_key, found.clone());
        Some(found)
    }
}

/// Parses lightweight key: value options inside a ```journal block.
fn parse_embed_state(source: &str) -> State {
    let mut state = State {
        editable: false,
        compact: true,
        embedded: true,
        limit: 20,
        ..State::default()
    };
    for line in source.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let v = v.trim();
        match k.trim().to_ascii_lowercase().as_str() {
            "tag" => {
                let t = v.trim_start_matches('#');
                if !t.is_empty() {
                    state.tag = Some(t.to_owned());
                }
            }
            "search" | "query" => state.search = v.to_owned(),
            "type" => state.content_type = ContentType::parse(v),
            "tab" => state.tab = Tab::parse(v),
            "layout" => state.layout = Layout::parse(v),
            "limit" => {
                if let Ok(n) = v.parse::<usize>()
                    && n > 0
                {
                    state.limit = n.min(200);
                }
            }
            "sort" => state.sort_asc = v.eq_ignore_ascii_case("asc"),
            _ => {}
        }
    }
    state
}

impl Plugin for Journal {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let view_name = params["view"].as_str().unwrap_or_default();
        let instance_key = refmd_plugin_sdk::view_key(&params);
        let document = text_of(&params["document"]);
        match method {
            "plugin.activate" => {
                self.language = text_of(&params["language"]);
                Ok(Value::Null)
            }
            "render" => {
                let source = params["source"].as_str().unwrap_or_default();
                let state = parse_embed_state(source);
                let today = now()?.days;
                let title = self.default_title();
                let journal_doc = workspace_from_params(&params)
                    .and_then(|ws| find_or_create_journal(&ws, &title, false));
                let (text, meta, doc_id) = match journal_doc {
                    Some(doc) => (read(&doc).unwrap_or_default(), read_meta(&doc), doc),
                    None => (String::new(), view::Meta::default(), String::new()),
                };
                let (mut data, _) =
                    view::data_with_meta(&text, &state, &meta, today, &self.language);
                data["document"] = Value::String(doc_id);
                Ok(json!({
                    "template": "journal",
                    "data": data,
                }))
            }
            "command.run" if params["command"] == "open-journal" => {
                if let Some(workspace) = params["workspace"].as_str() {
                    let title = self.default_title();
                    if let Some(doc) = find_or_create_journal(workspace, &title, true) {
                        let _ = host::workspace_open(&host::OpenTarget {
                            document: Some(doc),
                            place: Some("tab".to_owned()),
                            ..Default::default()
                        });
                    }
                }
                Ok(Value::Null)
            }
            "view.open" | "view.theme" if view_name == "journal" => {
                if let Some(language) = params["language"].as_str() {
                    self.language = language.to_owned();
                }
                self.sync_user(&instance_key, &params, false);
                self.view(&instance_key, &document)
            }
            "view.event" if view_name == "journal" && !document.is_empty() => {
                self.sync_user(&instance_key, &params, false);
                let target = params["event"]["target"].as_str().unwrap_or_default();
                let target = target.strip_prefix("d-").unwrap_or(target);
                if let Some(idx_s) = target.strip_prefix("switch-journal:")
                    && let Ok(idx) = idx_s.parse::<usize>()
                    && let Some(next_doc) = self
                        .views
                        .get(&instance_key)
                        .and_then(|s| s.index.journals.get(idx))
                        .cloned()
                {
                    let _ = host::workspace_open(&host::OpenTarget {
                        document: Some(next_doc),
                        place: Some("tab".to_owned()),
                        ..Default::default()
                    });
                    return self.view(&instance_key, &document);
                }
                if target == "new-journal"
                    && self.views.get(&instance_key).is_some_and(|s| s.editable)
                    && let Some(ws) = workspace_from_params(&params)
                {
                    let count = list_workspace_journals(&ws).len();
                    let title = format!("{} {}", self.default_title(), count + 1);
                    if let Ok(created) = host::document_create(&host::CreateDocument {
                        workspace: ws,
                        title,
                        kind: Some("journal".to_owned()),
                        parent: None,
                        text: None,
                    }) {
                        let _ = host::workspace_open(&host::OpenTarget {
                            document: Some(created.document),
                            place: Some("tab".to_owned()),
                            ..Default::default()
                        });
                        return self.view(&instance_key, &document);
                    }
                }
                if let Some(partial) = self.event(&instance_key, &document, &params["event"])? {
                    return Ok(partial);
                }
                self.view(&instance_key, &document)
            }
            "view.open" | "view.theme" if view_name == "journal-pane" => {
                if let Some(language) = params["language"].as_str() {
                    self.language = language.to_owned();
                }
                self.sync_user(&instance_key, &params, true);
                if let Some(journal_doc) = self.resolve_pane_journal(&instance_key, &params) {
                    return self.view(&instance_key, &journal_doc);
                }
                let today = now()?.days;
                let mut state = self.views.get(&instance_key).cloned().unwrap_or_default();
                state.editable = false;
                let (data, _) =
                    view::data_with_meta("", &state, &view::Meta::default(), today, &self.language);
                Ok(json!({ "template": "journal", "data": data }))
            }
            "view.event" if view_name == "journal-pane" => {
                self.sync_user(&instance_key, &params, true);
                let target = params["event"]["target"].as_str().unwrap_or_default();
                let target = target.strip_prefix("d-").unwrap_or(target);
                if let Some(idx_s) = target.strip_prefix("switch-journal:")
                    && let Ok(idx) = idx_s.parse::<usize>()
                    && let Some(ws) = workspace_from_params(&params)
                    && let Some(next_doc) = self
                        .views
                        .get(&instance_key)
                        .and_then(|s| s.index.journals.get(idx))
                        .cloned()
                {
                    self.pane_documents
                        .insert((instance_key.clone(), ws), next_doc.clone());
                    return self.view(&instance_key, &next_doc);
                }
                if target == "new-journal"
                    && self.views.get(&instance_key).is_some_and(|s| s.editable)
                    && let Some(ws) = workspace_from_params(&params)
                {
                    let count = list_workspace_journals(&ws).len();
                    let title = format!("{} {}", self.default_title(), count + 1);
                    if let Ok(created) = host::document_create(&host::CreateDocument {
                        workspace: ws.clone(),
                        title,
                        kind: Some("journal".to_owned()),
                        parent: None,
                        text: None,
                    }) {
                        self.pane_documents
                            .insert((instance_key.clone(), ws), created.document.clone());
                        return self.view(&instance_key, &created.document);
                    }
                }
                if let Some(journal_doc) = self.resolve_pane_journal(&instance_key, &params) {
                    if let Some(partial) =
                        self.event(&instance_key, &journal_doc, &params["event"])?
                    {
                        return Ok(partial);
                    }
                    return self.view(&instance_key, &journal_doc);
                }
                Ok(Value::Null)
            }
            "view.event" => Ok(Value::Null),
            "view.close" => {
                self.views.remove(&instance_key);
                self.pane_documents
                    .retain(|(inst, _), _| inst != &instance_key);
                Ok(Value::Null)
            }
            other => Err(Error::new("not_found", other)),
        }
    }
}
