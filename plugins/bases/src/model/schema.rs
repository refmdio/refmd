//! Configuration schema, filter/sort rules, UI state, and built-in property metadata.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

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
        if let Some(raw) = refmd_sdk::parse_fenced_json::<Value>(text) {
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
        refmd_sdk::format_fenced_json(&self.clone().normalized())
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
