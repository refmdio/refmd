//! Data model, configuration persistence, filtering, sorting, and grouping
//! for the official Bases (`org.refmd.bases`) plugin.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Persisted configuration stored inside a Base document's text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BaseConfig {
    /// Active layout: `"table"`, `"cards"`, or `"kanban"`.
    pub view: String,
    /// Optional search query matching title, path, tags, or property values.
    pub search: String,
    /// Optional tag filter (without `#`).
    pub tag: String,
    /// Optional folder prefix filter.
    pub folder: String,
    /// Property key to sort by (`"title"`, `"path"`, `"tasks"`, or any frontmatter key).
    pub sort_by: String,
    /// Whether sorting is descending.
    pub sort_desc: bool,
    /// Property key used to group Kanban columns (defaults to `"status"`).
    pub group_by: String,
    /// Explicit columns to display in table view; empty means auto-detect top properties.
    pub columns: Vec<String>,
}

impl Default for BaseConfig {
    fn default() -> Self {
        Self {
            view: "table".to_owned(),
            search: String::new(),
            tag: String::new(),
            folder: String::new(),
            sort_by: "title".to_owned(),
            sort_desc: false,
            group_by: "status".to_owned(),
            columns: Vec::new(),
        }
    }
}

impl BaseConfig {
    /// Parses a Base configuration from the document text (accepts raw JSON or
    /// a fenced ```json block). Falls back to defaults on empty/invalid text.
    pub fn from_document(text: &str) -> Self {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Self::default();
        }
        if let Ok(cfg) = serde_json::from_str::<Self>(trimmed) {
            return cfg.normalized();
        }
        if let Some(start) = trimmed.find("```json") {
            let after = &trimmed[start + "```json".len()..];
            if let Some(end) = after.find("```")
                && let Ok(cfg) = serde_json::from_str::<Self>(after[..end].trim())
            {
                return cfg.normalized();
            }
        }
        Self::default()
    }

    /// Serializes the configuration as a clean Markdown-wrapped JSON block so
    /// the document stays readable even when opened as plain Markdown.
    pub fn to_document(&self) -> String {
        let body = serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_owned());
        format!("```json\n{body}\n```\n")
    }

    pub fn normalized(mut self) -> Self {
        if !matches!(self.view.as_str(), "table" | "cards" | "kanban") {
            self.view = "table".to_owned();
        }
        if self.sort_by.trim().is_empty() {
            self.sort_by = "title".to_owned();
        }
        if self.group_by.trim().is_empty() {
            self.group_by = "status".to_owned();
        }
        self
    }
}

/// A normalized workspace document row returned from `documents.query`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocRow {
    pub document: String,
    pub title: String,
    pub path: String,
    pub doc_type: String,
    pub tags: Vec<String>,
    pub properties: BTreeMap<String, String>,
    pub tasks_done: usize,
    pub tasks_total: usize,
}

impl DocRow {
    pub fn from_query_item(item: &Value) -> Option<Self> {
        let document = item["document"].as_str()?.to_owned();
        let title = item["title"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("Untitled")
            .to_owned();
        let path = item["path"].as_str().unwrap_or(&title).to_owned();
        let doc_type = item["type"].as_str().unwrap_or("markdown").to_owned();

        let tags: Vec<String> = item["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|t| t.trim_start_matches('#').to_owned())
            .filter(|t| !t.is_empty())
            .collect();

        let mut properties = BTreeMap::new();
        if let Some(obj) = item["front_matter"].as_object() {
            for (k, v) in obj {
                if k.eq_ignore_ascii_case("tags") {
                    continue;
                }
                let formatted = format_value(v);
                if !formatted.is_empty() {
                    properties.insert(k.clone(), formatted);
                }
            }
        }

        let tasks = item["tasks"].as_array();
        let tasks_total = tasks.map_or(0, Vec::len);
        let tasks_done = tasks
            .into_iter()
            .flatten()
            .filter(|t| t["done"] == Value::Bool(true))
            .count();

        Some(Self {
            document,
            title,
            path,
            doc_type,
            tags,
            properties,
            tasks_done,
            tasks_total,
        })
    }

    pub fn property(&self, key: &str) -> &str {
        match key {
            "title" => &self.title,
            "path" => &self.path,
            other => self
                .properties
                .get(other)
                .map(String::as_str)
                .unwrap_or(""),
        }
    }

    pub fn matches(&self, cfg: &BaseConfig) -> bool {
        if !cfg.tag.is_empty()
            && !self
                .tags
                .iter()
                .any(|t| t.eq_ignore_ascii_case(&cfg.tag))
        {
            return false;
        }
        if !cfg.folder.is_empty()
            && !self
                .path
                .to_lowercase()
                .starts_with(&cfg.folder.to_lowercase())
        {
            return false;
        }
        let q = cfg.search.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        if self.title.to_lowercase().contains(&q)
            || self.path.to_lowercase().contains(&q)
            || self.tags.iter().any(|t| t.to_lowercase().contains(&q))
            || self
                .properties
                .values()
                .any(|v| v.to_lowercase().contains(&q))
        {
            return true;
        }
        false
    }
}

/// Computes the table columns, filtered/sorted rows, tags, and Kanban groups.
pub fn build_view_data(
    cfg: &BaseConfig,
    all_rows: &[DocRow],
    needs_grant: bool,
    status_message: Option<&str>,
) -> Value {
    let mut all_tags = BTreeSet::new();
    let mut prop_counts: BTreeMap<String, usize> = BTreeMap::new();
    for row in all_rows {
        for t in &row.tags {
            all_tags.insert(t.clone());
        }
        for k in row.properties.keys() {
            *prop_counts.entry(k.clone()).or_insert(0) += 1;
        }
    }

    let columns: Vec<String> = if !cfg.columns.is_empty() {
        cfg.columns.clone()
    } else {
        let mut ranked: Vec<(String, usize)> = prop_counts.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.into_iter().take(4).map(|(k, _)| k).collect()
    };

    let mut rows: Vec<&DocRow> = all_rows.iter().filter(|r| r.matches(cfg)).collect();
    rows.sort_by(|a, b| {
        let ord = match cfg.sort_by.as_str() {
            "tasks" => a.tasks_total.cmp(&b.tasks_total),
            key => a
                .property(key)
                .to_lowercase()
                .cmp(&b.property(key).to_lowercase()),
        };
        let ord = if cfg.sort_desc { ord.reverse() } else { ord };
        ord.then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });

    let total_tasks: usize = rows.iter().map(|r| r.tasks_total).sum();
    let done_tasks: usize = rows.iter().map(|r| r.tasks_done).sum();

    let rows_json: Vec<Value> = rows
        .iter()
        .map(|row| {
            let cells: Vec<Value> = columns
                .iter()
                .map(|col| {
                    json!({
                        "key": col,
                        "value": row.property(col),
                    })
                })
                .collect();
            let tasks_label = if row.tasks_total > 0 {
                format!("{}/{}", row.tasks_done, row.tasks_total)
            } else {
                String::new()
            };
            json!({
                "document": row.document,
                "title": row.title,
                "path": row.path,
                "tags": row.tags,
                "cells": cells,
                "tasks": tasks_label,
            })
        })
        .collect();

    // Build Kanban groups by `cfg.group_by` property (or "(Unset)").
    let mut grouped: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for (row, row_json) in rows.iter().zip(rows_json.iter()) {
        let bucket = row.property(&cfg.group_by).trim();
        let key = if bucket.is_empty() {
            "Unset".to_owned()
        } else {
            bucket.to_owned()
        };
        grouped.entry(key).or_default().push(row_json.clone());
    }
    let groups_json: Vec<Value> = grouped
        .into_iter()
        .map(|(name, items)| {
            json!({
                "name": name,
                "count": items.len(),
                "items": items,
            })
        })
        .collect();

    let tags_json: Vec<Value> = all_tags
        .into_iter()
        .map(|tag| {
            json!({
                "name": tag,
                "selected": cfg.tag.eq_ignore_ascii_case(&tag),
            })
        })
        .collect();

    json!({
        "view": cfg.view,
        "search": cfg.search,
        "tag": cfg.tag,
        "sort_by": cfg.sort_by,
        "sort_desc": cfg.sort_desc,
        "group_by": cfg.group_by,
        "columns": columns,
        "rows": rows_json,
        "groups": groups_json,
        "tags": tags_json,
        "count": rows.len(),
        "total_count": all_rows.len(),
        "tasks_summary": if total_tasks > 0 { format!("{done_tasks}/{total_tasks}") } else { String::new() },
        "needs_grant": needs_grant,
        "message": status_message.unwrap_or(""),
    })
}

fn format_value(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(format_value)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        Value::Object(_) => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trips_through_markdown_json() {
        let cfg = BaseConfig {
            view: "kanban".to_owned(),
            search: "alpha".to_owned(),
            tag: "project".to_owned(),
            folder: "Work".to_owned(),
            sort_by: "priority".to_owned(),
            sort_desc: true,
            group_by: "status".to_owned(),
            columns: vec!["status".to_owned(), "priority".to_owned()],
        };
        let doc = cfg.to_document();
        assert_eq!(BaseConfig::from_document(&doc), cfg);
    }

    #[test]
    fn filters_sorts_and_groups_workspace_rows() {
        let rows = vec![
            DocRow::from_query_item(&json!({
                "document": "d1",
                "title": "Beta",
                "path": "Projects/Beta",
                "tags": ["work"],
                "front_matter": { "status": "In Progress", "priority": "2" },
                "tasks": [{ "text": "a", "done": true }, { "text": "b", "done": false }]
            }))
            .unwrap(),
            DocRow::from_query_item(&json!({
                "document": "d2",
                "title": "Alpha",
                "path": "Projects/Alpha",
                "tags": ["work", "urgent"],
                "front_matter": { "status": "Done", "priority": "1" },
                "tasks": [{ "text": "c", "done": true }]
            }))
            .unwrap(),
        ];

        let cfg = BaseConfig {
            view: "table".to_owned(),
            tag: "work".to_owned(),
            sort_by: "title".to_owned(),
            ..BaseConfig::default()
        };
        let data = build_view_data(&cfg, &rows, false, None);
        assert_eq!(data["count"], 2);
        assert_eq!(data["rows"][0]["title"], "Alpha");
        assert_eq!(data["rows"][1]["title"], "Beta");
        assert_eq!(data["tasks_summary"], "2/3");
        assert_eq!(data["groups"].as_array().unwrap().len(), 2);
    }
}
