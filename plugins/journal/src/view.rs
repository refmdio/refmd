//! The journal's view: multi-layout quick-capture timeline (`Stream`,
//! `Moments`, `Gallery`, `Table`, `Calendar`, `Chat`), clickable 5-level
//! activity heatmap, collapsible & pinnable hierarchical tag tree, saved
//! queries, content-type filters, pins, archive, recycle bin (trash), and
//! interactive daily review stage.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use crate::clock;
use crate::entries::{self, Entry};

/// How many weeks the activity heatmap shows.
pub const WEEKS: i64 = 15;
/// How many entries the timeline shows at first in non-virtualized layouts.
pub const PAGE: usize = 40;
/// How many entries the virtualized `<refmd-list>` stream exposes per page.
pub const STREAM_PAGE: usize = 500;
/// Thresholds for collapsing long entries with "Show more / Show less".
const COLLAPSE_MAX_LINES: usize = 6;
const COLLAPSE_MAX_CHARS: usize = 320;

/// One reply attached to a journal entry, stored in `type_document` plugin data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub id: String,
    pub author: Option<String>,
    pub date: String,
    pub time: String,
    pub text: String,
}

impl Reply {
    pub fn from_json(value: &Value) -> Option<Self> {
        let id = value["id"].as_str()?.to_owned();
        let text = value["text"].as_str()?.to_owned();
        if id.is_empty() || text.trim().is_empty() {
            return None;
        }
        Some(Self {
            id,
            author: value["author"]
                .as_str()
                .filter(|a| !a.trim().is_empty())
                .map(str::to_owned),
            date: value["date"].as_str().unwrap_or_default().to_owned(),
            time: value["time"].as_str().unwrap_or_default().to_owned(),
            text,
        })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "author": self.author,
            "date": self.date,
            "time": self.time,
            "text": self.text,
        })
    }
}

/// A deleted journal entry held in the Recycle Bin (Trash) for restore/purge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashedEntry {
    pub id: String,
    pub date: String,
    pub time: String,
    pub text: String,
    pub author: Option<String>,
    pub replies: Vec<Reply>,
    pub deleted_at: String,
}

impl TrashedEntry {
    pub fn from_json(value: &Value) -> Option<Self> {
        let id = value["id"].as_str()?.to_owned();
        let date = value["date"].as_str()?.to_owned();
        let time = value["time"].as_str()?.to_owned();
        let text = value["text"].as_str()?.to_owned();
        if id.is_empty() || text.trim().is_empty() {
            return None;
        }
        let replies: Vec<Reply> = value["replies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Reply::from_json)
            .collect();
        Some(Self {
            id,
            date,
            time,
            text,
            author: value["author"]
                .as_str()
                .filter(|a| !a.trim().is_empty())
                .map(str::to_owned),
            replies,
            deleted_at: value["deleted_at"].as_str().unwrap_or_default().to_owned(),
        })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "date": self.date,
            "time": self.time,
            "text": self.text,
            "author": self.author,
            "replies": self.replies.iter().map(Reply::to_json).collect::<Vec<_>>(),
            "deleted_at": self.deleted_at,
        })
    }
}

/// A named saved filter query shown in the left sidebar and compact drawer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedQuery {
    pub id: String,
    pub name: String,
    pub search: String,
    pub tag: Option<String>,
    pub content_type: ContentType,
    pub tab: Tab,
    pub sort_asc: bool,
}

impl SavedQuery {
    pub fn from_json(value: &Value) -> Option<Self> {
        let id = value["id"].as_str()?.to_owned();
        let name = value["name"].as_str()?.trim().to_owned();
        if id.is_empty() || name.is_empty() {
            return None;
        }
        Some(Self {
            id,
            name,
            search: value["search"].as_str().unwrap_or_default().to_owned(),
            tag: value["tag"]
                .as_str()
                .filter(|t| !t.trim().is_empty())
                .map(str::to_owned),
            content_type: ContentType::parse(value["content_type"].as_str().unwrap_or("any")),
            tab: Tab::parse(value["tab"].as_str().unwrap_or("all")),
            sort_asc: value["sort_asc"].as_bool().unwrap_or(false),
        })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "search": self.search,
            "tag": self.tag,
            "content_type": self.content_type.as_str(),
            "tab": self.tab.as_str(),
            "sort_asc": self.sort_asc,
        })
    }
}

/// Collaborative metadata stored beside the journal's Markdown in
/// `type_document` plugin data.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meta {
    pub authors: BTreeMap<String, String>,
    pub replies: BTreeMap<String, Vec<Reply>>,
    pub pinned: BTreeSet<String>,
    pub pinned_tags: BTreeSet<String>,
    pub archived: BTreeSet<String>,
    pub trashed: Vec<TrashedEntry>,
    pub queries: Vec<SavedQuery>,
}

impl Meta {
    pub fn from_json(value: &Value) -> Self {
        let mut meta = Self::default();
        if let Some(authors) = value["authors"].as_object() {
            for (id, name) in authors {
                if let Some(name) = name.as_str().filter(|n| !n.trim().is_empty()) {
                    meta.authors.insert(id.clone(), name.to_owned());
                }
            }
        }
        if let Some(replies) = value["replies"].as_object() {
            for (id, list) in replies {
                let parsed: Vec<Reply> = list
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Reply::from_json)
                    .collect();
                if !parsed.is_empty() {
                    meta.replies.insert(id.clone(), parsed);
                }
            }
        }
        if let Some(pinned) = value["pinned"].as_array() {
            for id in pinned.iter().filter_map(Value::as_str) {
                if !id.is_empty() {
                    meta.pinned.insert(id.to_owned());
                }
            }
        }
        if let Some(pinned_tags) = value["pinned_tags"].as_array() {
            for tag in pinned_tags.iter().filter_map(Value::as_str) {
                if !tag.is_empty() {
                    meta.pinned_tags.insert(tag.to_owned());
                }
            }
        }
        if let Some(archived) = value["archived"].as_array() {
            for id in archived.iter().filter_map(Value::as_str) {
                if !id.is_empty() {
                    meta.archived.insert(id.to_owned());
                }
            }
        }
        if let Some(trashed) = value["trashed"].as_array() {
            meta.trashed = trashed.iter().filter_map(TrashedEntry::from_json).collect();
        }
        if let Some(queries) = value["queries"].as_array() {
            meta.queries = queries.iter().filter_map(SavedQuery::from_json).collect();
        }
        meta
    }

    pub fn to_json(&self) -> Value {
        let replies: BTreeMap<&String, Vec<Value>> = self
            .replies
            .iter()
            .filter(|(_, list)| !list.is_empty())
            .map(|(id, list)| (id, list.iter().map(Reply::to_json).collect()))
            .collect();
        let pinned: Vec<&String> = self.pinned.iter().collect();
        let pinned_tags: Vec<&String> = self.pinned_tags.iter().collect();
        let archived: Vec<&String> = self.archived.iter().collect();
        let trashed: Vec<Value> = self.trashed.iter().map(TrashedEntry::to_json).collect();
        let queries: Vec<Value> = self.queries.iter().map(SavedQuery::to_json).collect();
        json!({
            "authors": self.authors,
            "replies": replies,
            "pinned": pinned,
            "pinned_tags": pinned_tags,
            "archived": archived,
            "trashed": trashed,
            "queries": queries,
        })
    }

    pub fn show_authors(&self, current_author: Option<&str>) -> bool {
        let mut first: Option<&str> = None;
        for author in self.authors.values() {
            if let Some(current) = current_author
                && author != current
            {
                return true;
            }
            match first {
                None => first = Some(author.as_str()),
                Some(prev) if prev != author => return true,
                _ => {}
            }
        }
        false
    }

    pub fn rename_entry(&mut self, old_id: &str, new_id: &str) {
        if old_id == new_id {
            return;
        }
        if let Some(author) = self.authors.remove(old_id) {
            self.authors.insert(new_id.to_owned(), author);
        }
        if let Some(replies) = self.replies.remove(old_id) {
            self.replies
                .entry(new_id.to_owned())
                .or_default()
                .extend(replies);
        }
        if self.pinned.remove(old_id) {
            self.pinned.insert(new_id.to_owned());
        }
        if self.archived.remove(old_id) {
            self.archived.insert(new_id.to_owned());
        }
    }

    pub fn remove_entry(&mut self, id: &str) {
        self.authors.remove(id);
        self.replies.remove(id);
        self.pinned.remove(id);
        self.archived.remove(id);
    }

    /// Re-attaches orphaned metadata IDs (e.g. after an entry's text was edited
    /// directly in Markdown) when an unmatched metadata key shares a unique
    /// `YYYY-MM-DDTHH:MM` timestamp prefix with exactly one unmatched live entry.
    pub fn reconcile_for_entries(&mut self, live_entries: &[&Entry]) -> bool {
        let live_ids: BTreeSet<&str> = live_entries.iter().map(|e| e.id.as_str()).collect();
        let mut all_meta_ids: BTreeSet<String> = BTreeSet::new();
        all_meta_ids.extend(self.authors.keys().cloned());
        all_meta_ids.extend(self.replies.keys().cloned());
        all_meta_ids.extend(self.pinned.iter().cloned());
        all_meta_ids.extend(self.archived.iter().cloned());

        let orphans: Vec<String> = all_meta_ids
            .iter()
            .filter(|id| !live_ids.contains(id.as_str()))
            .cloned()
            .collect();
        if orphans.is_empty() {
            return false;
        }
        let unmatched_entries: Vec<&Entry> = live_entries
            .iter()
            .copied()
            .filter(|e| !all_meta_ids.contains(&e.id))
            .collect();
        if unmatched_entries.is_empty() {
            return false;
        }
        let mut orphans_by_prefix: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for old_id in &orphans {
            if let Some(prefix) = old_id.get(..16) {
                orphans_by_prefix
                    .entry(prefix)
                    .or_default()
                    .push(old_id.as_str());
            }
        }
        let mut entries_by_prefix: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for entry in &unmatched_entries {
            if let Some(prefix) = entry.id.get(..16) {
                entries_by_prefix
                    .entry(prefix)
                    .or_default()
                    .push(entry.id.as_str());
            }
        }
        let mut remaps: Vec<(String, String)> = Vec::new();
        for (prefix, old_ids) in orphans_by_prefix {
            if old_ids.len() == 1
                && let Some(new_ids) = entries_by_prefix.get(prefix)
                && new_ids.len() == 1
            {
                remaps.push((old_ids[0].to_owned(), new_ids[0].to_owned()));
            }
        }
        if remaps.is_empty() {
            return false;
        }
        for (old_id, new_id) in remaps {
            self.rename_entry(&old_id, &new_id);
        }
        true
    }
}

/// Active journal view layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Layout {
    #[default]
    Stream,
    Moments,
    Gallery,
    Table,
    Calendar,
    Chat,
}

impl Layout {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "moments" => Self::Moments,
            "gallery" => Self::Gallery,
            "table" => Self::Table,
            "calendar" => Self::Calendar,
            "chat" => Self::Chat,
            _ => Self::Stream,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stream => "stream",
            Self::Moments => "moments",
            Self::Gallery => "gallery",
            Self::Table => "table",
            Self::Calendar => "calendar",
            Self::Chat => "chat",
        }
    }
}

/// Active status/workflow tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    All,
    Tasks,
    Pinned,
    Review,
    Archived,
    Trash,
}

impl Tab {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tasks" => Self::Tasks,
            "pinned" => Self::Pinned,
            "review" => Self::Review,
            "archived" => Self::Archived,
            "trash" => Self::Trash,
            _ => Self::All,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Tasks => "tasks",
            Self::Pinned => "pinned",
            Self::Review => "review",
            Self::Archived => "archived",
            Self::Trash => "trash",
        }
    }

    pub fn locale_key(self) -> &'static str {
        match self {
            Self::All => "tab-all",
            Self::Tasks => "tab-tasks",
            Self::Pinned => "tab-pinned",
            Self::Review => "tab-review",
            Self::Archived => "tab-archived",
            Self::Trash => "tab-trash",
        }
    }
}

/// Scope for the Daily Review stage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReviewScope {
    #[default]
    Random,
    OnThisDay,
    RecentWeek,
}

impl ReviewScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Random => "random",
            Self::OnThisDay => "onthisday",
            Self::RecentWeek => "week",
        }
    }
}

/// Content-type / timeframe filter for journal entries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ContentType {
    #[default]
    Any,
    Today,
    ThisWeek,
    Links,
    Images,
    Code,
    Tagged,
    Untagged,
}

impl ContentType {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "today" => Self::Today,
            "week" | "this_week" => Self::ThisWeek,
            "links" | "link" => Self::Links,
            "images" | "image" => Self::Images,
            "code" => Self::Code,
            "tagged" | "tags" => Self::Tagged,
            "untagged" => Self::Untagged,
            _ => Self::Any,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Today => "today",
            Self::ThisWeek => "week",
            Self::Links => "links",
            Self::Images => "images",
            Self::Code => "code",
            Self::Tagged => "tagged",
            Self::Untagged => "untagged",
        }
    }

    pub fn locale_key(self) -> &'static str {
        match self {
            Self::Any => "ctype-any",
            Self::Today => "today",
            Self::ThisWeek => "ctype-week",
            Self::Links => "ctype-links",
            Self::Images => "ctype-images",
            Self::Code => "ctype-code",
            Self::Tagged => "ctype-tagged",
            Self::Untagged => "ctype-untagged",
        }
    }
}

/// Table view 3-state sort column.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TableSort {
    #[default]
    When,
    Text,
    Tags,
    Replies,
}

impl TableSort {
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "when" => Self::When,
            "text" => Self::Text,
            "tags" => Self::Tags,
            "replies" => Self::Replies,
            _ => return None,
        })
    }
}

/// 3-state table sort direction (`Desc -> Asc -> None`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortDir {
    #[default]
    None,
    Desc,
    Asc,
}

impl SortDir {
    pub fn cycle(self) -> Self {
        match self {
            Self::None => Self::Desc,
            Self::Desc => Self::Asc,
            Self::Asc => Self::None,
        }
    }

    pub fn indicator(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Desc => " ▼",
            Self::Asc => " ▲",
        }
    }
}

/// Index mapping from safe ASCII numeric DOM IDs back to tag names and
/// entry/reply IDs (so CJK tags, nested `#a/b` tags, and reply deletions never
/// fail `markup::valid_id`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComputedIndex {
    pub flat_tags: Vec<String>,
    pub tree_tags: Vec<String>,
    pub pinned_tags: Vec<String>,
    pub reply_pairs: Vec<(String, String)>,
    pub journals: Vec<String>,
    pub review_total: usize,
}

/// What the reader has done in the view of one journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub draft: String,
    pub search: String,
    pub layout: Layout,
    pub tab: Tab,
    pub content_type: ContentType,
    pub sort_asc: bool,
    pub table_sort: TableSort,
    pub table_sort_dir: SortDir,
    pub show_save_query: bool,
    pub query_name_draft: String,
    pub confirm_empty_trash: bool,
    pub confirm_purge_trash: Option<usize>,
    pub review_seed: u64,
    pub review_index: usize,
    pub review_scope: ReviewScope,
    pub collapsed_tags: BTreeSet<String>,
    pub expanded_entries: BTreeSet<String>,
    pub drawer_open: bool,
    pub search_open: bool,
    pub tag: Option<String>,
    pub day: Option<String>,
    pub month: i64,
    pub editing: Option<String>,
    pub edit_text: String,
    pub edit_time: String,
    pub replying: Option<String>,
    pub reply_text: String,
    pub author: Option<String>,
    pub editable: bool,
    pub compact: bool,
    pub embedded: bool,
    pub limit: usize,
    pub message: Option<(&'static str, bool)>,
    pub index: ComputedIndex,
}

impl Default for State {
    fn default() -> Self {
        Self {
            draft: String::new(),
            search: String::new(),
            layout: Layout::Stream,
            tab: Tab::All,
            content_type: ContentType::Any,
            sort_asc: false,
            table_sort: TableSort::When,
            table_sort_dir: SortDir::None,
            show_save_query: false,
            query_name_draft: String::new(),
            confirm_empty_trash: false,
            confirm_purge_trash: None,
            review_seed: 1,
            review_index: 0,
            review_scope: ReviewScope::Random,
            collapsed_tags: BTreeSet::new(),
            expanded_entries: BTreeSet::new(),
            drawer_open: false,
            search_open: false,
            tag: None,
            day: None,
            month: 0,
            editing: None,
            edit_text: String::new(),
            edit_time: String::new(),
            replying: None,
            reply_text: String::new(),
            author: None,
            editable: true,
            compact: false,
            embedded: false,
            limit: PAGE,
            message: None,
            index: ComputedIndex::default(),
        }
    }
}

fn tag_matches(entry: &Entry, wanted: &str) -> bool {
    entry
        .tags()
        .iter()
        .any(|own| own == wanted || own.starts_with(&format!("{wanted}/")))
}

fn shown_without_day(entry: &Entry, state: &State, meta: &Meta, today: i64) -> bool {
    let archived = meta.archived.contains(&entry.id);
    match state.tab {
        Tab::Trash => return false,
        Tab::Archived => {
            if !archived {
                return false;
            }
        }
        Tab::Pinned => {
            if archived || !meta.pinned.contains(&entry.id) {
                return false;
            }
        }
        Tab::Tasks => {
            if archived || !entry.has_open_tasks() {
                return false;
            }
        }
        Tab::All | Tab::Review => {
            if archived {
                return false;
            }
        }
    }
    match state.content_type {
        ContentType::Any => {}
        ContentType::Today => {
            if clock::days(&entry.date) != Some(today) {
                return false;
            }
        }
        ContentType::ThisWeek => {
            if !clock::days(&entry.date).is_some_and(|d| d >= today - 6 && d <= today) {
                return false;
            }
        }
        ContentType::Links => {
            if !entry.has_links() {
                return false;
            }
        }
        ContentType::Images => {
            if !entry.has_images() {
                return false;
            }
        }
        ContentType::Code => {
            if !entry.has_code() {
                return false;
            }
        }
        ContentType::Tagged => {
            if entry.tags().is_empty() {
                return false;
            }
        }
        ContentType::Untagged => {
            if !entry.tags().is_empty() {
                return false;
            }
        }
    }
    let tag_ok = state.tag.as_ref().is_none_or(|tag| tag_matches(entry, tag));
    let search = state.search.trim().to_lowercase();
    tag_ok && (search.is_empty() || entry.text.to_lowercase().contains(&search))
}

fn shown(entry: &Entry, state: &State, meta: &Meta, today: i64) -> bool {
    if !shown_without_day(entry, state, meta, today) {
        return false;
    }
    state.day.as_ref().is_none_or(|day| *day == entry.date)
}

fn review_rank(id: &str, seed: u64) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for b in id.bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Counts `(completed, total)` GFM task items outside fenced code blocks.
pub fn task_counts(text: &str) -> (usize, usize) {
    let mut in_fence = false;
    let mut done = 0usize;
    let mut total = 0usize;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("+ "))
        {
            if rest.starts_with("[ ] ") {
                total += 1;
            } else if rest.starts_with("[x] ") || rest.starts_with("[X] ") {
                done += 1;
                total += 1;
            }
        }
    }
    (done, total)
}

/// Determines whether `text` exceeds collapse thresholds and computes its
/// cleanly truncated preview text.
pub fn collapse_entry_text(text: &str) -> (bool, String) {
    let line_count = text.lines().count();
    let char_count = text.chars().count();
    if line_count <= COLLAPSE_MAX_LINES && char_count <= COLLAPSE_MAX_CHARS {
        return (false, text.to_owned());
    }
    let mut out = String::new();
    let mut chars_used = 0usize;
    let mut in_fence = false;
    for (idx, line) in text.lines().enumerate() {
        if idx >= COLLAPSE_MAX_LINES {
            break;
        }
        if idx > 0 {
            if chars_used + 1 >= COLLAPSE_MAX_CHARS {
                break;
            }
            out.push('\n');
            chars_used += 1;
        }
        let remaining = COLLAPSE_MAX_CHARS.saturating_sub(chars_used);
        let line_chars = line.chars().count();
        if line_chars <= remaining {
            out.push_str(line);
            chars_used += line_chars;
            let trimmed = line.trim_start();
            if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
                in_fence = !in_fence;
            }
        } else {
            let taken: String = line.chars().take(remaining).collect();
            out.push_str(taken.trim_end());
            break;
        }
    }
    let mut preview = out.trim_end().to_owned();
    if in_fence {
        preview.push_str("\n```");
    }
    preview.push('…');
    (true, preview)
}

/// Builds clickable heatmap columns (15 weeks x 7 days) using a 5-level green
/// scale (`lv-0`..`lv-4`), plus aligned month labels along the top.
fn clickable_heatmap(
    counts: &BTreeMap<i64, usize>,
    today: i64,
    selected_day: Option<&str>,
    language: &str,
) -> (Vec<Vec<Value>>, Vec<String>) {
    let first = today - clock::weekday(today) as i64 - (WEEKS - 1) * 7;
    let mut cols = Vec::with_capacity(WEEKS as usize);
    let mut col_months = Vec::with_capacity(WEEKS as usize);
    for week in 0..WEEKS {
        let week_start = first + week * 7;
        let start_date = clock::date(week_start);
        let start_month: i64 = start_date[5..7].parse().unwrap_or(1);
        col_months.push(start_month);

        let mut col = Vec::with_capacity(7);
        for dow in 0..7 {
            let day = week_start + dow;
            let future = day > today;
            let date = clock::date(day);
            let count = if future {
                0
            } else {
                counts.get(&day).copied().unwrap_or(0)
            };
            let level = match count {
                0 => 0,
                1 => 1,
                2 => 2,
                3 | 4 => 3,
                _ => 4,
            };
            let label =
                crate::locale::t_count_with(language, "day-label", count, &[("date", &date)]);
            col.push(json!({
                "date": date,
                "count": count,
                "level": level,
                "today": day == today,
                "future": future,
                "selected": selected_day == Some(date.as_str()),
                "label": label,
            }));
        }
        cols.push(col);
    }

    let mut month_labels = Vec::with_capacity(WEEKS as usize);
    let mut prev_month = 0i64;
    for (idx, &m) in col_months.iter().enumerate() {
        let next_changes = idx == 0 && col_months.get(1).is_some_and(|&next_m| next_m != m);
        if (idx == 0 && !next_changes) || (idx > 0 && m != prev_month) {
            month_labels.push(crate::locale::t(language, &format!("month-short-{m}")));
        } else {
            month_labels.push(String::new());
        }
        prev_month = m;
    }

    (cols, month_labels)
}

/// Builds a hierarchical, collapsible, pinnable tag tree with safe numeric
/// indices for DOM IDs.
fn build_tag_tree(
    tags: &BTreeMap<String, usize>,
    selected: Option<&str>,
    collapsed_tags: &BTreeSet<String>,
    pinned_tags: &BTreeSet<String>,
) -> (Vec<Value>, Vec<String>, Vec<Value>, Vec<String>) {
    let mut hierarchy: BTreeMap<String, usize> = BTreeMap::new();
    for (tag, count) in tags {
        let mut prefix = String::new();
        for (i, part) in tag.split('/').enumerate() {
            if i > 0 {
                prefix.push('/');
            }
            prefix.push_str(part);
            *hierarchy.entry(prefix.clone()).or_default() += count;
        }
    }

    let all_keys: Vec<String> = hierarchy.keys().cloned().collect();
    let mut tree_names = Vec::with_capacity(hierarchy.len());
    let mut tree_items = Vec::new();

    for (full, count) in &hierarchy {
        // Hide descendants if any strict ancestor folder is collapsed.
        let mut ancestor_collapsed = false;
        let mut cursor = full.as_str();
        while let Some((parent, _)) = cursor.rsplit_once('/') {
            if collapsed_tags.contains(parent) {
                ancestor_collapsed = true;
                break;
            }
            cursor = parent;
        }
        if ancestor_collapsed {
            continue;
        }

        let child_prefix = format!("{full}/");
        let has_children = all_keys.iter().any(|k| k.starts_with(&child_prefix));
        let depth = full.matches('/').count();
        let depth_clamped = depth.min(3);
        let short = full.rsplit('/').next().unwrap_or(full).to_owned();
        let sel = selected == Some(full.as_str());
        let is_collapsed = has_children && collapsed_tags.contains(full);
        let is_pinned = pinned_tags.contains(full);
        let index = tree_names.len();
        tree_names.push(full.clone());

        tree_items.push(json!({
            "index": index,
            "name": full,
            "short": short,
            "depth": depth,
            "depth_clamped": depth_clamped,
            "nested": depth > 0,
            "has_children": has_children,
            "collapsed": is_collapsed,
            "pinned": is_pinned,
            "count": count,
            "selected": sel,
        }));
    }

    let mut pinned_names = Vec::new();
    let mut pinned_items = Vec::new();
    for full in pinned_tags {
        let count = hierarchy.get(full).copied().unwrap_or(0);
        let short = full.rsplit('/').next().unwrap_or(full).to_owned();
        let index = pinned_names.len();
        pinned_names.push(full.clone());
        pinned_items.push(json!({
            "index": index,
            "name": full,
            "short": short,
            "count": count,
            "selected": selected == Some(full.as_str()),
        }));
    }

    (tree_items, tree_names, pinned_items, pinned_names)
}

fn month_of(today: i64, offset: i64) -> (i64, i64) {
    let date = clock::date(today);
    let year: i64 = date[..4].parse().unwrap_or(1970);
    let month: i64 = date[5..7].parse().unwrap_or(1);
    let index = year * 12 + (month - 1) + offset;
    (index.div_euclid(12), index.rem_euclid(12) + 1)
}

fn short_snippet(text: &str, max_chars: usize) -> String {
    let first = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default()
        .trim();
    let count = first.chars().count();
    if count <= max_chars {
        first.to_owned()
    } else {
        let mut s: String = first.chars().take(max_chars).collect();
        s.push('…');
        s
    }
}

fn calendar(
    today: i64,
    state: &State,
    entries_by_date: &BTreeMap<String, Vec<&Entry>>,
    language: &str,
) -> (String, String, Vec<Vec<Value>>) {
    let (year, month) = month_of(today, state.month);
    let month_prefix = format!("{year:04}-{month:02}");
    let first = clock::days(&format!("{year:04}-{month:02}-01")).unwrap_or(today);
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let next = clock::days(&format!("{next_year:04}-{next_month:02}-01")).unwrap_or(first + 31);
    let start = first - clock::weekday(first) as i64;
    let mut weeks = Vec::new();
    let mut day = start;
    while day < next {
        let mut week = Vec::new();
        for _ in 0..7 {
            let date = clock::date(day);
            let day_entries = entries_by_date.get(&date).map(Vec::as_slice).unwrap_or(&[]);
            let count = day_entries.len();
            let previews: Vec<String> = day_entries
                .iter()
                .take(2)
                .map(|e| short_snippet(&e.text, 26))
                .collect();
            let overflow = count.saturating_sub(2);
            week.push(json!({
                "date": date,
                "day": date[8..].trim_start_matches('0'),
                "in_month": (first..next).contains(&day),
                "count": count,
                "previews": previews,
                "overflow": overflow,
                "today": day == today,
                "selected": state.day.as_deref() == Some(date.as_str()),
                "label": crate::locale::t_count_with(
                    language,
                    "day-label",
                    count,
                    &[("date", &date)],
                ),
            }));
            day += 1;
        }
        weeks.push(week);
    }
    let month_name = crate::locale::t(language, &format!("month-{month}"));
    let label = crate::locale::t_with(
        language,
        "month-format",
        &[
            ("year", &year.to_string()),
            ("month", &month.to_string()),
            ("month_name", &month_name),
        ],
    );
    (label, month_prefix, weeks)
}

#[allow(clippy::too_many_arguments)]
fn build_entry_json(
    entry: &Entry,
    index: usize,
    state: &State,
    meta: &Meta,
    show_authors: bool,
    today_date: &str,
    flat_tag_lookup: &BTreeMap<String, usize>,
    reply_pairs: &mut Vec<(String, String)>,
    date_counts: &BTreeMap<String, usize>,
    show_date_header: bool,
    show_pinned_header: bool,
    language: &str,
) -> Value {
    let author = show_authors
        .then(|| meta.authors.get(&entry.id).cloned())
        .flatten();
    let replies: Vec<Value> = meta
        .replies
        .get(&entry.id)
        .into_iter()
        .flatten()
        .map(|reply| {
            let r_index = reply_pairs.len();
            reply_pairs.push((entry.id.clone(), reply.id.clone()));
            json!({
                "index": r_index,
                "id": reply.id,
                "author": reply.author,
                "when": format!("{} {}", reply.date.replace('-', "/"), reply.time),
                "text": reply.text,
            })
        })
        .collect();
    let reply_count = replies.len();
    let entry_tags = entry.tags();
    let tag_items: Vec<Value> = entry_tags
        .iter()
        .filter_map(|t| {
            flat_tag_lookup.get(t).map(|&tag_idx| {
                json!({
                    "index": tag_idx,
                    "name": t,
                })
            })
        })
        .collect();
    let first_line: String = entry
        .text
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(120)
        .collect();
    // Right-align own entries even in single-user journals.
    let is_self = !show_authors || author.is_none() || author == state.author;
    let image_md = entry.first_image().map(|url| format!("![]({url})"));
    let gallery_text = if image_md.is_some() {
        strip_first_markdown_image(&entry.text)
    } else {
        entry.text.clone()
    };

    let (is_long, collapsed_text) = collapse_entry_text(&entry.text);
    let expanded = state.expanded_entries.contains(&entry.id);
    let collapsed = is_long && !expanded;
    let display_text = if collapsed {
        collapsed_text
    } else {
        entry.text.clone()
    };

    let (gallery_long, gallery_collapsed_text) = collapse_entry_text(&gallery_text);
    let gallery_collapsed = gallery_long && !expanded;
    let gallery_display_text = if gallery_collapsed {
        gallery_collapsed_text
    } else {
        gallery_text.clone()
    };

    let (tasks_done, tasks_total) = task_counts(&entry.text);
    let task_progress = (tasks_total > 0).then(|| format!("{tasks_done}/{tasks_total}"));
    let date_count = date_counts.get(&entry.date).copied().unwrap_or(1);

    let mut obj = Map::new();
    obj.insert("index".into(), json!(index));
    obj.insert("id".into(), json!(entry.id));
    obj.insert("date".into(), json!(entry.date));
    obj.insert("time".into(), json!(entry.time));
    obj.insert(
        "when".into(),
        json!(format!("{} {}", entry.date.replace('-', "/"), entry.time)),
    );
    obj.insert("show_date_header".into(), json!(show_date_header));
    obj.insert("show_pinned_header".into(), json!(show_pinned_header));
    obj.insert("date_is_today".into(), json!(entry.date == today_date));
    obj.insert("date_count".into(), json!(date_count));
    obj.insert("author".into(), json!(author));
    obj.insert("is_self".into(), json!(is_self));
    obj.insert("text".into(), json!(entry.text));
    obj.insert("display_text".into(), json!(display_text));
    obj.insert("gallery_text".into(), json!(gallery_text));
    obj.insert("gallery_display_text".into(), json!(gallery_display_text));
    obj.insert("is_long".into(), json!(is_long));
    obj.insert("gallery_is_long".into(), json!(gallery_long));
    obj.insert("expanded".into(), json!(expanded));
    obj.insert("collapsed".into(), json!(collapsed));
    obj.insert("snippet".into(), json!(first_line));
    obj.insert("tags".into(), json!(entry_tags));
    obj.insert("tag_items".into(), json!(tag_items));
    obj.insert(
        "tags_joined".into(),
        json!(
            entry_tags
                .iter()
                .map(|t| format!("#{t}"))
                .collect::<Vec<_>>()
                .join(" ")
        ),
    );
    obj.insert("image_md".into(), json!(image_md));
    obj.insert("has_links".into(), json!(entry.has_links()));
    obj.insert("has_code".into(), json!(entry.has_code()));
    obj.insert("task_progress".into(), json!(task_progress));
    obj.insert("pinned".into(), json!(meta.pinned.contains(&entry.id)));
    obj.insert("archived".into(), json!(meta.archived.contains(&entry.id)));
    obj.insert(
        "editing".into(),
        json!(state.editable && state.editing.as_deref() == Some(entry.id.as_str())),
    );
    obj.insert(
        "replying".into(),
        json!(state.editable && state.replying.as_deref() == Some(entry.id.as_str())),
    );
    obj.insert("replies".into(), json!(replies));
    obj.insert("reply_count".into(), json!(reply_count));
    obj.insert(
        "label".into(),
        json!(crate::locale::t_with(
            language,
            "entry-label",
            &[("date", &entry.date), ("time", &entry.time)],
        )),
    );
    Value::Object(obj)
}

/// Distributes entries across `num_cols` Masonry columns balanced by estimated
/// rendered height (text length + lines + cover image weight).
fn build_masonry_columns(entries: &[Value], compact: bool) -> Vec<Vec<Value>> {
    if entries.is_empty() {
        return Vec::new();
    }
    let desired = if compact { 2 } else { 3 };
    let num_cols = desired.min(entries.len()).max(1);
    let mut cols: Vec<Vec<Value>> = vec![Vec::new(); num_cols];
    let mut heights: Vec<usize> = vec![0; num_cols];

    for entry in entries {
        let text = entry["gallery_display_text"].as_str().unwrap_or_default();
        let has_image = entry["image_md"].is_string();
        let chars = text.chars().count();
        let lines = text.lines().count().max(1);
        let weight = 64 + chars + lines * 32 + if has_image { 220 } else { 0 };

        let best_col = heights
            .iter()
            .enumerate()
            .min_by_key(|&(_, h)| *h)
            .map_or(0, |(idx, _)| idx);
        cols[best_col].push(entry.clone());
        heights[best_col] += weight;
    }

    cols
}

#[cfg(test)]
pub fn data(text: &str, state: &State, today: i64, _theme: &Value, language: &str) -> Value {
    data_with_meta(text, state, &Meta::default(), today, language).0
}

pub fn data_with_meta(
    text: &str,
    state: &State,
    meta: &Meta,
    today: i64,
    language: &str,
) -> (Value, ComputedIndex) {
    let days = entries::parse(text);
    let timeline = entries::timeline(&days);
    let total = timeline.len();
    let today_date = clock::date(today);
    let show_authors = meta.show_authors(state.author.as_deref());

    let mut counts: BTreeMap<i64, usize> = BTreeMap::new();
    let mut tags: BTreeMap<String, usize> = BTreeMap::new();
    let mut open_tasks_count = 0usize;
    let mut pinned_count = 0usize;
    let mut archived_count = 0usize;
    for entry in &timeline {
        let is_archived = meta.archived.contains(&entry.id);
        if is_archived {
            archived_count += 1;
            continue;
        }
        if meta.pinned.contains(&entry.id) {
            pinned_count += 1;
        }
        if entry.has_open_tasks() {
            open_tasks_count += 1;
        }
        if let Some(day) = clock::days(&entry.date) {
            *counts.entry(day).or_default() += 1;
        }
        for tag in entry.tags() {
            *tags.entry(tag).or_default() += 1;
        }
    }
    let recent: usize = counts
        .range(today - WEEKS * 7..=today)
        .map(|(_, count)| count)
        .sum();
    let mut tag_list: Vec<(String, usize)> = tags.clone().into_iter().collect();
    tag_list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let flat_tags: Vec<String> = tag_list.iter().map(|(n, _)| n.clone()).collect();
    let flat_tag_lookup: BTreeMap<String, usize> = flat_tags
        .iter()
        .enumerate()
        .map(|(i, n)| (n.clone(), i))
        .collect();

    // Entries grouped by date (filtered by tab/ctype/tag/search, NOT day) for
    // the full monthly Calendar view.
    let mut entries_by_date: BTreeMap<String, Vec<&Entry>> = BTreeMap::new();
    for entry in &timeline {
        if shown_without_day(entry, state, meta, today) {
            entries_by_date
                .entry(entry.date.clone())
                .or_default()
                .push(entry);
        }
    }

    let (month_label, month_prefix, weeks) = calendar(today, state, &entries_by_date, language);

    let mut matching: Vec<&Entry> = timeline
        .iter()
        .copied()
        .filter(|entry| shown(entry, state, meta, today))
        .collect();

    // In Calendar view without an explicit day filter, focus entries below the
    // grid on the displayed month.
    if state.tab != Tab::Review
        && state.tab != Tab::Trash
        && state.layout == Layout::Calendar
        && state.day.is_none()
    {
        matching.retain(|e| e.date.starts_with(&month_prefix));
    }

    let mut reply_pairs: Vec<(String, String)> = Vec::new();
    let mut review_json = Value::Null;
    let mut review_total = 0usize;

    if state.tab == Tab::Review {
        let candidates: Vec<&Entry> = match state.review_scope {
            ReviewScope::Random => {
                let mut list = matching.clone();
                list.sort_by_key(|entry| review_rank(&entry.id, state.review_seed));
                list
            }
            ReviewScope::OnThisDay => {
                let mm_dd = today_date.get(5..).unwrap_or_default();
                matching
                    .iter()
                    .copied()
                    .filter(|e| e.date.get(5..) == Some(mm_dd))
                    .collect()
            }
            ReviewScope::RecentWeek => {
                let mut list: Vec<&Entry> = matching
                    .iter()
                    .copied()
                    .filter(|e| clock::days(&e.date).is_some_and(|d| d >= today - 6 && d <= today))
                    .collect();
                list.sort_by_key(|entry| review_rank(&entry.id, state.review_seed));
                list
            }
        };
        let deck_len = candidates.len();
        review_total = deck_len;
        if deck_len > 0 {
            let idx = state.review_index % deck_len;
            let pos = idx + 1;
            let progress_pct = ((pos * 100) / deck_len).clamp(1, 100);
            let active_entry = candidates[idx];
            let mut single_date_counts = BTreeMap::new();
            single_date_counts.insert(active_entry.date.clone(), 1usize);
            let entry_val = build_entry_json(
                active_entry,
                0,
                state,
                meta,
                show_authors,
                &today_date,
                &flat_tag_lookup,
                &mut reply_pairs,
                &single_date_counts,
                false,
                false,
                language,
            );
            review_json = json!({
                "scope": state.review_scope.as_str(),
                "total": deck_len,
                "pos": pos,
                "progress_pct": progress_pct,
                "has_nav": deck_len > 1,
                "stack_1": deck_len > 1,
                "stack_2": deck_len > 2,
                "entry": entry_val,
            });
            // Keep matching aligned with candidates so `shown` reflects the deck count.
            matching = candidates;
        } else {
            review_json = json!({
                "scope": state.review_scope.as_str(),
                "total": 0,
                "pos": 0,
                "progress_pct": 0,
                "has_nav": false,
                "stack_1": false,
                "stack_2": false,
                "entry": Value::Null,
            });
            matching.clear();
        }
    } else if state.layout == Layout::Table && state.table_sort_dir != SortDir::None {
        matching.sort_by(|a, b| {
            let ord = match state.table_sort {
                TableSort::When => {
                    (a.date.as_str(), a.time.as_str()).cmp(&(b.date.as_str(), b.time.as_str()))
                }
                TableSort::Text => a.text.to_lowercase().cmp(&b.text.to_lowercase()),
                TableSort::Tags => a.tags().join(",").cmp(&b.tags().join(",")),
                TableSort::Replies => {
                    let ra = meta.replies.get(&a.id).map_or(0, Vec::len);
                    let rb = meta.replies.get(&b.id).map_or(0, Vec::len);
                    ra.cmp(&rb)
                }
            };
            if state.table_sort_dir == SortDir::Desc {
                ord.reverse()
            } else {
                ord
            }
        });
    } else {
        // Chat defaults to chronological (oldest-first); toggling `sort_asc` flips it cleanly.
        if state.sort_asc != (state.layout == Layout::Chat) {
            matching.reverse();
        }
        if state.tab != Tab::Archived && state.layout != Layout::Chat {
            matching.sort_by_key(|entry| !meta.pinned.contains(&entry.id));
        }
    }

    let virtual_stream = !state.embedded
        && !state.compact
        && state.tab != Tab::Trash
        && state.tab != Tab::Review
        && state.layout == Layout::Stream;
    let effective_limit = if virtual_stream {
        state.limit.max(STREAM_PAGE)
    } else {
        state.limit
    };
    let page_step = if virtual_stream { STREAM_PAGE } else { PAGE };

    let mut pinned_visible_count = 0usize;
    let entries: Vec<Value> = if state.tab == Tab::Review {
        Vec::new()
    } else {
        let visible_slice: Vec<&Entry> = matching.iter().copied().take(effective_limit).collect();
        let pinned_at_top = state.tab != Tab::Archived && state.layout != Layout::Chat;
        let mut date_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut has_unpinned = false;
        for entry in &visible_slice {
            if pinned_at_top && meta.pinned.contains(&entry.id) {
                pinned_visible_count += 1;
            } else {
                has_unpinned = true;
                *date_counts.entry(entry.date.clone()).or_default() += 1;
            }
        }
        let mut prev_date: Option<&str> = None;
        visible_slice
            .iter()
            .enumerate()
            .map(|(idx, entry)| {
                let is_pinned_group = pinned_at_top && meta.pinned.contains(&entry.id);
                let show_pinned_header = is_pinned_group && idx == 0 && has_unpinned;
                let show_date_header = if is_pinned_group {
                    false
                } else {
                    let changed = prev_date != Some(entry.date.as_str());
                    prev_date = Some(entry.date.as_str());
                    changed
                };
                build_entry_json(
                    entry,
                    idx,
                    state,
                    meta,
                    show_authors,
                    &today_date,
                    &flat_tag_lookup,
                    &mut reply_pairs,
                    &date_counts,
                    show_date_header,
                    show_pinned_header,
                    language,
                )
            })
            .collect()
    };

    let gallery_cols = if state.layout == Layout::Gallery && state.tab != Tab::Trash {
        build_masonry_columns(&entries, state.compact)
    } else {
        Vec::new()
    };

    let trash_items: Vec<Value> = meta
        .trashed
        .iter()
        .enumerate()
        .rev()
        .map(|(idx, item)| {
            json!({
                "index": idx,
                "id": item.id,
                "when": format!("{} {}", item.date.replace('-', "/"), item.time),
                "text": item.text,
                "deleted_at": item.deleted_at,
                "confirming_purge": state.confirm_purge_trash == Some(idx),
            })
        })
        .collect();

    let queries_json: Vec<Value> = meta
        .queries
        .iter()
        .enumerate()
        .map(|(idx, q)| {
            json!({
                "index": idx,
                "name": q.name,
            })
        })
        .collect();

    let trimmed_search = state.search.trim();
    let filtering = state.tag.is_some()
        || state.day.is_some()
        || !trimmed_search.is_empty()
        || state.content_type != ContentType::Any;
    let mut filter_parts = Vec::new();
    if let Some(tag) = &state.tag {
        filter_parts.push(format!("#{tag}"));
    }
    if let Some(day) = &state.day {
        filter_parts.push(day.clone());
    }
    if state.content_type != ContentType::Any {
        filter_parts.push(crate::locale::t(language, state.content_type.locale_key()));
    }
    if !trimmed_search.is_empty() {
        filter_parts.push(trimmed_search.to_owned());
    }
    let filter = filter_parts.join(" · ");

    let more = if state.tab == Tab::Review {
        0
    } else {
        matching
            .len()
            .saturating_sub(effective_limit)
            .min(page_step)
    };
    let weekdays_raw = crate::locale::t(language, "weekdays");
    let weekdays: Vec<String> = weekdays_raw.split(',').map(str::to_owned).collect();

    let tags_json: Vec<Value> = tag_list
        .iter()
        .enumerate()
        .map(|(index, (name, count))| {
            json!({
                "index": index,
                "name": name,
                "count": count,
                "selected": state.tag.as_deref() == Some(name.as_str()),
            })
        })
        .collect();
    let quick_tags: Vec<Value> = tags_json.iter().take(3).cloned().collect();
    let (tag_tree, tree_tags, pinned_tag_items, pinned_tag_names) = build_tag_tree(
        &tags,
        state.tag.as_deref(),
        &state.collapsed_tags,
        &meta.pinned_tags,
    );

    let (heatmap, heatmap_months) =
        clickable_heatmap(&counts, today, state.day.as_deref(), language);

    let empty_key = if total == 0 {
        if state.editable {
            "empty"
        } else {
            "empty-readonly"
        }
    } else {
        "no-matches"
    };

    let context_title = if state.tab == Tab::All
        && let Some(tag) = &state.tag
    {
        format!("#{tag}")
    } else {
        crate::locale::t(language, state.tab.locale_key())
    };
    let context_count = if state.tab == Tab::Trash {
        meta.trashed.len()
    } else {
        matching.len()
    };
    let show_composer = state.editable
        && !state.embedded
        && !matches!(state.tab, Tab::Trash | Tab::Archived | Tab::Review);
    let wide_layout = matches!(
        state.layout,
        Layout::Gallery | Layout::Table | Layout::Calendar
    ) && !matches!(state.tab, Tab::Trash | Tab::Review);
    let calendar_section_title = state.day.clone().unwrap_or_else(|| month_label.clone());

    let mut map = Map::new();
    map.insert("draft".into(), json!(state.draft));
    map.insert("search".into(), json!(state.search));
    map.insert("layout".into(), json!(state.layout.as_str()));
    map.insert("tab".into(), json!(state.tab.as_str()));
    map.insert("context_title".into(), json!(context_title));
    map.insert("context_count".into(), json!(context_count));
    map.insert("show_composer".into(), json!(show_composer));
    map.insert("wide_layout".into(), json!(wide_layout));
    map.insert("drawer_open".into(), json!(state.drawer_open));
    map.insert(
        "search_open".into(),
        json!(state.search_open || !trimmed_search.is_empty()),
    );
    map.insert("content_type".into(), json!(state.content_type.as_str()));
    map.insert(
        "content_type_label".into(),
        json!(crate::locale::t(language, state.content_type.locale_key())),
    );
    map.insert(
        "content_type_active".into(),
        json!(state.content_type != ContentType::Any),
    );
    map.insert("active_tag".into(), json!(state.tag));
    map.insert("active_day".into(), json!(state.day));
    map.insert(
        "active_search".into(),
        json!((!trimmed_search.is_empty()).then_some(trimmed_search)),
    );
    map.insert("sort_asc".into(), json!(state.sort_asc));
    map.insert("compact".into(), json!(state.compact));
    map.insert("embedded".into(), json!(state.embedded));
    map.insert(
        "tsort_when".into(),
        json!(if state.table_sort == TableSort::When {
            state.table_sort_dir.indicator()
        } else {
            ""
        }),
    );
    map.insert(
        "tsort_text".into(),
        json!(if state.table_sort == TableSort::Text {
            state.table_sort_dir.indicator()
        } else {
            ""
        }),
    );
    map.insert(
        "tsort_tags".into(),
        json!(if state.table_sort == TableSort::Tags {
            state.table_sort_dir.indicator()
        } else {
            ""
        }),
    );
    map.insert(
        "tsort_replies".into(),
        json!(if state.table_sort == TableSort::Replies {
            state.table_sort_dir.indicator()
        } else {
            ""
        }),
    );
    map.insert("show_save_query".into(), json!(state.show_save_query));
    map.insert("query_name_draft".into(), json!(state.query_name_draft));
    map.insert(
        "confirm_empty_trash".into(),
        json!(state.confirm_empty_trash),
    );
    map.insert("queries".into(), json!(queries_json));
    map.insert("open_tasks_count".into(), json!(open_tasks_count));
    map.insert("pinned_count".into(), json!(pinned_count));
    map.insert("archived_count".into(), json!(archived_count));
    map.insert("trash_count".into(), json!(meta.trashed.len()));
    map.insert("trash_items".into(), json!(trash_items));
    map.insert("edit_text".into(), json!(state.edit_text));
    map.insert("edit_time".into(), json!(state.edit_time));
    map.insert("reply_text".into(), json!(state.reply_text));
    map.insert("editable".into(), json!(state.editable));
    map.insert(
        "message".into(),
        json!(
            state
                .message
                .map(|(key, failed)| json!({ "key": key, "failed": failed }))
        ),
    );
    map.insert("entries".into(), json!(entries));
    map.insert("gallery_cols".into(), json!(gallery_cols));
    map.insert("review".into(), review_json);
    map.insert("total".into(), json!(total));
    map.insert("shown".into(), json!(matching.len()));
    map.insert("filtering".into(), json!(filtering));
    map.insert("filter".into(), json!(filter));
    map.insert("more".into(), json!(more));
    map.insert("empty".into(), json!(empty_key));
    map.insert(
        "stats".into(),
        json!({
            "entries": total.saturating_sub(archived_count),
            "tags": tags.len(),
            "days": counts.len(),
            "today": counts.get(&today).copied().unwrap_or(0),
        }),
    );
    map.insert("pinned_visible_count".into(), json!(pinned_visible_count));
    map.insert("heatmap".into(), json!(heatmap));
    map.insert("heatmap_months".into(), json!(heatmap_months));
    map.insert("heatmap_recent".into(), json!(recent));
    map.insert(
        "heatmap_summary".into(),
        json!(crate::locale::t_with(
            language,
            "heatmap-summary",
            &[
                ("weeks", &WEEKS.to_string()),
                ("recent", &recent.to_string()),
            ],
        )),
    );
    map.insert(
        "activity_label".into(),
        json!(crate::locale::t_with(
            language,
            "activity-label",
            &[
                ("weeks", &WEEKS.to_string()),
                ("recent", &recent.to_string()),
            ],
        )),
    );
    map.insert("tags".into(), json!(tags_json));
    map.insert("quick_tags".into(), json!(quick_tags));
    map.insert("pinned_tags".into(), json!(pinned_tag_items));
    map.insert("tag_tree".into(), json!(tag_tree));
    map.insert("month".into(), json!(month_label));
    map.insert(
        "calendar_section_title".into(),
        json!(calendar_section_title),
    );
    map.insert("weekdays".into(), json!(weekdays));
    map.insert("weeks".into(), json!(weeks));

    (
        Value::Object(map),
        ComputedIndex {
            flat_tags,
            tree_tags,
            pinned_tags: pinned_tag_names,
            reply_pairs,
            journals: Vec::new(),
            review_total,
        },
    )
}

/// Removes the first Markdown image `![alt](url)` from `text` so Gallery and
/// Moments cards don't duplicate the cover image already shown above the body.
pub fn strip_first_markdown_image(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b'!' && bytes[i + 1] == b'[' {
            let after_bang = &text[i + 2..];
            if let Some(close_bracket) = after_bang.find("](") {
                let after_open = &after_bang[close_bracket + 2..];
                if let Some(close_paren) = after_open.find(')') {
                    let end = i + 2 + close_bracket + 2 + close_paren + 1;
                    let mut out = String::with_capacity(text.len());
                    out.push_str(text[..i].trim_end());
                    let rest = text[end..].trim_start();
                    if !out.is_empty() && !rest.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(rest);
                    return out.trim().to_owned();
                }
            }
        }
        i += 1;
    }
    text.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const JOURNAL: &str = "\
## 2026-12-07

- 10:31 Newest #仕事 https://example.com
- 09:12 Earlier ![img](./attachments/pic.png)

## 2026-12-05

- 18:40 Older #仕事/設計 #work `code`
  - [x] Done step
  - [ ] Next step
";

    fn today() -> i64 {
        clock::days("2026-12-07").unwrap()
    }

    #[test]
    fn entries_index_cjk_and_nested_tags_with_numeric_ids() {
        let (v, idx) = data_with_meta(JOURNAL, &State::default(), &Meta::default(), today(), "ja");
        assert_eq!(v["heatmap"].as_array().unwrap().len(), WEEKS as usize);
        assert_eq!(
            v["heatmap_months"].as_array().unwrap().len(),
            WEEKS as usize
        );
        assert!(idx.tree_tags.iter().any(|t| t == "仕事"));
        assert!(idx.tree_tags.iter().any(|t| t == "仕事/設計"));
        assert_eq!(v["tag_tree"][0]["index"], 0);
    }

    #[test]
    fn collapsible_and_pinned_tag_tree_hides_descendants_when_collapsed() {
        let mut state = State::default();
        state.collapsed_tags.insert("仕事".into());
        let mut meta = Meta::default();
        meta.pinned_tags.insert("work".into());

        let (v, idx) = data_with_meta(JOURNAL, &state, &meta, today(), "ja");
        assert!(idx.tree_tags.iter().any(|t| t == "仕事"));
        assert!(!idx.tree_tags.iter().any(|t| t == "仕事/設計"));
        assert_eq!(idx.pinned_tags, vec!["work".to_owned()]);
        assert_eq!(v["pinned_tags"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn untagged_filter_and_chat_self_alignment_work() {
        let state = State {
            content_type: ContentType::Untagged,
            ..State::default()
        };
        let (v, _) = data_with_meta(JOURNAL, &state, &Meta::default(), today(), "en");
        assert_eq!(v["shown"], 1);
        assert_eq!(v["entries"][0]["time"], "09:12");

        let chat_state = State {
            layout: Layout::Chat,
            ..State::default()
        };
        let (c, _) = data_with_meta(JOURNAL, &chat_state, &Meta::default(), today(), "en");
        // Single-user chat entries right-align as self.
        assert_eq!(c["entries"][0]["is_self"], true);
    }

    #[test]
    fn content_type_filter_is_localized_and_chat_sort_flips_cleanly() {
        let state = State {
            content_type: ContentType::Links,
            ..State::default()
        };
        let (v, _) = data_with_meta(JOURNAL, &state, &Meta::default(), today(), "ja");
        assert_eq!(v["filter"], "リンク付き");

        let chat_default = State {
            layout: Layout::Chat,
            sort_asc: false,
            ..State::default()
        };
        let (c1, _) = data_with_meta(JOURNAL, &chat_default, &Meta::default(), today(), "en");
        let chat_flipped = State {
            layout: Layout::Chat,
            sort_asc: true,
            ..State::default()
        };
        let (c2, _) = data_with_meta(JOURNAL, &chat_flipped, &Meta::default(), today(), "en");
        assert_ne!(c1["entries"][0]["id"], c2["entries"][0]["id"]);
    }

    #[test]
    fn masonry_gallery_balances_columns_and_calendar_includes_previews() {
        let gallery_state = State {
            layout: Layout::Gallery,
            ..State::default()
        };
        let (g, _) = data_with_meta(JOURNAL, &gallery_state, &Meta::default(), today(), "en");
        let cols = g["gallery_cols"].as_array().unwrap();
        assert_eq!(cols.len(), 3);
        let total_cards: usize = cols.iter().map(|c| c.as_array().unwrap().len()).sum();
        assert_eq!(total_cards, 3);

        let cal_state = State {
            layout: Layout::Calendar,
            ..State::default()
        };
        let (cal, _) = data_with_meta(JOURNAL, &cal_state, &Meta::default(), today(), "en");
        let weeks = cal["weeks"].as_array().unwrap();
        let dec7 = weeks
            .iter()
            .flat_map(|w| w.as_array().unwrap())
            .find(|d| d["date"] == "2026-12-07")
            .unwrap();
        assert_eq!(dec7["count"], 2);
        assert_eq!(dec7["previews"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn review_stage_tracks_scopes_progress_and_hides_composer() {
        let state = State {
            tab: Tab::Review,
            review_scope: ReviewScope::OnThisDay,
            ..State::default()
        };
        let (v, _) = data_with_meta(JOURNAL, &state, &Meta::default(), today(), "en");
        assert_eq!(v["show_composer"], false);
        assert_eq!(v["review"]["total"], 2);
        assert_eq!(v["review"]["pos"], 1);
        assert_eq!(v["review"]["progress_pct"], 50);
    }

    #[test]
    fn long_entries_collapse_and_task_progress_is_computed() {
        let long = "Line 1\nLine 2\nLine 3\nLine 4\nLine 5\nLine 6\nLine 7";
        let (is_long, preview) = collapse_entry_text(long);
        assert!(is_long);
        assert!(preview.ends_with('…'));
        assert!(!preview.contains("Line 7"));

        let (v, _) = data_with_meta(JOURNAL, &State::default(), &Meta::default(), today(), "en");
        let older = v["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["time"] == "18:40")
            .unwrap();
        assert_eq!(older["task_progress"], "1/2");
    }

    #[test]
    fn trash_round_trips_replies_pinned_tags_and_reply_pairs_use_safe_indices() {
        let mut meta = Meta::default();
        meta.pinned_tags.insert("仕事".into());
        let days = entries::parse(JOURNAL);
        let first_id = days[0].entries[0].id.clone();
        meta.replies.insert(
            first_id.clone(),
            vec![Reply {
                id: "r-1".into(),
                author: Some("Alice".into()),
                date: "2026-12-07".into(),
                time: "11:00".into(),
                text: "Nice".into(),
            }],
        );
        let (_, idx) = data_with_meta(JOURNAL, &State::default(), &meta, today(), "en");
        assert_eq!(idx.reply_pairs, vec![(first_id, "r-1".to_owned())]);

        meta.trashed.push(TrashedEntry {
            id: "t1".into(),
            date: "2026-12-06".into(),
            time: "08:00".into(),
            text: "Deleted memo".into(),
            author: Some("Alice".into()),
            replies: vec![Reply {
                id: "r-1".into(),
                author: Some("Bob".into()),
                date: "2026-12-06".into(),
                time: "09:00".into(),
                text: "Reply".into(),
            }],
            deleted_at: "2026-12-07 12:00".into(),
        });
        assert_eq!(Meta::from_json(&meta.to_json()), meta);
    }

    #[test]
    fn strip_first_markdown_image_avoids_gallery_duplication_with_multibyte_text() {
        assert_eq!(
            strip_first_markdown_image("![写真](./attachments/a.png)"),
            ""
        );
        assert_eq!(
            strip_first_markdown_image("メモ ![写真](./attachments/a.png)\n本文"),
            "メモ\n本文"
        );
        assert_eq!(
            strip_first_markdown_image("![a](1.png) ![b](2.png)"),
            "![b](2.png)"
        );
    }

    #[test]
    fn pinned_entries_do_not_duplicate_date_headers_and_heatmap_summary_is_localized() {
        let multi = "\
## 2026-12-07

- 10:31 Today first
- 09:00 Today second

## 2026-12-05

- 18:40 Old pinned
- 12:00 Old normal
";
        let days = entries::parse(multi);
        let pinned_id = days[1].entries[0].id.clone();
        let mut meta = Meta::default();
        meta.pinned.insert(pinned_id);

        let (v, _) = data_with_meta(multi, &State::default(), &meta, today(), "en");
        let entries = v["entries"].as_array().unwrap();
        assert_eq!(entries[0]["pinned"], true);
        assert_eq!(entries[0]["show_pinned_header"], true);
        assert_eq!(entries[0]["show_date_header"], false);
        let dec5_headers: Vec<&Value> = entries
            .iter()
            .filter(|e| e["date"] == "2026-12-05" && e["show_date_header"] == true)
            .collect();
        assert_eq!(dec5_headers.len(), 1);
        assert_eq!(dec5_headers[0]["date_count"], 1);
        assert_eq!(v["heatmap_summary"], "4 in 15w");

        let (vj, _) = data_with_meta(multi, &State::default(), &meta, today(), "ja");
        assert_eq!(vj["heatmap_summary"], "直近15週: 4件");
    }
}
