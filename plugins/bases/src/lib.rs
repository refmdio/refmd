#![recursion_limit = "256"]
//! The official Bases plugin (`org.refmd.bases`): a multi-view property
//! database (Table, Cards, List, and Kanban) with a unified toolbar, multi-rule
//! sorting, inline filter editing, property checklist & reordering, per-column
//! summaries, inline YAML frontmatter editing, Kanban lane drag-and-drop,
//! 1-click note creation, and ```base code block embedding.

pub mod frontmatter;
pub mod model;

use std::collections::HashMap;

use base64ct::{Base64, Encoding as _};
use refmd_plugin_sdk::host::{self, CreateDocument, DocumentQuery, EditDocument, OpenTarget};
use refmd_plugin_sdk::{Error, Plugin};
use serde_json::{Value, json};

use model::{
    BaseConfig, BaseView, ComputedIndex, DocRow, FilterOp, FilterRule, SortRule, UiState,
    build_view_data, is_builtin_property, is_valid_summary_mode,
};

refmd_plugin_sdk::manifest!(include_str!("../manifest.json"));

refmd_plugin_sdk::locales! {
    "en" => include_str!("../locales/en.json"),
    "ja" => include_str!("../locales/ja.json"),
}

refmd_plugin_sdk::templates! {
    "base" => include_str!("../templates/base.html"),
}

refmd_plugin_sdk::style!(include_str!("../style.css"));

refmd_plugin_sdk::plugin!(crate::BasesPlugin);

#[derive(Default)]
struct ViewState {
    document: String,
    workspace: Option<String>,
    editable: bool,
    config: BaseConfig,
    rows: Vec<DocRow>,
    needs_grant: bool,
    ui: UiState,
    index: ComputedIndex,
}

impl ViewState {
    fn load_document(&mut self, document: &str) {
        self.document = document.to_owned();
        if let Ok(got) = host::document_get(document) {
            if !got.workspace.is_empty() {
                self.workspace = Some(got.workspace);
            }
            self.config = BaseConfig::from_document(&got.text);
        }
    }

    fn save_config(&self) {
        if self.editable && !self.ui.embedded && !self.document.is_empty() {
            let _ = refmd_plugin_sdk::save_document_if_changed(
                &self.document,
                &self.config.to_document(),
            );
        }
    }

    fn query_workspace(&mut self, language: &str) {
        let query = DocumentQuery {
            workspace: self.workspace.clone(),
            fields: Some(vec![
                "tags".into(),
                "front_matter".into(),
                "tasks".into(),
                "modified".into(),
            ]),
            ..Default::default()
        };
        match host::documents_query(&query) {
            Ok(items) => {
                self.needs_grant = false;
                self.rows = items
                    .into_iter()
                    .filter_map(|item| {
                        let val = serde_json::to_value(item).ok()?;
                        DocRow::from_query_item_in(&val, language)
                    })
                    .filter(|row| {
                        row.document != self.document && row.doc_type != "org.refmd.bases/base"
                    })
                    .collect();
                self.resolve_attachment_covers();
            }
            Err(_) => {
                self.needs_grant = true;
                self.rows.clear();
            }
        }
    }

    /// Resolves the engine folder document ID matching `folder_path`, if any.
    fn resolve_folder_parent(&self, ws: &str, folder_path: &str) -> Option<String> {
        let wanted = folder_path.trim();
        if wanted.is_empty() {
            return None;
        }
        if let Some(parent) = self
            .rows
            .iter()
            .find(|r| r.folder.eq_ignore_ascii_case(wanted) && r.parent.is_some())
            .and_then(|r| r.parent.clone())
        {
            return Some(parent);
        }
        let folders = host::folders_list(Some(ws)).ok()?;
        folders
            .into_iter()
            .find(|f| f.path.eq_ignore_ascii_case(wanted))
            .map(|f| f.folder)
    }

    /// Resolves relative attachment cover paths (`./attachments/...` or
    /// `attachments/...`) configured in the active view's `card_image_prop`
    /// into inline `data:<mime>;base64,...` URIs for Cards rendering.
    fn resolve_attachment_covers(&mut self) {
        let prop = self.config.active().card_image_prop.clone();
        if prop.is_empty() {
            return;
        }
        for row in &mut self.rows {
            let raw = row.property(&prop).trim().to_owned();
            let rel = raw
                .strip_prefix("./attachments/")
                .or_else(|| raw.strip_prefix("attachments/"))
                .map(|s| s.split(['#', '?']).next().unwrap_or(s).to_owned());
            let Some(wanted_name) = rel.filter(|s| !s.is_empty()) else {
                continue;
            };
            let Ok(list) = host::attachments_list(&row.document) else {
                continue;
            };
            let Some(info) = list.into_iter().find(|a| {
                a.name == wanted_name
                    || a.name
                        .rsplit('/')
                        .next()
                        .is_some_and(|base| base == wanted_name)
            }) else {
                continue;
            };
            if let Ok(content) = host::attachment_get(&info.attachment)
                && !content.content.is_empty()
            {
                let mime = if content.media_type.starts_with("image/") {
                    content.media_type
                } else {
                    "image/png".to_owned()
                };
                row.resolved_covers.insert(
                    prop.clone(),
                    format!("data:{mime};base64,{}", content.content),
                );
            }
        }
    }

    /// Writes a frontmatter property on `target_doc` without re-querying.
    fn write_property_no_query(&mut self, target_doc: &str, key: &str, value: &str) -> bool {
        if !self.editable
            || self.ui.embedded
            || target_doc.is_empty()
            || key.trim().is_empty()
            || is_builtin_property(key.trim())
        {
            return false;
        }
        let Ok(got) = host::document_get(target_doc) else {
            self.ui.notice = Some("write_failed".to_owned());
            return false;
        };
        let current = got.text.as_str();
        let updated = frontmatter::set_property(current, key, value);
        if updated != current
            && host::document_edit(&EditDocument::replace_range(
                target_doc,
                0,
                current.len(),
                &updated,
            ))
            .is_err()
        {
            self.ui.notice = Some("write_failed".to_owned());
            return false;
        }
        self.ui.notice = None;
        true
    }

    /// Writes a frontmatter property on `target_doc` and re-queries the workspace.
    fn write_property(&mut self, target_doc: &str, key: &str, value: &str, language: &str) {
        if self.write_property_no_query(target_doc, key, value) {
            self.query_workspace(language);
        }
    }

    /// Immediately creates a new note inheriting the active view's folder (or
    /// `folder_override`), tag, `Equals` filter properties, and optional extra
    /// property (e.g. Kanban lane), then opens it in a new tab.
    fn create_note(
        &mut self,
        extra_prop: Option<(String, String)>,
        folder_override: Option<String>,
        language: &str,
    ) {
        if !self.editable || self.ui.embedded {
            return;
        }
        let Some(ws) = self.workspace.clone() else {
            return;
        };
        let title = crate::locale::t(language, "untitled_note");
        let view = self.config.active().clone();
        let mut initial_props: Vec<(String, String)> = Vec::new();
        for f in &view.filters {
            if f.op == FilterOp::Equals
                && !is_builtin_property(&f.field)
                && !f.value.trim().is_empty()
            {
                initial_props.push((f.field.clone(), f.value.clone()));
            }
        }
        if let Some((k, v)) = extra_prop
            && !is_builtin_property(&k)
            && !v.trim().is_empty()
        {
            if let Some(existing) = initial_props.iter_mut().find(|(ek, _)| ek == &k) {
                existing.1 = v;
            } else {
                initial_props.push((k, v));
            }
        }
        let body = frontmatter::build_new_document(&title, &initial_props, &view.tag);
        let target_folder = folder_override.as_deref().unwrap_or(&view.folder);
        let parent = self.resolve_folder_parent(&ws, target_folder);
        let req = CreateDocument {
            workspace: ws,
            title,
            kind: None,
            parent,
            text: Some(body),
        };
        if let Ok(created) = host::document_create(&req) {
            self.ui.notice = None;
            self.query_workspace(language);
            let _ = host::workspace_open(&OpenTarget {
                document: Some(created.document),
                place: Some("new_tab".into()),
                ..Default::default()
            });
        } else {
            self.ui.notice = Some("write_failed".to_owned());
        }
    }

    fn materialize_columns(&mut self) {
        let cols = &mut self.config.active_mut().columns;
        if cols.is_empty() {
            *cols = self.index.columns.clone();
        }
    }

    fn render(&mut self, language: &str) -> Value {
        let (data, index) = build_view_data(
            &self.config,
            &self.rows,
            &self.ui,
            self.editable,
            self.needs_grant,
            language,
        );
        self.index = index;
        json!({
            "template": "base",
            "data": data,
        })
    }
}

#[derive(Default)]
pub struct BasesPlugin {
    views: HashMap<String, ViewState>,
    language: String,
}

impl Plugin for BasesPlugin {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        if let Some(language) = params["language"].as_str() {
            self.language = language.to_owned();
        }
        let key = refmd_plugin_sdk::view_key(&params);
        match method {
            "plugin.activate" | "plugin.deactivate" | "event" => Ok(Value::Null),
            "command.run" if params["command"] == "new-base" => {
                if let Some(ws) = params["workspace"].as_str() {
                    let title = crate::locale::t(&self.language, "untitled_base");
                    let created = host::document_create(&CreateDocument {
                        workspace: ws.to_owned(),
                        title,
                        kind: Some("base".into()),
                        parent: None,
                        text: Some(BaseConfig::default().to_document()),
                    })?;
                    let _ = host::workspace_open(&OpenTarget {
                        document: Some(created.document),
                        place: Some("new_tab".into()),
                        ..Default::default()
                    });
                }
                Ok(Value::Null)
            }
            "view.open" | "view.update" => {
                let state = self.views.entry(key).or_default();
                state.ui.embedded = false;
                if let Some(editable) = params["editable"].as_bool() {
                    state.editable = editable;
                }
                if let Some(ws) = params["workspace"].as_str() {
                    state.workspace = Some(ws.to_owned());
                }
                if let Some(doc) = params["document"].as_str() {
                    state.load_document(doc);
                }
                state.query_workspace(&self.language);
                Ok(state.render(&self.language))
            }
            "view.event" => {
                let Some(state) = self.views.get_mut(&key) else {
                    return Ok(Value::Null);
                };
                let event = &params["event"];
                let target = event["target"].as_str().unwrap_or_default();
                let kind = event["type"].as_str().unwrap_or_default();

                // Embedded ```base blocks are strictly read-only; only document links act.
                if state.ui.embedded {
                    if kind == "click"
                        && let Some(idx_s) = target.strip_prefix("open:")
                        && let Ok(r_idx) = idx_s.parse::<usize>()
                        && let Some(doc_id) = state.index.row_docs.get(r_idx)
                    {
                        let _ = host::workspace_open(&OpenTarget {
                            document: Some(doc_id.clone()),
                            ..Default::default()
                        });
                    }
                    return Ok(state.render(&self.language));
                }

                if let Some(fields) = event["fields"].as_object() {
                    if let Some(search) = fields.get("search").and_then(Value::as_str) {
                        state.config.active_mut().search = search.to_owned();
                    }
                    if let Some(val) = fields.get("filter-field").and_then(Value::as_str) {
                        state.ui.draft_filter_field = val.to_owned();
                    }
                    if let Some(val) = fields.get("filter-value").and_then(Value::as_str) {
                        state.ui.draft_filter_value = val.to_owned();
                    }
                    if let Some(val) = fields.get("add-col-input").and_then(Value::as_str) {
                        state.ui.draft_column = val.to_owned();
                    }
                    if let Some(val) = fields.get("rename-view-input").and_then(Value::as_str) {
                        state.ui.rename_view_draft = val.to_owned();
                    }
                    if let Some(val) = fields.get("add-lane-input").and_then(Value::as_str) {
                        state.ui.draft_lane_name = val.to_owned();
                    }
                    if let Some(val) = fields.get("lane-rename-input").and_then(Value::as_str) {
                        state.ui.rename_lane_draft = val.to_owned();
                    }
                    if let Some(val) = fields.get("prop-search").and_then(Value::as_str) {
                        state.ui.prop_search = val.to_owned();
                    }
                    if let Some(val) = fields.get("cell-input").and_then(Value::as_str) {
                        state.ui.edit_cell_value = val.to_owned();
                    }
                    for (fk, fv) in fields {
                        if let Some(idx_s) = fk.strip_prefix("frule-val:")
                            && let Ok(idx) = idx_s.parse::<usize>()
                            && let Some(val) = fv.as_str()
                            && let Some(rule) = state.config.active_mut().filters.get_mut(idx)
                        {
                            rule.value = val.to_owned();
                        }
                    }
                }

                // Dismiss inline cell editor automatically when interacting with any other control.
                if state.ui.editing_cell.is_some()
                    && target != "cell-input"
                    && target != "cell-form"
                    && target != "cell-cancel"
                    && !target.starts_with("cell:")
                    && !target.starts_with("cb-bool:")
                {
                    state.ui.editing_cell = None;
                    state.ui.edit_cell_value.clear();
                }

                let mut persist = false;
                let lang = self.language.clone();

                match (target, kind) {
                    // ── Toolbar popovers & search ──────────────────────────────
                    ("close-popovers", "click") => {
                        state.ui.close_popovers();
                    }
                    ("popover-panel", "key") => {
                        if event["value"].as_str() == Some("Escape") {
                            state.ui.close_popovers();
                        }
                    }
                    ("toggle-views", "click") => {
                        let next = !state.ui.show_views;
                        state.ui.close_popovers();
                        state.ui.show_views = next;
                    }
                    ("toggle-results", "click") => {
                        let next = !state.ui.show_results;
                        state.ui.close_popovers();
                        state.ui.show_results = next;
                    }
                    ("toggle-sort", "click") => {
                        let next = !state.ui.show_sort;
                        state.ui.close_popovers();
                        state.ui.show_sort = next;
                    }
                    ("toggle-group", "click") => {
                        let next = !state.ui.show_group;
                        state.ui.close_popovers();
                        state.ui.show_group = next;
                    }
                    ("toggle-filters", "click") => {
                        let next = !state.ui.show_filters;
                        state.ui.close_popovers();
                        state.ui.show_filters = next;
                    }
                    ("toggle-columns", "click") => {
                        let next = !state.ui.show_columns;
                        state.ui.close_popovers();
                        state.ui.show_columns = next;
                    }
                    ("toggle-search", "click") => {
                        state.ui.show_search = true;
                    }
                    ("clear-search", "click") => {
                        state.config.active_mut().search.clear();
                        state.ui.show_search = false;
                        persist = true;
                    }
                    ("search", "input") => {
                        state.config.active_mut().search =
                            event["value"].as_str().unwrap_or_default().to_owned();
                    }
                    ("search", "change") => {
                        state.config.active_mut().search =
                            event["value"].as_str().unwrap_or_default().to_owned();
                        persist = true;
                    }

                    // ── View switching, creation, duplication, rename, delete ──
                    (t, "click") if t.starts_with("vtab:") => {
                        if let Ok(idx) = t["vtab:".len()..].parse::<usize>()
                            && idx < state.config.views.len()
                        {
                            state.config.active_view = idx;
                            state.ui.editing_cell = None;
                            state.ui.renaming_lane = None;
                            state.ui.close_popovers();
                            state.resolve_attachment_covers();
                            persist = true;
                        }
                    }
                    ("view-table" | "view-cards" | "view-list" | "view-kanban", "click") => {
                        let layout = target.strip_prefix("view-").unwrap_or("table");
                        state.config.active_mut().layout = layout.to_owned();
                        if layout != "kanban" {
                            state.ui.show_group = false;
                        }
                        persist = true;
                    }
                    (
                        "add-view-table" | "add-view-cards" | "add-view-list" | "add-view-kanban",
                        "click",
                    ) if state.editable => {
                        let layout = target.strip_prefix("add-view-").unwrap_or("table");
                        let base_name = crate::locale::t(&lang, layout);
                        let name = format!("{base_name} {}", state.config.views.len() + 1);
                        state.config.views.push(BaseView {
                            name,
                            layout: layout.to_owned(),
                            ..BaseView::default()
                        });
                        state.config.active_view = state.config.views.len() - 1;
                        state.ui.confirm_delete_view = false;
                        state.ui.renaming_view = false;
                        persist = true;
                    }
                    ("duplicate-view", "click") if state.editable => {
                        let mut cloned = state.config.active().clone();
                        let suffix = crate::locale::t(&lang, "copy_suffix");
                        cloned.name = format!("{} ({suffix})", cloned.name);
                        let insert_at =
                            (state.config.active_view + 1).min(state.config.views.len());
                        state.config.views.insert(insert_at, cloned);
                        state.config.active_view = insert_at;
                        state.ui.confirm_delete_view = false;
                        state.ui.renaming_view = false;
                        persist = true;
                    }
                    ("rename-view-start", "click") if state.editable => {
                        state.ui.renaming_view = true;
                        state.ui.rename_view_draft = state.config.active().name.clone();
                        state.ui.confirm_delete_view = false;
                    }
                    ("rename-view-save", "click") | ("rename-view-form", "submit")
                        if state.editable =>
                    {
                        let name = state.ui.rename_view_draft.trim().to_owned();
                        if !name.is_empty() {
                            state.config.active_mut().name = name;
                            persist = true;
                        }
                        state.ui.renaming_view = false;
                    }
                    ("rename-view-cancel", "click") => {
                        state.ui.renaming_view = false;
                    }
                    ("rename-view-form", "key") => {
                        if event["value"].as_str() == Some("Escape") {
                            state.ui.renaming_view = false;
                        }
                    }
                    ("delete-view", "click") if state.editable && state.config.views.len() > 1 => {
                        state.ui.confirm_delete_view = true;
                        state.ui.renaming_view = false;
                    }
                    ("confirm-delete-view", "click")
                        if state.editable && state.config.views.len() > 1 =>
                    {
                        let idx = state.config.active_view;
                        state.config.views.remove(idx);
                        state.config.active_view = idx.min(state.config.views.len() - 1);
                        state.ui.confirm_delete_view = false;
                        persist = true;
                    }
                    ("cancel-delete-view", "click") => {
                        state.ui.confirm_delete_view = false;
                    }

                    // ── Layout-specific settings (<select> & checkboxes) ───────
                    ("table-row-height", "change") => {
                        if let Some(val) = event["value"].as_str()
                            && matches!(val, "short" | "medium" | "tall")
                        {
                            state.config.active_mut().row_height = val.to_owned();
                            persist = true;
                        }
                    }
                    ("card-size", "change") => {
                        if let Some(val) = event["value"].as_str()
                            && matches!(val, "sm" | "md" | "lg")
                        {
                            state.config.active_mut().card_size = val.to_owned();
                            persist = true;
                        }
                    }
                    ("card-image-prop", "change") => {
                        if let Some(val) = event["value"].as_str() {
                            state.config.active_mut().card_image_prop = val.trim().to_owned();
                            state.resolve_attachment_covers();
                            persist = true;
                        }
                    }
                    ("card-image-fit", "change") => {
                        if let Some(val) = event["value"].as_str()
                            && matches!(val, "cover" | "contain")
                        {
                            state.config.active_mut().card_image_fit = val.to_owned();
                            persist = true;
                        }
                    }
                    ("card-image-ratio", "change") => {
                        if let Some(val) = event["value"].as_str()
                            && matches!(val, "16/9" | "4/3" | "1/1" | "3/2")
                        {
                            state.config.active_mut().card_image_ratio = val.to_owned();
                            persist = true;
                        }
                    }
                    ("list-markers", "change") => {
                        if let Some(val) = event["value"].as_str()
                            && matches!(val, "bullet" | "number" | "none")
                        {
                            state.config.active_mut().list_markers = val.to_owned();
                            persist = true;
                        }
                    }
                    ("list-indent", "change") => {
                        let checked = event["value"]
                            .as_bool()
                            .unwrap_or(!state.config.active().list_indent_properties);
                        state.config.active_mut().list_indent_properties = checked;
                        persist = true;
                    }
                    ("view-group-by" | "group-by-select", "change") => {
                        if let Some(val) = event["value"].as_str() {
                            let trimmed = val.trim();
                            if !trimmed.is_empty() {
                                state.config.active_mut().group_by = trimmed.to_owned();
                                persist = true;
                            }
                        }
                    }
                    ("view-group-order" | "group-order-select", "change") => {
                        if let Some(val) = event["value"].as_str() {
                            state.config.active_mut().group_desc = val == "desc";
                            persist = true;
                        }
                    }

                    // ── Results popover ────────────────────────────────────────
                    ("results-limit", "change") => {
                        let limit = event["value"]
                            .as_str()
                            .and_then(|s| s.parse::<usize>().ok())
                            .filter(|n| *n > 0);
                        state.config.active_mut().limit = limit;
                        persist = true;
                    }
                    ("refresh", "click") => {
                        state.ui.notice = None;
                        state.query_workspace(&lang);
                    }

                    // ── Multi-rule Sort popover & Table column header sorting ──
                    ("sort-add", "click") => {
                        let v = state.config.active_mut();
                        let candidates = ["title", "modified", "folder", "path", "tasks"];
                        let chosen = candidates
                            .iter()
                            .copied()
                            .find(|c| !v.sorts.iter().any(|s| s.field == *c))
                            .or_else(|| {
                                state
                                    .index
                                    .frontmatter_properties
                                    .iter()
                                    .map(String::as_str)
                                    .find(|c| !v.sorts.iter().any(|s| s.field == *c))
                            })
                            .unwrap_or("title");
                        v.sorts.push(SortRule {
                            field: chosen.to_owned(),
                            desc: false,
                        });
                        v.sync_legacy_sort();
                        persist = true;
                    }
                    (t, "change") if t.starts_with("sort-field:") => {
                        if let Ok(idx) = t["sort-field:".len()..].parse::<usize>()
                            && let Some(val) = event["value"].as_str()
                            && !val.trim().is_empty()
                        {
                            let v = state.config.active_mut();
                            if let Some(rule) = v.sorts.get_mut(idx) {
                                rule.field = val.trim().to_owned();
                                v.sync_legacy_sort();
                                persist = true;
                            }
                        }
                    }
                    (t, "click") if t.starts_with("sort-dir:") => {
                        if let Ok(idx) = t["sort-dir:".len()..].parse::<usize>() {
                            let v = state.config.active_mut();
                            if let Some(rule) = v.sorts.get_mut(idx) {
                                rule.desc = !rule.desc;
                                v.sync_legacy_sort();
                                persist = true;
                            }
                        }
                    }
                    (t, "click") if t.starts_with("sort-remove:") => {
                        if let Ok(idx) = t["sort-remove:".len()..].parse::<usize>() {
                            let v = state.config.active_mut();
                            if idx < v.sorts.len() {
                                v.sorts.remove(idx);
                                v.sync_legacy_sort();
                                persist = true;
                            }
                        }
                    }
                    (t, "click") if t.starts_with("sort:") => {
                        let col_spec = &t["sort:".len()..];
                        let col = if col_spec == "title" {
                            Some("title".to_owned())
                        } else if let Ok(idx) = col_spec.parse::<usize>() {
                            state.index.columns.get(idx).cloned()
                        } else {
                            None
                        };
                        if let Some(col) = col {
                            let v = state.config.active_mut();
                            if let Some(first) = v.sorts.first_mut()
                                && first.field == col
                            {
                                first.desc = !first.desc;
                            } else if v.sorts.is_empty() && col == "title" {
                                v.sorts.push(SortRule {
                                    field: "title".to_owned(),
                                    desc: true,
                                });
                            } else {
                                v.sorts.retain(|r| r.field != col);
                                v.sorts.insert(
                                    0,
                                    SortRule {
                                        field: col,
                                        desc: false,
                                    },
                                );
                            }
                            v.sync_legacy_sort();
                            persist = true;
                        }
                    }

                    // ── Filter popover (folder, tag, combinator, inline rules) ─
                    ("filter-folder-select", "change") => {
                        state.config.active_mut().folder =
                            event["value"].as_str().unwrap_or_default().to_owned();
                        persist = true;
                    }
                    ("filter-tag-select", "change") => {
                        state.config.active_mut().tag =
                            event["value"].as_str().unwrap_or_default().to_owned();
                        persist = true;
                    }
                    ("filter-mode", "click") => {
                        let v = state.config.active_mut();
                        v.filter_mode = if v.filter_mode == "and" {
                            "or".to_owned()
                        } else {
                            "and".to_owned()
                        };
                        persist = true;
                    }
                    ("filter-clear-all", "click") => {
                        let v = state.config.active_mut();
                        v.folder.clear();
                        v.tag.clear();
                        v.filters.clear();
                        persist = true;
                    }
                    (t, "change") if t.starts_with("frule-field:") => {
                        if let Ok(idx) = t["frule-field:".len()..].parse::<usize>()
                            && let Some(val) = event["value"].as_str()
                            && !val.trim().is_empty()
                            && let Some(rule) = state.config.active_mut().filters.get_mut(idx)
                        {
                            rule.field = val.trim().to_owned();
                            persist = true;
                        }
                    }
                    (t, "change") if t.starts_with("frule-op:") => {
                        if let Ok(idx) = t["frule-op:".len()..].parse::<usize>()
                            && let Some(val) = event["value"].as_str()
                            && let Some(rule) = state.config.active_mut().filters.get_mut(idx)
                        {
                            rule.op = FilterOp::parse(val);
                            persist = true;
                        }
                    }
                    (t, "input") if t.starts_with("frule-val:") => {
                        if let Ok(idx) = t["frule-val:".len()..].parse::<usize>()
                            && let Some(val) = event["value"].as_str()
                            && let Some(rule) = state.config.active_mut().filters.get_mut(idx)
                        {
                            rule.value = val.to_owned();
                        }
                    }
                    (t, "change") if t.starts_with("frule-val:") => {
                        if let Ok(idx) = t["frule-val:".len()..].parse::<usize>()
                            && let Some(val) = event["value"].as_str()
                            && let Some(rule) = state.config.active_mut().filters.get_mut(idx)
                        {
                            rule.value = val.to_owned();
                            persist = true;
                        }
                    }
                    (t, "click") if t.starts_with("filter-remove:") => {
                        if let Ok(idx) = t["filter-remove:".len()..].parse::<usize>() {
                            let filters = &mut state.config.active_mut().filters;
                            if idx < filters.len() {
                                filters.remove(idx);
                                persist = true;
                            }
                        }
                    }
                    ("filter-field-select", "change") => {
                        state.ui.draft_filter_field_select =
                            event["value"].as_str().unwrap_or_default().to_owned();
                    }
                    ("filter-op", "change") => {
                        state.ui.draft_filter_op =
                            event["value"].as_str().unwrap_or("contains").to_owned();
                    }
                    ("filter-add", "click") | ("filter-form", "submit") => {
                        let chosen = if state.ui.draft_filter_field_select == "__custom__" {
                            state.ui.draft_filter_field.trim().to_owned()
                        } else if !state.ui.draft_filter_field_select.trim().is_empty() {
                            state.ui.draft_filter_field_select.trim().to_owned()
                        } else {
                            state
                                .index
                                .frontmatter_properties
                                .first()
                                .cloned()
                                .unwrap_or_else(|| "title".to_owned())
                        };
                        let field = if chosen.is_empty() {
                            "title".to_owned()
                        } else {
                            chosen
                        };
                        let op = FilterOp::parse(&state.ui.draft_filter_op);
                        let value = if op.needs_value() {
                            state.ui.draft_filter_value.trim().to_owned()
                        } else {
                            String::new()
                        };
                        state
                            .config
                            .active_mut()
                            .filters
                            .push(FilterRule { field, op, value });
                        state.ui.draft_filter_value.clear();
                        if state.ui.draft_filter_field_select == "__custom__" {
                            state.ui.draft_filter_field.clear();
                        }
                        persist = true;
                    }

                    // ── Properties checklist & column reordering ───────────────
                    ("prop-search", "input" | "change") => {
                        state.ui.prop_search =
                            event["value"].as_str().unwrap_or_default().to_owned();
                    }
                    ("col-auto", "click") => {
                        state.config.active_mut().columns.clear();
                        persist = true;
                    }
                    ("col-add", "click") | ("col-add-form", "submit") => {
                        let name = state.ui.draft_column.trim().to_owned();
                        if !name.is_empty() {
                            state.materialize_columns();
                            let cols = &mut state.config.active_mut().columns;
                            if !cols.iter().any(|c| c == &name) {
                                cols.push(name);
                            }
                            state.ui.draft_column.clear();
                            persist = true;
                        }
                    }
                    (t, "change") if t.starts_with("prop-vis:") => {
                        let idx_part = t["prop-vis:".len()..].split(':').next().unwrap_or_default();
                        if let Ok(col_idx) = idx_part.parse::<usize>() {
                            state.materialize_columns();
                            let cols = &mut state.config.active_mut().columns;
                            if col_idx < cols.len() {
                                cols.remove(col_idx);
                                persist = true;
                            }
                        }
                    }
                    (t, "change") if t.starts_with("prop-hid:") => {
                        let idx_part = t["prop-hid:".len()..].split(':').next().unwrap_or_default();
                        if let Ok(prop_idx) = idx_part.parse::<usize>()
                            && let Some(prop) = state.index.all_properties.get(prop_idx).cloned()
                        {
                            state.materialize_columns();
                            let cols = &mut state.config.active_mut().columns;
                            if !cols.iter().any(|c| c == &prop) {
                                cols.push(prop);
                            }
                            persist = true;
                        }
                    }
                    (t, "click") if t.starts_with("col-up:") => {
                        if let Ok(col_idx) = t["col-up:".len()..].parse::<usize>() {
                            state.materialize_columns();
                            let cols = &mut state.config.active_mut().columns;
                            if col_idx > 0 && col_idx < cols.len() {
                                cols.swap(col_idx, col_idx - 1);
                                persist = true;
                            }
                        }
                    }
                    (t, "click") if t.starts_with("col-down:") => {
                        if let Ok(col_idx) = t["col-down:".len()..].parse::<usize>() {
                            state.materialize_columns();
                            let cols = &mut state.config.active_mut().columns;
                            if col_idx + 1 < cols.len() {
                                cols.swap(col_idx, col_idx + 1);
                                persist = true;
                            }
                        }
                    }

                    // ── Per-column Table summaries ─────────────────────────────
                    (t, "click") if t.starts_with("sum:") && state.editable => {
                        let rest = &t["sum:".len()..];
                        if let Some((idx_s, mode)) = rest.split_once(':')
                            && let Ok(col_idx) = idx_s.parse::<usize>()
                            && is_valid_summary_mode(mode)
                            && let Some(col_name) = state.index.columns.get(col_idx).cloned()
                        {
                            state
                                .config
                                .active_mut()
                                .summaries
                                .insert(col_name, mode.to_owned());
                            persist = true;
                        }
                    }

                    // ── 1-click New Note (toolbar & per-lane Kanban) ───────────
                    ("create-note", "click") if state.editable => {
                        state.create_note(None, None, &lang);
                    }
                    (t, "click") if t.starts_with("lane-new:") && state.editable => {
                        if let Ok(lane_idx) = t["lane-new:".len()..].parse::<usize>()
                            && let Some(lane_val) = state.index.lanes.get(lane_idx).cloned()
                        {
                            let group_by = state.config.active().group_by.clone();
                            if group_by == "folder" {
                                state.create_note(None, lane_val, &lang);
                            } else {
                                let extra = lane_val.map(|val| (group_by, val));
                                state.create_note(extra, None, &lang);
                            }
                        }
                    }

                    // ── Kanban lanes: add, reorder, delete, drag-and-drop ──────
                    ("toggle-add-lane", "click") if state.editable => {
                        state.ui.adding_lane = !state.ui.adding_lane;
                        state.ui.draft_lane_name.clear();
                    }
                    ("add-lane-save", "click") | ("add-lane-form", "submit") if state.editable => {
                        let name = state.ui.draft_lane_name.trim().to_owned();
                        if !name.is_empty() {
                            let lanes = &mut state.config.active_mut().custom_lanes;
                            if !lanes.iter().any(|l| l.eq_ignore_ascii_case(&name)) {
                                lanes.push(name);
                                persist = true;
                            }
                        }
                        state.ui.draft_lane_name.clear();
                        state.ui.adding_lane = false;
                    }
                    ("add-lane-cancel", "click") => {
                        state.ui.adding_lane = false;
                        state.ui.draft_lane_name.clear();
                    }
                    ("add-lane-form", "key") => {
                        if event["value"].as_str() == Some("Escape") {
                            state.ui.adding_lane = false;
                            state.ui.draft_lane_name.clear();
                        }
                    }
                    (t, "click") if t.starts_with("lane-rename:") && state.editable => {
                        if let Ok(idx) = t["lane-rename:".len()..].parse::<usize>()
                            && let Some(current) =
                                state.config.active().custom_lanes.get(idx).cloned()
                        {
                            state.ui.renaming_lane = Some(idx);
                            state.ui.rename_lane_draft = current;
                        }
                    }
                    ("lane-rename-save", "click") | ("lane-rename-form", "submit")
                        if state.editable =>
                    {
                        if let Some(idx) = state.ui.renaming_lane.take() {
                            let new_name = state.ui.rename_lane_draft.trim().to_owned();
                            let group_key = state.config.active().group_by.clone();
                            let old_name = state.config.active().custom_lanes.get(idx).cloned();
                            let lanes = &mut state.config.active_mut().custom_lanes;
                            let dup = lanes
                                .iter()
                                .enumerate()
                                .any(|(i, l)| i != idx && l.eq_ignore_ascii_case(&new_name));
                            if !new_name.is_empty() && !dup && idx < lanes.len() {
                                lanes[idx] = new_name.clone();
                                persist = true;
                                if let Some(old_name) = old_name
                                    && !old_name.eq_ignore_ascii_case(&new_name)
                                    && !is_builtin_property(&group_key)
                                {
                                    let matching_docs: Vec<String> = state
                                        .rows
                                        .iter()
                                        .filter(|r| {
                                            r.property(&group_key)
                                                .trim()
                                                .eq_ignore_ascii_case(old_name.trim())
                                        })
                                        .map(|r| r.document.clone())
                                        .collect();
                                    let mut updated_any = false;
                                    for doc_id in matching_docs {
                                        if state
                                            .write_property_no_query(&doc_id, &group_key, &new_name)
                                        {
                                            updated_any = true;
                                        }
                                    }
                                    if updated_any {
                                        state.query_workspace(&lang);
                                    }
                                }
                            }
                        }
                        state.ui.rename_lane_draft.clear();
                    }
                    ("lane-rename-cancel", "click") => {
                        state.ui.renaming_lane = None;
                        state.ui.rename_lane_draft.clear();
                    }
                    ("lane-rename-form", "key") => {
                        if event["value"].as_str() == Some("Escape") {
                            state.ui.renaming_lane = None;
                            state.ui.rename_lane_draft.clear();
                        }
                    }
                    (t, "click") if t.starts_with("lane-left:") && state.editable => {
                        if let Ok(idx) = t["lane-left:".len()..].parse::<usize>() {
                            let lanes = &mut state.config.active_mut().custom_lanes;
                            if idx > 0 && idx < lanes.len() {
                                lanes.swap(idx, idx - 1);
                                state.ui.renaming_lane = None;
                                persist = true;
                            }
                        }
                    }
                    (t, "click") if t.starts_with("lane-right:") && state.editable => {
                        if let Ok(idx) = t["lane-right:".len()..].parse::<usize>() {
                            let lanes = &mut state.config.active_mut().custom_lanes;
                            if idx + 1 < lanes.len() {
                                lanes.swap(idx, idx + 1);
                                state.ui.renaming_lane = None;
                                persist = true;
                            }
                        }
                    }
                    (t, "click") if t.starts_with("lane-del:") && state.editable => {
                        if let Ok(idx) = t["lane-del:".len()..].parse::<usize>() {
                            let lanes = &mut state.config.active_mut().custom_lanes;
                            if idx < lanes.len() {
                                lanes.remove(idx);
                                state.ui.renaming_lane = None;
                                persist = true;
                            }
                        }
                    }
                    (t, "drop") if t.starts_with("lane:") && state.editable => {
                        if let Ok(lane_idx) = t["lane:".len()..].parse::<usize>()
                            && let Some(lane_val) = state.index.lanes.get(lane_idx).cloned()
                            && let Some(drag_id) = event["value"]["drag"].as_str()
                            && let Some(r_idx_s) = drag_id.strip_prefix("kcard:")
                            && let Ok(r_idx) = r_idx_s.parse::<usize>()
                            && let Some(doc_id) = state.index.row_docs.get(r_idx).cloned()
                        {
                            let group_key = state.config.active().group_by.clone();
                            let new_val = lane_val.as_deref().unwrap_or("");
                            state.write_property(&doc_id, &group_key, new_val, &lang);
                        }
                    }

                    // ── Inline cell editing & native boolean checkboxes ────────
                    (t, "change") if t.starts_with("cb-bool:") && state.editable => {
                        let mut parts = t["cb-bool:".len()..].split(':');
                        if let (Some(r_s), Some(c_s)) = (parts.next(), parts.next())
                            && let (Ok(r_idx), Ok(c_idx)) =
                                (r_s.parse::<usize>(), c_s.parse::<usize>())
                            && let (Some(doc_id), Some(col_name)) = (
                                state.index.row_docs.get(r_idx).cloned(),
                                state.index.columns.get(c_idx).cloned(),
                            )
                            && !is_builtin_property(&col_name)
                        {
                            let checked = event["value"].as_bool().unwrap_or(false);
                            let new_val = if checked { "true" } else { "false" };
                            state.write_property(&doc_id, &col_name, new_val, &lang);
                        }
                    }
                    (t, "click") if t.starts_with("cell:") && state.editable => {
                        let rest = &t["cell:".len()..];
                        if let Some((r_s, c_s)) = rest.split_once(':')
                            && let (Ok(r_idx), Ok(c_idx)) =
                                (r_s.parse::<usize>(), c_s.parse::<usize>())
                            && let (Some(doc_id), Some(col_name)) = (
                                state.index.row_docs.get(r_idx).cloned(),
                                state.index.columns.get(c_idx).cloned(),
                            )
                            && !is_builtin_property(&col_name)
                        {
                            let current = state
                                .rows
                                .iter()
                                .find(|r| r.document == doc_id)
                                .map(|r| r.property(&col_name).to_owned())
                                .unwrap_or_default();
                            state.ui.editing_cell = Some((doc_id, col_name));
                            state.ui.edit_cell_value = current;
                        }
                    }
                    ("cell-input", "change") | ("cell-form", "submit") if state.editable => {
                        if target == "cell-input"
                            && let Some(v) = event["value"].as_str()
                        {
                            state.ui.edit_cell_value = v.to_owned();
                        }
                        if let Some((doc_id, prop_key)) = state.ui.editing_cell.take() {
                            let val = state.ui.edit_cell_value.clone();
                            state.ui.edit_cell_value.clear();
                            state.write_property(&doc_id, &prop_key, &val, &lang);
                        }
                    }
                    ("cell-cancel", "click") => {
                        state.ui.editing_cell = None;
                        state.ui.edit_cell_value.clear();
                    }
                    ("cell-form", "key") if state.editable => {
                        if event["value"].as_str() == Some("Escape") {
                            state.ui.editing_cell = None;
                            state.ui.edit_cell_value.clear();
                        }
                    }

                    // ── Open document ──────────────────────────────────────────
                    (t, "click") if t.starts_with("open:") => {
                        if let Ok(r_idx) = t["open:".len()..].parse::<usize>()
                            && let Some(doc_id) = state.index.row_docs.get(r_idx)
                        {
                            let _ = host::workspace_open(&OpenTarget {
                                document: Some(doc_id.clone()),
                                ..Default::default()
                            });
                        }
                    }
                    _ => {}
                }

                if persist {
                    state.save_config();
                }
                Ok(state.render(&lang))
            }
            "view.theme" => {
                let Some(state) = self.views.get_mut(&key) else {
                    return Ok(Value::Null);
                };
                Ok(state.render(&self.language))
            }
            "process.export" => {
                let processor = params["processor"].as_str().unwrap_or_default();
                let title = params["title"].as_str().unwrap_or("base").trim();
                let text = params["text"].as_str().unwrap_or_default();
                let mut state = ViewState {
                    workspace: params["workspace"].as_str().map(str::to_owned),
                    config: BaseConfig::from_document(text),
                    ..ViewState::default()
                };
                if state.workspace.is_none()
                    && let Some(doc) = params["document"].as_str()
                    && let Some((ws, _)) = doc.split_once('.').or_else(|| doc.split_once('/'))
                {
                    state.workspace = Some(ws.to_owned());
                }
                state.query_workspace(&self.language);
                let (data, _) = build_view_data(
                    &state.config,
                    &state.rows,
                    &state.ui,
                    false,
                    state.needs_grant,
                    &self.language,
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
                Ok(json!({
                    "name": format!("{safe}.{ext}"),
                    "content": Base64::encode_string(content.as_bytes()),
                }))
            }
            "view.close" => {
                self.views.remove(&key);
                Ok(Value::Null)
            }
            _ => Err(Error::new("not_found", method)),
        }
    }
}

fn csv_escape(raw: &str) -> String {
    if raw.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", raw.replace('"', "\"\""))
    } else {
        raw.to_owned()
    }
}

fn export_view_csv(data: &Value) -> String {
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

fn export_view_json(data: &Value) -> String {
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

#[cfg(test)]
mod bases_extra_tests {
    use super::*;
    use crate::model::{FilterGroup, parse_date_key};

    #[test]
    fn date_comparison_filter_groups_cover_urls_and_csv_json_export() {
        assert_eq!(parse_date_key("2026-03-15"), Some((2026, 3, 15, 0, 0, 0)));
        assert!(FilterOp::GreaterThan.matches("2026-04-01", "2026-03-31"));
        assert!(FilterOp::LessThan.matches("2026-03-31T09:00:00Z", "2026-03-31T10:00:00Z"));

        let mut view = BaseView {
            card_image_prop: "cover".into(),
            ..BaseView::default()
        };
        view.filter_groups.push(FilterGroup {
            mode: "or".into(),
            rules: vec![
                FilterRule {
                    field: "status".into(),
                    op: FilterOp::Equals,
                    value: "done".into(),
                },
                FilterRule {
                    field: "due".into(),
                    op: FilterOp::GreaterThan,
                    value: "2026-05-01".into(),
                },
            ],
        });
        let mut row = DocRow::from_query_item_in(
            &json!({
                "document": "ws/d1",
                "title": "Launch, Plan",
                "front_matter": {
                    "status": "todo",
                    "due": "2026-06-01",
                    "cover": "./attachments/banner.png"
                }
            }),
            "en",
        )
        .unwrap();
        row.resolved_covers
            .insert("cover".into(), "data:image/png;base64,AAAA".into());
        assert!(row.matches(&view));
        let cfg = BaseConfig {
            version: 1,
            views: vec![view],
            active_view: 0,
        };
        let (data, _) = build_view_data(&cfg, &[row], &UiState::default(), false, false, "en");
        assert_eq!(data["rows"][0]["cover_kind"], "image");
        assert_eq!(data["rows"][0]["cover_value"], "data:image/png;base64,AAAA");

        let csv = export_view_csv(&data);
        assert!(csv.contains("\"Launch, Plan\""), "{csv}");
        let js = export_view_json(&data);
        assert!(js.contains("Launch, Plan"), "{js}");
    }
}
