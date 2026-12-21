//! View state and UI option enums for the journal view.

use std::collections::BTreeSet;

use super::PAGE;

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
