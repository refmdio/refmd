//! Shared inline Markdown tokenizer used by both inactive Live Preview
//! rendering and active-line editor decorations.

use std::ops::Range;

/// Splits an optional trailing ` ^block-id` marker off a line.
pub fn split_trailing_block_id(source: &str) -> (&str, Option<&str>) {
    refmd_markdown::syntax::split_trailing_block_id(source)
}

/// A single inline Markdown token scanned from `source[from..to]`.
///
/// Shared by both inactive Live Preview rendering and active-line editor
/// decorations so both views always agree on inline syntax boundaries.
pub(super) enum InlineToken {
    Escaped {
        slash: Range<usize>,
        ch: Range<usize>,
    },
    Comment(Range<usize>),
    Math {
        open: Range<usize>,
        body: Range<usize>,
        close: Range<usize>,
    },
    Code {
        open: Range<usize>,
        body: Range<usize>,
        close: Range<usize>,
    },
    InlineFootnote {
        open: Range<usize>,
        body: Range<usize>,
        close: Range<usize>,
    },
    FootnoteRef {
        open: Range<usize>,
        id: Range<usize>,
        close: Range<usize>,
    },
    Wikilink {
        open: Range<usize>,
        target: Range<usize>,
        pipe: Option<usize>,
        display: Range<usize>,
        close: Range<usize>,
    },
    Image {
        open: Range<usize>,
        alt: Range<usize>,
        tail: Range<usize>,
    },
    Link {
        open: Range<usize>,
        label: Range<usize>,
        url: Range<usize>,
        tail: Range<usize>,
    },
    Highlight {
        open: Range<usize>,
        body: Range<usize>,
        close: Range<usize>,
    },
    Strike {
        open: Range<usize>,
        body: Range<usize>,
        close: Range<usize>,
    },
    BoldItalic {
        open: Range<usize>,
        body: Range<usize>,
        close: Range<usize>,
    },
    Bold {
        open: Range<usize>,
        body: Range<usize>,
        close: Range<usize>,
    },
    Italic {
        open: Range<usize>,
        body: Range<usize>,
        close: Range<usize>,
    },
    Autolink {
        open: Range<usize>,
        url: Range<usize>,
        close: Range<usize>,
    },
    BareUrl(Range<usize>),
    Tag(Range<usize>),
    Plain(Range<usize>),
}

/// Scans the next [`InlineToken`] starting at byte offset `i` within `from..to`.
pub(super) fn next_inline_token(
    source: &str,
    i: usize,
    from: usize,
    to: usize,
) -> (InlineToken, usize) {
    let bytes = source.as_bytes();
    match bytes[i] {
        b'\\' if i + 1 < to => scan_escaped(source, i, to),
        b'%' if i + 1 < to && bytes[i + 1] == b'%' => scan_comment(source, i, to),
        b'$' => scan_math(source, i, to),
        b'`' => scan_code(bytes, i, to),
        b'^' if i + 1 < to && bytes[i + 1] == b'[' => scan_inline_footnote(source, i, to),
        b'[' if i + 1 < to && bytes[i + 1] == b'^' => scan_footnote_ref(source, i, to),
        b'[' if i + 1 < to && bytes[i + 1] == b'[' => scan_wikilink(source, i, to),
        b'!' if i + 1 < to && bytes[i + 1] == b'[' => scan_image(source, i, to),
        b'[' => scan_link(source, i, to),
        b'=' if i + 1 < to && bytes[i + 1] == b'=' => {
            scan_paired_delim(source, i, to, "==", |open, body, close| {
                InlineToken::Highlight { open, body, close }
            })
        }
        b'~' if i + 1 < to && bytes[i + 1] == b'~' => {
            scan_paired_delim(source, i, to, "~~", |open, body, close| {
                InlineToken::Strike { open, body, close }
            })
        }
        b'*' | b'_' => scan_emphasis(source, i, from, to),
        b'<' => scan_autolink(source, i, to),
        b'h' if (i == from || !bytes[i - 1].is_ascii_alphanumeric())
            && (source[i..to].starts_with("https://") || source[i..to].starts_with("http://")) =>
        {
            scan_bare_url(source, i, to)
        }
        b'#' => scan_tag(source, i, from, to),
        _ => {
            let step = source[i..to].chars().next().map_or(1, char::len_utf8);
            (InlineToken::Plain(i..i + step), i + step)
        }
    }
}

fn scan_escaped(source: &str, i: usize, to: usize) -> (InlineToken, usize) {
    let next_len = source[i + 1..to].chars().next().map_or(1, char::len_utf8);
    let end = i + 1 + next_len;
    (
        InlineToken::Escaped {
            slash: i..i + 1,
            ch: i + 1..end,
        },
        end,
    )
}

fn scan_comment(source: &str, i: usize, to: usize) -> (InlineToken, usize) {
    if let Some(rel_close) = source[i + 2..to].find("%%") {
        let end = i + 2 + rel_close + 2;
        return (InlineToken::Comment(i..end), end);
    }
    (InlineToken::Plain(i..i + 2), i + 2)
}

fn scan_math(source: &str, i: usize, to: usize) -> (InlineToken, usize) {
    let bytes = source.as_bytes();
    let is_double = i + 1 < to && bytes[i + 1] == b'$';
    if !is_double
        && i + 1 < to
        && !bytes[i + 1].is_ascii_whitespace()
        && let Some(rel_close) = source[i + 1..to].find('$')
    {
        let close = i + 1 + rel_close;
        let valid_end = close > i + 1
            && !bytes[close - 1].is_ascii_whitespace()
            && (close + 1 >= to || bytes[close + 1] != b'$');
        if valid_end {
            return (
                InlineToken::Math {
                    open: i..i + 1,
                    body: i + 1..close,
                    close: close..close + 1,
                },
                close + 1,
            );
        }
    }
    (InlineToken::Plain(i..i + 1), i + 1)
}

fn scan_code(bytes: &[u8], i: usize, to: usize) -> (InlineToken, usize) {
    let ticks = bytes[i..to].iter().take_while(|&&b| b == b'`').count();
    if let Some(close) = find_closing_ticks(bytes, i + ticks, to, ticks) {
        return (
            InlineToken::Code {
                open: i..i + ticks,
                body: i + ticks..close,
                close: close..close + ticks,
            },
            close + ticks,
        );
    }
    (InlineToken::Plain(i..i + ticks), i + ticks)
}

fn scan_inline_footnote(source: &str, i: usize, to: usize) -> (InlineToken, usize) {
    if let Some(rel_close) = source[i + 2..to].find(']') {
        let close = i + 2 + rel_close;
        if close > i + 2 {
            return (
                InlineToken::InlineFootnote {
                    open: i..i + 2,
                    body: i + 2..close,
                    close: close..close + 1,
                },
                close + 1,
            );
        }
    }
    (InlineToken::Plain(i..i + 1), i + 1)
}

fn scan_footnote_ref(source: &str, i: usize, to: usize) -> (InlineToken, usize) {
    if let Some(rel_close) = source[i + 2..to].find(']') {
        let close = i + 2 + rel_close;
        let id = &source[i + 2..close];
        if !id.is_empty() && !id.contains(char::is_whitespace) {
            return (
                InlineToken::FootnoteRef {
                    open: i..i + 2,
                    id: i + 2..close,
                    close: close..close + 1,
                },
                close + 1,
            );
        }
    }
    (InlineToken::Plain(i..i + 1), i + 1)
}

fn scan_wikilink(source: &str, i: usize, to: usize) -> (InlineToken, usize) {
    if let Some(rel_close) = source[i + 2..to].find("]]") {
        let close = i + 2 + rel_close;
        if close > i + 2 {
            let inner = &source[i + 2..close];
            let (target, pipe, display) = match inner.find('|') {
                Some(rel_pipe) => {
                    let pipe_pos = i + 2 + rel_pipe;
                    if pipe_pos + 1 < close {
                        (i + 2..pipe_pos, Some(pipe_pos), pipe_pos + 1..close)
                    } else {
                        (i + 2..close, Some(pipe_pos), i + 2..close)
                    }
                }
                None => (i + 2..close, None, i + 2..close),
            };
            return (
                InlineToken::Wikilink {
                    open: i..i + 2,
                    target,
                    pipe,
                    display,
                    close: close..close + 2,
                },
                close + 2,
            );
        }
    }
    (InlineToken::Plain(i..i + 2), i + 2)
}

fn scan_image(source: &str, i: usize, to: usize) -> (InlineToken, usize) {
    if let Some(alt_end_rel) = source[i + 2..to].find("](") {
        let alt_end = i + 2 + alt_end_rel;
        let alt = &source[i + 2..alt_end];
        if !alt.contains(']')
            && !alt.contains('[')
            && let Some(url_end_rel) = source[alt_end + 2..to].find(')')
        {
            let url_end = alt_end + 2 + url_end_rel;
            return (
                InlineToken::Image {
                    open: i..i + 2,
                    alt: i + 2..alt_end,
                    tail: alt_end..url_end + 1,
                },
                url_end + 1,
            );
        }
    }
    (InlineToken::Plain(i..i + 1), i + 1)
}

fn scan_link(source: &str, i: usize, to: usize) -> (InlineToken, usize) {
    if let Some(label_end_rel) = source[i + 1..to].find("](") {
        let label_end = i + 1 + label_end_rel;
        let label = &source[i + 1..label_end];
        if !label.contains(']')
            && !label.contains('[')
            && let Some(url_end_rel) = source[label_end + 2..to].find(')')
        {
            let url_end = label_end + 2 + url_end_rel;
            return (
                InlineToken::Link {
                    open: i..i + 1,
                    label: i + 1..label_end,
                    url: label_end + 2..url_end,
                    tail: label_end..url_end + 1,
                },
                url_end + 1,
            );
        }
    }
    (InlineToken::Plain(i..i + 1), i + 1)
}

fn scan_paired_delim(
    source: &str,
    i: usize,
    to: usize,
    delim: &str,
    build: impl FnOnce(Range<usize>, Range<usize>, Range<usize>) -> InlineToken,
) -> (InlineToken, usize) {
    if let Some(rel_close) = source[i + 2..to].find(delim) {
        let close = i + 2 + rel_close;
        if close > i + 2 {
            return (build(i..i + 2, i + 2..close, close..close + 2), close + 2);
        }
    }
    (InlineToken::Plain(i..i + 2), i + 2)
}

fn scan_emphasis(source: &str, i: usize, from: usize, to: usize) -> (InlineToken, usize) {
    let bytes = source.as_bytes();
    let ch = bytes[i];
    let is_triple = i + 2 < to && bytes[i + 1] == ch && bytes[i + 2] == ch;
    let is_double = i + 1 < to && bytes[i + 1] == ch;
    if is_triple {
        let delim = if ch == b'*' { "***" } else { "___" };
        if let Some(rel_close) = source[i + 3..to].find(delim) {
            let close = i + 3 + rel_close;
            if close > i + 3 && bytes[i + 3] != b' ' {
                return (
                    InlineToken::BoldItalic {
                        open: i..i + 3,
                        body: i + 3..close,
                        close: close..close + 3,
                    },
                    close + 3,
                );
            }
        }
    }
    if is_double {
        let delim = if ch == b'*' { "**" } else { "__" };
        if let Some(rel_close) = source[i + 2..to].find(delim) {
            let close = i + 2 + rel_close;
            if close > i + 2 && bytes[i + 2] != b' ' {
                return (
                    InlineToken::Bold {
                        open: i..i + 2,
                        body: i + 2..close,
                        close: close..close + 2,
                    },
                    close + 2,
                );
            }
        }
        return (InlineToken::Plain(i..i + 2), i + 2);
    }
    let prev_word = ch == b'_' && i > from && bytes[i - 1].is_ascii_alphanumeric();
    if !prev_word
        && let Some(close) = find_single_delim(bytes, i + 1, to, ch)
        && close > i + 1
        && bytes[i + 1] != b' '
    {
        return (
            InlineToken::Italic {
                open: i..i + 1,
                body: i + 1..close,
                close: close..close + 1,
            },
            close + 1,
        );
    }
    (InlineToken::Plain(i..i + 1), i + 1)
}

fn scan_autolink(source: &str, i: usize, to: usize) -> (InlineToken, usize) {
    if let Some(rel_close) = source[i + 1..to].find('>') {
        let close = i + 1 + rel_close;
        let candidate = &source[i + 1..close];
        let is_autolink = (candidate.starts_with("https://")
            || candidate.starts_with("http://")
            || candidate.starts_with("mailto:"))
            && !candidate.chars().any(char::is_whitespace);
        if is_autolink {
            return (
                InlineToken::Autolink {
                    open: i..i + 1,
                    url: i + 1..close,
                    close: close..close + 1,
                },
                close + 1,
            );
        }
    }
    (InlineToken::Plain(i..i + 1), i + 1)
}

fn scan_bare_url(source: &str, i: usize, to: usize) -> (InlineToken, usize) {
    let scheme_len = if source[i..to].starts_with("https://") {
        8
    } else {
        7
    };
    let mut end = i + scheme_len;
    while end < to {
        let ch = source[end..to].chars().next().unwrap();
        if ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '\'') {
            break;
        }
        end += ch.len_utf8();
    }
    while end > i + scheme_len {
        let last = source[i..end].chars().next_back().unwrap();
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']') {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    if end > i + scheme_len {
        return (InlineToken::BareUrl(i..end), end);
    }
    (InlineToken::Plain(i..i + 1), i + 1)
}

fn scan_tag(source: &str, i: usize, from: usize, to: usize) -> (InlineToken, usize) {
    let bytes = source.as_bytes();
    let at_word_start =
        refmd_markdown::references::is_inline_tag_boundary(source[from..i].chars().next_back());
    if at_word_start && i + 1 < to && !bytes[i + 1].is_ascii_whitespace() && bytes[i + 1] != b'#' {
        let mut end = i + 1;
        while end < to {
            let ch = source[end..to].chars().next().unwrap();
            if ch.is_alphanumeric() || matches!(ch, '_' | '-' | '/') {
                end += ch.len_utf8();
            } else {
                break;
            }
        }
        let raw = &source[i + 1..end];
        if !raw.is_empty() && raw.chars().any(|c| c.is_alphabetic() || c == '_') {
            return (InlineToken::Tag(i..end), end);
        }
    }
    (InlineToken::Plain(i..i + 1), i + 1)
}

fn find_closing_ticks(bytes: &[u8], i: usize, to: usize, ticks: usize) -> Option<usize> {
    refmd_markdown::syntax::find_closing_ticks(bytes, i, to, ticks)
}

fn find_single_delim(bytes: &[u8], mut i: usize, to: usize, delim: u8) -> Option<usize> {
    while i < to {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == delim {
            let doubled = i + 1 < to && bytes[i + 1] == delim;
            if !doubled && bytes[i - 1] != b' ' {
                return Some(i);
            }
            if doubled {
                i += 2;
                continue;
            }
        }
        i += 1;
    }
    None
}
