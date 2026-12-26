//! Shared line- and inline-level Markdown syntax primitives used by
//! `refmd-markdown` (`outline`, `references`) and the Live Preview editor.

use std::ops::Range;

/// A fenced code block with a non-empty info-string language extracted from Markdown text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FencedCodeBlock {
    /// Byte span in the original document from the opening fence character to the
    /// end of the closing fence (or end of the block if unclosed at EOF).
    pub range: Range<usize>,
    /// Lowercased language token (the first whitespace-delimited word of the info string).
    pub language: String,
    /// Unindented body lines inside the fence (without the trailing newline before the closing fence).
    pub source: String,
    /// 1-based line number of the opening fence.
    pub line: usize,
}

/// Extracts all fenced code blocks (` ```lang ` or ` ~~~lang `) that declare a
/// language, including blocks nested inside list items and block quotes.
pub fn fenced_code_blocks(text: &str) -> Vec<FencedCodeBlock> {
    struct OpenFence {
        ch: u8,
        len: usize,
        bq_depth: usize,
        list_indent: usize,
        fence_indent: usize,
        start_offset: usize,
        line: usize,
        language: Option<String>,
        body_lines: Vec<String>,
        last_offset: usize,
    }

    fn strip_blockquote_prefix(line: &str) -> (usize, &str) {
        let mut depth = 0usize;
        let mut rest = line;
        loop {
            let leading_spaces = rest.bytes().take_while(|&b| b == b' ').count();
            if leading_spaces <= 3 && rest[leading_spaces..].starts_with('>') {
                depth += 1;
                rest = &rest[leading_spaces + 1..];
                if rest.starts_with(' ') {
                    rest = &rest[1..];
                }
            } else {
                break;
            }
        }
        (depth, rest)
    }

    fn strip_exact_bq_depth(mut rest: &str, required: usize) -> Option<&str> {
        for _ in 0..required {
            let leading_spaces = rest.bytes().take_while(|&b| b == b' ').count();
            if leading_spaces <= 3 && rest[leading_spaces..].starts_with('>') {
                rest = &rest[leading_spaces + 1..];
                if rest.starts_with(' ') {
                    rest = &rest[1..];
                }
            } else {
                return None;
            }
        }
        Some(rest)
    }

    fn list_item_content_indent(after_bq: &str) -> Option<usize> {
        let spaces = after_bq.bytes().take_while(|&b| b == b' ').count();
        let trimmed = &after_bq[spaces..];
        if let Some(first) = trimmed.as_bytes().first().copied() {
            if matches!(first, b'-' | b'*' | b'+') {
                let after_marker = &trimmed[1..];
                let gap = after_marker.bytes().take_while(|&b| b == b' ').count();
                if gap >= 1 {
                    return Some(spaces + 1 + gap.min(4));
                }
            } else if first.is_ascii_digit() {
                let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
                if (1..=9).contains(&digits)
                    && let Some(&delim @ (b'.' | b')')) = trimmed.as_bytes().get(digits)
                {
                    let _ = delim;
                    let after_marker = &trimmed[digits + 1..];
                    let gap = after_marker.bytes().take_while(|&b| b == b' ').count();
                    if gap >= 1 {
                        return Some(spaces + digits + 1 + gap.min(4));
                    }
                }
            }
        }
        None
    }

    fn finalize_block(open: OpenFence, end_offset: usize, blocks: &mut Vec<FencedCodeBlock>) {
        if let Some(language) = open.language {
            blocks.push(FencedCodeBlock {
                range: open.start_offset..end_offset,
                language,
                source: open.body_lines.join("\n"),
                line: open.line,
            });
        }
    }

    let fm_end = crate::front_matter::end(text).unwrap_or(0);
    let start_line = 1 + text[..fm_end].bytes().filter(|&b| b == b'\n').count();
    let mut offset = fm_end;
    let mut blocks = Vec::new();
    let mut open: Option<OpenFence> = None;
    let mut list_stack: Vec<(usize, usize)> = Vec::new(); // (bq_depth, content_indent)

    for (cur_line_no, raw_line) in (start_line..).zip(text[fm_end..].split_inclusive('\n')) {
        let line_start = offset;
        let line_end = offset + raw_line.len();
        offset = line_end;

        let without_nl = raw_line.strip_suffix('\n').unwrap_or(raw_line);
        let content_end_in_raw = without_nl.strip_suffix('\r').unwrap_or(without_nl).len();
        let line = &raw_line[..content_end_in_raw];

        if let Some(mut active) = open.take() {
            if let Some(after_bq) = strip_exact_bq_depth(line, active.bq_depth) {
                let spaces = after_bq.bytes().take_while(|&b| b == b' ').count();
                let after_spaces = &after_bq[spaces..];
                if spaces <= active.list_indent + 3
                    && after_spaces.as_bytes().first().copied() == Some(active.ch)
                {
                    let run = after_spaces.bytes().take_while(|&b| b == active.ch).count();
                    if run >= active.len
                        && after_spaces[run..].bytes().all(|b| b == b' ' || b == b'\t')
                    {
                        let close_prefix_len = line.len() - after_spaces.len();
                        let close_end = line_start + close_prefix_len + run;
                        finalize_block(active, close_end, &mut blocks);
                        continue;
                    }
                }
                let strip = spaces.min(active.fence_indent);
                active.body_lines.push(after_bq[strip..].to_owned());
                active.last_offset = line_start + line.len();
                open = Some(active);
                continue;
            } else {
                // Fewer blockquote `>` markers closed the enclosing blockquote.
                let end = active.last_offset;
                finalize_block(active, end, &mut blocks);
            }
        }

        let outer_spaces = line.bytes().take_while(|&b| b == b' ').count();
        let (bq_depth, after_bq) = strip_blockquote_prefix(line);
        list_stack.retain(|&(d, _)| d <= bq_depth);

        if after_bq.trim().is_empty() {
            continue;
        }

        let spaces = after_bq.bytes().take_while(|&b| b == b' ').count();
        list_stack.retain(|&(d, indent)| {
            if d == 0 && bq_depth > 0 {
                outer_spaces >= indent
            } else {
                d < bq_depth || spaces >= indent
            }
        });

        // Track nested list item containers so fences indented inside lists are recognized.
        let mut scan_after_bq = after_bq;
        let mut base_col = 0usize;
        while let Some(rel_indent) = list_item_content_indent(scan_after_bq) {
            let total_indent = base_col + rel_indent;
            list_stack.push((bq_depth, total_indent));
            if rel_indent >= scan_after_bq.len() {
                break;
            }
            base_col += rel_indent;
            scan_after_bq = &scan_after_bq[rel_indent..];
        }

        let active_list_indent = list_stack
            .iter()
            .rev()
            .find(|&&(d, _)| d == bq_depth)
            .map_or(0, |&(_, indent)| indent);

        let effective_spaces = after_bq.bytes().take_while(|&b| b == b' ').count();
        if effective_spaces >= active_list_indent + 4 {
            continue;
        }

        let candidate = &after_bq[effective_spaces..];
        if let Some(&ch @ (b'`' | b'~')) = candidate.as_bytes().first() {
            let run = candidate.bytes().take_while(|&b| b == ch).count();
            if run >= 3 {
                let info = &candidate[run..];
                if ch == b'`' && info.as_bytes().contains(&b'`') {
                    continue;
                }
                let language = info
                    .split_whitespace()
                    .next()
                    .filter(|s| !s.is_empty())
                    .map(str::to_ascii_lowercase);
                let fence_byte_offset = line_start + (line.len() - candidate.len());
                open = Some(OpenFence {
                    ch,
                    len: run,
                    bq_depth,
                    list_indent: active_list_indent,
                    fence_indent: effective_spaces,
                    start_offset: fence_byte_offset,
                    line: cur_line_no,
                    language,
                    body_lines: Vec::new(),
                    last_offset: line_start + line.len(),
                });
            }
        }
    }

    if let Some(active) = open {
        let end = active.last_offset;
        finalize_block(active, end, &mut blocks);
    }

    blocks
}

/// The fence character (`b'\`'` or `b'~'`) and length (>= 3) if `line` opens or
/// closes a fenced code block (up to 3 leading spaces).
pub fn fence_marker(line: &str) -> Option<(u8, usize)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let &ch @ (b'`' | b'~') = rest.as_bytes().first()? else {
        return None;
    };
    let length = rest.bytes().take_while(|&b| b == ch).count();
    (length >= 3).then_some((ch, length))
}

/// Updates `in_fence` state for `line` and returns `true` when `line` is a
/// fence delimiter or lies inside an open fenced code block.
pub fn update_fence(in_fence: &mut Option<(u8, usize)>, line: &str) -> bool {
    let trimmed = line.trim_start();
    if line.len() - trimmed.len() <= 3
        && let Some(&ch @ (b'`' | b'~')) = trimmed.as_bytes().first()
    {
        let count = trimmed.bytes().take_while(|&b| b == ch).count();
        if count >= 3 {
            match *in_fence {
                Some((m, c)) if m == ch && count >= c && trimmed[count..].trim().is_empty() => {
                    *in_fence = None;
                    return true;
                }
                None => {
                    *in_fence = Some((ch, count));
                    return true;
                }
                _ => {}
            }
        }
    }
    in_fence.is_some()
}

/// ATX heading level (`1..=6`) for a trimmed line starting with `#` followed
/// by whitespace or end-of-line.
pub fn heading_level(trimmed: &str) -> Option<u8> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes)
        && trimmed[hashes..]
            .bytes()
            .next()
            .is_none_or(|b| b == b' ' || b == b'\t')
    {
        Some(hashes as u8)
    } else {
        None
    }
}

/// Splits an optional trailing ` ^block-id` marker off `source`, returning the
/// body (with trailing spaces before `^` trimmed) and the block identifier.
pub fn split_trailing_block_id(source: &str) -> (&str, Option<&str>) {
    let trimmed_end = source.trim_end_matches([' ', '\t']);
    let Some(caret_pos) = trimmed_end.rfind('^') else {
        return (source, None);
    };
    if caret_pos == 0 {
        return (source, None);
    }
    if !matches!(trimmed_end.as_bytes()[caret_pos - 1], b' ' | b'\t') {
        return (source, None);
    }
    let id = &trimmed_end[caret_pos + 1..];
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return (source, None);
    }
    let body = trimmed_end[..caret_pos].trim_end_matches([' ', '\t']);
    (body, Some(id))
}

/// Finds the starting byte index of a run of exactly `count` backticks inside
/// `bytes[from..to]`.
pub fn find_closing_ticks(bytes: &[u8], mut i: usize, to: usize, count: usize) -> Option<usize> {
    let end = to.min(bytes.len());
    while i < end {
        if bytes[i] == b'`' {
            let run = bytes[i..end].iter().take_while(|&&b| b == b'`').count();
            if run == count {
                return Some(i);
            }
            i += run;
        } else {
            i += 1;
        }
    }
    None
}

/// Applies `transform` to every slice of `text` that lies outside fenced code
/// blocks (` ``` ` / ` ~~~ `) and outside inline backtick code spans, preserving
/// code verbatim.
pub fn map_outside_code(text: &str, mut transform: impl FnMut(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_fence: Option<(u8, usize)> = None;
    for line in text.split_inclusive('\n') {
        let content = line.strip_suffix('\n').unwrap_or(line);
        let content = content.strip_suffix('\r').unwrap_or(content);
        if update_fence(&mut in_fence, content) {
            out.push_str(line);
            continue;
        }
        let bytes = line.as_bytes();
        let mut i = 0;
        let mut plain_start = 0;
        while i < bytes.len() {
            if bytes[i] == b'`' {
                let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                if let Some(close) = find_closing_ticks(bytes, i + run, bytes.len(), run) {
                    if plain_start < i {
                        out.push_str(&transform(&line[plain_start..i]));
                    }
                    let span_end = close + run;
                    out.push_str(&line[i..span_end]);
                    i = span_end;
                    plain_start = i;
                    continue;
                }
                i += run;
            } else {
                i += 1;
            }
        }
        if plain_start < line.len() {
            out.push_str(&transform(&line[plain_start..]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_outside_code_skips_fenced_and_inline_code() {
        let input = "before [a](attachments/a.png)\n```md\n[b](attachments/b.png)\n```\ninline `[c](attachments/c.png)` and [d](attachments/d.png)\n";
        let result = map_outside_code(input, |chunk| chunk.replace("attachments/", "REPLACED/"));
        assert_eq!(
            result,
            "before [a](REPLACED/a.png)\n```md\n[b](attachments/b.png)\n```\ninline `[c](attachments/c.png)` and [d](REPLACED/d.png)\n"
        );
    }

    #[test]
    fn fenced_code_blocks_handles_lists_blockquotes_tildes_and_indented_code() {
        let text = "---\ntitle: Demo\n---\n# Plan\n\n```Mermaid info\ngraph TD\nA-->B\n```\n\n- item\n\n  ```math\n  E = mc^2\n  ```\n\n> ~~~Rust\n> fn main() {}\n> ~~~\n\n    ```ignored_indented_code\n    nope\n    ```\n\n```\nno language\n```\n";
        let blocks = fenced_code_blocks(text);
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].language, "mermaid");
        assert_eq!(blocks[0].source, "graph TD\nA-->B");
        assert_eq!(blocks[0].line, 6);
        assert_eq!(
            &text[blocks[0].range.clone()],
            "```Mermaid info\ngraph TD\nA-->B\n```"
        );

        assert_eq!(blocks[1].language, "math");
        assert_eq!(blocks[1].source, "E = mc^2");
        assert_eq!(blocks[1].line, 13);
        assert_eq!(&text[blocks[1].range.clone()], "```math\n  E = mc^2\n  ```");

        assert_eq!(blocks[2].language, "rust");
        assert_eq!(blocks[2].source, "fn main() {}");
        assert_eq!(blocks[2].line, 17);
    }
}
