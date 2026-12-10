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

/// Expands template placeholders (`{{title}}`, `{{date}}`, `{{time}}`).
pub fn expand_template(template: &str, title: &str, date: &str, time: &str) -> String {
    template
        .replace("{{title}}", title)
        .replace("{{date}}", date)
        .replace("{{time}}", time)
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

/// Finds an existing daily note for `date_title` (preferring one inside the daily folder).
pub fn find_daily_note(documents: &[DocumentItem], date_title: &str) -> Option<ItemId> {
    let daily_folder = find_daily_folder(documents);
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

/// Finds a daily-note template inside a `Templates` / `テンプレート` folder if one exists.
pub fn find_daily_template(documents: &[DocumentItem]) -> Option<ItemId> {
    let template_folders: Vec<ItemId> = documents
        .iter()
        .filter(|doc| {
            doc.is_folder()
                && matches!(
                    doc.title.trim().to_ascii_lowercase().as_str(),
                    "templates" | "template" | "テンプレート"
                )
        })
        .map(|doc| doc.resource)
        .collect();
    if template_folders.is_empty() {
        return None;
    }
    documents.iter().find_map(|doc| {
        if doc.is_folder() {
            return None;
        }
        let in_templates = doc
            .parent
            .is_some_and(|parent| template_folders.contains(&parent));
        if !in_templates {
            return None;
        }
        let lower = doc.title.trim().to_ascii_lowercase();
        (lower.contains("daily") || lower.contains("デイリー")).then_some(doc.resource)
    })
}

/// Parses a standalone note embed (`![[Title]]`, `![[Title#Heading]]`, or
/// `![[Title#Heading|Alias]]`). Returns `(target_title, optional_heading)`.
pub fn parse_note_embed(source: &str) -> Option<(String, Option<String>)> {
    let trimmed = source.trim();
    let inner = trimmed.strip_prefix("![[")?.strip_suffix("]]")?;
    if inner.is_empty() || inner.contains('\n') || inner.contains("]]") {
        return None;
    }
    let target = inner.split('|').next()?.trim();
    if target.is_empty() {
        return None;
    }
    let (doc, heading) = match target.split_once('#') {
        Some((doc, heading)) => {
            let h = heading.trim();
            (doc.trim().to_owned(), (!h.is_empty()).then(|| h.to_owned()))
        }
        None => (target.to_owned(), None),
    };
    if doc.is_empty() {
        return None;
    }
    Some((doc, heading))
}

/// Extracts the Markdown section starting at the heading matching `heading`
/// (case-insensitive) up to the next heading of the same or higher level.
pub fn extract_heading_section(markdown: &str, heading: &str) -> Option<String> {
    let want = heading.trim().to_ascii_lowercase();
    if want.is_empty() {
        return None;
    }
    let mut collecting_level: Option<usize> = None;
    let mut lines = Vec::new();
    for line in markdown.lines() {
        let trimmed = line.trim_start();
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        let is_heading = (1..=6).contains(&hashes)
            && trimmed
                .as_bytes()
                .get(hashes)
                .is_some_and(|b| b.is_ascii_whitespace());
        if let Some(level) = collecting_level {
            if is_heading && hashes <= level {
                break;
            }
            lines.push(line);
        } else if is_heading {
            let text = trimmed[hashes..].trim().trim_end_matches('#').trim();
            if text.to_ascii_lowercase() == want {
                collecting_level = Some(hashes);
                lines.push(line);
            }
        }
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Replaces nested `![[...]]` note embeds inside an already-embedded note with
/// plain bracketed labels so recursive embeds cannot loop infinitely.
pub fn strip_nested_note_embeds(markdown: &str) -> String {
    let mut out = String::with_capacity(markdown.len());
    for (idx, line) in markdown.lines().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        if let Some((doc, heading)) = parse_note_embed(line) {
            match heading {
                Some(h) => out.push_str(&format!("*{doc} § {h}*")),
                None => out.push_str(&format!("*{doc}*")),
            }
        } else {
            out.push_str(line);
        }
    }
    out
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
    fn template_and_transclusion_helpers_work() {
        use super::{
            default_extract_title, expand_template, extract_heading_section, parse_note_embed,
            strip_nested_note_embeds,
        };

        assert_eq!(
            expand_template(
                "# {{title}}\n{{date}} {{time}}",
                "Daily",
                "2026-12-10",
                "09:30"
            ),
            "# Daily\n2026-12-10 09:30"
        );
        assert_eq!(
            parse_note_embed("![[Design Doc]]"),
            Some(("Design Doc".into(), None))
        );
        assert_eq!(
            parse_note_embed("![[Design Doc#Goals|Summary]]"),
            Some(("Design Doc".into(), Some("Goals".into())))
        );
        assert_eq!(parse_note_embed("[[Not an embed]]"), None);

        let md = "# Top\nintro\n## Goals\nline 1\n### Sub\nline 2\n## Next\nother";
        assert_eq!(
            extract_heading_section(md, "goals").as_deref(),
            Some("## Goals\nline 1\n### Sub\nline 2")
        );
        assert_eq!(
            strip_nested_note_embeds("before\n![[Other#Sec]]\nafter"),
            "before\n*Other § Sec*\nafter"
        );
        assert_eq!(default_extract_title("\n## My Section\nbody"), "My Section");
    }
}
