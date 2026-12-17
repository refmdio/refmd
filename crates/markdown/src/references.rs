//! Shared extraction of inline tags, wiki targets (headings and block IDs),
//! embeds (`![[...]]`), images with optional width (`![alt|300](url)`), and
//! trailing block identifiers (`^block-id`) for the clients, engine, and plugins.

use crate::front_matter;

/// Parsed destination of a wiki link or embed (`Note`, `Note#Heading`,
/// `Note#^block-id`, `#Heading`, `#^block-id`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WikiTarget {
    pub target: String,
    pub heading: Option<String>,
    pub block_id: Option<String>,
}

/// Parses a wiki link / embed destination (before any `|` alias/width).
pub fn parse_wiki_target(raw: &str) -> WikiTarget {
    let trimmed = raw.trim();
    if let Some((doc, frag)) = trimmed.split_once('#') {
        let doc = doc.trim().to_owned();
        let frag = frag.trim();
        if let Some(id) = frag.strip_prefix('^')
            && !id.is_empty()
        {
            return WikiTarget {
                target: doc,
                heading: None,
                block_id: Some(id.to_owned()),
            };
        }
        return WikiTarget {
            target: doc,
            heading: (!frag.is_empty()).then(|| frag.to_owned()),
            block_id: None,
        };
    }
    WikiTarget {
        target: trimmed.to_owned(),
        heading: None,
        block_id: None,
    }
}

/// An embed (`![[target#heading|alias]]` or `![[image.png|300]]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Embed {
    pub target: String,
    pub heading: Option<String>,
    pub block_id: Option<String>,
    pub alias: Option<String>,
    pub width: Option<u32>,
    pub offset: usize,
}

/// A Markdown image (`![alt](url)`, `![alt|300](url)`, or `![alt|300x200](url)`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageRef {
    pub alt: String,
    pub url: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub offset: usize,
}

/// A trailing block identifier (`^block-id`) on a line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockId {
    pub id: String,
    pub line: usize,
    pub offset: usize,
}

/// Parses a single line that consists solely of an embed `![[...]]`.
pub fn parse_embed_line(line: &str) -> Option<Embed> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix("![[")?.strip_suffix("]]")?;
    if inner.is_empty() || inner.contains("]]") {
        return None;
    }
    Some(parse_embed_inner(inner, 0))
}

/// Parses a single line that consists solely of an image `![alt](url)` or
/// `![alt|300](url)`.
pub fn parse_image_line(line: &str) -> Option<ImageRef> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("![")?;
    let sep = rest.find("](")?;
    let raw_alt = &rest[..sep];
    let after = &rest[sep + 2..];
    let url = after.strip_suffix(')')?.trim();
    if url.is_empty() || url.contains(')') {
        return None;
    }
    let (alt, width, height) = split_alt_size(raw_alt);
    Some(ImageRef {
        alt,
        url: url.to_owned(),
        width,
        height,
        offset: 0,
    })
}

fn parse_embed_inner(inner: &str, offset: usize) -> Embed {
    let (dest_raw, tail) = match inner.split_once('|') {
        Some((d, t)) => (d, Some(t.trim())),
        None => (inner, None),
    };
    let wiki = parse_wiki_target(dest_raw);
    let (alias, width) = match tail {
        Some(t) if !t.is_empty() => {
            if let Some(w) = parse_width_spec(t) {
                (None, Some(w))
            } else {
                (Some(t.to_owned()), None)
            }
        }
        _ => (None, None),
    };
    Embed {
        target: wiki.target,
        heading: wiki.heading,
        block_id: wiki.block_id,
        alias,
        width,
        offset,
    }
}

/// Splits trailing `|WIDTH` or `|WIDTHxHEIGHT` size notation from an image's
/// alt text.
pub fn split_alt_size(raw_alt: &str) -> (String, Option<u32>, Option<u32>) {
    if let Some((left, right)) = raw_alt.rsplit_once('|')
        && let Some((w, h)) = parse_size_spec(right.trim())
    {
        return (left.trim().to_owned(), Some(w), h);
    }
    (raw_alt.to_owned(), None, None)
}

/// Parses `WIDTH` or `WIDTHxHEIGHT` (case-insensitive `x`) within 16..=4096 px.
pub fn parse_size_spec(spec: &str) -> Option<(u32, Option<u32>)> {
    if let Some((w_str, h_str)) = spec.split_once(['x', 'X']) {
        let w: u32 = w_str.trim().parse().ok()?;
        let h: u32 = h_str.trim().parse().ok()?;
        if (16..=4096).contains(&w) && (16..=4096).contains(&h) {
            return Some((w, Some(h)));
        }
        return None;
    }
    let w: u32 = spec.parse().ok()?;
    (16..=4096).contains(&w).then_some((w, None))
}

fn parse_width_spec(spec: &str) -> Option<u32> {
    parse_size_spec(spec).map(|(w, _)| w)
}

/// Whether the character immediately before `#` starts an inline `#tag`
/// (as opposed to a URL fragment like `https://example.com/#top` or a word).
pub fn is_inline_tag_boundary(prev: Option<char>) -> bool {
    prev.is_none_or(|c| {
        c.is_whitespace()
            || matches!(
                c,
                '(' | '（'
                    | '['
                    | '「'
                    | '『'
                    | '【'
                    | '、'
                    | '。'
                    | ','
                    | ':'
                    | '：'
                    | ';'
                    | '；'
                    | '・'
            )
    })
}

/// Extracts all inline `#tag` / `#parent/child` spans `(byte_range, normalized_tag)`
/// from Markdown text, skipping front matter, fenced code blocks, inline code
/// spans, and `%%...%%` comments.
pub fn inline_tag_spans(text: &str) -> Vec<(std::ops::Range<usize>, String)> {
    let start = front_matter::end(text).unwrap_or(0);
    let mut spans = Vec::new();
    let mut in_fence: Option<(u8, usize)> = None;
    let mut line_offset = start;
    for raw_line in text[start..].split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\n', '\r']);
        if update_fence(&mut in_fence, line) {
            line_offset += raw_line.len();
            continue;
        }
        let bytes = line.as_bytes();
        let len = bytes.len();
        let mut i = 0;
        while i < len {
            match bytes[i] {
                b'`' => {
                    let ticks = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                    if let Some(close) = find_ticks(bytes, i + ticks, ticks) {
                        i = close + ticks;
                    } else {
                        i += ticks;
                    }
                }
                b'%' if i + 1 < len && bytes[i + 1] == b'%' => {
                    if let Some(rel) = line[i + 2..].find("%%") {
                        i = i + 2 + rel + 2;
                    } else {
                        i += 2;
                    }
                }
                b'#' => {
                    let at_boundary = is_inline_tag_boundary(line[..i].chars().next_back());
                    if at_boundary && i + 1 < len && bytes[i + 1] != b'#' {
                        let mut end = i + 1;
                        while end < len {
                            let ch = line[end..].chars().next().unwrap();
                            if ch.is_alphanumeric() || matches!(ch, '_' | '-' | '/') {
                                end += ch.len_utf8();
                            } else {
                                break;
                            }
                        }
                        let raw = &line[i + 1..end];
                        let has_alpha = raw.chars().any(|c| c.is_alphabetic() || c == '_');
                        if !raw.is_empty() && has_alpha {
                            spans.push((
                                (line_offset + i)..(line_offset + end),
                                raw.to_ascii_lowercase(),
                            ));
                        }
                        i = end;
                        continue;
                    }
                    i += 1;
                }
                _ => {
                    let ch = line[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
        }
        line_offset += raw_line.len();
    }
    spans
}

/// Extracts all unique inline `#tag` / `#parent/child` names from Markdown text,
/// skipping front matter, fenced code blocks, inline code spans, and `%%...%%`
/// comments.
pub fn inline_tags(text: &str) -> Vec<String> {
    let mut tags = Vec::new();
    for (_, tag) in inline_tag_spans(text) {
        if !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    tags
}

/// Returns the inline tag covering byte `offset` (inclusive of both the `#`
/// and the end of the tag), ignoring front matter, code blocks, inline code,
/// comments, and URL fragments.
pub fn tag_at(text: &str, offset: usize) -> Option<String> {
    inline_tag_spans(text)
        .into_iter()
        .find(|(range, _)| offset >= range.start && offset <= range.end)
        .map(|(_, tag)| tag)
}

/// Extracts all `![[...]]` embeds in `text`, skipping fenced code blocks and
/// inline code spans.
pub fn embeds(text: &str) -> Vec<Embed> {
    let mut out = Vec::new();
    let mut in_fence: Option<(u8, usize)> = None;
    let mut offset = 0;
    for raw_line in text.split_inclusive('\n') {
        let line = raw_line.trim_end_matches('\n').trim_end_matches('\r');
        if update_fence(&mut in_fence, line) {
            offset += raw_line.len();
            continue;
        }
        let bytes = line.as_bytes();
        let len = bytes.len();
        let mut i = 0;
        while i < len {
            if bytes[i] == b'`' {
                let ticks = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                if let Some(close) = find_ticks(bytes, i + ticks, ticks) {
                    i = close + ticks;
                } else {
                    i += ticks;
                }
                continue;
            }
            if i + 2 < len
                && bytes[i] == b'!'
                && bytes[i + 1] == b'['
                && bytes[i + 2] == b'['
                && let Some(rel) = line[i + 3..].find("]]")
            {
                let inner = &line[i + 3..i + 3 + rel];
                if !inner.is_empty() {
                    out.push(parse_embed_inner(inner, offset + i));
                }
                i = i + 3 + rel + 2;
                continue;
            }
            i += 1;
        }
        offset += raw_line.len();
    }
    out
}

/// Extracts all trailing `^block-id` markers in `text`, skipping fenced code
/// blocks.
pub fn block_ids(text: &str) -> Vec<BlockId> {
    let mut out = Vec::new();
    let mut in_fence: Option<(u8, usize)> = None;
    let mut offset = 0;
    for (line_idx, raw_line) in text.split_inclusive('\n').enumerate() {
        let line = raw_line.trim_end_matches('\n').trim_end_matches('\r');
        if update_fence(&mut in_fence, line) {
            offset += raw_line.len();
            continue;
        }
        if let (_, Some(id)) = crate::syntax::split_trailing_block_id(line) {
            let trimmed_end = line.trim_end_matches([' ', '\t']);
            let caret_pos = trimmed_end.len() - id.len() - 1;
            out.push(BlockId {
                id: id.to_owned(),
                line: line_idx + 1,
                offset: offset + caret_pos,
            });
        }
        offset += raw_line.len();
    }
    out
}

fn update_fence(in_fence: &mut Option<(u8, usize)>, line: &str) -> bool {
    crate::syntax::update_fence(in_fence, line)
}

fn find_ticks(bytes: &[u8], from: usize, count: usize) -> Option<usize> {
    crate::syntax::find_closing_ticks(bytes, from, bytes.len(), count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wiki_targets_embeds_images_tags_and_block_ids() {
        assert_eq!(
            parse_wiki_target("Plan#Roadmap"),
            WikiTarget {
                target: "Plan".into(),
                heading: Some("Roadmap".into()),
                block_id: None,
            }
        );
        assert_eq!(
            parse_wiki_target("Plan#^sec-1"),
            WikiTarget {
                target: "Plan".into(),
                heading: None,
                block_id: Some("sec-1".into()),
            }
        );
        assert_eq!(
            parse_embed_line("![[photo.png|320]]"),
            Some(Embed {
                target: "photo.png".into(),
                heading: None,
                block_id: None,
                alias: None,
                width: Some(320),
                offset: 0,
            })
        );
        assert_eq!(
            parse_image_line("![diagram|400](https://example.com/a.png)"),
            Some(ImageRef {
                alt: "diagram".into(),
                url: "https://example.com/a.png".into(),
                width: Some(400),
                height: None,
                offset: 0,
            })
        );
        let doc = "# Note #work/q4\nBody %%#hidden%% `#code` #123 ^blk-1\n![[Other#Intro]]\n";
        assert_eq!(inline_tags(doc), vec!["work/q4"]);
        assert_eq!(
            inline_tags("- タグ：#tutorial #markdown/guide https://example.com/#frag (#Todo)"),
            vec!["tutorial", "markdown/guide", "todo"]
        );
        assert_eq!(embeds(doc).len(), 1);
        assert_eq!(embeds(doc)[0].target, "Other");
        assert_eq!(embeds(doc)[0].heading.as_deref(), Some("Intro"));
        assert_eq!(block_ids(doc).len(), 1);
        assert_eq!(block_ids(doc)[0].id, "blk-1");
    }
}
