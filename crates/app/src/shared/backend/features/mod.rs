//! Built-in features that users can individually enable or disable in
//! Settings → Features.
//!
//! Opinionated or workflow-specific features (such as slash commands,
//! templates, layout presets, Neovim mode, and Git sync) start disabled by
//! default so minimal setups stay uncluttered; foundational navigation and
//! editing helpers start enabled.

use serde::{Deserialize, Serialize};

mod dates;
mod links;
mod paths;

use crate::shared::model::ItemId;
pub use dates::{
    DEFAULT_DATE_FORMAT, DEFAULT_TIME_FORMAT, DailyNotesConfig, TemplatesConfig,
    expand_template_at, format_moment_local,
};
#[cfg(test)]
pub use dates::{expand_template, expand_template_with_seconds, format_moment_seconds};
pub use links::{default_extract_title, link_first_mention, outgoing_links, unlinked_mentions};
pub use paths::{
    all_folder_paths, all_note_paths, find_daily_folder_with_config, find_daily_note_with_config,
    find_daily_template_with_config, list_templates,
};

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

/// Identifiers of built-in RefMD features toggled in Settings → Features.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FeatureId {
    Backlinks,
    OutgoingLinks,
    Outline,
    PagePreview,
    Properties,
    Bookmarks,
    DailyNotes,
    TemporaryNotes,
    NoteComposer,
    SlashCommands,
    Templates,
    Workspaces,
    Neovim,
    GitSync,
}

impl FeatureId {
    /// Display order in Settings → Features.
    pub const ALL: [Self; 14] = [
        Self::Backlinks,
        Self::OutgoingLinks,
        Self::Outline,
        Self::PagePreview,
        Self::Properties,
        Self::Bookmarks,
        Self::DailyNotes,
        Self::TemporaryNotes,
        Self::NoteComposer,
        Self::SlashCommands,
        Self::Templates,
        Self::Workspaces,
        Self::Neovim,
        Self::GitSync,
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
            Self::TemporaryNotes => "temporary_notes",
            Self::NoteComposer => "note_composer",
            Self::SlashCommands => "slash_commands",
            Self::Templates => "templates",
            Self::Workspaces => "workspaces",
            Self::Neovim => "neovim",
            Self::GitSync => "git_sync",
        }
    }

    /// Translation key for the feature's display name.
    pub const fn title_key(self) -> &'static str {
        match self {
            Self::Backlinks => "features.backlinks",
            Self::OutgoingLinks => "features.outgoing_links",
            Self::Outline => "features.outline",
            Self::PagePreview => "features.page_preview",
            Self::Properties => "features.properties",
            Self::Bookmarks => "features.bookmarks",
            Self::DailyNotes => "features.daily_notes",
            Self::TemporaryNotes => "features.temporary_notes",
            Self::NoteComposer => "features.note_composer",
            Self::SlashCommands => "features.slash_commands",
            Self::Templates => "features.templates",
            Self::Workspaces => "features.workspaces",
            Self::Neovim => "features.neovim",
            Self::GitSync => "features.git_sync",
        }
    }

    /// Translation key for the feature's description.
    pub const fn hint_key(self) -> &'static str {
        match self {
            Self::Backlinks => "features.backlinks_hint",
            Self::OutgoingLinks => "features.outgoing_links_hint",
            Self::Outline => "features.outline_hint",
            Self::PagePreview => "features.page_preview_hint",
            Self::Properties => "features.properties_hint",
            Self::Bookmarks => "features.bookmarks_hint",
            Self::DailyNotes => "features.daily_notes_hint",
            Self::TemporaryNotes => "features.temporary_notes_hint",
            Self::NoteComposer => "features.note_composer_hint",
            Self::SlashCommands => "features.slash_commands_hint",
            Self::Templates => "features.templates_hint",
            Self::Workspaces => "features.workspaces_hint",
            Self::Neovim => "features.neovim_hint",
            Self::GitSync => "features.git_sync_hint",
        }
    }
}

fn default_true() -> bool {
    true
}

/// Account-synchronized configuration for built-in features (stored under the
/// synced `"features_config"` UI setting key, separate from per-device ON/OFF
/// toggles in [`Features`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeaturesConfig {
    #[serde(default)]
    pub daily_notes_config: DailyNotesConfig,
    #[serde(default)]
    pub templates_config: TemplatesConfig,
}

/// Per-device enablement state of every built-in feature.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Features {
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
    pub temporary_notes: bool,
    #[serde(default = "default_true")]
    pub note_composer: bool,
    #[serde(default)]
    pub slash_commands: bool,
    #[serde(default)]
    pub templates: bool,
    #[serde(default)]
    pub workspaces: bool,
    #[serde(default)]
    pub git_sync: bool,
    #[serde(default)]
    pub daily_notes_config: DailyNotesConfig,
    #[serde(default)]
    pub templates_config: TemplatesConfig,
}

impl Default for Features {
    fn default() -> Self {
        Self {
            backlinks: true,
            outgoing_links: true,
            outline: true,
            page_preview: true,
            properties: true,
            bookmarks: true,
            daily_notes: true,
            temporary_notes: true,
            note_composer: true,
            slash_commands: false,
            templates: false,
            workspaces: false,
            git_sync: false,
            daily_notes_config: DailyNotesConfig::default(),
            templates_config: TemplatesConfig::default(),
        }
    }
}

impl Features {
    pub fn is_enabled(&self, id: FeatureId) -> bool {
        match id {
            FeatureId::Backlinks => self.backlinks,
            FeatureId::OutgoingLinks => self.outgoing_links,
            FeatureId::Outline => self.outline,
            FeatureId::PagePreview => self.page_preview,
            FeatureId::Properties => self.properties,
            FeatureId::Bookmarks => self.bookmarks,
            FeatureId::DailyNotes => self.daily_notes,
            FeatureId::TemporaryNotes => self.temporary_notes,
            FeatureId::NoteComposer => self.note_composer,
            FeatureId::SlashCommands => self.slash_commands,
            FeatureId::Templates => self.templates,
            FeatureId::Workspaces => self.workspaces,
            FeatureId::Neovim => false,
            FeatureId::GitSync => self.git_sync,
        }
    }

    pub fn set_enabled(&mut self, id: FeatureId, enabled: bool) {
        match id {
            FeatureId::Backlinks => self.backlinks = enabled,
            FeatureId::OutgoingLinks => self.outgoing_links = enabled,
            FeatureId::Outline => self.outline = enabled,
            FeatureId::PagePreview => self.page_preview = enabled,
            FeatureId::Properties => self.properties = enabled,
            FeatureId::Bookmarks => self.bookmarks = enabled,
            FeatureId::DailyNotes => self.daily_notes = enabled,
            FeatureId::TemporaryNotes => self.temporary_notes = enabled,
            FeatureId::NoteComposer => self.note_composer = enabled,
            FeatureId::SlashCommands => self.slash_commands = enabled,
            FeatureId::Templates => self.templates = enabled,
            FeatureId::Workspaces => self.workspaces = enabled,
            FeatureId::Neovim => {}
            FeatureId::GitSync => self.git_sync = enabled,
        }
    }
}

/// Built-in slash command suggestions narrowed by `query`.
pub fn slash_suggestions(query: &str) -> Vec<crate::shared::suggestions::Suggestion> {
    use crate::shared::suggestions::Suggestion;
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
    crate::shared::suggestions::narrow(items, query)
}

/// The `/` trigger for built-in slash commands, active only while
/// `FeatureId::SlashCommands` is enabled.
pub fn slash_trigger(
    enabled: impl Fn(&gpui_kit::App) -> bool + 'static,
) -> crate::shared::suggestions::Trigger {
    crate::shared::suggestions::Trigger {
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
    use super::{FeatureId, Features};

    #[test]
    fn defaults_keep_opinionated_features_off() {
        let cfg = Features::default();
        assert!(cfg.is_enabled(FeatureId::Backlinks));
        assert!(cfg.is_enabled(FeatureId::OutgoingLinks));
        assert!(cfg.is_enabled(FeatureId::Outline));
        assert!(cfg.is_enabled(FeatureId::PagePreview));
        assert!(cfg.is_enabled(FeatureId::Properties));
        assert!(cfg.is_enabled(FeatureId::Bookmarks));
        assert!(cfg.is_enabled(FeatureId::NoteComposer));
        assert!(!cfg.is_enabled(FeatureId::SlashCommands));
        assert!(!cfg.is_enabled(FeatureId::Templates));
        assert!(!cfg.is_enabled(FeatureId::Workspaces));
        assert!(!cfg.is_enabled(FeatureId::GitSync));
    }

    #[test]
    fn partial_json_preserves_defaults() {
        let cfg: Features = serde_json::from_str(r#"{"slash_commands":true,"outline":false}"#)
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
