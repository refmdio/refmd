//! Built-in core plugins that users can individually enable or disable in
//! Settings → Core plugins.
//!
//! Opinionated or workflow-specific features (such as slash commands,
//! templates, and layout presets) start disabled by default so minimal setups
//! stay uncluttered; foundational navigation and editing helpers start enabled.

use serde::{Deserialize, Serialize};

use super::model::{DocumentItem, ItemId};

/// A pinned document bookmark persisted per device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    pub workspace: ItemId,
    pub resource: ItemId,
    pub title: String,
}

/// A named snapshot of open document tabs for quick layout switching.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceLayoutPreset {
    pub name: String,
    pub documents: Vec<(ItemId, ItemId)>,
    pub active: Option<(ItemId, ItemId)>,
}

/// Finds outgoing links (`refmd://items/{workspace}/{item}`) in `text` that
/// target documents in `documents`.
pub fn outgoing_links(
    text: &str,
    workspace: ItemId,
    current: ItemId,
    documents: &[DocumentItem],
) -> Vec<DocumentItem> {
    let prefix = format!("refmd://items/{}/", workspace.encode());
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find(&prefix) {
        let after = &rest[pos + prefix.len()..];
        let id_len = after
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
            .unwrap_or(after.len());
        let encoded = &after[..id_len];
        if let Some(target) = ItemId::decode(encoded)
            && target != current
            && !found.iter().any(|d: &DocumentItem| d.resource == target)
            && let Some(doc) = documents
                .iter()
                .find(|d| d.resource == target && !d.is_folder())
        {
            found.push(doc.clone());
        }
        rest = &after[id_len..];
    }
    found
}

/// Finds documents in `documents` whose title appears in `text` outside of
/// already-linked occurrences, excluding `current` and already-linked targets.
pub fn unlinked_mentions(
    text: &str,
    workspace: ItemId,
    current: ItemId,
    documents: &[DocumentItem],
) -> Vec<DocumentItem> {
    let linked = outgoing_links(text, workspace, current, documents);
    let mut mentions = Vec::new();
    for doc in documents {
        if doc.resource == current || doc.is_folder() {
            continue;
        }
        let title = doc.title.trim();
        if title.chars().count() < 2 {
            continue;
        }
        if linked.iter().any(|d| d.resource == doc.resource) {
            continue;
        }
        if find_unlinked_mention(text, title).is_some() {
            mentions.push(doc.clone());
        }
    }
    mentions
}

/// Finds the byte range of the first occurrence of `title` in `text` that is
/// not inside a Markdown link `[...](...)`.
pub fn find_unlinked_mention(text: &str, title: &str) -> Option<std::ops::Range<usize>> {
    if title.is_empty() {
        return None;
    }
    let mut offset = 0;
    while let Some(rel) = text[offset..].find(title) {
        let start = offset + rel;
        let end = start + title.len();
        if !inside_markdown_link(text, start, end) {
            return Some(start..end);
        }
        offset = end;
    }
    None
}

/// Replaces the first unlinked occurrence of `title` in `text` with `link`.
pub fn link_first_mention(text: &str, title: &str, link: &str) -> Option<String> {
    let range = find_unlinked_mention(text, title)?;
    let mut out = String::with_capacity(text.len() + link.len());
    out.push_str(&text[..range.start]);
    out.push_str(link);
    out.push_str(&text[range.end..]);
    Some(out)
}

fn inside_markdown_link(text: &str, start: usize, end: usize) -> bool {
    let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[end..].find('\n').map_or(text.len(), |i| end + i);
    let before = &text[line_start..start];
    let after = &text[end..line_end];
    // Inside `[...](...)` label or URL.
    let in_brackets = before
        .rfind('[')
        .is_some_and(|open| before[open..].find(']').is_none() && after.contains("]("));
    let in_url = before
        .rfind("](")
        .is_some_and(|open| before[open..].find(')').is_none() && after.contains(')'));
    in_brackets || in_url
}

pub const DEFAULT_DATE_FORMAT: &str = "YYYY-MM-DD";
pub const DEFAULT_TIME_FORMAT: &str = "HH:mm";

/// Configuration for the built-in Daily notes core plugin.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyNotesConfig {
    /// Moment-style date format used for daily note titles (empty -> `YYYY-MM-DD`).
    #[serde(default)]
    pub date_format: String,
    /// Folder path inside the workspace where daily notes are created
    /// (e.g. `Daily` or `Journal/Daily`). Empty falls back to the conventional
    /// `Daily` / `Daily Notes` / `デイリー` folder or the workspace root.
    #[serde(default)]
    pub folder: String,
    /// Path or title of the template note applied when creating a new daily note
    /// (e.g. `Templates/Daily`). Empty falls back to a matching daily template
    /// inside the templates folder, or an empty note.
    #[serde(default)]
    pub template: String,
    /// Automatically open (or create) today's daily note when the workbench starts.
    #[serde(default)]
    pub open_on_startup: bool,
}

impl DailyNotesConfig {
    pub fn effective_date_format(&self) -> &str {
        let trimmed = self.date_format.trim();
        if trimmed.is_empty() {
            DEFAULT_DATE_FORMAT
        } else {
            trimmed
        }
    }
}

/// Configuration for the built-in Templates core plugin.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplatesConfig {
    /// Folder path inside the workspace containing template notes
    /// (e.g. `Templates`). Empty falls back to `Templates` / `Template` / `テンプレート`.
    #[serde(default)]
    pub folder: String,
    /// Moment-style date format used for `{{date}}` and Insert current date
    /// (empty -> `YYYY-MM-DD`).
    #[serde(default)]
    pub date_format: String,
    /// Moment-style time format used for `{{time}}` and Insert current time
    /// (empty -> `HH:mm`).
    #[serde(default)]
    pub time_format: String,
}

impl TemplatesConfig {
    pub fn effective_date_format(&self) -> &str {
        let trimmed = self.date_format.trim();
        if trimmed.is_empty() {
            DEFAULT_DATE_FORMAT
        } else {
            trimmed
        }
    }

    pub fn effective_time_format(&self) -> &str {
        let trimmed = self.time_format.trim();
        if trimmed.is_empty() {
            DEFAULT_TIME_FORMAT
        } else {
            trimmed
        }
    }
}

/// Formats `local_secs` (wall-clock local Unix seconds) using Moment.js-style
/// date/time tokens (`YYYY`, `YY`, `MMMM`, `MMM`, `MM`, `M`, `DD`, `D`, `dddd`,
/// `ddd`, `HH`, `H`, `hh`, `h`, `mm`, `m`, `ss`, `s`, `A`, `a`, and `[escaped]`).
pub fn format_moment_seconds(local_secs: i64, pattern: &str) -> String {
    const MONTHS_FULL: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const MONTHS_SHORT: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    const DAYS_FULL: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const DAYS_SHORT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

    let days = local_secs.div_euclid(86_400);
    let second_of_day = local_secs.rem_euclid(86_400);
    let hour = second_of_day / 3600;
    let minute = second_of_day % 3600 / 60;
    let second = second_of_day % 60;
    let hour12 = (hour + 11) % 12 + 1;
    let (year, month, day) = refmd_web_api::civil_from_days(days);
    let month_idx = (month.saturating_sub(1) as usize).min(11);
    let weekday = (days + 4).rem_euclid(7) as usize;

    let bytes = pattern.as_bytes();
    let mut i = 0usize;
    let mut out = String::with_capacity(pattern.len() + 8);
    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(rel_end) = pattern[i + 1..].find(']') {
                out.push_str(&pattern[i + 1..i + 1 + rel_end]);
                i += rel_end + 2;
                continue;
            }
            out.push('[');
            i += 1;
            continue;
        }
        let rest = &pattern[i..];
        if rest.starts_with("YYYY") {
            out.push_str(&format!("{year:04}"));
            i += 4;
        } else if rest.starts_with("YY") {
            out.push_str(&format!("{:02}", year.rem_euclid(100)));
            i += 2;
        } else if rest.starts_with("MMMM") {
            out.push_str(MONTHS_FULL[month_idx]);
            i += 4;
        } else if rest.starts_with("MMM") {
            out.push_str(MONTHS_SHORT[month_idx]);
            i += 3;
        } else if rest.starts_with("MM") {
            out.push_str(&format!("{month:02}"));
            i += 2;
        } else if rest.starts_with('M') {
            out.push_str(&month.to_string());
            i += 1;
        } else if rest.starts_with("DD") {
            out.push_str(&format!("{day:02}"));
            i += 2;
        } else if rest.starts_with('D') {
            out.push_str(&day.to_string());
            i += 1;
        } else if rest.starts_with("dddd") {
            out.push_str(DAYS_FULL[weekday]);
            i += 4;
        } else if rest.starts_with("ddd") {
            out.push_str(DAYS_SHORT[weekday]);
            i += 3;
        } else if rest.starts_with("HH") {
            out.push_str(&format!("{hour:02}"));
            i += 2;
        } else if rest.starts_with('H') {
            out.push_str(&hour.to_string());
            i += 1;
        } else if rest.starts_with("hh") {
            out.push_str(&format!("{hour12:02}"));
            i += 2;
        } else if rest.starts_with('h') {
            out.push_str(&hour12.to_string());
            i += 1;
        } else if rest.starts_with("mm") {
            out.push_str(&format!("{minute:02}"));
            i += 2;
        } else if rest.starts_with('m') {
            out.push_str(&minute.to_string());
            i += 1;
        } else if rest.starts_with("ss") {
            out.push_str(&format!("{second:02}"));
            i += 2;
        } else if rest.starts_with('s') {
            out.push_str(&second.to_string());
            i += 1;
        } else if rest.starts_with('A') {
            out.push_str(if hour < 12 { "AM" } else { "PM" });
            i += 1;
        } else if rest.starts_with('a') {
            out.push_str(if hour < 12 { "am" } else { "pm" });
            i += 1;
        } else if let Some(ch) = rest.chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// Formats a UTC timestamp in milliseconds using the device's local timezone
/// and a Moment.js-style format string.
pub fn format_moment_local(now_ms: i64, pattern: &str) -> String {
    let local_secs = crate::shared::plugins::template::local_seconds(now_ms);
    format_moment_seconds(local_secs, pattern)
}

/// Expands template placeholders (`{{title}}`, `{{date}}`, `{{time}}`,
/// `{{date:FORMAT}}`, and `{{time:FORMAT}}`).
pub fn expand_template_with_seconds(
    template: &str,
    title: &str,
    local_secs: i64,
    default_date_format: &str,
    default_time_format: &str,
) -> String {
    let date_fmt = if default_date_format.trim().is_empty() {
        DEFAULT_DATE_FORMAT
    } else {
        default_date_format.trim()
    };
    let time_fmt = if default_time_format.trim().is_empty() {
        DEFAULT_TIME_FORMAT
    } else {
        default_time_format.trim()
    };
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let token = &after_open[..end];
        let trimmed = token.trim();
        if trimmed == "title" {
            out.push_str(title);
        } else if trimmed == "date" {
            out.push_str(&format_moment_seconds(local_secs, date_fmt));
        } else if trimmed == "time" {
            out.push_str(&format_moment_seconds(local_secs, time_fmt));
        } else if let Some(fmt) = trimmed.strip_prefix("date:") {
            let fmt = fmt.trim();
            out.push_str(&format_moment_seconds(
                local_secs,
                if fmt.is_empty() { date_fmt } else { fmt },
            ));
        } else if let Some(fmt) = trimmed.strip_prefix("time:") {
            let fmt = fmt.trim();
            out.push_str(&format_moment_seconds(
                local_secs,
                if fmt.is_empty() { time_fmt } else { fmt },
            ));
        } else {
            // Preserve unknown `{{...}}` sequences verbatim.
            out.push_str(&rest[start..start + 2 + end + 2]);
        }
        rest = &after_open[end + 2..];
    }
    out.push_str(rest);
    out
}

/// Expands template placeholders in local time at `now_ms`.
pub fn expand_template_at(
    template: &str,
    title: &str,
    now_ms: i64,
    templates_config: &TemplatesConfig,
) -> String {
    let local_secs = crate::shared::plugins::template::local_seconds(now_ms);
    expand_template_with_seconds(
        template,
        title,
        local_secs,
        templates_config.effective_date_format(),
        templates_config.effective_time_format(),
    )
}

/// Expands template placeholders (`{{title}}`, `{{date}}`, `{{time}}`).
#[cfg(test)]
pub fn expand_template(template: &str, title: &str, date: &str, time: &str) -> String {
    template
        .replace("{{title}}", title)
        .replace("{{date}}", date)
        .replace("{{time}}", time)
}

fn normalize_path(raw: &str) -> String {
    raw.trim()
        .trim_matches('/')
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

/// Builds the full slash-separated path of `id` inside `documents` (e.g.
/// `"Templates/Meetings/Standup"`).
pub fn document_path(documents: &[DocumentItem], id: ItemId) -> String {
    let mut segments = Vec::new();
    let mut current = Some(id);
    for _ in 0..32 {
        let Some(cur_id) = current else {
            break;
        };
        let Some(doc) = documents.iter().find(|d| d.resource == cur_id) else {
            break;
        };
        segments.push(doc.title.trim().to_owned());
        current = doc.parent;
    }
    segments.reverse();
    segments.join("/")
}

/// Returns whether `parent` is `ancestor` or a nested descendant of `ancestor`.
pub fn is_descendant_of(
    documents: &[DocumentItem],
    mut parent: Option<ItemId>,
    ancestor: ItemId,
) -> bool {
    for _ in 0..32 {
        let Some(p) = parent else {
            return false;
        };
        if p == ancestor {
            return true;
        }
        parent = documents
            .iter()
            .find(|d| d.resource == p)
            .and_then(|d| d.parent);
    }
    false
}

/// Returns all folders in `documents` sorted by their full path.
pub fn all_folder_paths(documents: &[DocumentItem]) -> Vec<(ItemId, String)> {
    let mut out: Vec<(ItemId, String)> = documents
        .iter()
        .filter(|d| d.is_folder())
        .map(|d| (d.resource, document_path(documents, d.resource)))
        .filter(|(_, p)| !p.is_empty())
        .collect();
    out.sort_by_key(|a| a.1.to_lowercase());
    out
}

/// Returns all Markdown notes in `documents` sorted by their full path.
pub fn all_note_paths(documents: &[DocumentItem]) -> Vec<(ItemId, String)> {
    let mut out: Vec<(ItemId, String)> = documents
        .iter()
        .filter(|d| !d.is_folder() && d.kind == refmd_web_api::KIND_MARKDOWN)
        .map(|d| (d.resource, document_path(documents, d.resource)))
        .filter(|(_, p)| !p.is_empty())
        .collect();
    out.sort_by_key(|a| a.1.to_lowercase());
    out
}

/// Resolves a folder by slash-separated path (case-insensitive).
pub fn resolve_folder_by_path(documents: &[DocumentItem], path: &str) -> Option<ItemId> {
    let needle = normalize_path(path).to_lowercase();
    if needle.is_empty() {
        return None;
    }
    documents.iter().find_map(|doc| {
        if !doc.is_folder() {
            return None;
        }
        (normalize_path(&document_path(documents, doc.resource)).to_lowercase() == needle)
            .then_some(doc.resource)
    })
}

/// Resolves a Markdown note by full path (with optional `.md` suffix stripped,
/// case-insensitive) or bare title fallback.
pub fn resolve_note_by_path(documents: &[DocumentItem], path: &str) -> Option<ItemId> {
    let cleaned = normalize_path(path);
    let stripped = cleaned
        .strip_suffix(".md")
        .or_else(|| cleaned.strip_suffix(".MD"))
        .unwrap_or(&cleaned);
    let needle = stripped.to_lowercase();
    if needle.is_empty() {
        return None;
    }
    if let Some(exact) = documents.iter().find(|doc| {
        !doc.is_folder()
            && normalize_path(&document_path(documents, doc.resource)).to_lowercase() == needle
    }) {
        return Some(exact.resource);
    }
    if !needle.contains('/') {
        return documents
            .iter()
            .find(|doc| !doc.is_folder() && doc.title.trim().to_lowercase() == needle)
            .map(|doc| doc.resource);
    }
    None
}

/// Finds the folder where daily notes should be created/looked up, honoring
/// `config.folder` first and falling back to the conventional `Daily` / `デイリー`
/// folder when left empty.
pub fn find_daily_folder_with_config(
    documents: &[DocumentItem],
    config: &DailyNotesConfig,
) -> Option<ItemId> {
    if !config.folder.trim().is_empty() {
        return resolve_folder_by_path(documents, &config.folder);
    }
    find_daily_folder(documents)
}

/// Finds a dedicated daily-notes folder (`Daily`, `Daily Notes`, `デイリー`, `デイリーノート`).
pub fn find_daily_folder(documents: &[DocumentItem]) -> Option<ItemId> {
    documents.iter().find_map(|doc| {
        if !doc.is_folder() {
            return None;
        }
        let lower = doc.title.trim().to_ascii_lowercase();
        matches!(
            lower.as_str(),
            "daily" | "daily notes" | "daily-notes" | "デイリー" | "デイリーノート"
        )
        .then_some(doc.resource)
    })
}

/// Finds an existing daily note for `date_title`, preferring the configured
/// (or conventional) daily folder.
pub fn find_daily_note_with_config(
    documents: &[DocumentItem],
    date_title: &str,
    config: &DailyNotesConfig,
) -> Option<ItemId> {
    let daily_folder = find_daily_folder_with_config(documents, config);
    if let Some(folder) = daily_folder
        && let Some(doc) = documents.iter().find(|doc| {
            !doc.is_folder() && doc.parent == Some(folder) && doc.title.trim() == date_title
        })
    {
        return Some(doc.resource);
    }
    documents
        .iter()
        .find(|doc| !doc.is_folder() && doc.title.trim() == date_title)
        .map(|doc| doc.resource)
}

/// Finds the template folders for `templates_config` (explicit path if set,
/// otherwise conventional `Templates` / `Template` / `テンプレート` folders).
fn resolve_template_folders(
    documents: &[DocumentItem],
    templates_config: &TemplatesConfig,
) -> Vec<ItemId> {
    if !templates_config.folder.trim().is_empty() {
        return resolve_folder_by_path(documents, &templates_config.folder)
            .into_iter()
            .collect();
    }
    documents
        .iter()
        .filter(|doc| {
            doc.is_folder()
                && matches!(
                    doc.title.trim().to_ascii_lowercase().as_str(),
                    "templates" | "template" | "テンプレート"
                )
        })
        .map(|doc| doc.resource)
        .collect()
}

/// Lists candidate template notes for the template picker, recursively
/// including notes in subfolders of the configured (or conventional) template
/// folder. Returns `(resource, display_label)` sorted by label.
pub fn list_templates(
    documents: &[DocumentItem],
    templates_config: &TemplatesConfig,
) -> Vec<(ItemId, String)> {
    let folders = resolve_template_folders(documents, templates_config);
    if !folders.is_empty() {
        let mut in_folder: Vec<(ItemId, String)> = documents
            .iter()
            .filter(|doc| {
                !doc.is_folder()
                    && doc.kind == refmd_web_api::KIND_MARKDOWN
                    && folders
                        .iter()
                        .any(|&folder| is_descendant_of(documents, doc.parent, folder))
            })
            .map(|doc| {
                let full = document_path(documents, doc.resource);
                let label = folders
                    .iter()
                    .find(|&&f| is_descendant_of(documents, doc.parent, f))
                    .map(|&f| {
                        let prefix = format!("{}/", document_path(documents, f));
                        full.strip_prefix(&prefix).unwrap_or(&full).to_owned()
                    })
                    .unwrap_or(full);
                (doc.resource, label)
            })
            .collect();
        in_folder.sort_by_key(|a| a.1.to_lowercase());
        if !in_folder.is_empty() || !templates_config.folder.trim().is_empty() {
            return in_folder;
        }
    }
    all_note_paths(documents)
}

/// Finds the daily-note template, honoring `daily_config.template` first and
/// falling back to a note containing `daily` / `デイリー` inside the templates
/// folder (including subfolders).
pub fn find_daily_template_with_config(
    documents: &[DocumentItem],
    daily_config: &DailyNotesConfig,
    templates_config: &TemplatesConfig,
) -> Option<ItemId> {
    if !daily_config.template.trim().is_empty() {
        return resolve_note_by_path(documents, &daily_config.template);
    }
    let folders = resolve_template_folders(documents, templates_config);
    if folders.is_empty() {
        return None;
    }
    documents.iter().find_map(|doc| {
        if doc.is_folder() {
            return None;
        }
        let in_templates = folders
            .iter()
            .any(|&folder| is_descendant_of(documents, doc.parent, folder));
        if !in_templates {
            return None;
        }
        let lower = doc.title.trim().to_ascii_lowercase();
        (lower.contains("daily") || lower.contains("デイリー")).then_some(doc.resource)
    })
}

/// Derives a default title for an extracted note from its first non-empty line.
pub fn default_extract_title(selection: &str) -> String {
    selection
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.trim_start_matches('#').trim())
        .filter(|line| !line.is_empty())
        .map(|line| line.chars().take(60).collect())
        .unwrap_or_else(|| "Extracted note".to_owned())
}

/// Identifiers of built-in core plugins.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CorePluginId {
    Backlinks,
    OutgoingLinks,
    Outline,
    PagePreview,
    Properties,
    Bookmarks,
    DailyNotes,
    NoteComposer,
    SlashCommands,
    Templates,
    Workspaces,
}

impl CorePluginId {
    /// Display order in Settings → Core plugins.
    pub const ALL: [Self; 11] = [
        Self::Backlinks,
        Self::OutgoingLinks,
        Self::Outline,
        Self::PagePreview,
        Self::Properties,
        Self::Bookmarks,
        Self::DailyNotes,
        Self::NoteComposer,
        Self::SlashCommands,
        Self::Templates,
        Self::Workspaces,
    ];

    /// Stable element/setting identifier.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Backlinks => "backlinks",
            Self::OutgoingLinks => "outgoing_links",
            Self::Outline => "outline",
            Self::PagePreview => "page_preview",
            Self::Properties => "properties",
            Self::Bookmarks => "bookmarks",
            Self::DailyNotes => "daily_notes",
            Self::NoteComposer => "note_composer",
            Self::SlashCommands => "slash_commands",
            Self::Templates => "templates",
            Self::Workspaces => "workspaces",
        }
    }

    /// Translation key for the plugin's display name.
    pub const fn title_key(self) -> &'static str {
        match self {
            Self::Backlinks => "core_plugins.backlinks",
            Self::OutgoingLinks => "core_plugins.outgoing_links",
            Self::Outline => "core_plugins.outline",
            Self::PagePreview => "core_plugins.page_preview",
            Self::Properties => "core_plugins.properties",
            Self::Bookmarks => "core_plugins.bookmarks",
            Self::DailyNotes => "core_plugins.daily_notes",
            Self::NoteComposer => "core_plugins.note_composer",
            Self::SlashCommands => "core_plugins.slash_commands",
            Self::Templates => "core_plugins.templates",
            Self::Workspaces => "core_plugins.workspaces",
        }
    }

    /// Translation key for the plugin's description.
    pub const fn hint_key(self) -> &'static str {
        match self {
            Self::Backlinks => "core_plugins.backlinks_hint",
            Self::OutgoingLinks => "core_plugins.outgoing_links_hint",
            Self::Outline => "core_plugins.outline_hint",
            Self::PagePreview => "core_plugins.page_preview_hint",
            Self::Properties => "core_plugins.properties_hint",
            Self::Bookmarks => "core_plugins.bookmarks_hint",
            Self::DailyNotes => "core_plugins.daily_notes_hint",
            Self::NoteComposer => "core_plugins.note_composer_hint",
            Self::SlashCommands => "core_plugins.slash_commands_hint",
            Self::Templates => "core_plugins.templates_hint",
            Self::Workspaces => "core_plugins.workspaces_hint",
        }
    }
}

fn default_true() -> bool {
    true
}

/// Per-device enablement state of every built-in core plugin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorePlugins {
    #[serde(default = "default_true")]
    pub backlinks: bool,
    #[serde(default = "default_true")]
    pub outgoing_links: bool,
    #[serde(default = "default_true")]
    pub outline: bool,
    #[serde(default = "default_true")]
    pub page_preview: bool,
    #[serde(default = "default_true")]
    pub properties: bool,
    #[serde(default = "default_true")]
    pub bookmarks: bool,
    #[serde(default = "default_true")]
    pub daily_notes: bool,
    #[serde(default = "default_true")]
    pub note_composer: bool,
    #[serde(default)]
    pub slash_commands: bool,
    #[serde(default)]
    pub templates: bool,
    #[serde(default)]
    pub workspaces: bool,
    #[serde(default)]
    pub daily_notes_config: DailyNotesConfig,
    #[serde(default)]
    pub templates_config: TemplatesConfig,
}

impl Default for CorePlugins {
    fn default() -> Self {
        Self {
            backlinks: true,
            outgoing_links: true,
            outline: true,
            page_preview: true,
            properties: true,
            bookmarks: true,
            daily_notes: true,
            note_composer: true,
            slash_commands: false,
            templates: false,
            workspaces: false,
            daily_notes_config: DailyNotesConfig::default(),
            templates_config: TemplatesConfig::default(),
        }
    }
}

impl CorePlugins {
    pub fn is_enabled(&self, id: CorePluginId) -> bool {
        match id {
            CorePluginId::Backlinks => self.backlinks,
            CorePluginId::OutgoingLinks => self.outgoing_links,
            CorePluginId::Outline => self.outline,
            CorePluginId::PagePreview => self.page_preview,
            CorePluginId::Properties => self.properties,
            CorePluginId::Bookmarks => self.bookmarks,
            CorePluginId::DailyNotes => self.daily_notes,
            CorePluginId::NoteComposer => self.note_composer,
            CorePluginId::SlashCommands => self.slash_commands,
            CorePluginId::Templates => self.templates,
            CorePluginId::Workspaces => self.workspaces,
        }
    }

    pub fn set_enabled(&mut self, id: CorePluginId, enabled: bool) {
        match id {
            CorePluginId::Backlinks => self.backlinks = enabled,
            CorePluginId::OutgoingLinks => self.outgoing_links = enabled,
            CorePluginId::Outline => self.outline = enabled,
            CorePluginId::PagePreview => self.page_preview = enabled,
            CorePluginId::Properties => self.properties = enabled,
            CorePluginId::Bookmarks => self.bookmarks = enabled,
            CorePluginId::DailyNotes => self.daily_notes = enabled,
            CorePluginId::NoteComposer => self.note_composer = enabled,
            CorePluginId::SlashCommands => self.slash_commands = enabled,
            CorePluginId::Templates => self.templates = enabled,
            CorePluginId::Workspaces => self.workspaces = enabled,
        }
    }
}

/// Built-in slash command suggestions narrowed by `query`.
pub fn slash_suggestions(query: &str) -> Vec<super::suggestions::Suggestion> {
    use super::suggestions::Suggestion;
    let items = vec![
        Suggestion {
            label: "h1 — Heading 1".into(),
            detail: Some("# ".into()),
            insert: "# ".into(),
        },
        Suggestion {
            label: "h2 — Heading 2".into(),
            detail: Some("## ".into()),
            insert: "## ".into(),
        },
        Suggestion {
            label: "h3 — Heading 3".into(),
            detail: Some("### ".into()),
            insert: "### ".into(),
        },
        Suggestion {
            label: "todo — Task list".into(),
            detail: Some("- [ ] ".into()),
            insert: "- [ ] ".into(),
        },
        Suggestion {
            label: "bullet — Bulleted list".into(),
            detail: Some("- ".into()),
            insert: "- ".into(),
        },
        Suggestion {
            label: "quote — Blockquote".into(),
            detail: Some("> ".into()),
            insert: "> ".into(),
        },
        Suggestion {
            label: "callout — Callout".into(),
            detail: Some("> [!note]".into()),
            insert: "> [!note]\n> ".into(),
        },
        Suggestion {
            label: "code — Code block".into(),
            detail: Some("```".into()),
            insert: "```\n\n```".into(),
        },
        Suggestion {
            label: "table — Table".into(),
            detail: Some("| Col 1 | Col 2 |".into()),
            insert: "| Column 1 | Column 2 |\n| --- | --- |\n|  |  |".into(),
        },
        Suggestion {
            label: "math — Math block".into(),
            detail: Some("$$".into()),
            insert: "$$\n\n$$".into(),
        },
        Suggestion {
            label: "divider — Horizontal rule".into(),
            detail: Some("---".into()),
            insert: "---\n".into(),
        },
    ];
    super::suggestions::narrow(items, query)
}

/// The `/` trigger for built-in slash commands, active only while
/// `CorePluginId::SlashCommands` is enabled.
pub fn slash_trigger(
    enabled: impl Fn(&gpui_kit::App) -> bool + 'static,
) -> super::suggestions::Trigger {
    super::suggestions::Trigger {
        prefix: "/",
        word_start: true,
        spaces: false,
        source: std::rc::Rc::new(move |query, cx| {
            if enabled(cx) {
                slash_suggestions(query)
            } else {
                Vec::new()
            }
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::{CorePluginId, CorePlugins};

    #[test]
    fn defaults_keep_opinionated_plugins_off() {
        let cfg = CorePlugins::default();
        assert!(cfg.is_enabled(CorePluginId::Backlinks));
        assert!(cfg.is_enabled(CorePluginId::OutgoingLinks));
        assert!(cfg.is_enabled(CorePluginId::Outline));
        assert!(cfg.is_enabled(CorePluginId::PagePreview));
        assert!(cfg.is_enabled(CorePluginId::Properties));
        assert!(cfg.is_enabled(CorePluginId::Bookmarks));
        assert!(cfg.is_enabled(CorePluginId::NoteComposer));
        assert!(!cfg.is_enabled(CorePluginId::SlashCommands));
        assert!(!cfg.is_enabled(CorePluginId::Templates));
        assert!(!cfg.is_enabled(CorePluginId::Workspaces));
    }

    #[test]
    fn partial_json_preserves_defaults() {
        let cfg: CorePlugins = serde_json::from_str(r#"{"slash_commands":true,"outline":false}"#)
            .expect("parse partial json");
        assert!(cfg.slash_commands);
        assert!(!cfg.outline);
        assert!(cfg.backlinks);
        assert!(!cfg.templates);
    }

    #[test]
    fn outgoing_links_and_unlinked_mentions_work() {
        use super::{link_first_mention, outgoing_links, unlinked_mentions};
        use crate::shared::model::{DocumentItem, ItemId};

        let ws = ItemId([1; 16]);
        let doc_a = ItemId([2; 16]);
        let doc_b = ItemId([3; 16]);
        let doc_c = ItemId([4; 16]);
        let docs = vec![
            DocumentItem {
                resource: doc_a,
                title: "Current".into(),
                kind: "markdown".into(),
                parent: None,
                trashed: None,
            },
            DocumentItem {
                resource: doc_b,
                title: "Architecture".into(),
                kind: "markdown".into(),
                parent: None,
                trashed: None,
            },
            DocumentItem {
                resource: doc_c,
                title: "Roadmap".into(),
                kind: "markdown".into(),
                parent: None,
                trashed: None,
            },
        ];
        let text = format!(
            "See [Architecture](refmd://items/{}/{}) and check the Roadmap soon.",
            ws.encode(),
            doc_b.encode()
        );
        let out = outgoing_links(&text, ws, doc_a, &docs);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].resource, doc_b);

        let mentions = unlinked_mentions(&text, ws, doc_a, &docs);
        assert_eq!(mentions.len(), 1);
        assert_eq!(mentions[0].resource, doc_c);

        let linked = link_first_mention(&text, "Roadmap", "[Roadmap](refmd://items/x/y)").unwrap();
        assert!(linked.contains("[Roadmap](refmd://items/x/y)"));
    }

    #[test]
    fn template_helpers_work() {
        use super::{
            DailyNotesConfig, TemplatesConfig, default_extract_title, expand_template,
            expand_template_with_seconds, find_daily_folder_with_config,
            find_daily_template_with_config, format_moment_seconds, list_templates,
        };
        use crate::shared::model::{DocumentItem, ItemId};

        assert_eq!(
            expand_template(
                "# {{title}}\n{{date}} {{time}}",
                "Daily",
                "2026-12-10",
                "09:30"
            ),
            "# Daily\n2026-12-10 09:30"
        );
        assert_eq!(default_extract_title("\n## My Section\nbody"), "My Section");

        // 2026-12-13 09:05:07 (Sunday)
        // Days from 1970-01-01 to 2026-12-13 = 20800 -> 20800 * 86400 + 9*3600 + 5*60 + 7
        let secs = 20_800 * 86_400 + 9 * 3600 + 5 * 60 + 7;
        assert_eq!(format_moment_seconds(secs, "YYYY-MM-DD"), "2026-12-13");
        assert_eq!(
            format_moment_seconds(secs, "YYYY/M/D (ddd) HH:mm:ss A"),
            "2026/12/13 (Sun) 09:05:07 AM"
        );
        assert_eq!(
            format_moment_seconds(secs, "[Day] DD MMMM YYYY"),
            "Day 13 December 2026"
        );
        assert_eq!(
            expand_template_with_seconds(
                "Title={{title}} | {{date}} | {{date:YYYY/MM/DD}} | {{time}} | {{time:HH:mm:ss}} | {{unknown}}",
                "Spec",
                secs,
                "YYYY-MM-DD",
                "HH:mm"
            ),
            "Title=Spec | 2026-12-13 | 2026/12/13 | 09:05 | 09:05:07 | {{unknown}}"
        );

        // Nested template folders and explicit config resolution.
        let f_templates = ItemId([10; 16]);
        let f_meetings = ItemId([11; 16]);
        let f_journal = ItemId([12; 16]);
        let d_standup = ItemId([20; 16]);
        let d_daily_tpl = ItemId([21; 16]);
        let docs = vec![
            DocumentItem {
                resource: f_templates,
                title: "Templates".into(),
                kind: "folder".into(),
                parent: None,
                trashed: None,
            },
            DocumentItem {
                resource: f_meetings,
                title: "Meetings".into(),
                kind: "folder".into(),
                parent: Some(f_templates),
                trashed: None,
            },
            DocumentItem {
                resource: f_journal,
                title: "Journal".into(),
                kind: "folder".into(),
                parent: None,
                trashed: None,
            },
            DocumentItem {
                resource: d_standup,
                title: "Standup".into(),
                kind: "markdown".into(),
                parent: Some(f_meetings),
                trashed: None,
            },
            DocumentItem {
                resource: d_daily_tpl,
                title: "My Day".into(),
                kind: "markdown".into(),
                parent: Some(f_templates),
                trashed: None,
            },
        ];

        let listed = list_templates(&docs, &TemplatesConfig::default());
        assert_eq!(
            listed,
            vec![
                (d_standup, "Meetings/Standup".to_owned()),
                (d_daily_tpl, "My Day".to_owned()),
            ]
        );

        let custom_daily = DailyNotesConfig {
            folder: "Journal".into(),
            template: "Templates/My Day".into(),
            ..Default::default()
        };
        assert_eq!(
            find_daily_folder_with_config(&docs, &custom_daily),
            Some(f_journal)
        );
        assert_eq!(
            find_daily_template_with_config(&docs, &custom_daily, &TemplatesConfig::default()),
            Some(d_daily_tpl)
        );
    }
}
