//! Per-view runtime state and host workspace/document operations for Bases.

use refmd_sdk::host::{self, CreateDocument, DataPlace, DocumentQuery, EditDocument, OpenTarget};
use serde_json::{Value, json};

use crate::crdt::{
    BasesCrdtSnapshot, apply_type_document_patch, markdown_hash, new_view_id, resolve_loaded_config,
};
use crate::frontmatter;
use crate::model::{
    BaseConfig, BaseView, ComputedIndex, DocRow, FilterOp, UiState, build_view_data,
    is_builtin_property,
};

pub(crate) struct ViewState {
    pub document: String,
    pub workspace: Option<String>,
    pub editable: bool,
    pub can_read_documents: bool,
    pub config: BaseConfig,
    pub view_ids: Vec<String>,
    pub crdt_baseline: Option<BasesCrdtSnapshot>,
    pub rows: Vec<DocRow>,
    pub needs_grant: bool,
    pub ui: UiState,
    pub index: ComputedIndex,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            document: String::new(),
            workspace: None,
            editable: false,
            can_read_documents: true,
            config: BaseConfig::default(),
            view_ids: Vec::new(),
            crdt_baseline: None,
            rows: Vec::new(),
            needs_grant: false,
            ui: UiState::default(),
            index: ComputedIndex::default(),
        }
    }
}

impl ViewState {
    pub(crate) fn load_document(&mut self, document: &str) {
        self.document = document.to_owned();
        if let Ok(got) = host::document_get(document) {
            if !got.workspace.is_empty() {
                self.workspace = Some(got.workspace);
            }
            let crdt = host::data_get::<Value>(&DataPlace::TypeDocument(document.to_owned()))
                .ok()
                .flatten();
            let (cfg, ids, baseline, needs_heal) = resolve_loaded_config(crdt.as_ref(), &got.text);
            self.config = cfg;
            self.view_ids = ids;
            self.crdt_baseline = baseline;
            if needs_heal && self.editable {
                self.save_config();
            }
        }
    }

    pub(crate) fn save_config(&mut self) {
        if self.editable && !self.document.is_empty() {
            let markdown = self.config.to_document();
            let next_snap = BasesCrdtSnapshot::from_config(
                &self.config,
                &self.view_ids,
                Some(markdown_hash(&markdown)),
            );
            let ops = next_snap.diff_ops(self.crdt_baseline.as_ref());
            if apply_type_document_patch(&self.document, &ops) {
                self.view_ids = next_snap.view_order.clone();
                self.crdt_baseline = Some(next_snap);
            }
            let _ = refmd_sdk::save_document_if_changed(&self.document, &markdown);
        }
    }

    pub(crate) fn push_view(&mut self, view: BaseView) {
        while self.view_ids.len() < self.config.views.len() {
            let idx = self.view_ids.len();
            self.view_ids.push(new_view_id(idx));
        }
        let id = new_view_id(self.config.views.len());
        self.config.views.push(view);
        self.view_ids.push(id);
        self.config.active_view = self.config.views.len() - 1;
    }

    pub(crate) fn insert_view(&mut self, index: usize, view: BaseView) {
        while self.view_ids.len() < self.config.views.len() {
            let idx = self.view_ids.len();
            self.view_ids.push(new_view_id(idx));
        }
        let insert_at = index.min(self.config.views.len());
        let id = new_view_id(self.config.views.len());
        self.config.views.insert(insert_at, view);
        self.view_ids.insert(insert_at, id);
        self.config.active_view = insert_at;
    }

    pub(crate) fn remove_view(&mut self, index: usize) {
        if self.config.views.len() <= 1 || index >= self.config.views.len() {
            return;
        }
        self.config.views.remove(index);
        if index < self.view_ids.len() {
            self.view_ids.remove(index);
        }
        self.config.active_view = index.min(self.config.views.len() - 1);
    }

    pub(crate) fn query_workspace(&mut self, language: &str) {
        if !self.can_read_documents {
            self.needs_grant = true;
            self.rows.clear();
            return;
        }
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
    /// into inline `data:<mime>;base64,...` URIs for Cards rendering, bounded
    /// in count and total bytes to stay well inside host view limits.
    pub(crate) fn resolve_attachment_covers(&mut self) {
        const MAX_COVER_IMAGES: usize = 24;
        const MAX_COVER_BYTES: usize = 2 * 1024 * 1024;
        let prop = self.config.active().card_image_prop.clone();
        if prop.is_empty() {
            return;
        }
        let mut resolved_count = 0usize;
        let mut resolved_bytes = 0usize;
        for row in &mut self.rows {
            if resolved_count >= MAX_COVER_IMAGES || resolved_bytes >= MAX_COVER_BYTES {
                break;
            }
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
                && resolved_bytes + content.content.len() <= MAX_COVER_BYTES
            {
                let mime = if content.media_type.starts_with("image/") {
                    content.media_type
                } else {
                    "image/png".to_owned()
                };
                let data_url = format!("data:{mime};base64,{}", content.content);
                resolved_bytes += data_url.len();
                resolved_count += 1;
                row.resolved_covers.insert(prop.clone(), data_url);
            }
        }
    }

    /// Writes a frontmatter property on `target_doc` without re-querying.
    pub(crate) fn write_property_no_query(
        &mut self,
        target_doc: &str,
        key: &str,
        value: &str,
    ) -> bool {
        if !self.editable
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
        if let Some((start, old_end, replacement)) = minimal_utf8_splice(current, &updated)
            && host::document_edit(&EditDocument::replace_range(
                target_doc,
                start,
                old_end,
                replacement,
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
    pub(crate) fn write_property(
        &mut self,
        target_doc: &str,
        key: &str,
        value: &str,
        language: &str,
    ) {
        if self.write_property_no_query(target_doc, key, value) {
            self.query_workspace(language);
        }
    }

    /// Immediately creates a new note inheriting the active view's folder (or
    /// `folder_override`), tag, `Equals` filter properties, and optional extra
    /// property (e.g. Kanban lane), then opens it in a new tab.
    pub(crate) fn create_note(
        &mut self,
        extra_prop: Option<(String, String)>,
        folder_override: Option<String>,
        language: &str,
    ) {
        if !self.editable {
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

    pub(crate) fn materialize_columns(&mut self) {
        let cols = &mut self.config.active_mut().columns;
        if cols.is_empty() {
            *cols = self.index.columns.clone();
        }
    }

    pub(crate) fn render(&mut self, language: &str) -> Value {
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

/// Computes the minimal UTF-8 char-boundary byte splice `(start, old_end, replacement)`
/// transforming `old` into `new`, or `None` when identical.
fn minimal_utf8_splice<'a>(old: &str, new: &'a str) -> Option<(usize, usize, &'a str)> {
    if old == new {
        return None;
    }
    let old_b = old.as_bytes();
    let new_b = new.as_bytes();
    let mut start = old_b
        .iter()
        .zip(new_b.iter())
        .take_while(|(a, b)| a == b)
        .count();
    while start > 0 && (!old.is_char_boundary(start) || !new.is_char_boundary(start)) {
        start -= 1;
    }
    let max_suffix = (old_b.len() - start).min(new_b.len() - start);
    let mut suffix = old_b[old_b.len() - max_suffix..]
        .iter()
        .rev()
        .zip(new_b[new_b.len() - max_suffix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    while suffix > 0
        && (!old.is_char_boundary(old_b.len() - suffix)
            || !new.is_char_boundary(new_b.len() - suffix))
    {
        suffix -= 1;
    }
    let old_end = old_b.len() - suffix;
    let new_end = new_b.len() - suffix;
    Some((start, old_end, &new[start..new_end]))
}
