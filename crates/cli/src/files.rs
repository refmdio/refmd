//! File names for export and import (docs/cli.md, section 6).

use std::collections::BTreeSet;
use std::path::Path;

/// Names that Windows reserves for devices, in any case and with any
/// extension.
const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// A file name for a title that is valid on every platform: characters that
/// file systems reserve become `_`, trailing dots and spaces are removed,
/// and reserved device names get a trailing `_`.
pub fn file_name(title: &str) -> String {
    let mut name: String = title
        .chars()
        .map(|character| match character {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            character if character.is_control() => '_',
            character => character,
        })
        .collect();
    while name.ends_with(['.', ' ']) {
        name.pop();
    }
    let name = name.trim_start().to_owned();
    if name.is_empty() {
        return "Untitled".into();
    }
    if RESERVED
        .iter()
        .any(|reserved| name.eq_ignore_ascii_case(reserved))
    {
        return format!("{name}_");
    }
    name
}

/// Picks `name`, or `name (2)`, `name (3)`, ..., so that names within one
/// directory differ regardless of case.
pub fn unique(name: String, used: &mut BTreeSet<String>) -> String {
    let mut candidate = name.clone();
    let mut counter = 2;
    while !used.insert(candidate.to_lowercase()) {
        candidate = format!("{name} ({counter})");
        counter += 1;
    }
    candidate
}

/// Whether a file holds Markdown, by its extension.
pub fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("md") || extension.eq_ignore_ascii_case("markdown")
        })
}

/// Whether an imported directory entry is hidden, such as an editor's
/// settings directory.
pub fn is_hidden(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with('.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_portable_file_names() {
        assert_eq!(file_name("Plan: Q3/Q4?"), "Plan_ Q3_Q4_");
        assert_eq!(file_name("notes. "), "notes");
        assert_eq!(file_name("  "), "Untitled");
        assert_eq!(file_name("con"), "con_");
        assert_eq!(file_name("会議メモ"), "会議メモ");
        let mut used = BTreeSet::new();
        assert_eq!(unique("Plan".into(), &mut used), "Plan");
        assert_eq!(unique("plan".into(), &mut used), "plan (2)");
        assert_eq!(unique("Plan".into(), &mut used), "Plan (3)");
    }

    #[test]
    fn recognizes_markdown_and_hidden_entries() {
        assert!(is_markdown(Path::new("a/Plan.MD")));
        assert!(is_markdown(Path::new("x.markdown")));
        assert!(!is_markdown(Path::new("image.png")));
        assert!(is_hidden(Path::new("vault/.obsidian")));
        assert!(!is_hidden(Path::new("vault/notes")));
    }
}
