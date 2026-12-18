//! Live Preview styling and inline Markdown formatting helpers for
//! [`super::rendered::RenderedEditor`].
//!
//! Computes block-level typography (headings, fenced code, quotes, tables) and
//! byte-range [`TextDecoration`]s for inline Markdown syntax so that the active
//! block keeps its visual hierarchy while editing, with Markdown delimiters
//! dimmed in live preview.

use std::ops::Range;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::TextDecoration;
use gpui_kit::{
    App, FontStyle, FontWeight, HighlightStyle, Rems, StrikethroughStyle, UnderlineStyle, px, rems,
};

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

    if let Some(end) = super::properties::end(text)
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

    if let Some(end) = super::properties::end(text)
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

/// Concealed/rendered inline representation of a single non-active Markdown
/// line, ready for `gpui_kit::StyledText::new(text).with_highlights(highlights)`.
pub struct RenderedInline {
    pub text: String,
    pub highlights: Vec<(Range<usize>, HighlightStyle)>,
    pub links: Vec<(Range<usize>, String)>,
    pub math_spans: Vec<(Range<usize>, String)>,
}

/// Strips inline Markdown syntax delimiters (`**`, `*`, `***`, `~~`, `==`,
/// `` ` ``, `%%...%%`, `[label](url)`, `[[target|alias]]`, `[^1]`, `^[note]`,
/// trailing `^block-id`) recursively so nested emphasis, inline code inside
/// bold, highlights, hidden comments, and footnote references all render cleanly.
pub fn render_inline_styled(source: &str, cx: &App) -> RenderedInline {
    let theme = cx.theme();
    let palette = RenderInlinePalette {
        bold: HighlightStyle {
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        },
        italic: HighlightStyle {
            font_style: Some(FontStyle::Italic),
            ..Default::default()
        },
        strike: HighlightStyle {
            color: Some(theme.muted_foreground),
            strikethrough: Some(StrikethroughStyle {
                thickness: px(1.),
                color: Some(theme.muted_foreground),
            }),
            ..Default::default()
        },
        highlight: HighlightStyle {
            background_color: Some(theme.warning.opacity(0.28)),
            ..Default::default()
        },
        code: HighlightStyle {
            color: Some(theme.accent_foreground),
            background_color: Some(theme.muted.opacity(0.85)),
            ..Default::default()
        },
        link: HighlightStyle {
            color: Some(theme.link),
            underline: Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(theme.link),
                wavy: false,
            }),
            ..Default::default()
        },
        tag: HighlightStyle {
            color: Some(theme.link),
            background_color: Some(theme.primary.opacity(0.14)),
            ..Default::default()
        },
        footnote: HighlightStyle {
            color: Some(theme.link),
            font_weight: Some(FontWeight::MEDIUM),
            ..Default::default()
        },
        block_id: HighlightStyle {
            color: Some(theme.muted_foreground.opacity(0.55)),
            ..Default::default()
        },
    };

    let (body, trailing_block_id) = split_trailing_block_id(source);
    let mut out = String::with_capacity(source.len());
    let mut highlights = Vec::new();
    let mut links = Vec::new();
    let mut math_spans = Vec::new();

    render_inline_span(
        body,
        HighlightStyle::default(),
        &palette,
        0,
        &mut out,
        &mut highlights,
        &mut links,
        &mut math_spans,
    );

    if let Some(block_id) = trailing_block_id {
        if !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
        let s = out.len();
        out.push('^');
        out.push_str(block_id);
        let e = out.len();
        push_highlight(&mut highlights, s..e, palette.block_id);
    }

    RenderedInline {
        text: out,
        highlights,
        links,
        math_spans,
    }
}

struct RenderInlinePalette {
    bold: HighlightStyle,
    italic: HighlightStyle,
    strike: HighlightStyle,
    highlight: HighlightStyle,
    code: HighlightStyle,
    link: HighlightStyle,
    tag: HighlightStyle,
    footnote: HighlightStyle,
    block_id: HighlightStyle,
}

fn merge_highlight(base: HighlightStyle, overlay: HighlightStyle) -> HighlightStyle {
    HighlightStyle {
        color: overlay.color.or(base.color),
        font_weight: overlay.font_weight.or(base.font_weight),
        font_style: overlay.font_style.or(base.font_style),
        background_color: overlay.background_color.or(base.background_color),
        underline: overlay.underline.or(base.underline),
        strikethrough: overlay.strikethrough.or(base.strikethrough),
        fade_out: overlay.fade_out.or(base.fade_out),
    }
}

fn push_highlight(
    highlights: &mut Vec<(Range<usize>, HighlightStyle)>,
    range: Range<usize>,
    style: HighlightStyle,
) {
    if range.is_empty() || style == HighlightStyle::default() {
        return;
    }
    if let Some((last_range, last_style)) = highlights.last_mut()
        && last_range.end == range.start
        && *last_style == style
    {
        last_range.end = range.end;
        return;
    }
    highlights.push((range, style));
}

/// Splits an optional trailing ` ^block-id` marker off a line.
pub fn split_trailing_block_id(source: &str) -> (&str, Option<&str>) {
    refmd_markdown::syntax::split_trailing_block_id(source)
}

/// A single inline Markdown token scanned from `source[from..to]`.
///
/// Shared by both inactive Live Preview rendering ([`render_inline_span`]) and
/// active-line editor decorations ([`scan_inline`]) so both views always agree
/// on inline syntax boundaries.
enum InlineToken {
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
fn next_inline_token(source: &str, i: usize, from: usize, to: usize) -> (InlineToken, usize) {
    let bytes = source.as_bytes();
    match bytes[i] {
        b'\\' if i + 1 < to => {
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
        b'%' if i + 1 < to && bytes[i + 1] == b'%' => {
            if let Some(rel_close) = source[i + 2..to].find("%%") {
                let end = i + 2 + rel_close + 2;
                return (InlineToken::Comment(i..end), end);
            }
            (InlineToken::Plain(i..i + 2), i + 2)
        }
        b'$' => {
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
        b'`' => {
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
        b'^' if i + 1 < to && bytes[i + 1] == b'[' => {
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
        b'[' if i + 1 < to && bytes[i + 1] == b'^' => {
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
        b'[' if i + 1 < to && bytes[i + 1] == b'[' => {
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
        b'!' if i + 1 < to && bytes[i + 1] == b'[' => {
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
        b'[' => {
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
        b'=' if i + 1 < to && bytes[i + 1] == b'=' => {
            if let Some(rel_close) = source[i + 2..to].find("==") {
                let close = i + 2 + rel_close;
                if close > i + 2 {
                    return (
                        InlineToken::Highlight {
                            open: i..i + 2,
                            body: i + 2..close,
                            close: close..close + 2,
                        },
                        close + 2,
                    );
                }
            }
            (InlineToken::Plain(i..i + 2), i + 2)
        }
        b'~' if i + 1 < to && bytes[i + 1] == b'~' => {
            if let Some(rel_close) = source[i + 2..to].find("~~") {
                let close = i + 2 + rel_close;
                if close > i + 2 {
                    return (
                        InlineToken::Strike {
                            open: i..i + 2,
                            body: i + 2..close,
                            close: close..close + 2,
                        },
                        close + 2,
                    );
                }
            }
            (InlineToken::Plain(i..i + 2), i + 2)
        }
        b'*' | b'_' => {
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
        b'<' => {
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
        b'h' if (i == from || !bytes[i - 1].is_ascii_alphanumeric())
            && (source[i..to].starts_with("https://") || source[i..to].starts_with("http://")) =>
        {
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
        b'#' => {
            let at_word_start = refmd_markdown::references::is_inline_tag_boundary(
                source[from..i].chars().next_back(),
            );
            if at_word_start
                && i + 1 < to
                && !bytes[i + 1].is_ascii_whitespace()
                && bytes[i + 1] != b'#'
            {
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
        _ => {
            let step = source[i..to].chars().next().map_or(1, char::len_utf8);
            (InlineToken::Plain(i..i + step), i + step)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_inline_span(
    source: &str,
    base: HighlightStyle,
    palette: &RenderInlinePalette,
    depth: u8,
    out: &mut String,
    highlights: &mut Vec<(Range<usize>, HighlightStyle)>,
    links: &mut Vec<(Range<usize>, String)>,
    math_spans: &mut Vec<(Range<usize>, String)>,
) {
    if depth > 8 {
        let s = out.len();
        out.push_str(source);
        push_highlight(highlights, s..out.len(), base);
        return;
    }
    let to = source.len();
    let mut i = 0;

    while i < to {
        let (token, next) = next_inline_token(source, i, 0, to);
        i = next;
        match token {
            InlineToken::Escaped { ch, .. } | InlineToken::Plain(ch) => {
                let s = out.len();
                out.push_str(&source[ch]);
                push_highlight(highlights, s..out.len(), base);
            }
            InlineToken::Comment(_) => {}
            InlineToken::Math { body, .. } => {
                let expr = &source[body];
                let s = out.len();
                out.push_str(expr);
                let e = out.len();
                let math_style = HighlightStyle {
                    color: Some(palette.code.color.unwrap_or_default()),
                    background_color: palette.code.background_color,
                    font_style: Some(FontStyle::Italic),
                    ..Default::default()
                };
                push_highlight(highlights, s..e, merge_highlight(base, math_style));
                if !expr.trim().is_empty() {
                    math_spans.push((s..e, expr.to_owned()));
                }
            }
            InlineToken::Code { body, .. } => {
                let s = out.len();
                out.push_str(&source[body]);
                push_highlight(
                    highlights,
                    s..out.len(),
                    merge_highlight(base, palette.code),
                );
            }
            InlineToken::InlineFootnote { body, .. } => {
                let s = out.len();
                out.push('(');
                out.push_str(&source[body]);
                out.push(')');
                push_highlight(
                    highlights,
                    s..out.len(),
                    merge_highlight(base, palette.block_id),
                );
            }
            InlineToken::FootnoteRef { id, .. } => {
                let id_str = &source[id];
                let s = out.len();
                out.push('[');
                out.push_str(id_str);
                out.push(']');
                let e = out.len();
                push_highlight(highlights, s..e, merge_highlight(base, palette.footnote));
                links.push((s..e, format!("#fn:{id_str}")));
            }
            InlineToken::Wikilink {
                target, display, ..
            } => {
                let s = out.len();
                out.push_str(&source[display]);
                let e = out.len();
                if s < e {
                    push_highlight(highlights, s..e, merge_highlight(base, palette.link));
                    links.push((s..e, source[target].to_owned()));
                }
            }
            InlineToken::Image { alt, .. } => {
                let alt_str = &source[alt];
                let label = if alt_str.is_empty() { "image" } else { alt_str };
                let s = out.len();
                out.push_str(label);
                push_highlight(
                    highlights,
                    s..out.len(),
                    merge_highlight(base, palette.code),
                );
            }
            InlineToken::Link { label, url, .. } => {
                let s = out.len();
                render_inline_span(
                    &source[label],
                    merge_highlight(base, palette.link),
                    palette,
                    depth + 1,
                    out,
                    highlights,
                    links,
                    math_spans,
                );
                let e = out.len();
                if s < e {
                    links.push((s..e, source[url].to_owned()));
                }
            }
            InlineToken::Highlight { body, .. } => render_inline_span(
                &source[body],
                merge_highlight(base, palette.highlight),
                palette,
                depth + 1,
                out,
                highlights,
                links,
                math_spans,
            ),
            InlineToken::Strike { body, .. } => render_inline_span(
                &source[body],
                merge_highlight(base, palette.strike),
                palette,
                depth + 1,
                out,
                highlights,
                links,
                math_spans,
            ),
            InlineToken::BoldItalic { body, .. } => {
                let merged = merge_highlight(merge_highlight(base, palette.bold), palette.italic);
                render_inline_span(
                    &source[body],
                    merged,
                    palette,
                    depth + 1,
                    out,
                    highlights,
                    links,
                    math_spans,
                );
            }
            InlineToken::Bold { body, .. } => render_inline_span(
                &source[body],
                merge_highlight(base, palette.bold),
                palette,
                depth + 1,
                out,
                highlights,
                links,
                math_spans,
            ),
            InlineToken::Italic { body, .. } => render_inline_span(
                &source[body],
                merge_highlight(base, palette.italic),
                palette,
                depth + 1,
                out,
                highlights,
                links,
                math_spans,
            ),
            InlineToken::Autolink { url, .. } | InlineToken::BareUrl(url) => {
                let url_str = &source[url];
                let s = out.len();
                out.push_str(url_str);
                let e = out.len();
                push_highlight(highlights, s..e, merge_highlight(base, palette.link));
                links.push((s..e, url_str.to_owned()));
            }
            InlineToken::Tag(range) => {
                let raw = &source[range];
                let s = out.len();
                out.push_str(raw);
                let e = out.len();
                push_highlight(highlights, s..e, merge_highlight(base, palette.tag));
                if let Some(tag) = raw.strip_prefix('#') {
                    links.push((s..e, format!("#tag:{tag}")));
                }
            }
        }
    }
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

fn heading_level(trimmed: &str) -> Option<u8> {
    refmd_markdown::syntax::heading_level(trimmed)
}

fn is_fence_open(trimmed: &str) -> bool {
    refmd_markdown::syntax::fence_marker(trimmed).is_some()
}

fn is_table_delimiter(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.contains('-')
        && trimmed.contains('|')
        && trimmed
            .bytes()
            .all(|b| matches!(b, b'|' | b'-' | b':' | b' ' | b'\t'))
}

/// Builds live Markdown syntax decorations for the active block.
pub fn inline_decorations(source: &str, cx: &App) -> Vec<TextDecoration> {
    let theme = cx.theme();
    let syntax = HighlightStyle {
        color: Some(theme.muted_foreground.opacity(0.65)),
        ..Default::default()
    };
    let marker_style = HighlightStyle {
        color: Some(theme.muted_foreground),
        font_weight: Some(FontWeight::MEDIUM),
        ..Default::default()
    };
    let bold_style = HighlightStyle {
        font_weight: Some(FontWeight::BOLD),
        ..Default::default()
    };
    let italic_style = HighlightStyle {
        font_style: Some(FontStyle::Italic),
        ..Default::default()
    };
    let strike_style = HighlightStyle {
        color: Some(theme.muted_foreground),
        strikethrough: Some(StrikethroughStyle {
            thickness: px(1.),
            color: Some(theme.muted_foreground),
        }),
        ..Default::default()
    };
    let code_style = HighlightStyle {
        color: Some(theme.accent_foreground),
        background_color: Some(theme.muted.opacity(0.85)),
        ..Default::default()
    };
    let link_style = HighlightStyle {
        color: Some(theme.link),
        underline: Some(UnderlineStyle {
            thickness: px(1.),
            color: Some(theme.link),
            wavy: false,
        }),
        ..Default::default()
    };
    let tag_style = HighlightStyle {
        color: Some(theme.link),
        background_color: Some(theme.primary.opacity(0.14)),
        ..Default::default()
    };

    let mut out = Vec::new();
    let mut in_fence: Option<(u8, usize)> = None;
    let mut line_start = 0;

    for raw_line in source.split_inclusive('\n') {
        let line = raw_line.trim_end_matches('\n').trim_end_matches('\r');
        let trimmed = line.trim_start();
        let leading = line.len() - trimmed.len();

        if let Some((fence_ch, fence_len)) = in_fence {
            let count = trimmed.bytes().take_while(|&b| b == fence_ch).count();
            if leading <= 3 && count >= fence_len && trimmed[count..].trim().is_empty() {
                out.push(TextDecoration::new(
                    line_start..line_start + line.len(),
                    syntax,
                ));
                in_fence = None;
            }
            line_start += raw_line.len();
            continue;
        }

        if leading <= 3 && is_fence_open(trimmed) {
            let fence_ch = trimmed.as_bytes()[0];
            let fence_len = trimmed.bytes().take_while(|&b| b == fence_ch).count();
            out.push(TextDecoration::new(
                line_start..line_start + line.len(),
                syntax,
            ));
            in_fence = Some((fence_ch, fence_len));
            line_start += raw_line.len();
            continue;
        }

        let mut content_start = line_start + leading;

        // Heading hashes (`# ` .. `###### `).
        if leading <= 3
            && let Some(level) = heading_level(trimmed)
        {
            let mut end = content_start + level as usize;
            if line.as_bytes().get(leading + level as usize) == Some(&b' ') {
                end += 1;
            }
            out.push(TextDecoration::new(content_start..end, syntax));
            content_start = end;
        } else if leading <= 3 && trimmed.starts_with('>') {
            // Blockquote marker (`>` or `> `).
            let mut end = content_start + 1;
            if line.as_bytes().get(leading + 1) == Some(&b' ') {
                end += 1;
            }
            out.push(TextDecoration::new(content_start..end, marker_style));
            content_start = end;
        } else if let Some((marker_len, checked)) = list_or_task_prefix(trimmed) {
            let end = content_start + marker_len;
            out.push(TextDecoration::new(content_start..end, marker_style));
            content_start = end;
            if checked == Some(true) && content_start < line_start + line.len() {
                out.push(TextDecoration::new(
                    content_start..line_start + line.len(),
                    strike_style,
                ));
            }
        }

        // Inline Markdown tokens within the rest of the line (with trailing
        // `^block-id` dimmed separately).
        let line_end = line_start + line.len();
        let (body_slice, trailing_id) = split_trailing_block_id(&source[content_start..line_end]);
        let scan_end = if trailing_id.is_some() {
            let id_start = content_start + body_slice.len();
            if id_start < line_end {
                out.push(TextDecoration::new(id_start..line_end, syntax));
            }
            id_start
        } else {
            line_end
        };
        if content_start < scan_end {
            let highlight_style = HighlightStyle {
                background_color: Some(theme.warning.opacity(0.28)),
                ..Default::default()
            };
            let comment_style = HighlightStyle {
                color: Some(theme.muted_foreground.opacity(0.55)),
                font_style: Some(FontStyle::Italic),
                ..Default::default()
            };
            let bold_italic_style = HighlightStyle {
                font_weight: Some(FontWeight::BOLD),
                font_style: Some(FontStyle::Italic),
                ..Default::default()
            };
            scan_inline(
                source,
                content_start,
                scan_end,
                &InlineStyles {
                    syntax,
                    bold: bold_style,
                    italic: italic_style,
                    bold_italic: bold_italic_style,
                    strike: strike_style,
                    highlight: highlight_style,
                    comment: comment_style,
                    code: code_style,
                    link: link_style,
                    tag: tag_style,
                },
                &mut out,
            );
        }

        line_start += raw_line.len();
    }

    out
}

/// Syntax decorations for a single raw YAML frontmatter line in Source Mode.
pub fn frontmatter_line_decorations(
    line: &str,
    is_delimiter: bool,
    cx: &App,
) -> Vec<TextDecoration> {
    if line.is_empty() {
        return Vec::new();
    }
    let theme = cx.theme();
    let delim = HighlightStyle {
        color: Some(theme.muted_foreground.opacity(0.55)),
        ..Default::default()
    };
    let comment = HighlightStyle {
        color: Some(theme.muted_foreground.opacity(0.6)),
        font_style: Some(FontStyle::Italic),
        ..Default::default()
    };
    let key_style = HighlightStyle {
        color: Some(theme.accent_foreground),
        font_weight: Some(FontWeight::MEDIUM),
        ..Default::default()
    };
    let value_style = HighlightStyle {
        color: Some(theme.muted_foreground),
        ..Default::default()
    };

    if is_delimiter {
        return vec![TextDecoration::new(0..line.len(), delim)];
    }
    let trimmed = line.trim_start();
    let leading = line.len() - trimmed.len();
    if trimmed.starts_with('#') {
        return vec![TextDecoration::new(leading..line.len(), comment)];
    }
    if trimmed.starts_with("- ") || trimmed == "-" {
        let mut out = vec![TextDecoration::new(
            leading..(leading + 2).min(line.len()),
            delim,
        )];
        if leading + 2 < line.len() {
            out.push(TextDecoration::new(leading + 2..line.len(), value_style));
        }
        return out;
    }
    if leading == 0
        && let Some(colon) = line.find(':')
    {
        let mut out = vec![
            TextDecoration::new(0..colon, key_style),
            TextDecoration::new(colon..colon + 1, delim),
        ];
        if colon + 1 < line.len() {
            out.push(TextDecoration::new(colon + 1..line.len(), value_style));
        }
        return out;
    }
    vec![TextDecoration::new(0..line.len(), value_style)]
}

/// Syntax decorations for a single GFM pipe table row in Source Mode.
pub fn table_line_decorations(line: &str, cx: &App) -> Vec<TextDecoration> {
    let theme = cx.theme();
    let syntax = HighlightStyle {
        color: Some(theme.muted_foreground.opacity(0.6)),
        ..Default::default()
    };
    if is_table_delimiter(line) {
        return vec![TextDecoration::new(0..line.len(), syntax)];
    }
    let mut out = inline_decorations(line, cx);
    for (idx, b) in line.bytes().enumerate() {
        if b == b'|' {
            out.push(TextDecoration::new(idx..idx + 1, syntax));
        }
    }
    out
}

/// Computes `TextDecoration`s for a single Source Mode line, shared by both
/// inactive `StyledText` rows and the active `Textarea` so caret focus causes
/// zero visual jump.
pub fn source_line_decorations(line: &str, kind: &LiveUnitKind, cx: &App) -> Vec<TextDecoration> {
    match kind {
        LiveUnitKind::FrontMatterLine { is_delimiter } => {
            frontmatter_line_decorations(line, *is_delimiter, cx)
        }
        LiveUnitKind::TableLine => table_line_decorations(line, cx),
        LiveUnitKind::Rule => vec![TextDecoration::new(
            0..line.len(),
            HighlightStyle {
                color: Some(cx.theme().muted_foreground.opacity(0.6)),
                ..Default::default()
            },
        )],
        LiveUnitKind::CodeFenceOpen { .. } | LiveUnitKind::CodeFenceClose { .. } => {
            vec![TextDecoration::new(
                0..line.len(),
                HighlightStyle {
                    color: Some(cx.theme().muted_foreground.opacity(0.65)),
                    ..Default::default()
                },
            )]
        }
        _ => inline_decorations(line, cx),
    }
}

/// Flattens potentially overlapping [`TextDecoration`]s into sorted,
/// non-overlapping `(Range<usize>, HighlightStyle)` spans for `StyledText`.
pub fn decorations_to_highlights(
    len: usize,
    decorations: &[TextDecoration],
) -> Vec<(Range<usize>, HighlightStyle)> {
    if len == 0 || decorations.is_empty() {
        return Vec::new();
    }
    let mut boundaries: Vec<usize> = Vec::with_capacity(decorations.len() * 2);
    for d in decorations {
        let s = d.range.start.min(len);
        let e = d.range.end.min(len);
        if s < e {
            boundaries.push(s);
            boundaries.push(e);
        }
    }
    if boundaries.is_empty() {
        return Vec::new();
    }
    boundaries.sort_unstable();
    boundaries.dedup();
    let mut out = Vec::new();
    for pair in boundaries.windows(2) {
        let (s, e) = (pair[0], pair[1]);
        let mut combined = HighlightStyle::default();
        for d in decorations {
            if d.range.start <= s && d.range.end >= e {
                combined = merge_highlight(combined, d.style);
            }
        }
        push_highlight(&mut out, s..e, combined);
    }
    out
}

/// Returns `(prefix_byte_len, Option<task_checked>)` if `trimmed` begins with a
/// list item or task list marker.
fn list_or_task_prefix(trimmed: &str) -> Option<(usize, Option<bool>)> {
    let base =
        if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ ") {
            2
        } else {
            let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
            if (1..=9).contains(&digits)
                && matches!(trimmed.as_bytes().get(digits), Some(b'.' | b')'))
                && trimmed.as_bytes().get(digits + 1) == Some(&b' ')
            {
                digits + 2
            } else {
                return None;
            }
        };
    let rest = &trimmed[base..];
    if rest.starts_with("[ ] ") {
        Some((base + 4, Some(false)))
    } else if rest.starts_with("[x] ") || rest.starts_with("[X] ") {
        Some((base + 4, Some(true)))
    } else {
        Some((base, None))
    }
}

struct InlineStyles {
    syntax: HighlightStyle,
    bold: HighlightStyle,
    italic: HighlightStyle,
    bold_italic: HighlightStyle,
    strike: HighlightStyle,
    highlight: HighlightStyle,
    comment: HighlightStyle,
    code: HighlightStyle,
    link: HighlightStyle,
    tag: HighlightStyle,
}

fn scan_inline(
    source: &str,
    from: usize,
    to: usize,
    styles: &InlineStyles,
    out: &mut Vec<TextDecoration>,
) {
    let mut i = from;
    while i < to {
        let (token, next) = next_inline_token(source, i, from, to);
        i = next;
        match token {
            InlineToken::Escaped { slash, .. } => {
                out.push(TextDecoration::new(slash, styles.syntax));
            }
            InlineToken::Comment(full) => {
                out.push(TextDecoration::new(full, styles.comment));
            }
            InlineToken::Math { open, body, close } | InlineToken::Code { open, body, close } => {
                out.push(TextDecoration::new(open, styles.syntax));
                if !body.is_empty() {
                    out.push(TextDecoration::new(body, styles.code));
                }
                out.push(TextDecoration::new(close, styles.syntax));
            }
            InlineToken::InlineFootnote { open, body, close } => {
                out.push(TextDecoration::new(open, styles.syntax));
                out.push(TextDecoration::new(body, styles.comment));
                out.push(TextDecoration::new(close, styles.syntax));
            }
            InlineToken::FootnoteRef { open, id, close } => {
                out.push(TextDecoration::new(open, styles.syntax));
                out.push(TextDecoration::new(id, styles.link));
                out.push(TextDecoration::new(close, styles.syntax));
            }
            InlineToken::Wikilink {
                open, pipe, close, ..
            } => {
                out.push(TextDecoration::new(open.clone(), styles.syntax));
                if let Some(pipe_pos) = pipe {
                    out.push(TextDecoration::new(open.end..pipe_pos + 1, styles.syntax));
                    if pipe_pos + 1 < close.start {
                        out.push(TextDecoration::new(pipe_pos + 1..close.start, styles.link));
                    }
                } else {
                    out.push(TextDecoration::new(open.end..close.start, styles.link));
                }
                out.push(TextDecoration::new(close, styles.syntax));
            }
            InlineToken::Image { open, alt, tail } => {
                out.push(TextDecoration::new(open, styles.syntax));
                if !alt.is_empty() {
                    out.push(TextDecoration::new(alt, styles.link));
                }
                out.push(TextDecoration::new(tail, styles.syntax));
            }
            InlineToken::Link {
                open, label, tail, ..
            } => {
                out.push(TextDecoration::new(open, styles.syntax));
                if !label.is_empty() {
                    out.push(TextDecoration::new(label, styles.link));
                }
                out.push(TextDecoration::new(tail, styles.syntax));
            }
            InlineToken::Highlight { open, body, close } => {
                out.push(TextDecoration::new(open, styles.syntax));
                out.push(TextDecoration::new(body, styles.highlight));
                out.push(TextDecoration::new(close, styles.syntax));
            }
            InlineToken::Strike { open, body, close } => {
                out.push(TextDecoration::new(open, styles.syntax));
                out.push(TextDecoration::new(body, styles.strike));
                out.push(TextDecoration::new(close, styles.syntax));
            }
            InlineToken::BoldItalic { open, body, close } => {
                out.push(TextDecoration::new(open, styles.syntax));
                out.push(TextDecoration::new(body, styles.bold_italic));
                out.push(TextDecoration::new(close, styles.syntax));
            }
            InlineToken::Bold { open, body, close } => {
                out.push(TextDecoration::new(open, styles.syntax));
                out.push(TextDecoration::new(body, styles.bold));
                out.push(TextDecoration::new(close, styles.syntax));
            }
            InlineToken::Italic { open, body, close } => {
                out.push(TextDecoration::new(open, styles.syntax));
                out.push(TextDecoration::new(body, styles.italic));
                out.push(TextDecoration::new(close, styles.syntax));
            }
            InlineToken::Autolink { open, url, close } => {
                out.push(TextDecoration::new(open, styles.syntax));
                out.push(TextDecoration::new(url, styles.link));
                out.push(TextDecoration::new(close, styles.syntax));
            }
            InlineToken::BareUrl(url) => {
                out.push(TextDecoration::new(url, styles.link));
            }
            InlineToken::Tag(range) => {
                out.push(TextDecoration::new(range, styles.tag));
            }
            InlineToken::Plain(_) => {}
        }
    }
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

/// Wraps or unwraps `selection` in `source` with `prefix` and `suffix` (e.g.
/// `("**", "**")` or `("[[", "]]")`), returning the new text and the updated
/// selection range.
///
/// Unwraps both when the delimiters sit immediately outside the selection
/// (`**` + `[word]` + `**`) and when the selection itself includes them
/// (`[**word**]`).
pub fn toggle_inline_wrap(
    source: &str,
    selection: Range<usize>,
    prefix: &str,
    suffix: &str,
) -> (String, Range<usize>) {
    let mut start = selection.start.min(source.len());
    while start > 0 && !source.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = selection.end.min(source.len()).max(start);
    while end < source.len() && !source.is_char_boundary(end) {
        end += 1;
    }
    let p = prefix.len();
    let s = suffix.len();

    // Case 1: delimiters sit immediately outside the selection.
    if start >= p
        && end + s <= source.len()
        && source.is_char_boundary(start - p)
        && source.is_char_boundary(end + s)
        && &source[start - p..start] == prefix
        && &source[end..end + s] == suffix
    {
        let mut out = String::with_capacity(source.len() - p - s);
        out.push_str(&source[..start - p]);
        out.push_str(&source[start..end]);
        out.push_str(&source[end + s..]);
        return (out, (start - p)..(end - p));
    }

    // Case 2: selection itself starts with prefix and ends with suffix.
    if end - start >= p + s
        && source.is_char_boundary(start + p)
        && source.is_char_boundary(end - s)
        && &source[start..start + p] == prefix
        && &source[end - s..end] == suffix
    {
        let mut out = String::with_capacity(source.len() - p - s);
        out.push_str(&source[..start]);
        out.push_str(&source[start + p..end - s]);
        out.push_str(&source[end..]);
        return (out, start..(end - p - s));
    }

    // Case 3: wrap selection (or insert empty pair with caret inside).
    let mut out = String::with_capacity(source.len() + p + s);
    out.push_str(&source[..start]);
    out.push_str(prefix);
    out.push_str(&source[start..end]);
    out.push_str(suffix);
    out.push_str(&source[end..]);
    (out, (start + p)..(end + p))
}

/// Wraps or unwraps `selection` in `source` with symmetric `marker` (e.g.
/// `"**"`, `"*"`, `"~~"`, ``"`"``), returning the new text and the updated
/// selection range.
pub fn toggle_inline_format(
    source: &str,
    selection: Range<usize>,
    marker: &str,
) -> (String, Range<usize>) {
    toggle_inline_wrap(source, selection, marker, marker)
}

/// Maps a character offset in raw inline Markdown `raw` to the corresponding
/// byte offset in its syntax-stripped `display` text.
pub fn map_source_char_to_display_byte(raw: &str, display: &str, source_char: usize) -> usize {
    if raw == display {
        return display
            .char_indices()
            .nth(source_char)
            .map_or(display.len(), |(b, _)| b);
    }
    let mut raw_chars = raw.chars();
    let mut disp_indices = display.char_indices().peekable();
    let mut consumed = 0usize;
    while consumed < source_char {
        let Some(rc) = raw_chars.next() else {
            return display.len();
        };
        consumed += 1;
        if let Some(&(_, dc)) = disp_indices.peek()
            && rc == dc
        {
            disp_indices.next();
        }
    }
    disp_indices.peek().map_or(display.len(), |&(b, _)| b)
}

/// Maps a UTF-8 byte offset in raw inline Markdown `raw` to the corresponding
/// byte offset in its syntax-stripped `display` text.
pub fn map_source_byte_to_display_byte(raw: &str, display: &str, source_byte: usize) -> usize {
    let clamped = source_byte.min(raw.len());
    let mut boundary = clamped;
    while boundary > 0 && !raw.is_char_boundary(boundary) {
        boundary -= 1;
    }
    if raw == display {
        return boundary;
    }
    let source_char = raw[..boundary].chars().count();
    map_source_char_to_display_byte(raw, display, source_char)
}

/// Maps a UTF-8 byte offset in syntax-stripped `display` text back to the
/// corresponding byte offset in the raw inline Markdown `raw`.
pub fn map_display_byte_to_source_byte(raw: &str, display: &str, display_byte: usize) -> usize {
    if display_byte == 0 {
        return 0;
    }
    let clamped = display_byte.min(display.len());
    let mut boundary = clamped;
    while boundary > 0 && !display.is_char_boundary(boundary) {
        boundary -= 1;
    }
    if raw == display {
        return boundary;
    }
    if boundary >= display.len() {
        return raw.len();
    }
    let target_chars = display[..boundary].chars().count();
    let mut disp_chars = display.chars().take(target_chars).peekable();
    let mut last_matched_end = 0usize;
    for (idx, rc) in raw.char_indices() {
        let Some(&dc) = disp_chars.peek() else {
            break;
        };
        if rc == dc {
            disp_chars.next();
            last_matched_end = idx + rc.len_utf8();
        }
    }
    if disp_chars.peek().is_none() {
        last_matched_end
    } else {
        raw.len()
    }
}

/// Column text alignment in a GFM pipe table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableAlign {
    None,
    Left,
    Center,
    Right,
}

/// Structured representation of a GFM pipe table for cell-level inline editing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedTable {
    pub headers: Vec<String>,
    pub alignments: Vec<TableAlign>,
    pub rows: Vec<Vec<String>>,
}

impl ParsedTable {
    pub fn col_count(&self) -> usize {
        self.headers.len()
    }

    /// Total editable rows including the header row (`row == 0`).
    pub fn row_count(&self) -> usize {
        1 + self.rows.len()
    }

    pub fn cell(&self, row: usize, col: usize) -> &str {
        if row == 0 {
            self.headers.get(col).map_or("", String::as_str)
        } else {
            self.rows
                .get(row - 1)
                .and_then(|r| r.get(col))
                .map_or("", String::as_str)
        }
    }

    pub fn set_cell(&mut self, row: usize, col: usize, value: String) {
        if col >= self.headers.len() {
            return;
        }
        if row == 0 {
            self.headers[col] = value;
        } else if let Some(r) = self.rows.get_mut(row - 1) {
            if r.len() < self.headers.len() {
                r.resize(self.headers.len(), String::new());
            }
            r[col] = value;
        }
    }

    pub fn add_row(&mut self, after_row: Option<usize>) -> usize {
        let blank = vec![String::new(); self.headers.len()];
        match after_row {
            Some(row) if row < self.rows.len() => {
                self.rows.insert(row, blank);
                row + 1
            }
            _ => {
                self.rows.push(blank);
                self.rows.len()
            }
        }
    }

    /// Inserts a blank body row at `body_index` (`0` = first body row).
    /// Returns the new 1-based table row index.
    pub fn insert_row(&mut self, body_index: usize) -> usize {
        let idx = body_index.min(self.rows.len());
        self.rows
            .insert(idx, vec![String::new(); self.headers.len()]);
        idx + 1
    }

    /// Moves a body row (`1..row_count`) from `from_row` to `to_row`.
    pub fn move_row(&mut self, from_row: usize, to_row: usize) -> bool {
        if from_row == 0
            || to_row == 0
            || from_row > self.rows.len()
            || to_row > self.rows.len()
            || from_row == to_row
        {
            return false;
        }
        let row = self.rows.remove(from_row - 1);
        self.rows.insert(to_row - 1, row);
        true
    }

    /// Deletes a body row (`row >= 1`). Returns `false` if `row == 0` (header)
    /// or out of bounds.
    pub fn delete_row(&mut self, row: usize) -> bool {
        if row == 0 || row > self.rows.len() {
            return false;
        }
        self.rows.remove(row - 1);
        true
    }

    pub fn add_col(&mut self) -> usize {
        self.insert_col(self.headers.len())
    }

    /// Inserts a blank column at `at_col`.
    pub fn insert_col(&mut self, at_col: usize) -> usize {
        let idx = at_col.min(self.headers.len());
        self.headers.insert(idx, String::new());
        self.alignments.insert(idx, TableAlign::None);
        for row in &mut self.rows {
            if row.len() < idx {
                row.resize(idx, String::new());
            }
            row.insert(idx, String::new());
        }
        idx
    }

    /// Moves column `from_col` to `to_col`, keeping headers, alignments, and
    /// all body rows in sync.
    pub fn move_col(&mut self, from_col: usize, to_col: usize) -> bool {
        let cols = self.headers.len();
        if from_col >= cols || to_col >= cols || from_col == to_col {
            return false;
        }
        let h = self.headers.remove(from_col);
        self.headers.insert(to_col, h);
        if self.alignments.len() < cols {
            self.alignments.resize(cols, TableAlign::None);
        }
        let a = self.alignments.remove(from_col);
        self.alignments.insert(to_col, a);
        for row in &mut self.rows {
            if row.len() < cols {
                row.resize(cols, String::new());
            }
            let c = row.remove(from_col);
            row.insert(to_col, c);
        }
        true
    }

    /// Deletes column `col` when the table has at least 2 columns.
    pub fn delete_col(&mut self, col: usize) -> bool {
        if self.headers.len() <= 1 || col >= self.headers.len() {
            return false;
        }
        self.headers.remove(col);
        if col < self.alignments.len() {
            self.alignments.remove(col);
        }
        for row in &mut self.rows {
            if col < row.len() {
                row.remove(col);
            }
        }
        true
    }

    pub fn set_align(&mut self, col: usize, align: TableAlign) {
        if let Some(slot) = self.alignments.get_mut(col) {
            *slot = align;
        }
    }

    /// Serializes the table back into clean GFM pipe-table Markdown.
    pub fn to_markdown(&self) -> String {
        let cols = self.headers.len().max(1);
        let format_row = |cells: &[String]| -> String {
            let mut out = String::from("|");
            for c in 0..cols {
                let raw = cells.get(c).map_or("", String::as_str);
                let escaped = escape_table_cell(raw);
                out.push(' ');
                out.push_str(&escaped);
                out.push_str(" |");
            }
            out
        };
        let mut lines = Vec::with_capacity(2 + self.rows.len());
        lines.push(format_row(&self.headers));
        let mut delim = String::from("|");
        for c in 0..cols {
            let token = match self.alignments.get(c).copied().unwrap_or(TableAlign::None) {
                TableAlign::None => "---",
                TableAlign::Left => ":---",
                TableAlign::Center => ":---:",
                TableAlign::Right => "---:",
            };
            delim.push(' ');
            delim.push_str(token);
            delim.push_str(" |");
        }
        lines.push(delim);
        for row in &self.rows {
            lines.push(format_row(row));
        }
        lines.join("\n")
    }
}

fn escape_table_cell(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\n' => out.push_str("<br>"),
            '\r' => {}
            '\\' => {
                out.push('\\');
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            '|' => out.push_str("\\|"),
            _ => out.push(ch),
        }
    }
    out
}

fn split_table_row(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = if inner.ends_with('|') && !inner.ends_with("\\|") {
        &inner[..inner.len() - 1]
    } else {
        inner
    };
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek() == Some(&'|') {
            chars.next();
            current.push('|');
        } else if ch == '|' {
            cells.push(current.trim().to_owned());
            current.clear();
        } else {
            current.push(ch);
        }
    }
    cells.push(current.trim().to_owned());
    cells
}

fn parse_table_align(cell: &str) -> TableAlign {
    let t = cell.trim();
    let left = t.starts_with(':');
    let right = t.ends_with(':');
    match (left, right) {
        (true, true) => TableAlign::Center,
        (true, false) => TableAlign::Left,
        (false, true) => TableAlign::Right,
        (false, false) => TableAlign::None,
    }
}

/// Parses a GFM pipe table from its raw Markdown source.
pub fn parse_gfm_table(source: &str) -> Option<ParsedTable> {
    let lines: Vec<&str> = source.lines().collect();
    if lines.len() < 2 || !lines[0].contains('|') || !is_table_delimiter(lines[1]) {
        return None;
    }
    let mut headers = split_table_row(lines[0]);
    let delim_cells = split_table_row(lines[1]);
    let mut alignments: Vec<TableAlign> = delim_cells
        .iter()
        .map(|cell| parse_table_align(cell))
        .collect();
    let mut rows: Vec<Vec<String>> = lines[2..].iter().map(|l| split_table_row(l)).collect();

    let cols = headers
        .len()
        .max(alignments.len())
        .max(rows.iter().map(Vec::len).max().unwrap_or(0))
        .max(1);
    headers.resize(cols, String::new());
    alignments.resize(cols, TableAlign::None);
    for row in &mut rows {
        row.resize(cols, String::new());
    }
    Some(ParsedTable {
        headers,
        alignments,
        rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_active_block_styles() {
        assert_eq!(active_block_style("# Title"), ActiveBlockStyle::Heading(1));
        assert_eq!(
            active_block_style("### Subheading"),
            ActiveBlockStyle::Heading(3)
        );
        assert_eq!(active_block_style("#tag"), ActiveBlockStyle::Body);
        assert_eq!(
            active_block_style("```rust\nfn main() {}\n```"),
            ActiveBlockStyle::Code
        );
        assert_eq!(active_block_style("> quoted"), ActiveBlockStyle::Quote);
        assert_eq!(
            active_block_style("| a | b |\n|---|---|\n| 1 | 2 |"),
            ActiveBlockStyle::Table
        );
        assert_eq!(
            active_block_style("plain paragraph"),
            ActiveBlockStyle::Body
        );
    }

    #[test]
    fn toggles_inline_formatting_wrappers() {
        let (wrapped, sel) = toggle_inline_format("hello world", 6..11, "**");
        assert_eq!(wrapped, "hello **world**");
        assert_eq!(sel, 8..13);

        let (unwrapped, sel) = toggle_inline_format(&wrapped, sel, "**");
        assert_eq!(unwrapped, "hello world");
        assert_eq!(sel, 6..11);

        let (empty_pair, sel) = toggle_inline_format("hello ", 6..6, "`");
        assert_eq!(empty_pair, "hello ``");
        assert_eq!(sel, 7..7);
    }

    #[test]
    fn splits_line_native_live_units_preserving_blank_lines() {
        let doc = "# Title\n\nPara line 1\nPara line 2\n\n- one\n- [x] done\n\n> q1\n> q2\n\n```rust\nfn a() {}\n\nfn b() {}\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n---";
        let units = split_live_units(doc);
        let summary: Vec<(&str, &str)> = units
            .iter()
            .map(|u| {
                let kind = match &u.kind {
                    LiveUnitKind::Blank => "blank",
                    LiveUnitKind::Heading(_) => "heading",
                    LiveUnitKind::ListItem { task: Some(_), .. } => "task",
                    LiveUnitKind::ListItem { .. } => "list",
                    LiveUnitKind::Quote { .. } => "quote",
                    LiveUnitKind::Rule => "rule",
                    LiveUnitKind::Paragraph => "para",
                    LiveUnitKind::FrontMatter => "frontmatter",
                    LiveUnitKind::FrontMatterLine { .. } => "frontmatter-line",
                    LiveUnitKind::CodeFenceOpen { .. } => "code-open",
                    LiveUnitKind::CodeLine { .. } => "code-line",
                    LiveUnitKind::CodeFenceClose { .. } => "code-close",
                    LiveUnitKind::Code { .. } => "code",
                    LiveUnitKind::MathBlock => "math",
                    LiveUnitKind::Callout { .. } => "callout",
                    LiveUnitKind::FootnoteDef { .. } => "footnote-def",
                    LiveUnitKind::Embed(_) => "embed",
                    LiveUnitKind::Image(_) => "image",
                    LiveUnitKind::Table => "table",
                    LiveUnitKind::TableLine => "table-line",
                };
                (kind, &doc[u.range.clone()])
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("heading", "# Title"),
                ("blank", ""),
                ("para", "Para line 1"),
                ("para", "Para line 2"),
                ("blank", ""),
                ("list", "- one"),
                ("task", "- [x] done"),
                ("blank", ""),
                ("quote", "> q1"),
                ("quote", "> q2"),
                ("blank", ""),
                ("code-open", "```rust"),
                ("code-line", "fn a() {}"),
                ("code-line", ""),
                ("code-line", "fn b() {}"),
                ("code-close", "```"),
                ("blank", ""),
                ("table", "| a | b |\n|---|---|\n| 1 | 2 |"),
                ("blank", ""),
                ("rule", "---"),
            ]
        );
    }

    #[test]
    fn parses_edits_and_serializes_gfm_tables() {
        let src = "| Name | Score |\n| :--- | ---: |\n| Alice | 10 |\n| Bob | 20 |";
        let mut table = parse_gfm_table(src).expect("should parse GFM table");
        assert_eq!(table.col_count(), 2);
        assert_eq!(table.row_count(), 3);
        assert_eq!(table.alignments, vec![TableAlign::Left, TableAlign::Right]);
        assert_eq!(table.cell(0, 0), "Name");
        assert_eq!(table.cell(2, 1), "20");

        table.set_cell(1, 1, "15".into());
        let new_row = table.add_row(None);
        assert_eq!(new_row, 3);
        table.set_cell(new_row, 0, "Cara".into());
        table.set_cell(new_row, 1, "30".into());
        let new_col = table.add_col();
        assert_eq!(new_col, 2);
        table.set_cell(0, new_col, "Note".into());
        table.set_align(new_col, TableAlign::Center);
        assert_eq!(
            table.to_markdown(),
            "| Name | Score | Note |\n| :--- | ---: | :---: |\n| Alice | 15 |  |\n| Bob | 20 |  |\n| Cara | 30 |  |"
        );
        assert!(table.delete_col(2));
        assert!(table.delete_row(3));
        assert!(!table.delete_row(0));

        // Reorder rows and columns.
        assert!(table.move_row(1, 2));
        assert_eq!(table.cell(1, 0), "Bob");
        assert_eq!(table.cell(2, 0), "Alice");
        assert!(table.move_col(0, 1));
        assert_eq!(table.cell(0, 0), "Score");
        assert_eq!(table.cell(0, 1), "Name");
        assert_eq!(table.alignments, vec![TableAlign::Right, TableAlign::Left]);
        assert_eq!(table.insert_row(0), 1);
        assert_eq!(table.insert_col(0), 0);
        assert_eq!(table.col_count(), 3);
        assert_eq!(table.row_count(), 4);
    }

    #[gpui_kit::test]
    fn renders_nested_inline_highlight_comment_footnotes_and_block_id(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            // Nested bold + italic + inline code + link.
            let nested =
                render_inline_styled("***bi*** and **bold `code` [lnk](https://a.b)**", cx);
            assert_eq!(nested.text, "bi and bold code lnk");
            assert_eq!(nested.links.len(), 1);
            assert_eq!(nested.links[0].1, "https://a.b");
            // Highlights must be strictly non-overlapping and sorted.
            for pair in nested.highlights.windows(2) {
                assert!(
                    pair[0].0.end <= pair[1].0.start,
                    "overlapping highlights: {pair:?}"
                );
            }
            let bi_style = nested
                .highlights
                .iter()
                .find(|(r, _)| r.start == 0 && r.end == 2)
                .expect("bold-italic span")
                .1;
            assert_eq!(bi_style.font_weight, Some(FontWeight::BOLD));
            assert_eq!(bi_style.font_style, Some(FontStyle::Italic));

            // Highlight ==text== and hidden %%comment%%.
            let hl = render_inline_styled("a ==mark== %%secret%% b", cx);
            assert_eq!(hl.text, "a mark  b");
            assert!(
                hl.highlights
                    .iter()
                    .any(|(r, s)| &hl.text[r.clone()] == "mark" && s.background_color.is_some())
            );

            // Footnote reference, inline footnote, inline math, and trailing ^block-id.
            let fn_line = render_inline_styled("text[^1] ^[note] $x^2$ ^my-block", cx);
            assert_eq!(fn_line.text, "text[1] (note) x^2 ^my-block");
            assert_eq!(fn_line.links.len(), 1);
            assert_eq!(fn_line.links[0].1, "#fn:1");

            // Inline tags (ASCII, nested, Japanese, after full-width colon) are
            // clickable `#tag:` links; pure numbers like `#123` are not tags.
            let tags_line =
                render_inline_styled("タグ：#tutorial See #work/q4 and　#メモ and #123", cx);
            let tag_urls: Vec<&str> = tags_line.links.iter().map(|(_, u)| u.as_str()).collect();
            assert_eq!(tag_urls, vec!["#tag:tutorial", "#tag:work/q4", "#tag:メモ"]);
        });
    }

    #[test]
    fn splits_callouts_math_blocks_and_footnote_defs() {
        let doc = "> [!warning]- Watch out\n> Line 1\n> Line 2\n\n$$\na^2 + b^2 = c^2\n$$\n\n[^1]: Footnote body";
        let units = split_live_units(doc);
        assert_eq!(units.len(), 5);
        assert_eq!(
            units[0].kind,
            LiveUnitKind::Callout {
                kind: "warning".into(),
                title: "Watch out".into(),
                foldable: Some(false),
            }
        );
        assert_eq!(
            callout_body_lines(&doc[units[0].range.clone()]),
            vec!["Line 1", "Line 2"]
        );
        assert_eq!(units[2].kind, LiveUnitKind::MathBlock);
        assert_eq!(
            math_block_body(&doc[units[2].range.clone()]),
            "a^2 + b^2 = c^2"
        );
        assert_eq!(
            units[4].kind,
            LiveUnitKind::FootnoteDef {
                id: "1".into(),
                content_start: 6,
            }
        );
    }
}
