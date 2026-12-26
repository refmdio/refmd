//! Line-based and inline text diff for the document history panel.
//!
//! Uses a prefix/suffix trim followed by a bounded Myers diff so typical
//! document edits produce a minimal unified diff in microseconds, and pairs
//! adjacent removed/added lines to highlight the exact span that changed.

use std::ops::Range;

/// Maximum edit distance explored by Myers diff before falling back to a
/// coarse block replacement so pathological multi-thousand-line rewrites never
/// stall the UI thread.
const MAX_MYERS_DISTANCE: usize = 2048;

/// Unchanged lines kept around every changed hunk before collapsing.
const DEFAULT_CONTEXT_LINES: usize = 3;

/// Classification of one line in a unified diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffKind {
    Context,
    Added,
    Removed,
}

/// One visible line in a unified diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffKind,
    /// 1-based line number in the base (older/reference) text.
    pub old_line: Option<usize>,
    /// 1-based line number in the target (selected) text.
    pub new_line: Option<usize>,
    pub text: String,
    /// Byte range within `text` that changed relative to its paired line.
    pub emphasis: Option<Range<usize>>,
}

/// Either a diff line or a collapsed run of unchanged context lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffRow {
    Line(DiffLine),
    Collapsed { count: usize },
}

/// Computed unified diff between two versions of a document.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextDiff {
    pub rows: Vec<DiffRow>,
    pub added: usize,
    pub removed: usize,
}

impl TextDiff {
    /// Returns `true` when both texts are identical.
    pub fn is_empty(&self) -> bool {
        self.added == 0 && self.removed == 0
    }
}

/// Computes a unified diff from `old` to `new` with surrounding context lines
/// and collapsed unchanged runs.
pub fn diff_texts(old: &str, new: &str) -> TextDiff {
    diff_texts_with_context(old, new, DEFAULT_CONTEXT_LINES)
}

/// Computes a unified diff from `old` to `new` keeping `context` unchanged
/// lines around each edit.
pub fn diff_texts_with_context(old: &str, new: &str, context: usize) -> TextDiff {
    let old_lines = split_lines(old);
    let new_lines = split_lines(new);

    let prefix = old_lines
        .iter()
        .zip(new_lines.iter())
        .take_while(|(a, b)| a == b)
        .count();

    let old_rem = old_lines.len() - prefix;
    let new_rem = new_lines.len() - prefix;
    let suffix = old_lines[prefix..]
        .iter()
        .rev()
        .zip(new_lines[prefix..].iter().rev())
        .take(old_rem.min(new_rem))
        .take_while(|(a, b)| a == b)
        .count();

    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];

    let mut raw: Vec<DiffLine> = Vec::with_capacity(old_lines.len().max(new_lines.len()));
    let mut old_no = 1usize;
    let mut new_no = 1usize;

    for line in &old_lines[..prefix] {
        raw.push(DiffLine {
            kind: DiffKind::Context,
            old_line: Some(old_no),
            new_line: Some(new_no),
            text: (*line).to_owned(),
            emphasis: None,
        });
        old_no += 1;
        new_no += 1;
    }

    let mut added = 0usize;
    let mut removed = 0usize;
    for op in diff_slice(old_mid, new_mid) {
        match op {
            Op::Equal(line) => {
                raw.push(DiffLine {
                    kind: DiffKind::Context,
                    old_line: Some(old_no),
                    new_line: Some(new_no),
                    text: line.to_owned(),
                    emphasis: None,
                });
                old_no += 1;
                new_no += 1;
            }
            Op::Delete(line) => {
                removed += 1;
                raw.push(DiffLine {
                    kind: DiffKind::Removed,
                    old_line: Some(old_no),
                    new_line: None,
                    text: line.to_owned(),
                    emphasis: None,
                });
                old_no += 1;
            }
            Op::Insert(line) => {
                added += 1;
                raw.push(DiffLine {
                    kind: DiffKind::Added,
                    old_line: None,
                    new_line: Some(new_no),
                    text: line.to_owned(),
                    emphasis: None,
                });
                new_no += 1;
            }
        }
    }

    for line in &old_lines[old_lines.len() - suffix..] {
        raw.push(DiffLine {
            kind: DiffKind::Context,
            old_line: Some(old_no),
            new_line: Some(new_no),
            text: (*line).to_owned(),
            emphasis: None,
        });
        old_no += 1;
        new_no += 1;
    }

    if added == 0 && removed == 0 {
        return TextDiff::default();
    }

    apply_inline_emphasis(&mut raw);
    let rows = collapse_context(raw, context);
    TextDiff {
        rows,
        added,
        removed,
    }
}

fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

#[derive(Clone, Copy, Debug)]
enum Op<'a> {
    Equal(&'a str),
    Delete(&'a str),
    Insert(&'a str),
}

/// Bounded Myers O((N+M)D) diff over line slices.
fn diff_slice<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<Op<'a>> {
    let n = old.len();
    let m = new.len();
    if n == 0 {
        return new.iter().map(|line| Op::Insert(line)).collect();
    }
    if m == 0 {
        return old.iter().map(|line| Op::Delete(line)).collect();
    }

    let max_d = (n + m).min(MAX_MYERS_DISTANCE);
    let offset = max_d as isize;
    let mut v = vec![0isize; 2 * max_d + 1];
    let mut trace: Vec<Vec<isize>> = Vec::new();

    for d in 0..=max_d {
        trace.push(v.clone());
        let d_i = d as isize;
        let mut k = -d_i;
        while k <= d_i {
            let idx = (k + offset) as usize;
            let mut x = if k == -d_i || (k != d_i && v[idx - 1] < v[idx + 1]) {
                v[idx + 1]
            } else {
                v[idx - 1] + 1
            };
            let mut y = x - k;
            while (x as usize) < n && (y as usize) < m && old[x as usize] == new[y as usize] {
                x += 1;
                y += 1;
            }
            v[idx] = x;
            if (x as usize) >= n && (y as usize) >= m {
                return backtrack(old, new, &trace, offset);
            }
            k += 2;
        }
    }

    // Budget exceeded: emit a clean block replacement instead of stalling.
    let mut ops = Vec::with_capacity(n + m);
    ops.extend(old.iter().map(|line| Op::Delete(line)));
    ops.extend(new.iter().map(|line| Op::Insert(line)));
    ops
}

fn backtrack<'a>(
    old: &[&'a str],
    new: &[&'a str],
    trace: &[Vec<isize>],
    offset: isize,
) -> Vec<Op<'a>> {
    let mut x = old.len() as isize;
    let mut y = new.len() as isize;
    let mut ops = Vec::new();

    for (d, v) in trace.iter().enumerate().rev() {
        let d_i = d as isize;
        let k = x - y;
        let idx = (k + offset) as usize;
        let prev_k = if d == 0 {
            0
        } else if k == -d_i || (k != d_i && v[idx - 1] < v[idx + 1]) {
            k + 1
        } else {
            k - 1
        };
        let prev_x = if d == 0 {
            0
        } else {
            v[(prev_k + offset) as usize]
        };
        let prev_y = prev_x - prev_k;

        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            ops.push(Op::Equal(old[x as usize]));
        }

        if d > 0 {
            if x == prev_x {
                y -= 1;
                ops.push(Op::Insert(new[y as usize]));
            } else {
                x -= 1;
                ops.push(Op::Delete(old[x as usize]));
            }
        }
    }

    ops.reverse();
    ops
}

/// Pairs consecutive removed/added blocks line-by-line and marks the changed
/// interior span on each line when both lines share a prefix or suffix.
fn apply_inline_emphasis(lines: &mut [DiffLine]) {
    let mut i = 0;
    while i < lines.len() {
        if lines[i].kind != DiffKind::Removed {
            i += 1;
            continue;
        }
        let del_start = i;
        while i < lines.len() && lines[i].kind == DiffKind::Removed {
            i += 1;
        }
        let del_end = i;
        let add_start = i;
        while i < lines.len() && lines[i].kind == DiffKind::Added {
            i += 1;
        }
        let add_end = i;
        let pairs = (del_end - del_start).min(add_end - add_start);
        for offset in 0..pairs {
            let (old_em, new_em) = inline_diff_ranges(
                &lines[del_start + offset].text,
                &lines[add_start + offset].text,
            );
            lines[del_start + offset].emphasis = old_em;
            lines[add_start + offset].emphasis = new_em;
        }
    }
}

/// Computes the differing byte range within `old` and `new` by trimming their
/// shared UTF-8 character prefix and suffix. Returns `(None, None)` when the
/// lines have nothing in common so full-line replacements are not double-tinted.
fn inline_diff_ranges(old: &str, new: &str) -> (Option<Range<usize>>, Option<Range<usize>>) {
    let mut prefix = 0usize;
    for (a, b) in old.chars().zip(new.chars()) {
        if a != b {
            break;
        }
        prefix += a.len_utf8();
    }

    let mut suffix = 0usize;
    let old_tail = &old[prefix..];
    let new_tail = &new[prefix..];
    for (a, b) in old_tail.chars().rev().zip(new_tail.chars().rev()) {
        if a != b {
            break;
        }
        suffix += a.len_utf8();
    }

    if prefix == 0 && suffix == 0 {
        return (None, None);
    }

    let old_end = old.len().saturating_sub(suffix);
    let new_end = new.len().saturating_sub(suffix);
    let old_range = (prefix < old_end).then_some(prefix..old_end);
    let new_range = (prefix < new_end).then_some(prefix..new_end);
    (old_range, new_range)
}

fn collapse_context(lines: Vec<DiffLine>, context: usize) -> Vec<DiffRow> {
    let len = lines.len();
    let mut keep = vec![false; len];
    for (index, line) in lines.iter().enumerate() {
        if line.kind != DiffKind::Context {
            let start = index.saturating_sub(context);
            let end = (index + context + 1).min(len);
            for slot in &mut keep[start..end] {
                *slot = true;
            }
        }
    }

    let mut rows = Vec::new();
    let mut i = 0;
    while i < len {
        if keep[i] {
            rows.push(DiffRow::Line(lines[i].clone()));
            i += 1;
            continue;
        }
        let run_start = i;
        while i < len && !keep[i] {
            i += 1;
        }
        let count = i - run_start;
        if count == 1 {
            // Showing one line takes no more space than a collapsed banner.
            rows.push(DiffRow::Line(lines[run_start].clone()));
        } else {
            rows.push(DiffRow::Collapsed { count });
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::{DiffKind, DiffRow, diff_texts, diff_texts_with_context};

    #[test]
    fn identical_texts_produce_empty_diff() {
        let diff = diff_texts("alpha\nbeta", "alpha\nbeta");
        assert!(diff.is_empty());
        assert!(diff.rows.is_empty());
        assert_eq!(diff.added, 0);
        assert_eq!(diff.removed, 0);
    }

    #[test]
    fn initial_version_marks_all_lines_as_added() {
        let diff = diff_texts("", "First line\nSecond line");
        assert_eq!(diff.added, 2);
        assert_eq!(diff.removed, 0);
        assert_eq!(diff.rows.len(), 2);
        match &diff.rows[0] {
            DiffRow::Line(line) => {
                assert_eq!(line.kind, DiffKind::Added);
                assert_eq!(line.old_line, None);
                assert_eq!(line.new_line, Some(1));
                assert_eq!(line.text, "First line");
            }
            other => panic!("unexpected row: {other:?}"),
        }
    }

    #[test]
    fn single_line_edit_computes_utf8_inline_emphasis() {
        let diff = diff_texts("タイトル: 旧案です\n本文", "タイトル: 新案です\n本文");
        assert_eq!(diff.removed, 1);
        assert_eq!(diff.added, 1);
        let removed = match &diff.rows[0] {
            DiffRow::Line(line) => line,
            other => panic!("unexpected row: {other:?}"),
        };
        let added = match &diff.rows[1] {
            DiffRow::Line(line) => line,
            other => panic!("unexpected row: {other:?}"),
        };
        assert_eq!(removed.kind, DiffKind::Removed);
        assert_eq!(added.kind, DiffKind::Added);
        assert_eq!(
            &removed.text[removed.emphasis.clone().expect("old emphasis")],
            "旧"
        );
        assert_eq!(
            &added.text[added.emphasis.clone().expect("new emphasis")],
            "新"
        );
    }

    #[test]
    fn distant_unchanged_runs_collapse_while_keeping_context() {
        let old_lines: Vec<String> = (1..=20).map(|n| format!("line {n}")).collect();
        let mut new_lines = old_lines.clone();
        new_lines[10] = "line 11 edited".into();
        let old = old_lines.join("\n");
        let new = new_lines.join("\n");

        let diff = diff_texts_with_context(&old, &new, 2);
        assert_eq!(diff.removed, 1);
        assert_eq!(diff.added, 1);
        assert!(matches!(
            diff.rows.first(),
            Some(DiffRow::Collapsed { count: 8 })
        ));
        assert!(matches!(
            diff.rows.last(),
            Some(DiffRow::Collapsed { count: 7 })
        ));
    }

    #[test]
    fn crlf_and_lf_are_normalized() {
        let diff = diff_texts("one\r\ntwo", "one\ntwo");
        assert!(diff.is_empty());
    }
}
