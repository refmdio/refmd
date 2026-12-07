//! Splits Markdown text into the blocks that rendered editing shows one by
//! one: headings, paragraphs, lists, block quotes, tables, fenced code, and
//! thematic breaks, each with its byte range in the text.

use std::ops::Range;

/// What a block is, as far as rendered editing distinguishes them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlockKind {
    Heading,
    Paragraph,
    List,
    Quote,
    Table,
    /// Fenced code, with the language of its info string.
    Code {
        language: String,
    },
    Rule,
    /// The YAML front matter at the start of the text, shown as the
    /// document's properties.
    FrontMatter,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// The bytes of the block in the text, without the blank lines around it.
    pub range: Range<usize>,
    pub kind: BlockKind,
}

struct Line<'a> {
    start: usize,
    /// The end of the line's text, before its line break.
    end: usize,
    text: &'a str,
}

fn lines(text: &str) -> Vec<Line<'_>> {
    let mut lines = Vec::new();
    let mut start = 0;
    for piece in text.split_inclusive('\n') {
        let body = piece.trim_end_matches('\n').trim_end_matches('\r');
        lines.push(Line {
            start,
            end: start + body.len(),
            text: body,
        });
        start += piece.len();
    }
    lines
}

fn indent(text: &str) -> usize {
    text.len() - text.trim_start_matches(' ').len()
}

fn fence(text: &str) -> Option<(char, usize, &str)> {
    let trimmed = text.trim_start();
    if indent(text) > 3 {
        return None;
    }
    let marker = trimmed.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|c| *c == marker).count();
    (count >= 3).then(|| (marker, count, trimmed[count..].trim()))
}

fn is_heading(text: &str) -> bool {
    let trimmed = text.trim_start();
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    indent(text) <= 3
        && (1..=6).contains(&hashes)
        && trimmed[hashes..]
            .chars()
            .next()
            .is_none_or(|c| c == ' ' || c == '\t')
}

fn is_rule(text: &str) -> bool {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    indent(text) <= 3
        && compact.len() >= 3
        && ['-', '*', '_']
            .iter()
            .any(|marker| compact.chars().all(|c| c == *marker))
}

fn is_list_item(text: &str) -> bool {
    let trimmed = text.trim_start();
    if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))
    {
        let _ = rest;
        return true;
    }
    if matches!(trimmed, "-" | "*" | "+") {
        return true;
    }
    let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
    (1..=9).contains(&digits)
        && trimmed[digits..]
            .strip_prefix('.')
            .or_else(|| trimmed[digits..].strip_prefix(')'))
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

fn is_quote(text: &str) -> bool {
    indent(text) <= 3 && text.trim_start().starts_with('>')
}

fn is_table_delimiter(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.contains('-')
        && trimmed.contains('|')
        && trimmed
            .chars()
            .all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
}

/// The blocks of `text`, in order.
pub fn split(text: &str) -> Vec<Block> {
    let lines = lines(text);
    let mut blocks = Vec::new();
    let mut index = 0;
    if let Some(end) = super::properties::end(text)
        && let Some(last) = lines.iter().rposition(|line| line.start < end)
    {
        blocks.push(Block {
            range: 0..lines[last].end,
            kind: BlockKind::FrontMatter,
        });
        index = last + 1;
    }
    while index < lines.len() {
        let line = &lines[index];
        if line.text.trim().is_empty() {
            index += 1;
            continue;
        }
        let first = index;
        let kind;
        if let Some((marker, count, info)) = fence(line.text) {
            kind = BlockKind::Code {
                language: info.split_whitespace().next().unwrap_or("").to_owned(),
            };
            index += 1;
            while index < lines.len() {
                let closing = fence(lines[index].text)
                    .is_some_and(|(m, c, rest)| m == marker && c >= count && rest.is_empty());
                index += 1;
                if closing {
                    break;
                }
            }
        } else if is_heading(line.text) {
            kind = BlockKind::Heading;
            index += 1;
        } else if is_rule(line.text) && !is_list_item(line.text) {
            kind = BlockKind::Rule;
            index += 1;
        } else if is_quote(line.text) {
            kind = BlockKind::Quote;
            index += 1;
            while index < lines.len() && !lines[index].text.trim().is_empty() {
                index += 1;
            }
        } else if is_list_item(line.text) {
            kind = BlockKind::List;
            index += 1;
            // Items, their continuation lines, and blank lines between items
            // or before indented content belong to the list.
            while index < lines.len() {
                let text = lines[index].text;
                if !text.trim().is_empty() {
                    if fence(text).is_some() && indent(text) == 0 || is_heading(text) {
                        break;
                    }
                    index += 1;
                    continue;
                }
                let next = lines[index..]
                    .iter()
                    .position(|line| !line.text.trim().is_empty())
                    .map(|offset| &lines[index + offset]);
                match next {
                    Some(next) if is_list_item(next.text) || indent(next.text) >= 2 => index += 1,
                    _ => break,
                }
            }
        } else if index + 1 < lines.len()
            && line.text.contains('|')
            && is_table_delimiter(lines[index + 1].text)
        {
            kind = BlockKind::Table;
            index += 2;
            while index < lines.len()
                && !lines[index].text.trim().is_empty()
                && lines[index].text.contains('|')
            {
                index += 1;
            }
        } else {
            kind = BlockKind::Paragraph;
            index += 1;
            while index < lines.len() {
                let text = lines[index].text;
                if text.trim().is_empty()
                    || fence(text).is_some()
                    || is_heading(text)
                    || is_quote(text)
                    || (is_list_item(text) && indent(text) < 4)
                {
                    break;
                }
                index += 1;
            }
        }
        let mut last = index - 1;
        while last > first && lines[last].text.trim().is_empty() {
            last -= 1;
        }
        blocks.push(Block {
            range: lines[first].start..lines[last].end,
            kind,
        });
    }
    blocks
}

/// The index of the block that holds `offset`, or of the block before it
/// when `offset` lies between blocks.
pub fn block_at(blocks: &[Block], offset: usize) -> Option<usize> {
    if blocks.is_empty() {
        return None;
    }
    let index = blocks.partition_point(|block| block.range.start <= offset);
    Some(index.saturating_sub(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<(BlockKind, &str)> {
        split(text)
            .into_iter()
            .map(|block| {
                let source = &text[block.range.clone()];
                (block.kind, source)
            })
            .collect()
    }

    #[test]
    fn splits_common_markdown() {
        let text = "# Title\nIntro line one\nline two\n\n- one\n- [ ] two\n\n  more of two\n- three\n\n> quoted\n> still\n\n| a | b |\n|---|:-:|\n| 1 | 2 |\n\n```mermaid\ngraph TD\n\nA-->B\n```\n\n---\nLast";
        let found = kinds(text);
        assert_eq!(
            found,
            vec![
                (BlockKind::Heading, "# Title"),
                (BlockKind::Paragraph, "Intro line one\nline two"),
                (
                    BlockKind::List,
                    "- one\n- [ ] two\n\n  more of two\n- three"
                ),
                (BlockKind::Quote, "> quoted\n> still"),
                (BlockKind::Table, "| a | b |\n|---|:-:|\n| 1 | 2 |"),
                (
                    BlockKind::Code {
                        language: "mermaid".into()
                    },
                    "```mermaid\ngraph TD\n\nA-->B\n```"
                ),
                (BlockKind::Rule, "---"),
                (BlockKind::Paragraph, "Last"),
            ]
        );
    }

    #[test]
    fn unclosed_fences_run_to_the_end_and_crlf_is_kept_out() {
        assert_eq!(
            kinds("text\r\n\r\n~~~math\r\nx^2"),
            vec![
                (BlockKind::Paragraph, "text"),
                (
                    BlockKind::Code {
                        language: "math".into()
                    },
                    "~~~math\r\nx^2"
                ),
            ]
        );
        assert!(split("").is_empty());
        assert!(split("\n\n  \n").is_empty());
    }

    #[test]
    fn finds_the_block_of_an_offset() {
        let text = "one\n\ntwo\n\nthree";
        let blocks = split(text);
        assert_eq!(block_at(&blocks, 0), Some(0));
        assert_eq!(block_at(&blocks, 4), Some(0));
        assert_eq!(block_at(&blocks, 5), Some(1));
        assert_eq!(block_at(&blocks, text.len()), Some(2));
        assert_eq!(block_at(&[], 3), None);
    }
}
