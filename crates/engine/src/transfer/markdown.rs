//! The Markdown that import and export rewrite: links and embeds outside
//! code, front matter, and tags written in the text.

/// A link or embed found in Markdown text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link<'a> {
    /// `[[target]]`, `[[target|label]]`, or, as an embed, `![[target]]`.
    Wiki {
        embed: bool,
        target: &'a str,
        label: Option<&'a str>,
    },
    /// `[text](url "title")`, or, as an image, `![text](url)`.
    Markdown {
        image: bool,
        text: &'a str,
        url: &'a str,
        /// What follows the URL inside the parentheses, such as a title.
        rest: &'a str,
    },
}

/// Rewrites the links of Markdown text outside code blocks and code spans.
/// `rewrite` returns the replacement of a whole link, or `None` to keep it.
pub fn rewrite_links(text: &str, mut rewrite: impl FnMut(Link<'_>) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<(char, usize)> = None;
    for line in text.split_inclusive('\n') {
        if let Some(marker) = fence_marker(line) {
            match fence {
                None => fence = Some(marker),
                Some((character, length)) if marker.0 == character && marker.1 >= length => {
                    fence = None;
                }
                Some(_) => {}
            }
            out.push_str(line);
            continue;
        }
        if fence.is_some() {
            out.push_str(line);
            continue;
        }
        rewrite_line(line, &mut out, &mut rewrite);
    }
    out
}

/// The character and length of a code fence that a line opens or closes.
fn fence_marker(line: &str) -> Option<(char, usize)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let character = rest.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let length = rest.chars().take_while(|c| *c == character).count();
    (length >= 3).then_some((character, length))
}

fn rewrite_line(
    line: &str,
    out: &mut String,
    rewrite: &mut impl FnMut(Link<'_>) -> Option<String>,
) {
    let bytes = line.as_bytes();
    let mut index = 0;
    let mut copied = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'`' => {
                // A code span runs to the next run of as many backticks.
                let run = bytes[index..].iter().take_while(|b| **b == b'`').count();
                let fence = &line[index..index + run];
                match line[index + run..].find(fence) {
                    Some(end) => index += run + end + run,
                    None => index += run,
                }
            }
            b'!' | b'[' => {
                let start = index;
                let image = bytes[index] == b'!';
                let open = if image { index + 1 } else { index };
                if bytes.get(open) != Some(&b'[') {
                    index += 1;
                    continue;
                }
                match parse_link(line, open, image) {
                    Some((link, end)) => {
                        if let Some(replacement) = rewrite(link) {
                            out.push_str(&line[copied..start]);
                            out.push_str(&replacement);
                            copied = end;
                        }
                        index = end;
                    }
                    None => index = open + 1,
                }
            }
            _ => index += 1,
        }
    }
    out.push_str(&line[copied.min(line.len())..]);
}

/// Parses a link whose `[` is at `open`; returns it and the end of it.
fn parse_link(line: &str, open: usize, embed: bool) -> Option<(Link<'_>, usize)> {
    let rest = &line[open..];
    if let Some(inner) = rest.strip_prefix("[[") {
        let end = inner.find("]]")?;
        let body = &inner[..end];
        if body.is_empty() || body.contains('\n') {
            return None;
        }
        let (target, label) = match body.split_once('|') {
            Some((target, label)) => (target, Some(label)),
            None => (body, None),
        };
        return Some((
            Link::Wiki {
                embed,
                target: target.trim(),
                label,
            },
            open + 2 + end + 2,
        ));
    }
    // The text runs to its matching bracket.
    let bytes = line.as_bytes();
    let mut depth = 0usize;
    let mut index = open;
    let close = loop {
        match bytes.get(index)? {
            b'\\' => index += 1,
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    break index;
                }
            }
            b'\n' => return None,
            _ => {}
        }
        index += 1;
    };
    if bytes.get(close + 1) != Some(&b'(') {
        return None;
    }
    let text = &line[open + 1..close];
    let start = close + 2;
    let (url, after_url) = if bytes.get(start) == Some(&b'<') {
        let end = line[start + 1..].find('>')? + start + 1;
        (&line[start + 1..end], end + 1)
    } else {
        let mut parens = 0usize;
        let mut end = start;
        while let Some(byte) = bytes.get(end) {
            match byte {
                b'(' => parens += 1,
                b')' if parens == 0 => break,
                b')' => parens -= 1,
                b' ' | b'\t' | b'\n' => break,
                _ => {}
            }
            end += 1;
        }
        (&line[start..end], end)
    };
    let close_paren = line[after_url..].find(')')? + after_url;
    let rest = &line[after_url..close_paren];
    if rest.contains('\n') {
        return None;
    }
    Some((
        Link::Markdown {
            image: embed,
            text,
            url,
            rest,
        },
        close_paren + 1,
    ))
}

/// Splits leading YAML front matter, between `---` lines, from the text.
pub fn split_front_matter(text: &str) -> (Option<&str>, &str) {
    let Some(after) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return (None, text);
    };
    let mut offset = 0;
    for line in after.split_inclusive('\n') {
        let trimmed = line.trim_end();
        if trimmed == "---" || trimmed == "..." {
            return (Some(&after[..offset]), &after[offset + line.len()..]);
        }
        offset += line.len();
    }
    (None, text)
}

/// Takes the tags out of YAML front matter: `tags:` (or `tag:`) as a list,
/// as `[a, b]`, or as text separated by commas or spaces. Returns the tags
/// and the front matter without them.
pub fn take_front_matter_tags(front: &str) -> (Vec<String>, String) {
    let mut tags = Vec::new();
    let mut kept = String::new();
    let mut in_tags = false;
    for line in front.split_inclusive('\n') {
        let trimmed = line.trim();
        if in_tags {
            if let Some(item) = trimmed.strip_prefix('-') {
                push_tags(item, &mut tags);
                continue;
            }
            if line.starts_with([' ', '\t']) && trimmed.is_empty() {
                continue;
            }
            in_tags = false;
        }
        let key = trimmed
            .strip_prefix("tags:")
            .or_else(|| trimmed.strip_prefix("tag:"));
        match key {
            Some(value) if !line.starts_with([' ', '\t']) => {
                let value = value.trim();
                if value.is_empty() {
                    in_tags = true;
                } else {
                    let value = value
                        .strip_prefix('[')
                        .and_then(|value| value.strip_suffix(']'))
                        .unwrap_or(value);
                    for item in value.split(',') {
                        push_tags(item, &mut tags);
                    }
                }
            }
            _ => kept.push_str(line),
        }
    }
    (tags, kept)
}

/// Extracts `aliases:` (or `alias:`) from YAML front matter as a list,
/// `[a, b]`, or a single value, without removing them from the front matter.
pub fn front_matter_aliases(front: &str) -> Vec<String> {
    let mut aliases = Vec::new();
    let mut in_aliases = false;
    for line in front.split_inclusive('\n') {
        let trimmed = line.trim();
        if in_aliases {
            if let Some(item) = trimmed.strip_prefix('-') {
                push_alias(item, &mut aliases);
                continue;
            }
            if line.starts_with([' ', '\t']) && trimmed.is_empty() {
                continue;
            }
            in_aliases = false;
        }
        let key = trimmed
            .strip_prefix("aliases:")
            .or_else(|| trimmed.strip_prefix("alias:"));
        if let Some(value) = key
            && !line.starts_with([' ', '\t'])
        {
            let value = value.trim();
            if value.is_empty() {
                in_aliases = true;
            } else if let Some(inner) = value.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
                for item in inner.split(',') {
                    push_alias(item, &mut aliases);
                }
            } else {
                push_alias(value, &mut aliases);
            }
        }
    }
    aliases
}

fn push_alias(item: &str, aliases: &mut Vec<String>) {
    let alias = item.trim().trim_matches(['"', '\'']).trim();
    if !alias.is_empty() && !aliases.iter().any(|existing| existing == alias) {
        aliases.push(alias.to_owned());
    }
}

fn push_tags(item: &str, tags: &mut Vec<String>) {
    for word in item.split_whitespace() {
        let tag = normalize_tag(word.trim_matches(['"', '\'', ',']));
        if let Some(tag) = tag
            && !tags.contains(&tag)
        {
            tags.push(tag);
        }
    }
}

/// A tag as stored: without `#`, if it is a valid tag.
pub fn normalize_tag(word: &str) -> Option<String> {
    let tag = word.trim().trim_start_matches('#');
    let valid = !tag.is_empty()
        && tag.chars().count() <= 100
        && tag
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '/'))
        && !tag.chars().all(|c| c.is_ascii_digit());
    valid.then(|| tag.to_owned())
}

/// The tags written in the text as `#tag`, outside code.
pub fn inline_tags(text: &str) -> Vec<String> {
    let mut tags = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    for line in text.split_inclusive('\n') {
        if let Some(marker) = fence_marker(line) {
            fence = match fence {
                None => Some(marker),
                Some((character, length)) if marker.0 == character && marker.1 >= length => None,
                other => other,
            };
            continue;
        }
        if fence.is_some() {
            continue;
        }
        let mut in_code = false;
        let mut previous = ' ';
        for (index, character) in line.char_indices() {
            if character == '`' {
                in_code = !in_code;
            } else if character == '#' && !in_code && previous.is_whitespace() {
                let rest = &line[index + 1..];
                let end = rest
                    .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '/')))
                    .unwrap_or(rest.len());
                if let Some(tag) = normalize_tag(&rest[..end])
                    && !tags.contains(&tag)
                {
                    tags.push(tag);
                }
            }
            previous = character;
        }
    }
    tags
}

/// Decodes `%XX` escapes in a link's URL.
pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(value) = text
                .get(index + 1..index + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(value);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
}

/// Escapes what a relative link's path cannot hold as it is.
pub fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for character in path.chars() {
        match character {
            ' ' => out.push_str("%20"),
            '%' => out.push_str("%25"),
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            '#' => out.push_str("%23"),
            '?' => out.push_str("%3F"),
            character => out.push(character),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<String> {
        let mut found = Vec::new();
        rewrite_links(text, |link| {
            found.push(format!("{link:?}"));
            None
        });
        found
    }

    #[test]
    fn finds_links_outside_code() {
        let text = "See [[Plan|the plan]] and ![[logo.png]].\n\
                    `[[not a link]]` [a](b.md \"t\") ![x](<img one.png>)\n\
                    ```\n[[inside]]\n```\n";
        let found = kinds(text);
        assert_eq!(found.len(), 4, "{found:?}");
        assert!(found[0].contains("target: \"Plan\"") && found[0].contains("Some(\"the plan\")"));
        assert!(found[1].contains("embed: true"));
        assert!(found[2].contains("url: \"b.md\"") && found[2].contains("rest: \" \\\"t\\\"\""));
        assert!(found[3].contains("url: \"img one.png\""));
        let replaced = rewrite_links("a [[B]] c", |_| Some("[B](document:x)".into()));
        assert_eq!(replaced, "a [B](document:x) c");
    }

    #[test]
    fn reads_front_matter_and_tags() {
        let text =
            "---\ntitle: Plan\ntags:\n  - work\n  - \"#q3\"\n---\nBody #idea and `#code` #123\n";
        let (front, body) = split_front_matter(text);
        let (tags, kept) = take_front_matter_tags(front.unwrap());
        assert_eq!(tags, ["work", "q3"]);
        assert_eq!(kept, "title: Plan\n");
        assert_eq!(body, "Body #idea and `#code` #123\n");
        assert_eq!(inline_tags(body), ["idea"]);
        let (tags, kept) = take_front_matter_tags("tags: [a, b/c]\n");
        assert_eq!((tags, kept.as_str()), (vec!["a".into(), "b/c".into()], ""));
        assert_eq!(split_front_matter("no front matter").0, None);
        assert_eq!(percent_decode("a%20b%2"), "a b%2");
        assert_eq!(percent_encode_path("a b(1).png"), "a%20b%281%29.png");
    }
}
