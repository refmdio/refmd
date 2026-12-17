//! Data model, multi-view configuration persistence, filter builder, multi-rule
//! sorting, property selection, summaries, Cards/List settings, and Kanban
//! grouping for the official Bases (`org.refmd.bases`) plugin.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Built-in file properties selectable as columns alongside frontmatter keys.
pub const BUILTIN_COLUMN_PROPS: &[&str] = &["folder", "path", "tags", "tasks", "modified"];

/// Whether `key` is a computed/built-in file property (read-only for inline edit).
pub fn is_builtin_property(key: &str) -> bool {
    matches!(
        key,
        "title" | "folder" | "path" | "tags" | "tasks" | "modified"
    )
}

/// Returns a localized display label for built-in properties, or the raw key
/// for user frontmatter properties.
pub fn property_label(key: &str, language: &str) -> String {
    match key {
        "title" | "folder" | "path" | "tags" | "tasks" | "modified" => {
            crate::locale::t(language, key)
        }
        other => other.to_owned(),
    }
}

/// Returns the Lucide icon name for a layout identifier.
pub fn layout_icon_name(layout: &str) -> &'static str {
    match layout {
        "cards" => "layout-grid",
        "list" => "list",
        "kanban" => "square-kanban",
        _ => "table",
    }
}

/// Comparison operator for a structured filter rule.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterOp {
    #[default]
    Contains,
    Equals,
    NotEquals,
    IsEmpty,
    IsNotEmpty,
    GreaterThan,
    LessThan,
}

impl FilterOp {
    pub fn parse(raw: &str) -> Self {
        match raw {
            "equals" => Self::Equals,
            "not_equals" => Self::NotEquals,
            "is_empty" => Self::IsEmpty,
            "is_not_empty" => Self::IsNotEmpty,
            "greater_than" => Self::GreaterThan,
            "less_than" => Self::LessThan,
            _ => Self::Contains,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Contains => "contains",
            Self::Equals => "equals",
            Self::NotEquals => "not_equals",
            Self::IsEmpty => "is_empty",
            Self::IsNotEmpty => "is_not_empty",
            Self::GreaterThan => "greater_than",
            Self::LessThan => "less_than",
        }
    }

    pub fn locale_key(self) -> &'static str {
        match self {
            Self::Contains => "op_contains",
            Self::Equals => "op_equals",
            Self::NotEquals => "op_not_equals",
            Self::IsEmpty => "op_is_empty",
            Self::IsNotEmpty => "op_is_not_empty",
            Self::GreaterThan => "op_gt",
            Self::LessThan => "op_lt",
        }
    }

    pub fn needs_value(self) -> bool {
        !matches!(self, Self::IsEmpty | Self::IsNotEmpty)
    }

    pub fn matches(self, actual: &str, expected: &str) -> bool {
        let a = actual.trim();
        let e = expected.trim();
        match self {
            Self::Contains => a.to_lowercase().contains(&e.to_lowercase()),
            Self::Equals => match (parse_date_key(a), parse_date_key(e)) {
                (Some(da), Some(de)) => da == de,
                _ => a.eq_ignore_ascii_case(e),
            },
            Self::NotEquals => match (parse_date_key(a), parse_date_key(e)) {
                (Some(da), Some(de)) => da != de,
                _ => !a.eq_ignore_ascii_case(e),
            },
            Self::IsEmpty => a.is_empty(),
            Self::IsNotEmpty => !a.is_empty(),
            Self::GreaterThan => match (a.parse::<f64>(), e.parse::<f64>()) {
                (Ok(x), Ok(y)) => x > y,
                _ => match (parse_date_key(a), parse_date_key(e)) {
                    (Some(da), Some(de)) => da > de,
                    _ => a > e,
                },
            },
            Self::LessThan => match (a.parse::<f64>(), e.parse::<f64>()) {
                (Ok(x), Ok(y)) => x < y,
                _ => match (parse_date_key(a), parse_date_key(e)) {
                    (Some(da), Some(de)) => da < de,
                    _ => a < e,
                },
            },
        }
    }
}

/// Parses ISO-8601 dates (`YYYY-MM-DD`, `YYYY/MM/DD`, or `YYYY-MM-DDTHH:MM:SS...`)
/// into a lexicographically comparable tuple for date-aware filtering & sorting.
pub fn parse_date_key(raw: &str) -> Option<(i32, u32, u32, u32, u32, u32)> {
    let s = raw.trim();
    if s.len() < 10 {
        return None;
    }
    let b = s.as_bytes();
    let sep = b[4];
    if !matches!(sep, b'-' | b'/') || b[7] != sep {
        return None;
    }
    let year: i32 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let rest = &s[10..];
    if rest.is_empty() {
        return Some((year, month, day, 0, 0, 0));
    }
    if let Some(time) = rest.strip_prefix('T').or_else(|| rest.strip_prefix(' '))
        && time.len() >= 5
        && time.as_bytes()[2] == b':'
    {
        let hour: u32 = time[0..2].parse().ok()?;
        let min: u32 = time[3..5].parse().ok()?;
        let sec: u32 = if time.len() >= 8 && time.as_bytes()[5] == b':' {
            time[6..8].parse().unwrap_or(0)
        } else {
            0
        };
        if hour <= 23 && min <= 59 && sec <= 60 {
            return Some((year, month, day, hour, min, sec));
        }
    }
    Some((year, month, day, 0, 0, 0))
}

/// A nested filter group combining its inner rules with `"and"` or `"or"`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterGroup {
    pub mode: String,
    pub rules: Vec<FilterRule>,
}

impl Default for FilterGroup {
    fn default() -> Self {
        Self {
            mode: "and".to_owned(),
            rules: Vec::new(),
        }
    }
}

/// One structured filter rule in a Base view.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterRule {
    pub field: String,
    pub op: FilterOp,
    pub value: String,
}

impl Default for FilterRule {
    fn default() -> Self {
        Self {
            field: "status".to_owned(),
            op: FilterOp::Contains,
            value: String::new(),
        }
    }
}

/// One sort rule in a Base view's multi-rule sort chain.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SortRule {
    pub field: String,
    pub desc: bool,
}

impl Default for SortRule {
    fn default() -> Self {
        Self {
            field: "title".to_owned(),
            desc: false,
        }
    }
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn default_row_height() -> String {
    "medium".to_owned()
}

fn is_default_row_height(v: &str) -> bool {
    v == "medium"
}

fn default_card_size() -> String {
    "md".to_owned()
}

fn is_default_card_size(v: &str) -> bool {
    v == "md"
}

fn default_card_image_fit() -> String {
    "cover".to_owned()
}

fn is_default_card_image_fit(v: &str) -> bool {
    v == "cover"
}

fn default_card_image_ratio() -> String {
    "16/9".to_owned()
}

fn is_default_card_image_ratio(v: &str) -> bool {
    v == "16/9"
}

fn default_list_markers() -> String {
    "bullet".to_owned()
}

fn is_default_list_markers(v: &str) -> bool {
    v == "bullet"
}

fn default_list_separator() -> String {
    " · ".to_owned()
}

fn is_default_list_separator(v: &str) -> bool {
    v == " · "
}

/// Valid summary mode identifiers for per-column table footers.
pub fn is_valid_summary_mode(mode: &str) -> bool {
    matches!(
        mode,
        "none" | "count" | "filled" | "empty" | "sum" | "avg" | "min" | "max"
    )
}

/// One saved named view inside a Base document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BaseView {
    pub name: String,
    /// Active layout: `"table"`, `"cards"`, `"list"`, or `"kanban"`.
    pub layout: String,
    /// Optional search query matching title, path, tags, or property values.
    pub search: String,
    /// Optional tag filter (without `#`).
    pub tag: String,
    /// Optional folder prefix filter.
    pub folder: String,
    /// `"and"` or `"or"` combinator for `filters`.
    pub filter_mode: String,
    /// Structured property filter rules.
    pub filters: Vec<FilterRule>,
    /// Optional nested filter groups combined with `filter_mode` alongside `filters`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filter_groups: Vec<FilterGroup>,
    /// Legacy primary sort field (kept synchronized with `sorts[0]` for compatibility).
    pub sort_by: String,
    /// Legacy primary sort direction (kept synchronized with `sorts[0]`).
    pub sort_desc: bool,
    /// Ordered multi-rule sort chain.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sorts: Vec<SortRule>,
    /// Property key used to group Kanban columns (defaults to `"status"`).
    pub group_by: String,
    /// Whether discovered Kanban lanes are sorted descending.
    #[serde(default, skip_serializing_if = "is_false")]
    pub group_desc: bool,
    /// Optional user-defined Kanban lanes kept visible even when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_lanes: Vec<String>,
    /// Explicit properties/columns to display; empty means auto-detect top properties.
    pub columns: Vec<String>,
    /// Optional maximum number of rows shown after sorting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Table row density: `"short"`, `"medium"`, or `"tall"`.
    #[serde(
        default = "default_row_height",
        skip_serializing_if = "is_default_row_height"
    )]
    pub row_height: String,
    /// Per-column table footer summary mode (`none|count|filled|empty|sum|avg|min|max`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub summaries: BTreeMap<String, String>,
    /// Card grid size: `"sm"`, `"md"`, or `"lg"`.
    #[serde(
        default = "default_card_size",
        skip_serializing_if = "is_default_card_size"
    )]
    pub card_size: String,
    /// Optional property name supplying a card cover image URL or HEX color swatch.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub card_image_prop: String,
    /// Card image fit mode: `"cover"` or `"contain"`.
    #[serde(
        default = "default_card_image_fit",
        skip_serializing_if = "is_default_card_image_fit"
    )]
    pub card_image_fit: String,
    /// Card cover aspect ratio: `"16/9"`, `"4/3"`, `"1/1"`, or `"3/2"`.
    #[serde(
        default = "default_card_image_ratio",
        skip_serializing_if = "is_default_card_image_ratio"
    )]
    pub card_image_ratio: String,
    /// List view marker style: `"bullet"`, `"number"`, or `"none"`.
    #[serde(
        default = "default_list_markers",
        skip_serializing_if = "is_default_list_markers"
    )]
    pub list_markers: String,
    /// Whether List view renders properties indented beneath each item title.
    #[serde(default, skip_serializing_if = "is_false")]
    pub list_indent_properties: bool,
    /// Separator between inline properties in List view.
    #[serde(
        default = "default_list_separator",
        skip_serializing_if = "is_default_list_separator"
    )]
    pub list_separator: String,
}

impl Default for BaseView {
    fn default() -> Self {
        Self {
            name: "Table".to_owned(),
            layout: "table".to_owned(),
            search: String::new(),
            tag: String::new(),
            folder: String::new(),
            filter_mode: "and".to_owned(),
            filters: Vec::new(),
            filter_groups: Vec::new(),
            sort_by: "title".to_owned(),
            sort_desc: false,
            sorts: Vec::new(),
            group_by: "status".to_owned(),
            group_desc: false,
            custom_lanes: Vec::new(),
            columns: Vec::new(),
            limit: None,
            row_height: default_row_height(),
            summaries: BTreeMap::new(),
            card_size: default_card_size(),
            card_image_prop: String::new(),
            card_image_fit: default_card_image_fit(),
            card_image_ratio: default_card_image_ratio(),
            list_markers: default_list_markers(),
            list_indent_properties: false,
            list_separator: default_list_separator(),
        }
    }
}

impl BaseView {
    pub fn normalized(mut self) -> Self {
        if !matches!(self.layout.as_str(), "table" | "cards" | "list" | "kanban") {
            self.layout = "table".to_owned();
        }
        if self.name.trim().is_empty() {
            self.name = match self.layout.as_str() {
                "cards" => "Cards",
                "list" => "List",
                "kanban" => "Kanban",
                _ => "Table",
            }
            .to_owned();
        }
        if !matches!(self.filter_mode.as_str(), "and" | "or") {
            self.filter_mode = "and".to_owned();
        }
        self.sorts.retain(|r| !r.field.trim().is_empty());
        if self.sorts.is_empty() {
            let legacy = self.sort_by.trim();
            if (!legacy.is_empty() && legacy != "title") || self.sort_desc {
                let field = if legacy.is_empty() { "title" } else { legacy };
                self.sorts.push(SortRule {
                    field: field.to_owned(),
                    desc: self.sort_desc,
                });
            }
        }
        if let Some(first) = self.sorts.first() {
            self.sort_by = first.field.clone();
            self.sort_desc = first.desc;
        } else {
            self.sort_by = "title".to_owned();
            self.sort_desc = false;
        }
        if self.group_by.trim().is_empty() {
            self.group_by = "status".to_owned();
        }
        if self.limit == Some(0) {
            self.limit = None;
        }
        if !matches!(self.row_height.as_str(), "short" | "medium" | "tall") {
            self.row_height = default_row_height();
        }
        self.summaries
            .retain(|k, v| !k.trim().is_empty() && is_valid_summary_mode(v));
        if !matches!(self.card_size.as_str(), "sm" | "md" | "lg") {
            self.card_size = default_card_size();
        }
        if !matches!(self.card_image_fit.as_str(), "cover" | "contain") {
            self.card_image_fit = default_card_image_fit();
        }
        if !matches!(
            self.card_image_ratio.as_str(),
            "16/9" | "4/3" | "1/1" | "3/2"
        ) {
            self.card_image_ratio = default_card_image_ratio();
        }
        if !matches!(self.list_markers.as_str(), "bullet" | "number" | "none") {
            self.list_markers = default_list_markers();
        }
        if self.list_separator.is_empty() {
            self.list_separator = default_list_separator();
        }
        self
    }

    /// Synchronizes legacy `sort_by`/`sort_desc` with `sorts`.
    pub fn sync_legacy_sort(&mut self) {
        if let Some(first) = self.sorts.first() {
            self.sort_by = first.field.clone();
            self.sort_desc = first.desc;
        } else {
            self.sort_by = "title".to_owned();
            self.sort_desc = false;
        }
    }
}

/// Persisted configuration stored inside a Base document's text.
/// Supports seamless migration from legacy single-view v1 JSON configs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BaseConfig {
    pub version: u32,
    pub active_view: usize,
    pub views: Vec<BaseView>,
}

/// Legacy v1 single-view schema for backward-compatible parsing.
#[derive(Deserialize)]
#[serde(default)]
struct LegacyV1Config {
    view: String,
    search: String,
    tag: String,
    folder: String,
    sort_by: String,
    sort_desc: bool,
    group_by: String,
    columns: Vec<String>,
}

impl Default for LegacyV1Config {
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

impl Default for BaseConfig {
    fn default() -> Self {
        Self {
            version: 2,
            active_view: 0,
            views: vec![BaseView::default()],
        }
    }
}

impl BaseConfig {
    /// Parses a Base configuration from the document text (accepts raw JSON or
    /// a fenced ```json block, v1 or v2). Falls back to defaults on invalid text.
    pub fn from_document(text: &str) -> Self {
        if let Some(raw) = refmd_plugin_sdk::parse_fenced_json::<Value>(text) {
            if raw.get("views").and_then(Value::as_array).is_some()
                && let Ok(cfg) = serde_json::from_value::<Self>(raw.clone())
            {
                return cfg.normalized();
            }
            if let Ok(v1) = serde_json::from_value::<LegacyV1Config>(raw) {
                let view = BaseView {
                    name: match v1.view.as_str() {
                        "cards" => "Cards",
                        "list" => "List",
                        "kanban" => "Kanban",
                        _ => "Table",
                    }
                    .to_owned(),
                    layout: v1.view,
                    search: v1.search,
                    tag: v1.tag,
                    folder: v1.folder,
                    sort_by: v1.sort_by,
                    sort_desc: v1.sort_desc,
                    group_by: v1.group_by,
                    columns: v1.columns,
                    ..BaseView::default()
                }
                .normalized();
                return Self {
                    version: 2,
                    active_view: 0,
                    views: vec![view],
                };
            }
        }
        Self::default()
    }

    pub fn to_document(&self) -> String {
        refmd_plugin_sdk::format_fenced_json(&self.clone().normalized())
    }

    pub fn normalized(mut self) -> Self {
        self.version = 2;
        if self.views.is_empty() {
            self.views.push(BaseView::default());
        } else {
            self.views = self.views.into_iter().map(BaseView::normalized).collect();
        }
        if self.active_view >= self.views.len() {
            self.active_view = 0;
        }
        self
    }

    pub fn active(&self) -> &BaseView {
        self.views
            .get(self.active_view)
            .unwrap_or_else(|| &self.views[0])
    }

    pub fn active_mut(&mut self) -> &mut BaseView {
        if self.views.is_empty() {
            self.views.push(BaseView::default());
        }
        if self.active_view >= self.views.len() {
            self.active_view = 0;
        }
        &mut self.views[self.active_view]
    }
}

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
    let (y, m, d) = refmd_plugin_sdk::civil_from_days(days);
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

/// Ephemeral UI state for a Bases view (popovers, inline cell editing, drafts).
#[derive(Clone, Debug, Default)]
pub struct UiState {
    pub show_views: bool,
    pub show_results: bool,
    pub show_sort: bool,
    pub show_group: bool,
    pub show_filters: bool,
    pub show_columns: bool,
    pub show_search: bool,
    pub renaming_view: bool,
    pub rename_view_draft: String,
    pub confirm_delete_view: bool,
    pub adding_lane: bool,
    pub draft_lane_name: String,
    pub renaming_lane: Option<usize>,
    pub rename_lane_draft: String,
    pub prop_search: String,
    pub draft_filter_field_select: String,
    pub draft_filter_field: String,
    pub draft_filter_op: String,
    pub draft_filter_value: String,
    pub draft_column: String,
    pub editing_cell: Option<(String, String)>,
    pub edit_cell_value: String,
    pub notice: Option<String>,
    pub embedded: bool,
}

impl UiState {
    pub fn close_popovers(&mut self) {
        self.show_views = false;
        self.show_results = false;
        self.show_sort = false;
        self.show_group = false;
        self.show_filters = false;
        self.show_columns = false;
        self.renaming_view = false;
        self.confirm_delete_view = false;
        self.prop_search.clear();
    }
}

/// Snapshot of computed indices for safe ID mapping back to domain names.
#[derive(Clone, Debug, Default)]
pub struct ComputedIndex {
    pub frontmatter_properties: Vec<String>,
    pub all_properties: Vec<String>,
    pub columns: Vec<String>,
    pub row_docs: Vec<String>,
    /// `None` represents the unset lane sentinel (clears the group property).
    pub lanes: Vec<Option<String>>,
}

fn compare_rows_by(a: &DocRow, b: &DocRow, key: &str) -> Ordering {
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

fn compute_column_summary(rows: &[&DocRow], col: &str, mode: Option<&str>) -> String {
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

/// Computes the view template data and index mappings.
pub fn build_view_data(
    cfg: &BaseConfig,
    all_rows: &[DocRow],
    ui: &UiState,
    editable: bool,
    needs_grant: bool,
    language: &str,
) -> (Value, ComputedIndex) {
    let view = cfg.active();
    let effective_editable = editable && !ui.embedded;
    let mut all_tags = BTreeSet::new();
    let mut all_folders = BTreeSet::new();
    let mut prop_counts: BTreeMap<String, usize> = BTreeMap::new();
    for row in all_rows {
        for t in &row.tags {
            all_tags.insert(t.clone());
        }
        if !row.folder.is_empty() {
            all_folders.insert(row.folder.clone());
        }
        for k in row.properties.keys() {
            *prop_counts.entry(k.clone()).or_insert(0) += 1;
        }
    }
    if !view.tag.trim().is_empty() && !all_tags.contains(view.tag.trim()) {
        all_tags.insert(view.tag.trim().to_owned());
    }
    if !view.folder.trim().is_empty() && !all_folders.contains(view.folder.trim()) {
        all_folders.insert(view.folder.trim().to_owned());
    }

    let frontmatter_properties: Vec<String> = prop_counts.keys().cloned().collect();
    let mut all_properties: Vec<String> = frontmatter_properties.clone();
    for builtin in BUILTIN_COLUMN_PROPS {
        if !all_properties.iter().any(|p| p == builtin) {
            all_properties.push((*builtin).to_owned());
        }
    }
    for col in &view.columns {
        if !all_properties.iter().any(|p| p == col) {
            all_properties.push(col.clone());
        }
    }

    let columns: Vec<String> = if !view.columns.is_empty() {
        view.columns.clone()
    } else {
        let mut ranked: Vec<(String, usize)> = prop_counts.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.into_iter().take(4).map(|(k, _)| k).collect()
    };

    let mut rows: Vec<&DocRow> = all_rows.iter().filter(|r| r.matches(view)).collect();

    let default_sort = [SortRule {
        field: "title".to_owned(),
        desc: false,
    }];
    let active_sorts: &[SortRule] = if view.sorts.is_empty() {
        &default_sort
    } else {
        &view.sorts
    };

    rows.sort_by(|a, b| {
        for rule in active_sorts {
            let ord = compare_rows_by(a, b, &rule.field);
            let ord = if rule.desc { ord.reverse() } else { ord };
            if ord != Ordering::Equal {
                return ord;
            }
        }
        a.title.to_lowercase().cmp(&b.title.to_lowercase())
    });

    let matched_count = rows.len();
    if let Some(limit) = view.limit {
        rows.truncate(limit);
    }
    let is_limited = view.limit.is_some() && matched_count > rows.len();

    let total_tasks: usize = rows.iter().map(|r| r.tasks_total).sum();
    let done_tasks: usize = rows.iter().map(|r| r.tasks_done).sum();
    let row_docs: Vec<String> = rows.iter().map(|r| r.document.clone()).collect();

    let primary_sort = active_sorts.first();
    let sort_indicator_for = |field: &str| -> &'static str {
        if let Some(s) = primary_sort
            && s.field == field
        {
            if s.desc { " ▼" } else { " ▲" }
        } else {
            ""
        }
    };

    let column_summaries: Vec<Value> = columns
        .iter()
        .enumerate()
        .map(|(idx, col)| {
            let mode = view.summaries.get(col).map(String::as_str);
            let summary = compute_column_summary(&rows, col, mode);
            json!({
                "index": idx,
                "key": col,
                "mode": mode.unwrap_or("auto"),
                "summary": summary,
            })
        })
        .collect();

    let columns_json: Vec<Value> = columns
        .iter()
        .enumerate()
        .map(|(idx, col)| {
            json!({
                "index": idx,
                "name": col,
                "label": property_label(col, language),
                "sort_indicator": sort_indicator_for(col),
            })
        })
        .collect();

    let title_sort = sort_indicator_for("title");

    let rows_json: Vec<Value> = rows
        .iter()
        .enumerate()
        .map(|(row_idx, row)| {
            let mut cells = Vec::with_capacity(columns.len());
            let mut kanban_cells = Vec::new();
            let mut non_empty_cells = Vec::new();

            for (col_idx, col) in columns.iter().enumerate() {
                let val = row.display_value(col);
                let trimmed = val.trim();
                let is_bool = !is_builtin_property(col) && matches!(trimmed, "true" | "false");
                let items = row.array_items(col).unwrap_or_default();
                let is_list = !items.is_empty();
                let is_number = !is_bool
                    && !is_list
                    && !trimmed.is_empty()
                    && trimmed.parse::<f64>().is_ok_and(f64::is_finite);
                let cell_editable = effective_editable && !is_builtin_property(col);
                let editing = cell_editable
                    && ui
                        .editing_cell
                        .as_ref()
                        .is_some_and(|(d, k)| d == &row.document && k == col);
                let cell_json = json!({
                    "row_idx": row_idx,
                    "col_idx": col_idx,
                    "key": col,
                    "label": property_label(col, language),
                    "value": val,
                    "is_bool": is_bool,
                    "checked": trimmed == "true",
                    "is_list": is_list,
                    "items": items,
                    "is_number": is_number,
                    "editable": cell_editable,
                    "editing": editing,
                });
                if !trimmed.is_empty() {
                    non_empty_cells.push(cell_json.clone());
                    if col != &view.group_by {
                        kanban_cells.push(cell_json.clone());
                    }
                }
                cells.push(cell_json);
            }

            let (cover_kind, cover_value) = if !view.card_image_prop.is_empty() {
                if let Some(resolved) = row.resolved_covers.get(&view.card_image_prop) {
                    ("image", resolved.clone())
                } else {
                    let raw = row.property(&view.card_image_prop).trim();
                    if is_hex_color(raw) {
                        ("color", raw.to_owned())
                    } else if raw.len() > "data:image/".len()
                        && raw[.."data:image/".len()].eq_ignore_ascii_case("data:image/")
                    {
                        ("image", raw.to_owned())
                    } else {
                        ("", String::new())
                    }
                }
            } else {
                ("", String::new())
            };

            let tasks_label = if row.tasks_total > 0 {
                format!("{}/{}", row.tasks_done, row.tasks_total)
            } else {
                String::new()
            };

            json!({
                "row_idx": row_idx,
                "document": row.document,
                "title": row.title,
                "path": row.path,
                "folder": row.folder,
                "modified": row.modified,
                "tags": row.tags,
                "cells": cells,
                "non_empty_cells": non_empty_cells,
                "kanban_cells": kanban_cells,
                "cover_kind": cover_kind,
                "cover_value": cover_value,
                "tasks": tasks_label,
            })
        })
        .collect();

    // Build Kanban groups by `view.group_by` property.
    // Order: user-pinned `custom_lanes` first, then discovered non-empty buckets
    // (sorted asc or desc by `view.group_desc`), then the unset sentinel (`None`) last.
    let mut named_buckets: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut unset_items: Vec<Value> = Vec::new();
    for (row, row_json) in rows.iter().zip(rows_json.iter()) {
        let bucket = row.display_value(&view.group_by);
        let bucket = bucket.trim();
        if bucket.is_empty() {
            unset_items.push(row_json.clone());
        } else {
            named_buckets
                .entry(bucket.to_owned())
                .or_default()
                .push(row_json.clone());
        }
    }

    struct LaneSpec {
        raw: Option<String>,
        display: String,
        items: Vec<Value>,
        custom_idx: Option<usize>,
    }

    let mut ordered_lanes: Vec<LaneSpec> = Vec::new();
    let mut seen_custom: BTreeSet<String> = BTreeSet::new();
    let custom_total = view.custom_lanes.len();
    for (c_idx, lane) in view.custom_lanes.iter().enumerate() {
        let trimmed = lane.trim();
        if trimmed.is_empty() || !seen_custom.insert(trimmed.to_lowercase()) {
            continue;
        }
        let items = named_buckets.remove(trimmed).unwrap_or_default();
        ordered_lanes.push(LaneSpec {
            raw: Some(trimmed.to_owned()),
            display: trimmed.to_owned(),
            items,
            custom_idx: Some(c_idx),
        });
    }
    let mut discovered: Vec<(String, Vec<Value>)> = named_buckets.into_iter().collect();
    if view.group_desc {
        discovered.reverse();
    }
    for (name, items) in discovered {
        ordered_lanes.push(LaneSpec {
            raw: Some(name.clone()),
            display: name,
            items,
            custom_idx: None,
        });
    }
    if !unset_items.is_empty() {
        let unset_label = crate::locale::t(language, "unset");
        ordered_lanes.push(LaneSpec {
            raw: None,
            display: unset_label,
            items: unset_items,
            custom_idx: None,
        });
    }

    let lanes: Vec<Option<String>> = ordered_lanes.iter().map(|l| l.raw.clone()).collect();
    let groups_json: Vec<Value> = ordered_lanes
        .into_iter()
        .enumerate()
        .map(|(lane_idx, lane)| {
            let is_custom = lane.custom_idx.is_some();
            let c_idx = lane.custom_idx.unwrap_or(0);
            json!({
                "lane_idx": lane_idx,
                "name": lane.display,
                "count": lane.items.len(),
                "items": lane.items,
                "is_custom": is_custom,
                "custom_idx": c_idx,
                "renaming": effective_editable && is_custom && ui.renaming_lane == Some(c_idx),
                "can_move_left": is_custom && c_idx > 0,
                "can_move_right": is_custom && c_idx + 1 < custom_total,
            })
        })
        .collect();

    let tags_vec: Vec<String> = all_tags.into_iter().collect();
    let tags_json: Vec<Value> = tags_vec
        .iter()
        .enumerate()
        .map(|(idx, tag)| {
            json!({
                "index": idx,
                "name": tag,
                "selected": view.tag.eq_ignore_ascii_case(tag),
            })
        })
        .collect();

    let folders_vec: Vec<String> = all_folders.into_iter().collect();
    let folders_json: Vec<Value> = folders_vec
        .iter()
        .enumerate()
        .map(|(idx, folder)| {
            json!({
                "index": idx,
                "name": folder,
                "selected": view.folder.eq_ignore_ascii_case(folder),
            })
        })
        .collect();

    // Visible properties (ordered) and hidden properties for the Properties checklist,
    // optionally filtered by the ephemeral `ui.prop_search` query while preserving real indices.
    let prop_q = ui.prop_search.trim().to_lowercase();
    let prop_matches = |name: &str, label: &str| -> bool {
        prop_q.is_empty()
            || name.to_lowercase().contains(&prop_q)
            || label.to_lowercase().contains(&prop_q)
    };

    let visible_props: Vec<Value> = columns
        .iter()
        .enumerate()
        .filter_map(|(col_idx, col)| {
            let label = property_label(col, language);
            prop_matches(col, &label).then(|| {
                json!({
                    "col_idx": col_idx,
                    "name": col,
                    "label": label,
                    "is_first": col_idx == 0,
                    "is_last": col_idx + 1 == columns.len(),
                })
            })
        })
        .collect();

    let hidden_props: Vec<Value> = all_properties
        .iter()
        .enumerate()
        .filter(|(_, prop)| !columns.iter().any(|c| c == *prop))
        .filter_map(|(prop_idx, prop)| {
            let label = property_label(prop, language);
            prop_matches(prop, &label).then(|| {
                json!({
                    "prop_idx": prop_idx,
                    "name": prop,
                    "label": label,
                })
            })
        })
        .collect();

    // Field option lists for Sort, Filter, Group, and Card Image selectors.
    let mut sort_field_keys: Vec<String> = vec![
        "title".to_owned(),
        "modified".to_owned(),
        "folder".to_owned(),
        "path".to_owned(),
        "tasks".to_owned(),
        "tags".to_owned(),
    ];
    for p in &frontmatter_properties {
        if !sort_field_keys.iter().any(|k| k == p) {
            sort_field_keys.push(p.clone());
        }
    }
    for s in &view.sorts {
        if !sort_field_keys.iter().any(|k| k == &s.field) {
            sort_field_keys.push(s.field.clone());
        }
    }
    let sort_fields: Vec<Value> = sort_field_keys
        .iter()
        .map(|k| json!({ "value": k, "label": property_label(k, language) }))
        .collect();

    let sorts_json: Vec<Value> = view
        .sorts
        .iter()
        .enumerate()
        .map(|(idx, s)| {
            json!({
                "index": idx,
                "field": s.field,
                "desc": s.desc,
            })
        })
        .collect();

    let mut filter_field_keys: Vec<String> = frontmatter_properties.clone();
    for builtin in ["title", "folder", "tags", "modified", "path", "tasks"] {
        if !filter_field_keys.iter().any(|k| k == builtin) {
            filter_field_keys.push(builtin.to_owned());
        }
    }
    let filter_fields: Vec<Value> = filter_field_keys
        .iter()
        .map(|k| json!({ "value": k, "label": property_label(k, language) }))
        .collect();

    let filters_json: Vec<Value> = view
        .filters
        .iter()
        .enumerate()
        .map(|(idx, f)| {
            let mut opts = filter_fields.clone();
            if !filter_field_keys.iter().any(|k| k == &f.field) {
                opts.insert(
                    0,
                    json!({ "value": f.field, "label": property_label(&f.field, language) }),
                );
            }
            json!({
                "index": idx,
                "field": f.field,
                "op_key": f.op.as_str(),
                "op": crate::locale::t(language, f.op.locale_key()),
                "needs_value": f.op.needs_value(),
                "value": f.value,
                "field_options": opts,
            })
        })
        .collect();

    let mut group_field_keys: Vec<String> = frontmatter_properties.clone();
    for candidate in [view.group_by.as_str(), "status", "folder"] {
        if !candidate.is_empty() && !group_field_keys.iter().any(|k| k == candidate) {
            group_field_keys.push(candidate.to_owned());
        }
    }
    let group_fields: Vec<Value> = group_field_keys
        .iter()
        .map(|k| json!({ "value": k, "label": property_label(k, language) }))
        .collect();

    let mut card_image_props: Vec<String> = frontmatter_properties.clone();
    if !view.card_image_prop.is_empty()
        && !card_image_props.iter().any(|k| k == &view.card_image_prop)
    {
        card_image_props.insert(0, view.card_image_prop.clone());
    }

    let views_json: Vec<Value> = cfg
        .views
        .iter()
        .enumerate()
        .map(|(idx, v)| {
            json!({
                "index": idx,
                "name": v.name,
                "layout": v.layout,
                "layout_icon": layout_icon_name(&v.layout),
                "active": idx == cfg.active_view,
            })
        })
        .collect();

    let layout_key = match view.layout.as_str() {
        "cards" => "cards",
        "list" => "list",
        "kanban" => "kanban",
        _ => "table",
    };
    let filter_mode_label = crate::locale::t(
        language,
        if view.filter_mode == "or" {
            "or"
        } else {
            "and"
        },
    );

    let draft_filter_field_select = if ui.draft_filter_field_select.is_empty() {
        filter_field_keys
            .first()
            .cloned()
            .unwrap_or_else(|| "title".to_owned())
    } else {
        ui.draft_filter_field_select.clone()
    };
    let draft_filter_op = if ui.draft_filter_op.is_empty() {
        "contains".to_owned()
    } else {
        ui.draft_filter_op.clone()
    };
    let draft_filter_needs_value = FilterOp::parse(&draft_filter_op).needs_value();

    let filter_count = view.filters.len()
        + usize::from(!view.folder.is_empty())
        + usize::from(!view.tag.is_empty());

    let card_image_ratio_slug = view.card_image_ratio.replace('/', "-");

    let kanban_draggable = effective_editable && !is_builtin_property(&view.group_by);

    let mut data = Map::new();
    data.insert("editable".into(), json!(effective_editable));
    data.insert("kanban_draggable".into(), json!(kanban_draggable));
    data.insert("embedded".into(), json!(ui.embedded));
    data.insert("views".into(), json!(views_json));
    data.insert("can_delete_view".into(), json!(cfg.views.len() > 1));
    data.insert("view".into(), json!(view.layout));
    data.insert(
        "layout_label".into(),
        json!(crate::locale::t(language, layout_key)),
    );
    data.insert("layout_icon".into(), json!(layout_icon_name(&view.layout)));
    data.insert("view_name".into(), json!(view.name));
    data.insert("search".into(), json!(view.search));
    data.insert(
        "show_search".into(),
        json!((ui.show_search || !view.search.is_empty()) && !ui.embedded),
    );
    data.insert("tag".into(), json!(view.tag));
    data.insert("folder".into(), json!(view.folder));
    data.insert("filter_mode".into(), json!(view.filter_mode));
    data.insert("filter_mode_label".into(), json!(filter_mode_label));
    data.insert("filters".into(), json!(filters_json));
    data.insert("filter_fields".into(), json!(filter_fields));
    data.insert("filter_count".into(), json!(filter_count));
    data.insert("sorts".into(), json!(sorts_json));
    data.insert("sort_fields".into(), json!(sort_fields));
    data.insert("sort_count".into(), json!(view.sorts.len()));
    data.insert("sort_by".into(), json!(view.sort_by));
    data.insert("sort_desc".into(), json!(view.sort_desc));
    data.insert("title_sort".into(), json!(title_sort));
    data.insert("group_by".into(), json!(view.group_by));
    data.insert(
        "group_by_label".into(),
        json!(property_label(&view.group_by, language)),
    );
    data.insert(
        "group_order".into(),
        json!(if view.group_desc { "desc" } else { "asc" }),
    );
    data.insert("group_fields".into(), json!(group_fields));
    data.insert("columns".into(), json!(columns_json));
    data.insert("column_summaries".into(), json!(column_summaries));
    data.insert("visible_props".into(), json!(visible_props));
    data.insert("hidden_props".into(), json!(hidden_props));
    data.insert("custom_columns".into(), json!(!view.columns.is_empty()));
    data.insert("rows".into(), json!(rows_json));
    data.insert("groups".into(), json!(groups_json));
    data.insert("tags".into(), json!(tags_json));
    data.insert("folders".into(), json!(folders_json));
    data.insert("count".into(), json!(rows.len()));
    data.insert("matched_count".into(), json!(matched_count));
    data.insert("total_count".into(), json!(all_rows.len()));
    data.insert("is_limited".into(), json!(is_limited));
    data.insert(
        "limit_value".into(),
        json!(view.limit.map(|n| n.to_string()).unwrap_or_default()),
    );
    data.insert("row_height".into(), json!(view.row_height));
    data.insert("card_size".into(), json!(view.card_size));
    data.insert("card_image_prop".into(), json!(view.card_image_prop));
    data.insert("card_image_props".into(), json!(card_image_props));
    data.insert("card_image_fit".into(), json!(view.card_image_fit));
    data.insert("card_image_ratio".into(), json!(view.card_image_ratio));
    data.insert("card_image_ratio_slug".into(), json!(card_image_ratio_slug));
    data.insert("list_markers".into(), json!(view.list_markers));
    data.insert(
        "list_indent_properties".into(),
        json!(view.list_indent_properties),
    );
    data.insert("list_separator".into(), json!(view.list_separator));
    data.insert(
        "tasks_summary".into(),
        json!(if total_tasks > 0 {
            format!("{done_tasks}/{total_tasks}")
        } else {
            String::new()
        }),
    );
    data.insert("needs_grant".into(), json!(needs_grant));
    data.insert("show_views".into(), json!(ui.show_views && !ui.embedded));
    data.insert(
        "show_results".into(),
        json!(ui.show_results && !ui.embedded),
    );
    data.insert("show_sort".into(), json!(ui.show_sort && !ui.embedded));
    data.insert(
        "show_group".into(),
        json!(ui.show_group && view.layout == "kanban" && !ui.embedded),
    );
    data.insert(
        "show_filters".into(),
        json!(ui.show_filters && !ui.embedded),
    );
    data.insert(
        "show_columns".into(),
        json!(ui.show_columns && !ui.embedded),
    );
    data.insert(
        "renaming_view".into(),
        json!(ui.renaming_view && effective_editable),
    );
    data.insert("rename_view_draft".into(), json!(ui.rename_view_draft));
    data.insert(
        "confirm_delete_view".into(),
        json!(ui.confirm_delete_view && effective_editable && cfg.views.len() > 1),
    );
    data.insert(
        "adding_lane".into(),
        json!(ui.adding_lane && effective_editable),
    );
    data.insert("draft_lane_name".into(), json!(ui.draft_lane_name));
    data.insert("rename_lane_draft".into(), json!(ui.rename_lane_draft));
    data.insert("prop_search".into(), json!(ui.prop_search));
    data.insert(
        "draft_filter_field_select".into(),
        json!(draft_filter_field_select),
    );
    data.insert("draft_filter_field".into(), json!(ui.draft_filter_field));
    data.insert("draft_filter_op".into(), json!(draft_filter_op));
    data.insert(
        "draft_filter_needs_value".into(),
        json!(draft_filter_needs_value),
    );
    data.insert("draft_filter_value".into(), json!(ui.draft_filter_value));
    data.insert("draft_column".into(), json!(ui.draft_column));
    data.insert("edit_cell_value".into(), json!(ui.edit_cell_value));
    data.insert("notice".into(), json!(ui.notice));

    let index = ComputedIndex {
        frontmatter_properties,
        all_properties,
        columns,
        row_docs,
        lanes,
    };

    (Value::Object(data), index)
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
    fn migrates_legacy_v1_and_round_trips_v2_multi_view() {
        let v1 = r#"```json
{"view":"kanban","search":"alpha","tag":"project","folder":"Work","sort_by":"priority","sort_desc":true,"group_by":"status","columns":["status","priority"]}
```"#;
        let cfg = BaseConfig::from_document(v1);
        assert_eq!(cfg.version, 2);
        assert_eq!(cfg.views.len(), 1);
        assert_eq!(cfg.active().layout, "kanban");
        assert_eq!(cfg.active().folder, "Work");
        assert_eq!(
            cfg.active().sorts,
            vec![SortRule {
                field: "priority".to_owned(),
                desc: true
            }]
        );

        let mut cfg2 = cfg;
        let mut summaries = BTreeMap::new();
        summaries.insert("points".to_owned(), "sum".to_owned());
        cfg2.views.push(BaseView {
            name: "Done Items".to_owned(),
            layout: "cards".to_owned(),
            filters: vec![FilterRule {
                field: "status".to_owned(),
                op: FilterOp::Equals,
                value: "Done".to_owned(),
            }],
            limit: Some(25),
            card_size: "lg".to_owned(),
            card_image_prop: "cover".to_owned(),
            card_image_fit: "contain".to_owned(),
            card_image_ratio: "4/3".to_owned(),
            summaries,
            ..BaseView::default()
        });
        cfg2.views.push(BaseView {
            name: "Reading List".to_owned(),
            layout: "list".to_owned(),
            list_markers: "number".to_owned(),
            list_indent_properties: true,
            ..BaseView::default()
        });
        let doc = cfg2.to_document();
        assert_eq!(BaseConfig::from_document(&doc), cfg2);
    }

    #[test]
    fn formats_epoch_dates_and_validates_hex_colors() {
        assert_eq!(format_epoch_date(0), "");
        assert_eq!(format_epoch_date(1_704_067_200_000), "2024-01-01");
        assert_eq!(format_epoch_date(1_709_164_800_000), "2024-02-29");
        assert_eq!(format_epoch_date(1_735_689_600), "2025-01-01");
        assert!(is_hex_color("#fff"));
        assert!(is_hex_color("#3b82f6"));
        assert!(is_hex_color("#3b82f6aa"));
        assert!(!is_hex_color("#12345"));
        assert!(!is_hex_color("https://example.com/a.png"));
        assert!(!is_hex_color("#gggggg"));
    }

    #[test]
    fn filters_multi_sorts_limits_summarizes_and_groups_workspace_rows() {
        let rows = vec![
            DocRow::from_query_item(&json!({
                "document": "d1",
                "title": "Beta",
                "path": "Projects/Beta",
                "modified": 1_704_153_600_000_u64,
                "tags": ["work"],
                "front_matter": { "status": "In Progress", "points": 8, "cover": "#3b82f6" },
                "tasks": [{ "text": "a", "done": true }, { "text": "b", "done": false }]
            }))
            .unwrap(),
            DocRow::from_query_item(&json!({
                "document": "d2",
                "title": "Alpha",
                "path": "Projects/Alpha",
                "modified": 1_704_067_200_000_u64,
                "tags": ["work", "urgent"],
                "front_matter": { "status": "Done", "points": 4, "cover": "data:image/png;base64,iVBORw0KGgo=" },
                "tasks": [{ "text": "c", "done": true }]
            }))
            .unwrap(),
            DocRow::from_query_item(&json!({
                "document": "d3",
                "title": "Personal",
                "path": "Notes/Personal",
                "modified": 1_704_240_000_000_u64,
                "tags": ["home"],
                "front_matter": { "status": "Done", "points": 2 }
            }))
            .unwrap(),
        ];

        let mut cfg = BaseConfig::default();
        cfg.active_mut().folder = "Projects".to_owned();
        cfg.active_mut().columns = vec![
            "status".to_owned(),
            "points".to_owned(),
            "modified".to_owned(),
        ];
        cfg.active_mut().card_image_prop = "cover".to_owned();
        cfg.active_mut().filters.push(FilterRule {
            field: "points".to_owned(),
            op: FilterOp::GreaterThan,
            value: "3".to_owned(),
        });

        let (data, idx) = build_view_data(&cfg, &rows, &UiState::default(), true, false, "en");
        assert_eq!(data["count"], 2);
        assert_eq!(data["matched_count"], 2);
        assert_eq!(data["rows"][0]["title"], "Alpha");
        assert_eq!(data["rows"][0]["modified"], "2024-01-01");
        assert_eq!(data["rows"][0]["cover_kind"], "image");
        assert_eq!(data["rows"][1]["title"], "Beta");
        assert_eq!(data["rows"][1]["cover_kind"], "color");
        assert_eq!(data["rows"][1]["cover_value"], "#3b82f6");
        assert_eq!(data["tasks_summary"], "2/3");
        assert_eq!(data["column_summaries"][1]["summary"], "Σ 12 · μ 6.0");
        assert_eq!(idx.lanes.len(), 2);
        // Built-in column `modified` is read-only; frontmatter column `points` is editable.
        assert_eq!(data["rows"][0]["cells"][1]["editable"], true);
        assert_eq!(data["rows"][0]["cells"][2]["editable"], false);
        assert_eq!(data["rows"][0]["cells"][1]["is_number"], true);

        // Per-column summary overrides and multi-rule sorting + limit.
        cfg.active_mut()
            .summaries
            .insert("points".to_owned(), "max".to_owned());
        cfg.active_mut().sorts = vec![SortRule {
            field: "modified".to_owned(),
            desc: true,
        }];
        cfg.active_mut().limit = Some(1);
        let (limited, _) = build_view_data(&cfg, &rows, &UiState::default(), true, false, "en");
        assert_eq!(limited["count"], 1);
        assert_eq!(limited["matched_count"], 2);
        assert_eq!(limited["is_limited"], true);
        assert_eq!(limited["rows"][0]["title"], "Beta");
        assert_eq!(limited["column_summaries"][1]["summary"], "max 8");

        // Custom lanes persist even when empty, and kanban_cells excludes group_by.
        cfg.active_mut().limit = None;
        cfg.active_mut().custom_lanes = vec!["Backlog".to_owned(), "Done".to_owned()];
        let (ja_data, ja_idx) =
            build_view_data(&cfg, &rows, &UiState::default(), true, false, "ja");
        assert_eq!(ja_idx.lanes[0], Some("Backlog".to_owned()));
        assert_eq!(ja_data["groups"][0]["count"], 0);
        assert_eq!(ja_data["groups"][0]["is_custom"], true);
        assert_eq!(ja_idx.lanes[1], Some("Done".to_owned()));
        assert_eq!(ja_data["filter_mode_label"], "すべて一致 (AND)");
        let kcells = ja_data["rows"][0]["kanban_cells"].as_array().unwrap();
        assert!(kcells.iter().all(|c| c["key"] != "status"));
    }

    #[test]
    fn supports_multi_rule_tiebreak_builtin_props_array_pills_and_kanban_group_desc() {
        let rows = vec![
            DocRow::from_query_item(&json!({
                "document": "d1",
                "title": "Zeta",
                "path": "Work/Zeta",
                "tags": ["alpha", "beta"],
                "front_matter": { "priority": 1, "status": "Active", "labels": ["ui", "core"], "done": true }
            }))
            .unwrap(),
            DocRow::from_query_item(&json!({
                "document": "d2",
                "title": "Alpha",
                "path": "Work/Alpha",
                "tags": ["gamma"],
                "front_matter": { "priority": 1, "status": "Blocked", "done": false }
            }))
            .unwrap(),
            DocRow::from_query_item(&json!({
                "document": "d3",
                "title": "Mid",
                "path": "Work/Mid",
                "front_matter": { "priority": 2, "status": "Active" }
            }))
            .unwrap(),
        ];

        let mut cfg = BaseConfig::default();
        cfg.active_mut().columns = vec![
            "priority".to_owned(),
            "tags".to_owned(),
            "labels".to_owned(),
            "done".to_owned(),
        ];
        cfg.active_mut().sorts = vec![
            SortRule {
                field: "priority".to_owned(),
                desc: false,
            },
            SortRule {
                field: "title".to_owned(),
                desc: true,
            },
        ];
        cfg.active_mut().group_by = "status".to_owned();
        cfg.active_mut().group_desc = true;

        let (data, _) = build_view_data(&cfg, &rows, &UiState::default(), true, false, "en");
        // Priority 1 rows tiebreak by title DESC -> Zeta before Alpha, then Mid (priority 2).
        assert_eq!(data["rows"][0]["title"], "Zeta");
        assert_eq!(data["rows"][1]["title"], "Alpha");
        assert_eq!(data["rows"][2]["title"], "Mid");
        // Tags and array frontmatter render as pill lists; booleans are marked is_bool.
        assert_eq!(data["rows"][0]["cells"][1]["is_list"], true);
        assert_eq!(data["rows"][0]["cells"][2]["is_list"], true);
        assert_eq!(data["rows"][0]["cells"][3]["is_bool"], true);
        assert_eq!(data["rows"][0]["cells"][3]["checked"], true);
        // Kanban discovered lanes sorted descending: Blocked before Active.
        assert_eq!(data["groups"][0]["name"], "Blocked");
        assert_eq!(data["groups"][1]["name"], "Active");
        // Hidden properties include built-ins not in columns (folder, path, tasks, modified).
        let hidden: Vec<&str> = data["hidden_props"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["name"].as_str())
            .collect();
        assert!(hidden.contains(&"folder"));
        assert!(hidden.contains(&"modified"));
        assert!(hidden.contains(&"tasks"));

        // Non-data:image/ URLs do not render broken card cover images; folder Kanban disables drag.
        cfg.active_mut().card_image_prop = "cover".to_owned();
        cfg.active_mut().group_by = "folder".to_owned();
        cfg.active_mut().folder = "Archived/Missing".to_owned();
        cfg.active_mut().tag = "missing-tag".to_owned();
        let rows_with_http = vec![
            DocRow::from_query_item(&json!({
                "document": "d9",
                "title": "Http Cover",
                "path": "Archived/Missing/Http",
                "tags": ["missing-tag"],
                "front_matter": { "cover": "https://example.com/pic.png" }
            }))
            .unwrap(),
        ];
        let ui_search = UiState {
            prop_search: "mod".to_owned(),
            ..UiState::default()
        };
        let (d_folder, _) = build_view_data(&cfg, &rows_with_http, &ui_search, true, false, "en");
        assert_eq!(d_folder["rows"][0]["cover_kind"], "");
        assert_eq!(d_folder["kanban_draggable"], false);
        assert_eq!(d_folder["hidden_props"].as_array().unwrap().len(), 1);
        assert_eq!(d_folder["hidden_props"][0]["name"], "modified");

        // Persisted folder/tag remain selectable even when no rows match.
        let (d_empty, _) = build_view_data(&cfg, &[], &UiState::default(), true, false, "en");
        assert!(
            d_empty["folders"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["name"] == "Archived/Missing")
        );
        assert!(
            d_empty["tags"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == "missing-tag")
        );
    }
}
