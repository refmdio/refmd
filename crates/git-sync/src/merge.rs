//! Line-based three-way merge against the last synchronized version, plus
//! conflict marker detection and one-click resolution.

/// Which side to keep when resolving a conflict block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictSide {
    /// Keep the `RefMD` (`ours`) side.
    Ours,
    /// Keep the `Git` (`theirs`) side.
    Theirs,
}

/// The result of merging two changed versions of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Merged {
    pub text: String,
    /// Whether overlapping changes were kept side by side with conflict
    /// markers.
    pub conflict: bool,
}

/// Merges `local` and `remote`, both changed from `base`, line by line.
/// Overlapping changes keep both versions between conflict markers, the
/// document's first, labeled `RefMD` and `Git`.
pub fn merge(base: &str, local: &str, remote: &str) -> Merged {
    if local == remote {
        return Merged {
            text: local.to_owned(),
            conflict: false,
        };
    }
    let mut options = diffy::MergeOptions::new();
    options.set_conflict_style(diffy::ConflictStyle::Merge);
    match options.merge(base, local, remote) {
        Ok(text) => Merged {
            text,
            conflict: false,
        },
        Err(text) => Merged {
            text: relabel(&text),
            conflict: true,
        },
    }
}

/// Returns `true` if `text` contains an unresolved RefMD/Git conflict block.
pub fn has_conflict_markers(text: &str) -> bool {
    let mut state = 0u8;
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        match state {
            0 if line == "<<<<<<< RefMD" => state = 1,
            1 if line == "=======" => state = 2,
            2 if line == ">>>>>>> Git" => return true,
            _ => {}
        }
    }
    false
}

/// Resolves every `<<<<<<< RefMD` / `=======` / `>>>>>>> Git` block in `text`
/// by keeping `side` (`Ours` = RefMD, `Theirs` = Git).
pub fn resolve_conflicts(text: &str, side: ConflictSide) -> String {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Normal,
        Ours,
        Theirs,
    }

    let mut out = String::with_capacity(text.len());
    let mut mode = Mode::Normal;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        match (mode, trimmed) {
            (Mode::Normal, "<<<<<<< RefMD") => {
                mode = Mode::Ours;
            }
            (Mode::Ours, "=======") => {
                mode = Mode::Theirs;
            }
            (Mode::Theirs, ">>>>>>> Git") => {
                mode = Mode::Normal;
            }
            (Mode::Normal, _) => out.push_str(line),
            (Mode::Ours, _) => {
                if side == ConflictSide::Ours {
                    out.push_str(line);
                }
            }
            (Mode::Theirs, _) => {
                if side == ConflictSide::Theirs {
                    out.push_str(line);
                }
            }
        }
    }
    out
}

/// Names the two sides of each conflict.
fn relabel(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let (content, newline) = match line.strip_suffix('\n') {
            Some(content) => (content, "\n"),
            None => (line, ""),
        };
        match content {
            "<<<<<<< ours" => out.push_str("<<<<<<< RefMD"),
            ">>>>>>> theirs" => out.push_str(">>>>>>> Git"),
            _ => out.push_str(content),
        }
        out.push_str(newline);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separate_changes_merge_cleanly() {
        let base = "# Title\n\nfirst\nsecond\nthird\n";
        let local = "# Title\n\nfirst, edited here\nsecond\nthird\n";
        let remote = "# Title\n\nfirst\nsecond\nthird, edited there\n";
        let merged = merge(base, local, remote);
        assert!(!merged.conflict);
        assert!(!has_conflict_markers(&merged.text));
        assert_eq!(
            merged.text,
            "# Title\n\nfirst, edited here\nsecond\nthird, edited there\n"
        );
    }

    #[test]
    fn overlapping_changes_keep_both_versions_and_resolve_cleanly() {
        let merged = merge("a\nb\nc\n", "a\nlocal\nc\n", "a\nremote\nc\n");
        assert!(merged.conflict);
        assert!(has_conflict_markers(&merged.text));
        assert_eq!(
            merged.text,
            "a\n<<<<<<< RefMD\nlocal\n=======\nremote\n>>>>>>> Git\nc\n"
        );
        assert_eq!(
            resolve_conflicts(&merged.text, ConflictSide::Ours),
            "a\nlocal\nc\n"
        );
        assert_eq!(
            resolve_conflicts(&merged.text, ConflictSide::Theirs),
            "a\nremote\nc\n"
        );
    }

    #[test]
    fn identical_changes_and_empty_bases_are_handled() {
        assert_eq!(
            merge("a\n", "b\n", "b\n"),
            Merged {
                text: "b\n".into(),
                conflict: false
            }
        );
        let merged = merge("", "local\n", "remote\n");
        assert!(merged.conflict);
        assert!(merged.text.contains("local") && merged.text.contains("remote"));
    }
}
