//! The commands of the workbench, their keyboard shortcuts, which the user
//! can change, and the search of the command palette.
//!
//! The workbench matches shortcuts itself, before GPUI's key bindings, so that
//! a shortcut the user removes or moves stops working at once on every
//! platform. The keymap is a device setting of the account.

use std::collections::BTreeMap;

use gpui_kit::{Keystroke, Modifiers};
use serde_json::{Value, json};

/// The name of the device setting that holds the user's shortcuts.
pub const SETTING: &str = "keymap";

/// A command of the workbench.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Command {
    ShowCommands,
    KeyboardShortcuts,
    GoToDocument,
    SwitchWorkspace,
    NewDocument,
    NewFolder,
    NewWorkspace,
    SearchDocuments,
    FindInDocument,
    ReplaceInDocument,
    GoBack,
    GoForward,
    NewTab,
    ToggleLeftSidebar,
    ToggleRightSidebar,
    LinkToDocument,
    EditSource,
    EditRendered,
    ShowPreview,
    TogglePreview,
    ToggleNvimMode,
    ToggleBookmark,
    SaveWorkspaceLayout,
    LoadWorkspaceLayout,
    InsertTemplate,
    InsertCurrentDate,
    InsertCurrentTime,
    OpenDailyNote,
    NewTemporaryNote,
    SaveTemporaryNote,
    GitSyncNow,
    GitConfigure,
    ExtractToNewNote,
    MergeWithDocument,
    SplitView,
    AddComment,
    ToggleComments,
    ActivateDecoration,
    SplitRight,
    SplitDown,
    CloseTab,
    NextTab,
    PreviousTab,
    FocusNextPane,
    FocusPreviousPane,
    MoveTabToNextPane,
    ClosePane,
    GrowPane,
    ShrinkPane,
    ZoomIn,
    ZoomOut,
    ResetZoom,
    /// Open the workspace link graph view.
    OpenGraphView,
    /// Open the local link graph centered on the active document.
    OpenLocalGraphView,
    /// Uses the default theme until the next start, so that a theme that
    /// makes the interface hard to use can always be turned off (themes
    /// section 8).
    UseDefaultTheme,
}

impl Command {
    pub const ALL: [Command; 55] = [
        Command::ShowCommands,
        Command::KeyboardShortcuts,
        Command::GoToDocument,
        Command::SwitchWorkspace,
        Command::NewDocument,
        Command::NewFolder,
        Command::NewWorkspace,
        Command::SearchDocuments,
        Command::FindInDocument,
        Command::ReplaceInDocument,
        Command::GoBack,
        Command::GoForward,
        Command::NewTab,
        Command::ToggleLeftSidebar,
        Command::ToggleRightSidebar,
        Command::LinkToDocument,
        Command::EditSource,
        Command::EditRendered,
        Command::ShowPreview,
        Command::TogglePreview,
        Command::ToggleNvimMode,
        Command::ToggleBookmark,
        Command::SaveWorkspaceLayout,
        Command::LoadWorkspaceLayout,
        Command::InsertTemplate,
        Command::InsertCurrentDate,
        Command::InsertCurrentTime,
        Command::OpenDailyNote,
        Command::NewTemporaryNote,
        Command::SaveTemporaryNote,
        Command::GitSyncNow,
        Command::GitConfigure,
        Command::ExtractToNewNote,
        Command::MergeWithDocument,
        Command::SplitView,
        Command::AddComment,
        Command::ToggleComments,
        Command::ActivateDecoration,
        Command::SplitRight,
        Command::SplitDown,
        Command::CloseTab,
        Command::NextTab,
        Command::PreviousTab,
        Command::FocusNextPane,
        Command::FocusPreviousPane,
        Command::MoveTabToNextPane,
        Command::ClosePane,
        Command::GrowPane,
        Command::ShrinkPane,
        Command::ZoomIn,
        Command::ZoomOut,
        Command::ResetZoom,
        Command::OpenGraphView,
        Command::OpenLocalGraphView,
        Command::UseDefaultTheme,
    ];

    /// The stable name in the stored keymap.
    pub fn id(self) -> &'static str {
        match self {
            Command::ShowCommands => "show_commands",
            Command::KeyboardShortcuts => "keyboard_shortcuts",
            Command::GoToDocument => "go_to_document",
            Command::SwitchWorkspace => "switch_workspace",
            Command::NewDocument => "new_document",
            Command::NewFolder => "new_folder",
            Command::NewWorkspace => "new_workspace",
            Command::SearchDocuments => "search_documents",
            Command::FindInDocument => "find_in_document",
            Command::ReplaceInDocument => "replace_in_document",
            Command::GoBack => "go_back",
            Command::GoForward => "go_forward",
            Command::NewTab => "new_tab",
            Command::ToggleLeftSidebar => "toggle_left_sidebar",
            Command::ToggleRightSidebar => "toggle_right_sidebar",
            Command::LinkToDocument => "link_to_document",
            Command::EditSource => "edit_source",
            Command::EditRendered => "edit_rendered",
            Command::ShowPreview => "show_preview",
            Command::TogglePreview => "toggle_preview",
            Command::ToggleNvimMode => "toggle_nvim_mode",
            Command::ToggleBookmark => "toggle_bookmark",
            Command::SaveWorkspaceLayout => "save_workspace_layout",
            Command::LoadWorkspaceLayout => "load_workspace_layout",
            Command::InsertTemplate => "insert_template",
            Command::InsertCurrentDate => "insert_current_date",
            Command::InsertCurrentTime => "insert_current_time",
            Command::OpenDailyNote => "open_daily_note",
            Command::NewTemporaryNote => "new_temporary_note",
            Command::SaveTemporaryNote => "save_temporary_note",
            Command::GitSyncNow => "git_sync_now",
            Command::GitConfigure => "git_configure",
            Command::ExtractToNewNote => "extract_to_new_note",
            Command::MergeWithDocument => "merge_with_document",
            Command::SplitView => "split_view",
            Command::AddComment => "add_comment",
            Command::ToggleComments => "toggle_comments",
            Command::ActivateDecoration => "activate_decoration",
            Command::SplitRight => "split_right",
            Command::SplitDown => "split_down",
            Command::CloseTab => "close_tab",
            Command::NextTab => "next_tab",
            Command::PreviousTab => "previous_tab",
            Command::FocusNextPane => "focus_next_pane",
            Command::FocusPreviousPane => "focus_previous_pane",
            Command::MoveTabToNextPane => "move_tab_to_next_pane",
            Command::ClosePane => "close_pane",
            Command::GrowPane => "grow_pane",
            Command::ShrinkPane => "shrink_pane",
            Command::ZoomIn => "zoom_in",
            Command::ZoomOut => "zoom_out",
            Command::ResetZoom => "reset_zoom",
            Command::OpenGraphView => "open_graph_view",
            Command::OpenLocalGraphView => "open_local_graph_view",
            Command::UseDefaultTheme => "use_default_theme",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|command| command.id() == id)
    }

    /// The name shown in the palette and the shortcut settings, in the
    /// interface's language.
    pub fn title(self) -> String {
        crate::i18n::tr(&format!("command.{}", self.id())).to_string()
    }

    /// Translations of this command's title in other interface languages, for
    /// cross-language command palette search.
    pub fn search_aliases(self) -> Vec<gpui_kit::SharedString> {
        crate::i18n::tr_aliases(&format!("command.{}", self.id()))
    }

    /// Whether the command needs an open document.
    pub fn needs_document(self) -> bool {
        matches!(
            self,
            Command::EditSource
                | Command::FindInDocument
                | Command::ReplaceInDocument
                | Command::LinkToDocument
                | Command::EditRendered
                | Command::ShowPreview
                | Command::TogglePreview
                | Command::SaveTemporaryNote
                | Command::ToggleBookmark
                | Command::InsertTemplate
                | Command::InsertCurrentDate
                | Command::InsertCurrentTime
                | Command::ExtractToNewNote
                | Command::MergeWithDocument
                | Command::SplitView
                | Command::AddComment
                | Command::ToggleComments
                | Command::ActivateDecoration
                | Command::OpenLocalGraphView
                | Command::SplitRight
                | Command::SplitDown
                | Command::CloseTab
                | Command::NextTab
                | Command::PreviousTab
                | Command::MoveTabToNextPane
                | Command::GoBack
                | Command::GoForward
        )
    }

    /// The shortcut a command has until the user changes it.
    pub fn default_shortcut(self) -> Option<&'static str> {
        // Command on macOS, natively or in a browser; Control elsewhere.
        if crate::command_key() {
            return match self {
                Command::ShowCommands => Some("cmd-p"),
                Command::KeyboardShortcuts => Some("cmd-,"),
                Command::GoToDocument => Some("cmd-o"),
                Command::ZoomIn => Some("cmd-="),
                Command::ZoomOut => Some("cmd--"),
                Command::ResetZoom => Some("cmd-0"),
                Command::SwitchWorkspace => Some("cmd-shift-o"),
                Command::NewDocument => Some("cmd-n"),
                Command::NewFolder => Some("cmd-shift-n"),
                Command::NewTemporaryNote => Some("cmd-alt-n"),
                Command::SaveTemporaryNote => Some("cmd-s"),
                // Cmd-K links, as in most editors; search has Cmd-Shift-F.
                Command::SearchDocuments => Some("cmd-shift-f"),
                Command::FindInDocument => Some("cmd-f"),
                Command::ReplaceInDocument => Some("cmd-alt-f"),
                Command::GoBack => Some("cmd-alt-left"),
                Command::GoForward => Some("cmd-alt-right"),
                Command::NewTab => Some("cmd-t"),
                Command::LinkToDocument => Some("cmd-k"),
                Command::TogglePreview => Some("cmd-e"),
                Command::AddComment => Some("cmd-alt-m"),
                Command::ActivateDecoration => Some("cmd-."),
                Command::SplitRight => Some("cmd-\\"),
                Command::CloseTab => Some("cmd-w"),
                Command::NextTab => Some("ctrl-tab"),
                Command::PreviousTab => Some("ctrl-shift-tab"),
                _ => None,
            };
        }
        match self {
            Command::ShowCommands => Some("ctrl-p"),
            Command::KeyboardShortcuts => Some("ctrl-,"),
            Command::GoToDocument => Some("ctrl-o"),
            Command::ZoomIn => Some("ctrl-="),
            Command::ZoomOut => Some("ctrl--"),
            Command::ResetZoom => Some("ctrl-0"),
            Command::SwitchWorkspace => Some("ctrl-shift-o"),
            Command::NewDocument => Some("ctrl-n"),
            Command::NewFolder => Some("ctrl-shift-n"),
            Command::NewTemporaryNote => Some("ctrl-alt-n"),
            Command::SaveTemporaryNote => Some("ctrl-s"),
            Command::SearchDocuments => Some("ctrl-shift-f"),
            Command::FindInDocument => Some("ctrl-f"),
            Command::ReplaceInDocument => Some("ctrl-h"),
            Command::GoBack => Some("ctrl-alt-left"),
            Command::GoForward => Some("ctrl-alt-right"),
            Command::NewTab => Some("ctrl-t"),
            Command::LinkToDocument => Some("ctrl-k"),
            Command::TogglePreview => Some("ctrl-e"),
            Command::AddComment => Some("ctrl-alt-m"),
            Command::ActivateDecoration => Some("ctrl-."),
            Command::SplitRight => Some("ctrl-\\"),
            Command::CloseTab => Some("ctrl-w"),
            Command::NextTab => Some("ctrl-tab"),
            Command::PreviousTab => Some("ctrl-shift-tab"),
            _ => None,
        }
    }
}

/// A shortcut in its canonical text form, such as `ctrl-shift-p`.
pub fn canonical(keystroke: &Keystroke) -> String {
    let modifiers = &keystroke.modifiers;
    let mut text = String::new();
    for (on, name) in [
        (modifiers.control, "ctrl-"),
        (modifiers.alt, "alt-"),
        (modifiers.shift, "shift-"),
        (modifiers.platform, "cmd-"),
        (modifiers.function, "fn-"),
    ] {
        if on {
            text.push_str(name);
        }
    }
    text.push_str(&keystroke.key.to_lowercase());
    text
}

/// The modifiers and key of a shortcut written as text, such as
/// `Ctrl-Shift-P`.
fn split(text: &str) -> Option<(Modifiers, String)> {
    let text = text.trim().to_lowercase();
    let (prefix, key) = match text.strip_suffix("--") {
        Some(prefix) => (prefix.to_owned(), "-".to_owned()),
        None => {
            let (prefix, key) = text.rsplit_once('-').unwrap_or(("", &text));
            (prefix.to_owned(), key.to_owned())
        }
    };
    if key.is_empty() || key.contains(char::is_whitespace) {
        return None;
    }
    let mut modifiers = Modifiers::default();
    for name in prefix.split('-').filter(|name| !name.is_empty()) {
        match name {
            "ctrl" | "control" => modifiers.control = true,
            "alt" | "option" => modifiers.alt = true,
            "shift" => modifiers.shift = true,
            "cmd" | "super" | "win" | "platform" => modifiers.platform = true,
            "fn" => modifiers.function = true,
            _ => return None,
        }
    }
    Some((modifiers, key))
}

/// The canonical form of a shortcut written as text, or `None`.
pub fn parse(text: &str) -> Option<String> {
    let (modifiers, key) = split(text)?;
    Some(canonical(&Keystroke {
        modifiers,
        key,
        key_char: None,
    }))
}

/// The keystroke of a canonical shortcut, for showing it.
pub fn keystroke(shortcut: &str) -> Option<Keystroke> {
    let (modifiers, key) = split(shortcut)?;
    Some(Keystroke {
        modifiers,
        key,
        key_char: None,
    })
}

/// Why a keystroke cannot become a shortcut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Without Control, Alt, or Command it would take over typing.
    NeedsModifier,
    /// Text editing uses it.
    Reserved,
}

impl Refusal {
    pub fn message(&self) -> String {
        crate::i18n::tr(match self {
            Refusal::NeedsModifier => "shortcuts.needs_modifier",
            Refusal::Reserved => "shortcuts.reserved",
        })
        .to_string()
    }
}

const RESERVED: [&str; 10] = [
    "c",
    "v",
    "x",
    "z",
    "a",
    "y",
    "shift-z",
    "left",
    "right",
    "backspace",
];

/// Checks that a canonical shortcut can be assigned to a command.
pub fn assignable(shortcut: &str) -> Result<(), Refusal> {
    let (modifiers, key) = split(shortcut).ok_or(Refusal::NeedsModifier)?;
    let keystroke = Keystroke {
        modifiers,
        key,
        key_char: None,
    };
    let modifiers = &keystroke.modifiers;
    let function_key = keystroke.key.len() > 1
        && keystroke.key.starts_with('f')
        && keystroke.key[1..].parse::<u8>().is_ok();
    if !(modifiers.control || modifiers.alt || modifiers.platform || function_key) {
        return Err(Refusal::NeedsModifier);
    }
    let rest = shortcut
        .trim_start_matches("ctrl-")
        .trim_start_matches("cmd-");
    let primary_only = (modifiers.control || modifiers.platform) && !modifiers.alt;
    if primary_only && RESERVED.contains(&rest) {
        return Err(Refusal::Reserved);
    }
    Ok(())
}

/// The shortcuts of the commands: the defaults with the user's changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Keymap {
    /// Commands whose shortcut the user changed, to a shortcut or to none.
    changes: BTreeMap<Command, Option<String>>,
}

impl Keymap {
    pub fn shortcut(&self, command: Command) -> Option<String> {
        match self.changes.get(&command) {
            Some(changed) => changed.clone(),
            None => command.default_shortcut().and_then(parse),
        }
    }

    pub fn is_changed(&self, command: Command) -> bool {
        self.changes.contains_key(&command)
    }

    /// The command a canonical shortcut runs.
    pub fn command_for(&self, shortcut: &str) -> Option<Command> {
        Command::ALL
            .into_iter()
            .find(|command| self.shortcut(*command).as_deref() == Some(shortcut))
    }

    /// The other command that already uses a shortcut.
    pub fn conflict(&self, command: Command, shortcut: &str) -> Option<Command> {
        self.command_for(shortcut).filter(|other| *other != command)
    }

    /// Gives a command a shortcut, taking it from any command that has it.
    pub fn assign(&mut self, command: Command, shortcut: Option<String>) {
        if let Some(shortcut) = &shortcut
            && let Some(other) = self.conflict(command, shortcut)
        {
            self.set(other, None);
        }
        self.set(command, shortcut);
    }

    fn set(&mut self, command: Command, shortcut: Option<String>) {
        if shortcut.as_deref() == command.default_shortcut().and_then(parse).as_deref() {
            self.changes.remove(&command);
        } else {
            self.changes.insert(command, shortcut);
        }
    }

    /// Restores a command's default shortcut, unless another command now
    /// uses it.
    pub fn reset(&mut self, command: Command) -> Result<(), Command> {
        if let Some(default) = command.default_shortcut().and_then(parse)
            && let Some(other) = self.conflict(command, &default)
        {
            return Err(other);
        }
        self.changes.remove(&command);
        Ok(())
    }

    pub fn reset_all(&mut self) {
        self.changes.clear();
    }

    pub fn to_json(&self) -> String {
        let changes: serde_json::Map<String, Value> = self
            .changes
            .iter()
            .map(|(command, shortcut)| (command.id().to_owned(), json!(shortcut)))
            .collect();
        json!({ "version": 1, "shortcuts": changes }).to_string()
    }

    /// A stored keymap; unknown commands and unreadable shortcuts are left
    /// out.
    pub fn from_json(text: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(text).ok()?;
        if value["version"].as_u64() != Some(1) {
            return None;
        }
        let mut keymap = Self::default();
        for (id, shortcut) in value["shortcuts"].as_object()? {
            let Some(command) = Command::from_id(id) else {
                continue;
            };
            let shortcut = match shortcut {
                Value::Null => None,
                Value::String(text) => match parse(text) {
                    Some(shortcut) if assignable(&shortcut).is_ok() => Some(shortcut),
                    _ => continue,
                },
                _ => continue,
            };
            keymap.assign(command, shortcut);
        }
        Some(keymap)
    }
}

/// How well `query` matches `text` using `fzf`-style extended syntax and
/// Smith-Waterman fuzzy alignment. Returns the score and the UTF-8 byte offsets
/// of the matched characters.
pub fn fuzzy_match(query: &str, text: &str) -> Option<(i32, Vec<usize>)> {
    refmd_model::fuzzy::Query::parse_case_insensitive(query)
        .match_text(text)
        .map(|m| (m.score, m.positions))
}

/// The commands that match a query across the active and other interface
/// languages, best first.
#[cfg(test)]
pub fn search(query: &str, commands: &[Command]) -> Vec<(Command, Vec<usize>)> {
    let parsed = refmd_model::fuzzy::Query::parse_case_insensitive(query);
    let mut found: Vec<(i32, usize, Command, Vec<usize>)> = commands
        .iter()
        .enumerate()
        .filter_map(|(order, command)| {
            let title = command.title();
            let aliases = command.search_aliases();
            let mut fields: Vec<(&str, i32)> = Vec::with_capacity(1 + aliases.len());
            fields.push((title.as_str(), 32));
            for alias in &aliases {
                fields.push((alias.as_ref(), 0));
            }
            parsed
                .match_fields(&fields)
                .map(|m| (m.score, order, *command, m.field_positions[0].clone()))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    found
        .into_iter()
        .map(|(_, _, command, positions)| (command, positions))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_has_a_unique_id_and_default() {
        let ids: std::collections::BTreeSet<&str> = Command::ALL.iter().map(|c| c.id()).collect();
        assert_eq!(ids.len(), Command::ALL.len());
        let keymap = Keymap::default();
        let mut seen = std::collections::BTreeSet::new();
        for command in Command::ALL {
            assert_eq!(Command::from_id(command.id()), Some(command));
            if let Some(shortcut) = keymap.shortcut(command) {
                assert!(
                    seen.insert(shortcut.clone()),
                    "{shortcut} is assigned twice"
                );
                assert_eq!(assignable(&shortcut), Ok(()), "{shortcut}");
            }
        }
    }

    #[test]
    fn shortcuts_are_reassigned_without_conflicts() {
        let mut keymap = Keymap::default();
        let new_document = keymap.shortcut(Command::NewDocument).unwrap();
        assert_eq!(
            keymap.command_for(&new_document),
            Some(Command::NewDocument)
        );
        assert_eq!(
            keymap.conflict(Command::SplitDown, &new_document),
            Some(Command::NewDocument)
        );

        keymap.assign(Command::SplitDown, Some(new_document.clone()));
        assert_eq!(keymap.command_for(&new_document), Some(Command::SplitDown));
        assert_eq!(keymap.shortcut(Command::NewDocument), None);

        // The default cannot come back while another command holds it.
        assert_eq!(keymap.reset(Command::NewDocument), Err(Command::SplitDown));
        keymap.assign(Command::SplitDown, None);
        assert_eq!(keymap.reset(Command::NewDocument), Ok(()));
        assert_eq!(keymap.shortcut(Command::NewDocument), Some(new_document));
        assert!(!keymap.is_changed(Command::SplitDown));
    }

    #[test]
    fn keymaps_round_trip_through_json() {
        let mut keymap = Keymap::default();
        keymap.assign(Command::ClosePane, Some(parse("alt-shift-w").unwrap()));
        keymap.assign(Command::NewDocument, None);
        let restored = Keymap::from_json(&keymap.to_json()).unwrap();
        assert_eq!(restored, keymap);
        assert_eq!(restored.shortcut(Command::NewDocument), None);
        assert_eq!(
            Keymap::from_json(r#"{"version":1,"shortcuts":{"unknown":"ctrl-j","close_pane":"j"}}"#),
            Some(Keymap::default())
        );
    }

    #[test]
    fn typing_and_editing_keys_are_refused() {
        assert_eq!(assignable("j"), Err(Refusal::NeedsModifier));
        assert_eq!(assignable("shift-j"), Err(Refusal::NeedsModifier));
        assert_eq!(assignable("ctrl-c"), Err(Refusal::Reserved));
        assert_eq!(assignable("cmd-v"), Err(Refusal::Reserved));
        assert_eq!(assignable("ctrl-shift-c"), Ok(()));
        assert_eq!(assignable("f5"), Ok(()));
        assert_eq!(parse("Ctrl-Shift-P").as_deref(), Some("ctrl-shift-p"));
    }

    #[test]
    fn the_palette_finds_commands_by_scattered_letters() {
        assert!(fuzzy_match("spr", "Split Right").is_some());
        assert!(fuzzy_match("xyz", "Split Right").is_none());
        let (_, positions) = fuzzy_match("nd", "New Document").unwrap();
        assert_eq!(positions, [0, 4]);
        let found = search("sr", &Command::ALL);
        assert_eq!(found[0].0, Command::SplitRight);
        let found = search("prev", &Command::ALL);
        assert_eq!(found[0].0, Command::PreviousTab);
        assert_eq!(search("", &Command::ALL).len(), Command::ALL.len());
    }

    #[test]
    fn the_palette_matches_commands_across_i18n_languages() {
        let english = search("daily", &Command::ALL);
        assert_eq!(english[0].0, Command::OpenDailyNote);

        let japanese = search("デイリー", &Command::ALL);
        assert_eq!(japanese[0].0, Command::OpenDailyNote);
    }
}
