//! Line-based three-way merge against the last synchronized version.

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
        assert_eq!(
            merged.text,
            "# Title\n\nfirst, edited here\nsecond\nthird, edited there\n"
        );
    }

    #[test]
    fn overlapping_changes_keep_both_versions() {
        let merged = merge("a\nb\nc\n", "a\nlocal\nc\n", "a\nremote\nc\n");
        assert!(merged.conflict);
        assert_eq!(
            merged.text,
            "a\n<<<<<<< RefMD\nlocal\n=======\nremote\n>>>>>>> Git\nc\n"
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
