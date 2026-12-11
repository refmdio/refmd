//! Shared line- and inline-level Markdown syntax primitives used by
//! `refmd-markdown` (`outline`, `references`) and the Live Preview editor.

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
