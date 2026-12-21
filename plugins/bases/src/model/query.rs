//! Workspace document row normalization, filtering, sorting, and column summaries.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use serde_json::Value;

use super::schema::{BaseView, FilterGroup, FilterRule, parse_date_key};

/// Formats a Unix epoch timestamp (milliseconds or seconds) concisely as `YYYY-MM-DD`.
pub fn format_epoch_date(raw: u64) -> String {
    if raw == 0 {
        return String::new();
    }
    let secs = if raw >= 100_000_000_000 {
        raw / 1000
    } else {
        raw
    };
    let days = (secs / 86_400) as i64;
    let (y, m, d) = refmd_sdk::civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Checks whether `raw` is a safe CSS hex color (`#RGB`, `#RRGGBB`, or `#RRGGBBAA`).
pub fn is_hex_color(raw: &str) -> bool {
    let Some(hex) = raw.trim().strip_prefix('#') else {
        return false;
    };
    matches!(hex.len(), 3 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A normalized workspace document row returned from `documents.query`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocRow {
    pub document: String,
    pub parent: Option<String>,
    pub title: String,
    pub path: String,
    pub folder: String,
    pub doc_type: String,
    pub modified_ms: u64,
    pub modified: String,
    pub tags: Vec<String>,
    pub properties: BTreeMap<String, String>,
    pub array_properties: BTreeMap<String, Vec<String>>,
    /// Resolved `data:image/...` URIs for relative attachment cover images.
    pub resolved_covers: BTreeMap<String, String>,
    pub tasks_done: usize,
    pub tasks_total: usize,
}

impl DocRow {
    pub fn from_query_item(item: &Value) -> Option<Self> {
        Self::from_query_item_in(item, "en")
    }

    pub fn from_query_item_in(item: &Value, language: &str) -> Option<Self> {
        let document = item["document"].as_str()?.to_owned();
        let parent = item["parent"].as_str().map(str::to_owned);
        let title = item["title"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| crate::locale::t(language, "untitled_note"));
        let path = item["path"].as_str().unwrap_or(&title).to_owned();
        let folder = path
            .rsplit_once('/')
            .map(|(dir, _)| dir.to_owned())
            .unwrap_or_default();
        let doc_type = item["type"].as_str().unwrap_or("markdown").to_owned();

        let (modified_ms, modified) = match &item["modified"] {
            Value::Number(n) => {
                let raw = n.as_u64().unwrap_or(0);
                (raw, format_epoch_date(raw))
            }
            Value::String(s) if !s.trim().is_empty() => {
                let trimmed = s.trim();
                if let Ok(raw) = trimmed.parse::<u64>() {
                    (raw, format_epoch_date(raw))
                } else {
                    (0, trimmed.chars().take(10).collect())
                }
            }
            _ => (0, String::new()),
        };

        let tags: Vec<String> = item["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|t| t.trim_start_matches('#').to_owned())
            .filter(|t| !t.is_empty())
            .collect();

        let mut properties = BTreeMap::new();
        let mut array_properties = BTreeMap::new();
        if let Some(obj) = item["front_matter"].as_object() {
            for (k, v) in obj {
                if k.eq_ignore_ascii_case("tags") {
                    continue;
                }
                if let Value::Array(items) = v {
                    let list: Vec<String> = items
                        .iter()
                        .map(format_value)
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .collect();
                    if !list.is_empty() {
                        properties.insert(k.clone(), list.join(", "));
                        array_properties.insert(k.clone(), list);
                    }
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
            parent,
            title,
            path,
            folder,
            doc_type,
            modified_ms,
            modified,
            tags,
            properties,
            array_properties,
            resolved_covers: BTreeMap::new(),
            tasks_done,
            tasks_total,
        })
    }

    pub fn property(&self, key: &str) -> &str {
        match key {
            "title" => &self.title,
            "path" => &self.path,
            "folder" => &self.folder,
            "modified" => &self.modified,
            other => self.properties.get(other).map(String::as_str).unwrap_or(""),
        }
    }

    pub fn display_value(&self, key: &str) -> String {
        match key {
            "tags" => self.tags.join(", "),
            "tasks" => {
                if self.tasks_total > 0 {
                    format!("{}/{}", self.tasks_done, self.tasks_total)
                } else {
                    String::new()
                }
            }
            other => self.property(other).to_owned(),
        }
    }

    pub fn array_items(&self, key: &str) -> Option<Vec<String>> {
        if key == "tags" {
            if self.tags.is_empty() {
                None
            } else {
                Some(self.tags.iter().map(|t| format!("#{t}")).collect())
            }
        } else {
            self.array_properties.get(key).cloned()
        }
    }

    pub fn matches(&self, view: &BaseView) -> bool {
        if !view.tag.is_empty() && !self.tags.iter().any(|t| t.eq_ignore_ascii_case(&view.tag)) {
            return false;
        }
        if !view.folder.is_empty() {
            let folder_lc = view.folder.trim().to_lowercase();
            let matches_folder = self.folder.to_lowercase() == folder_lc
                || self
                    .folder
                    .to_lowercase()
                    .starts_with(&format!("{folder_lc}/"))
                || self
                    .path
                    .to_lowercase()
                    .starts_with(&format!("{folder_lc}/"));
            if !matches_folder {
                return false;
            }
        }
        if !view.filters.is_empty() || !view.filter_groups.is_empty() {
            let eval = |rule: &FilterRule| {
                let actual = self.display_value(&rule.field);
                rule.op.matches(&actual, &rule.value)
            };
            let eval_group = |group: &FilterGroup| {
                if group.rules.is_empty() {
                    true
                } else if group.mode == "or" {
                    group.rules.iter().any(eval)
                } else {
                    group.rules.iter().all(eval)
                }
            };
            let ok = if view.filter_mode == "or" {
                view.filters.iter().any(eval) || view.filter_groups.iter().any(eval_group)
            } else {
                view.filters.iter().all(eval) && view.filter_groups.iter().all(eval_group)
            };
            if !ok {
                return false;
            }
        }
        let q = view.search.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        self.title.to_lowercase().contains(&q)
            || self.path.to_lowercase().contains(&q)
            || self.modified.to_lowercase().contains(&q)
            || self.tags.iter().any(|t| t.to_lowercase().contains(&q))
            || self
                .properties
                .values()
                .any(|v| v.to_lowercase().contains(&q))
    }
}

pub(super) fn compare_rows_by(a: &DocRow, b: &DocRow, key: &str) -> Ordering {
    match key {
        "tasks" => a
            .tasks_total
            .cmp(&b.tasks_total)
            .then_with(|| a.tasks_done.cmp(&b.tasks_done)),
        "modified" => a
            .modified_ms
            .cmp(&b.modified_ms)
            .then_with(|| a.modified.cmp(&b.modified)),
        "tags" => a
            .tags
            .join(", ")
            .to_lowercase()
            .cmp(&b.tags.join(", ").to_lowercase()),
        _ => {
            let va = a.property(key).trim();
            let vb = b.property(key).trim();
            match (va.parse::<f64>(), vb.parse::<f64>()) {
                (Ok(na), Ok(nb)) if na.is_finite() && nb.is_finite() => na.total_cmp(&nb),
                _ => match (parse_date_key(va), parse_date_key(vb)) {
                    (Some(da), Some(db)) => da.cmp(&db),
                    _ => va.to_lowercase().cmp(&vb.to_lowercase()),
                },
            }
        }
    }
}

fn format_number(n: f64) -> String {
    if n.fract().abs() < 1e-9 {
        format!("{}", n.round() as i64)
    } else {
        format!("{n:.1}")
    }
}

pub(super) fn compute_column_summary(rows: &[&DocRow], col: &str, mode: Option<&str>) -> String {
    let values: Vec<String> = rows
        .iter()
        .map(|r| r.display_value(col).trim().to_owned())
        .filter(|v| !v.is_empty())
        .collect();
    let nums: Vec<f64> = values
        .iter()
        .filter_map(|v| v.parse::<f64>().ok().filter(|n| n.is_finite()))
        .collect();
    match mode {
        Some("none") => String::new(),
        Some("count") => format!("{}", rows.len()),
        Some("filled") => format!("{}", values.len()),
        Some("empty") => format!("{}", rows.len().saturating_sub(values.len())),
        Some("sum") => {
            if nums.is_empty() {
                String::new()
            } else {
                format!("Σ {}", format_number(nums.iter().sum()))
            }
        }
        Some("avg") => {
            if nums.is_empty() {
                String::new()
            } else {
                let sum: f64 = nums.iter().sum();
                format!("μ {:.1}", sum / nums.len() as f64)
            }
        }
        Some("min") => nums
            .iter()
            .copied()
            .reduce(f64::min)
            .map(|m| format!("min {}", format_number(m)))
            .unwrap_or_default(),
        Some("max") => nums
            .iter()
            .copied()
            .reduce(f64::max)
            .map(|m| format!("max {}", format_number(m)))
            .unwrap_or_default(),
        _ => {
            if !values.is_empty() && nums.len() == values.len() {
                let sum: f64 = nums.iter().sum();
                let avg = sum / (nums.len() as f64);
                format!("Σ {} · μ {:.1}", format_number(sum), avg)
            } else if !values.is_empty() {
                format!("{}/{}", values.len(), rows.len())
            } else {
                String::new()
            }
        }
    }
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
