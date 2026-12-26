//! Block-level unit splitting and typography classification for Live Preview
//! and Source Mode.

use std::ops::Range;

use gpui_kit::{FontWeight, Rems, rems};

/// Returns unified `(font_size, line_height, font_weight)` shared by both
/// rendered (non-active) lines and the active `Textarea` so switching between
/// rendered and raw states causes zero vertical layout jump.
pub fn unit_typography(style: ActiveBlockStyle) -> (Rems, Rems, FontWeight) {
    match style {
        ActiveBlockStyle::Heading(1) => (rems(1.618), rems(1.618 * 1.15), FontWeight::BOLD),
        ActiveBlockStyle::Heading(2) => (rems(1.462), rems(1.462 * 1.21), FontWeight::SEMIBOLD),
        ActiveBlockStyle::Heading(3) => (rems(1.318), rems(1.318 * 1.27), FontWeight::SEMIBOLD),
        ActiveBlockStyle::Heading(4) => (rems(1.188), rems(1.188 * 1.33), FontWeight::SEMIBOLD),
        ActiveBlockStyle::Heading(5) => (rems(1.076), rems(1.076 * 1.39), FontWeight::SEMIBOLD),
        ActiveBlockStyle::Heading(_) => (rems(1.0), rems(1.45), FontWeight::SEMIBOLD),
        ActiveBlockStyle::Code | ActiveBlockStyle::Table | ActiveBlockStyle::FrontMatter => {
            (rems(0.875), rems(1.45), FontWeight::NORMAL)
        }
        ActiveBlockStyle::Quote | ActiveBlockStyle::Body => {
            (rems(1.0), rems(1.55), FontWeight::NORMAL)
        }
    }
}

/// Line-native Live Preview unit kind:
/// - Single-line units: Blank, Heading, ListItem, Quote, Rule, Paragraph
/// - Multi-line block units: FrontMatter, Code (fenced), Table (GFM pipe)
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveUnitKind {
    Blank,
    Heading(u8),
    ListItem {
        /// Leading indentation spaces before the list marker.
        indent: usize,
        /// Ordered prefix (e.g. `"1."`) or `None` for bullet (`•`).
        ordered: Option<String>,
        /// Task checkbox `(checked, marker_range_relative_to_unit_start)`.
        task: Option<(bool, Range<usize>)>,
        /// Byte offset within the line where item text starts.
        content_start: usize,
    },
    Quote {
        depth: usize,
        content_start: usize,
    },
    Rule,
    Paragraph,
    FrontMatter,
    /// Single raw YAML frontmatter line used in Source Mode (`---`, `key: val`, `- item`).
    FrontMatterLine {
        is_delimiter: bool,
    },
    /// Opening fence line of a normal fenced code block (` ```lang `).
    CodeFenceOpen {
        block_start: usize,
        language: String,
        has_body: bool,
        has_close: bool,
    },
    /// One line inside a normal fenced code block (including blank lines).
    CodeLine {
        block_start: usize,
        /// True when this is the final line of an unclosed fenced code block.
        is_last_unclosed: bool,
    },
    /// Closing fence line of a normal fenced code block (` ``` `).
    CodeFenceClose {
        block_start: usize,
    },
    /// Multi-line plugin-rendered fenced code block (e.g. diagram or math).
    Code {
        language: String,
    },
    /// Display math block delimited by `$$ ... $$`.
    MathBlock,
    /// Callout block starting with `> [!type]` and optional `+`/`-` fold marker.
    Callout {
        kind: String,
        title: String,
        foldable: Option<bool>,
    },
    /// Footnote definition line (`[^id]: text`).
    FootnoteDef {
        id: String,
        content_start: usize,
    },
    /// Embedded note or attachment (`![[target#heading|alias]]` / `![[img|300]]`).
    Embed(refmd_markdown::references::Embed),
    /// Standalone external image with optional width (`![alt|300](https://...)`).
    Image(refmd_markdown::references::ImageRef),
    Table,
    /// Single raw GFM pipe table row used in Source Mode.
    TableLine,
}

impl LiveUnitKind {
    /// Whether this unit is a multi-line block (FrontMatter, Code, MathBlock,
    /// Callout, Table) that expands as a whole block when entered.
    pub fn is_multiline_block(&self) -> bool {
        matches!(
            self,
            Self::FrontMatter
                | Self::Code { .. }
                | Self::MathBlock
                | Self::Callout { .. }
                | Self::Table
        )
    }
}

/// One visual unit in line-native Live Preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveUnit {
    /// UTF-8 byte range in the document, excluding trailing `\r`/`\n`.
    pub range: Range<usize>,
    pub kind: LiveUnitKind,
}

struct RawLine<'a> {
    start: usize,
    end: usize,
    text: &'a str,
}

fn split_raw_lines(text: &str) -> Vec<RawLine<'_>> {
    let mut out = Vec::new();
    let mut start = 0;
    for piece in text.split_inclusive('\n') {
        let body = piece.trim_end_matches('\n').trim_end_matches('\r');
        out.push(RawLine {
            start,
            end: start + body.len(),
            text: body,
        });
        start += piece.len();
    }
    if text.ends_with('\n') {
        out.push(RawLine {
            start: text.len(),
            end: text.len(),
            text: "",
        });
    }
    out
}

fn fence_info(line: &str) -> Option<(u8, usize, &str)> {
    let trimmed = line.trim_start();
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let ch = *trimmed.as_bytes().first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let count = trimmed.bytes().take_while(|&b| b == ch).count();
    let info = trimmed[count..].trim();
    // CommonMark §4.5: the info string for a backtick code fence cannot contain
    // backtick characters (otherwise a paragraph starting with ```` ```lang ````
    // would be misparsed as an unclosed 4-backtick code block).
    if count < 3 || (ch == b'`' && info.contains('`')) {
        return None;
    }
    Some((ch, count, info))
}

fn is_rule_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    if line.len() - trimmed.len() > 3 {
        return false;
    }
    let compact: Vec<u8> = trimmed
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    compact.len() >= 3
        && matches!(compact[0], b'-' | b'*' | b'_')
        && compact.iter().all(|&b| b == compact[0])
}

fn parse_list_item(line: &str) -> Option<LiveUnitKind> {
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    let (ordered, marker_len) =
        if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ ") {
            (None, 2)
        } else if matches!(trimmed, "-" | "*" | "+") {
            (None, 1)
        } else {
            let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
            if (1..=9).contains(&digits)
                && matches!(trimmed.as_bytes().get(digits), Some(b'.' | b')'))
                && trimmed
                    .as_bytes()
                    .get(digits + 1)
                    .is_none_or(|&b| b == b' ')
            {
                let sep = trimmed.as_bytes()[digits] as char;
                let len = (digits + 2).min(trimmed.len());
                (Some(format!("{}{sep}", &trimmed[..digits])), len)
            } else {
                return None;
            }
        };

    let after_marker = indent + marker_len;
    let rest = &line[after_marker..];
    let (task, content_start) = if rest.starts_with("[ ] ") || rest == "[ ]" {
        let end = (after_marker + 4).min(line.len());
        (Some((false, after_marker..after_marker + 3)), end)
    } else if rest.starts_with("[x] ") || rest.starts_with("[X] ") || rest == "[x]" || rest == "[X]"
    {
        let end = (after_marker + 4).min(line.len());
        (Some((true, after_marker..after_marker + 3)), end)
    } else {
        (None, after_marker)
    };

    Some(LiveUnitKind::ListItem {
        indent,
        ordered,
        task,
        content_start,
    })
}

/// Parsed callout header: `(kind_lowercase, display_title, foldable)`.
pub fn parse_callout_header(line: &str) -> Option<(String, String, Option<bool>)> {
    let trimmed = line.trim_start();
    if line.len() - trimmed.len() > 3 || !trimmed.starts_with('>') {
        return None;
    }
    let after_gt = trimmed[1..].trim_start();
    let rest = after_gt.strip_prefix("[!")?;
    let close = rest.find(']')?;
    let raw_kind = rest[..close].trim();
    if raw_kind.is_empty()
        || !raw_kind
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    let after_bracket = &rest[close + 1..];
    let (foldable, title_raw) = if let Some(r) = after_bracket.strip_prefix('+') {
        (Some(true), r.trim())
    } else if let Some(r) = after_bracket.strip_prefix('-') {
        (Some(false), r.trim())
    } else {
        (None, after_bracket.trim())
    };
    let kind = raw_kind.to_ascii_lowercase();
    let title = if title_raw.is_empty() {
        let mut chars = kind.chars();
        match chars.next() {
            Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
            None => String::new(),
        }
    } else {
        title_raw.to_owned()
    };
    Some((kind, title, foldable))
}

/// Extracts the body lines of a callout block (everything after the header
/// line, with one leading `>` and optional space stripped per line).
pub fn callout_body_lines(source: &str) -> Vec<&str> {
    source
        .lines()
        .skip(1)
        .map(|line| {
            let trimmed = line.trim_start();
            let rest = trimmed.strip_prefix('>').unwrap_or(trimmed);
            rest.strip_prefix(' ').unwrap_or(rest)
        })
        .collect()
}

/// Extracts the inner LaTeX expression from a `$$ ... $$` math block.
pub fn math_block_body(source: &str) -> &str {
    let trimmed = source.trim();
    let inner = trimmed
        .strip_prefix("$$")
        .and_then(|s| s.strip_suffix("$$"))
        .unwrap_or(trimmed);
    inner.trim()
}

fn parse_footnote_def(line: &str) -> Option<(String, usize)> {
    let trimmed = line.trim_start();
    let leading = line.len() - trimmed.len();
    if leading > 3 || !trimmed.starts_with("[^") {
        return None;
    }
    let close = trimmed[2..].find("]:")?;
    let id = &trimmed[2..2 + close];
    if id.is_empty() || id.contains(char::is_whitespace) {
        return None;
    }
    let after = leading + 2 + close + 2;
    let rest = &line[after..];
    let ws = rest.len() - rest.trim_start().len();
    Some((id.to_owned(), after + ws))
}

fn parse_quote_line(line: &str) -> Option<LiveUnitKind> {
    let trimmed = line.trim_start();
    let leading = line.len() - trimmed.len();
    if leading > 3 || !trimmed.starts_with('>') {
        return None;
    }
    let bytes = line.as_bytes();
    let mut i = leading;
    let mut depth = 0;
    while i < bytes.len() && bytes[i] == b'>' {
        depth += 1;
        i += 1;
        if i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
    }
    Some(LiveUnitKind::Quote {
        depth,
        content_start: i,
    })
}

/// Splits `text` into line-native Live Preview units without dropping any blank
/// lines. Normal fenced code blocks are split per line (`CodeFenceOpen`,
/// `CodeLine`, `CodeFenceClose`); only YAML front matter, plugin-rendered code
/// blocks, and pipe tables span multiple lines.
#[cfg(test)]
pub fn split_live_units(text: &str) -> Vec<LiveUnit> {
    split_live_units_with(text, |_| false)
}

/// Like [`split_live_units`], keeping fenced code blocks for which
/// `is_plugin_code(block_source)` returns `true` as single multi-line
/// [`LiveUnitKind::Code`] units.
pub fn split_live_units_with(
    text: &str,
    mut is_plugin_code: impl FnMut(&str) -> bool,
) -> Vec<LiveUnit> {
    let lines = split_raw_lines(text);
    let mut units = Vec::with_capacity(lines.len());
    let mut i = 0;

    if let Some(end) = crate::shared::properties::end(text)
        && let Some(last) = lines.iter().rposition(|line| line.start < end)
    {
        units.push(LiveUnit {
            range: 0..lines[last].end,
            kind: LiveUnitKind::FrontMatter,
        });
        i = last + 1;
    }

    while i < lines.len() {
        let line = &lines[i];
        if line.text.trim().is_empty() {
            units.push(LiveUnit {
                range: line.start..line.end,
                kind: LiveUnitKind::Blank,
            });
            i += 1;
            continue;
        }

        // Fenced code block: plugin-rendered blocks stay multi-line; normal
        // code blocks split into per-line units (open fence, body lines, close fence).
        if let Some((marker, count, info)) = fence_info(line.text) {
            let first = i;
            let language = info.split_whitespace().next().unwrap_or("").to_owned();
            let mut has_close = false;
            i += 1;
            while i < lines.len() {
                let closing = fence_info(lines[i].text)
                    .is_some_and(|(m, c, rest)| m == marker && c >= count && rest.is_empty());
                i += 1;
                if closing {
                    has_close = true;
                    break;
                }
            }
            let last = i - 1;
            let block_range = lines[first].start..lines[last].end;
            if is_plugin_code(&text[block_range.clone()]) {
                units.push(LiveUnit {
                    range: block_range,
                    kind: LiveUnitKind::Code { language },
                });
            } else {
                let body_end = if has_close { last } else { last + 1 };
                let has_body = body_end > first + 1;
                let block_start = lines[first].start;
                units.push(LiveUnit {
                    range: lines[first].start..lines[first].end,
                    kind: LiveUnitKind::CodeFenceOpen {
                        block_start,
                        language,
                        has_body,
                        has_close,
                    },
                });
                for (offset, body_line) in lines[first + 1..body_end].iter().enumerate() {
                    let is_last_unclosed = !has_close && first + 1 + offset == last;
                    units.push(LiveUnit {
                        range: body_line.start..body_line.end,
                        kind: LiveUnitKind::CodeLine {
                            block_start,
                            is_last_unclosed,
                        },
                    });
                }
                if has_close {
                    units.push(LiveUnit {
                        range: lines[last].start..lines[last].end,
                        kind: LiveUnitKind::CodeFenceClose { block_start },
                    });
                }
            }
            continue;
        }

        // Display math block (`$$ ... $$`, single-line or multi-line).
        let trimmed_line = line.text.trim();
        if trimmed_line.starts_with("$$") {
            let first = i;
            if trimmed_line.len() > 2 && trimmed_line.ends_with("$$") {
                units.push(LiveUnit {
                    range: lines[first].start..lines[first].end,
                    kind: LiveUnitKind::MathBlock,
                });
                i += 1;
                continue;
            }
            if trimmed_line == "$$" {
                i += 1;
                while i < lines.len() {
                    let closing = lines[i].text.trim() == "$$";
                    i += 1;
                    if closing {
                        break;
                    }
                }
                let last = i - 1;
                units.push(LiveUnit {
                    range: lines[first].start..lines[last].end,
                    kind: LiveUnitKind::MathBlock,
                });
                continue;
            }
        }

        // Callout block (`> [!type]` followed by contiguous `>` lines).
        if let Some((kind, title, foldable)) = parse_callout_header(line.text) {
            let first = i;
            i += 1;
            while i < lines.len() && parse_quote_line(lines[i].text).is_some() {
                i += 1;
            }
            let last = i - 1;
            units.push(LiveUnit {
                range: lines[first].start..lines[last].end,
                kind: LiveUnitKind::Callout {
                    kind,
                    title,
                    foldable,
                },
            });
            continue;
        }

        // GFM pipe table (multi-line).
        if i + 1 < lines.len() && line.text.contains('|') && is_table_delimiter(lines[i + 1].text) {
            let first = i;
            i += 2;
            while i < lines.len() && !lines[i].text.trim().is_empty() && lines[i].text.contains('|')
            {
                i += 1;
            }
            let last = i - 1;
            units.push(LiveUnit {
                range: lines[first].start..lines[last].end,
                kind: LiveUnitKind::Table,
            });
            continue;
        }

        // Footnote definition (`[^id]: text`) with optional indented
        // continuation lines (`  ...` or `\t...`).
        if let Some((id, content_start)) = parse_footnote_def(line.text) {
            let first = i;
            let mut last = i;
            i += 1;
            while i < lines.len() {
                let next = lines[i].text;
                if next.starts_with("  ") || next.starts_with('\t') {
                    last = i;
                    i += 1;
                } else {
                    break;
                }
            }
            units.push(LiveUnit {
                range: lines[first].start..lines[last].end,
                kind: LiveUnitKind::FootnoteDef { id, content_start },
            });
            continue;
        }

        // Single-line units: Heading, Rule, Quote, ListItem, Paragraph.
        let trimmed = line.text.trim_start();
        let leading = line.text.len() - trimmed.len();
        let kind = if leading <= 3
            && let Some(level) = heading_level(trimmed)
        {
            LiveUnitKind::Heading(level)
        } else if is_rule_line(line.text) && parse_list_item(line.text).is_none() {
            LiveUnitKind::Rule
        } else if let Some(embed) = refmd_markdown::references::parse_embed_line(line.text) {
            LiveUnitKind::Embed(embed)
        } else if let Some(image) = refmd_markdown::references::parse_image_line(line.text)
            .filter(|img| crate::shared::preview::attachment_key(&img.url).is_none())
        {
            LiveUnitKind::Image(image)
        } else if let Some(quote) = parse_quote_line(line.text) {
            quote
        } else if let Some(item) = parse_list_item(line.text) {
            item
        } else {
            LiveUnitKind::Paragraph
        };

        units.push(LiveUnit {
            range: line.start..line.end,
            kind,
        });
        i += 1;
    }

    units
}

/// Splits `text` strictly 1-to-1 by line for styled Source Mode:
/// every syntax marker stays visible and editable while preserving per-line
/// typography (scaled H1–H6 headings, muted monospace frontmatter & code
/// blocks, pipe tables, quotes, lists, and inline Markdown styling).
pub fn split_source_units(text: &str) -> Vec<LiveUnit> {
    let lines = split_raw_lines(text);
    let mut units = Vec::with_capacity(lines.len());
    let mut i = 0;

    if let Some(end) = crate::shared::properties::end(text)
        && let Some(last) = lines.iter().rposition(|line| line.start < end)
    {
        for (idx, line) in lines[..=last].iter().enumerate() {
            let is_delimiter = idx == 0 || idx == last;
            units.push(LiveUnit {
                range: line.start..line.end,
                kind: LiveUnitKind::FrontMatterLine { is_delimiter },
            });
        }
        i = last + 1;
    }

    while i < lines.len() {
        let line = &lines[i];
        if line.text.trim().is_empty() {
            units.push(LiveUnit {
                range: line.start..line.end,
                kind: LiveUnitKind::Blank,
            });
            i += 1;
            continue;
        }

        // Fenced code blocks always split per line in Source Mode (never collapsed).
        if let Some((marker, count, info)) = fence_info(line.text) {
            let first = i;
            let language = info.split_whitespace().next().unwrap_or("").to_owned();
            let mut has_close = false;
            i += 1;
            while i < lines.len() {
                let closing = fence_info(lines[i].text)
                    .is_some_and(|(m, c, rest)| m == marker && c >= count && rest.is_empty());
                i += 1;
                if closing {
                    has_close = true;
                    break;
                }
            }
            let last = i - 1;
            let body_end = if has_close { last } else { last + 1 };
            let has_body = body_end > first + 1;
            let block_start = lines[first].start;
            units.push(LiveUnit {
                range: lines[first].start..lines[first].end,
                kind: LiveUnitKind::CodeFenceOpen {
                    block_start,
                    language,
                    has_body,
                    has_close,
                },
            });
            for (offset, body_line) in lines[first + 1..body_end].iter().enumerate() {
                let is_last_unclosed = !has_close && first + 1 + offset == last;
                units.push(LiveUnit {
                    range: body_line.start..body_line.end,
                    kind: LiveUnitKind::CodeLine {
                        block_start,
                        is_last_unclosed,
                    },
                });
            }
            if has_close {
                units.push(LiveUnit {
                    range: lines[last].start..lines[last].end,
                    kind: LiveUnitKind::CodeFenceClose { block_start },
                });
            }
            continue;
        }

        // GFM pipe tables split row-by-row into TableLine units in Source Mode.
        if i + 1 < lines.len() && line.text.contains('|') && is_table_delimiter(lines[i + 1].text) {
            units.push(LiveUnit {
                range: lines[i].start..lines[i].end,
                kind: LiveUnitKind::TableLine,
            });
            units.push(LiveUnit {
                range: lines[i + 1].start..lines[i + 1].end,
                kind: LiveUnitKind::TableLine,
            });
            i += 2;
            while i < lines.len() && !lines[i].text.trim().is_empty() && lines[i].text.contains('|')
            {
                units.push(LiveUnit {
                    range: lines[i].start..lines[i].end,
                    kind: LiveUnitKind::TableLine,
                });
                i += 1;
            }
            continue;
        }

        let trimmed = line.text.trim_start();
        let leading = line.text.len() - trimmed.len();
        let kind = if leading <= 3
            && let Some(level) = heading_level(trimmed)
        {
            LiveUnitKind::Heading(level)
        } else if is_rule_line(line.text) && parse_list_item(line.text).is_none() {
            LiveUnitKind::Rule
        } else if let Some(quote) = parse_quote_line(line.text) {
            quote
        } else if let Some(item) = parse_list_item(line.text) {
            item
        } else {
            LiveUnitKind::Paragraph
        };

        units.push(LiveUnit {
            range: line.start..line.end,
            kind,
        });
        i += 1;
    }

    units
}

/// The visual presentation of the block currently being edited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveBlockStyle {
    Heading(u8),
    Code,
    Quote,
    Table,
    FrontMatter,
    Body,
}

/// Classifies the block's live typography from its current Markdown source.
pub fn active_block_style(source: &str) -> ActiveBlockStyle {
    let first_line = source.lines().next().unwrap_or("");
    let trimmed = first_line.trim_start();
    let indent = first_line.len() - trimmed.len();

    if indent <= 3 {
        if let Some(level) = heading_level(trimmed) {
            return ActiveBlockStyle::Heading(level);
        }
        if is_fence_open(trimmed) {
            return ActiveBlockStyle::Code;
        }
        if trimmed.starts_with('>') {
            return ActiveBlockStyle::Quote;
        }
    }

    let mut lines = source.lines();
    if let (Some(l1), Some(l2)) = (lines.next(), lines.next())
        && l1.contains('|')
        && is_table_delimiter(l2)
    {
        return ActiveBlockStyle::Table;
    }

    ActiveBlockStyle::Body
}

pub(super) fn heading_level(trimmed: &str) -> Option<u8> {
    refmd_markdown::syntax::heading_level(trimmed)
}

pub(super) fn is_fence_open(trimmed: &str) -> bool {
    refmd_markdown::syntax::fence_marker(trimmed).is_some()
}

pub(super) fn is_table_delimiter(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.contains('-')
        && trimmed.contains('|')
        && trimmed
            .bytes()
            .all(|b| matches!(b, b'|' | b'-' | b':' | b' ' | b'\t'))
}
