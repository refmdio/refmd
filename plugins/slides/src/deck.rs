//! Marp-compatible Markdown slide deck parser.
//!
//! Splits a Markdown document on horizontal rules (`---`) outside fenced code
//! blocks and HTML comments, extracts Marp front-matter options (`theme`,
//! `paginate`, `header`, `footer`, `size`, `class`), handles per-slide
//! directives (`<!-- _class: lead -->`, `<!-- _paginate: false -->`, etc.),
//! and collects remaining HTML comments as presenter notes.

/// Parsed Marp-compatible presentation deck.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deck {
    pub theme: String,
    pub size: String,
    pub paginate: bool,
    pub header: String,
    pub footer: String,
    pub slides: Vec<Slide>,
}

/// A single slide within a [`Deck`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slide {
    /// 1-based slide number.
    pub number: usize,
    /// Byte offset range in the original document for cursor-following.
    pub start: usize,
    pub end: usize,
    /// Cleaned Markdown body (without directives or presenter notes).
    pub body: String,
    /// Short title or first-line summary for the overview grid.
    pub summary: String,
    /// Presenter notes collected from HTML comments in this slide.
    pub notes: String,
    /// Effective header text for this slide.
    pub header: String,
    /// Effective footer text for this slide.
    pub footer: String,
    /// Whether the page number is shown on this slide.
    pub paginate: bool,
    /// Effective slide classes (e.g. `lead`, `invert`).
    pub classes: Vec<String>,
}

#[derive(Clone, Debug, Default)]
struct Directives {
    theme: String,
    size: String,
    paginate: bool,
    header: String,
    footer: String,
    classes: Vec<String>,
}

/// Parses `source` into a [`Deck`].
pub fn parse(source: &str) -> Deck {
    let mut global = Directives {
        theme: "default".to_owned(),
        size: "16:9".to_owned(),
        paginate: true,
        header: String::new(),
        footer: String::new(),
        classes: Vec::new(),
    };

    let (body_start, front_matter) = split_front_matter(source);
    if let Some(fm) = front_matter {
        apply_front_matter(fm, &mut global);
    }

    let raw_slides = split_slides(source, body_start);
    let mut slides = Vec::with_capacity(raw_slides.len().max(1));

    for (idx, (start, end)) in raw_slides.into_iter().enumerate() {
        let raw = &source[start..end];
        let mut local = global.clone();
        let mut body_lines = Vec::new();
        let mut notes = Vec::new();

        extract_comments_and_directives(
            raw,
            &mut global,
            &mut local,
            &mut body_lines,
            &mut notes,
        );

        let body = body_lines.join("\n").trim().to_owned();
        let summary = summarize_slide(&body, idx + 1);

        slides.push(Slide {
            number: idx + 1,
            start,
            end,
            body,
            summary,
            notes: notes.join("\n\n"),
            header: local.header,
            footer: local.footer,
            paginate: local.paginate,
            classes: local.classes,
        });
    }

    if slides.is_empty() {
        slides.push(Slide {
            number: 1,
            start: body_start,
            end: source.len(),
            body: String::new(),
            summary: "Slide 1".to_owned(),
            notes: String::new(),
            header: global.header.clone(),
            footer: global.footer.clone(),
            paginate: global.paginate,
            classes: global.classes.clone(),
        });
    }

    Deck {
        theme: normalize_theme(&global.theme),
        size: normalize_size(&global.size),
        paginate: global.paginate,
        header: global.header,
        footer: global.footer,
        slides,
    }
}

/// Returns the 0-based index of the slide containing byte offset `cursor`.
pub fn slide_for_offset(deck: &Deck, cursor: usize) -> usize {
    for (idx, slide) in deck.slides.iter().enumerate() {
        if cursor >= slide.start && cursor <= slide.end {
            return idx;
        }
    }
    if cursor < deck.slides.first().map_or(0, |s| s.start) {
        0
    } else {
        deck.slides.len().saturating_sub(1)
    }
}

fn split_front_matter(source: &str) -> (usize, Option<&str>) {
    let bytes = source.as_bytes();
    let Some(first_line_end) = source.find('\n') else {
        return (0, None);
    };
    let first_line = source[..first_line_end].trim_end_matches('\r');
    if first_line != "---" {
        return (0, None);
    }

    let mut offset = first_line_end + 1;
    while offset <= bytes.len() {
        let rest = &source[offset..];
        let next_nl = rest.find('\n');
        let line_len = next_nl.unwrap_or(rest.len());
        let line = rest[..line_len].trim_end_matches('\r');
        let line_end = offset + line_len + usize::from(next_nl.is_some());
        if line == "---" || line == "..." {
            return (line_end, Some(&source[first_line_end + 1..offset]));
        }
        if next_nl.is_none() {
            break;
        }
        offset = line_end;
    }

    (0, None)
}

fn apply_front_matter(fm: &str, directives: &mut Directives) {
    for line in fm.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((key, val)) = trimmed.split_once(':') {
            apply_directive(key.trim(), unquote(val.trim()), directives);
        }
    }
}

fn apply_directive(key: &str, val: &str, directives: &mut Directives) {
    match key {
        "theme" => directives.theme = normalize_theme(val),
        "size" => directives.size = normalize_size(val),
        "paginate" => {
            if let Some(b) = parse_bool(val) {
                directives.paginate = b;
            }
        }
        "header" => directives.header = val.to_owned(),
        "footer" => directives.footer = val.to_owned(),
        "class" => {
            directives.classes = val
                .split_whitespace()
                .map(str::to_ascii_lowercase)
                .collect();
        }
        _ => {}
    }
}

fn split_slides(source: &str, body_start: usize) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut slide_start = body_start;
    let mut offset = body_start;
    let mut in_fence: Option<char> = None;
    let mut in_comment = false;

    while offset <= source.len() {
        let rest = &source[offset..];
        let next_nl = rest.find('\n');
        let line_len = next_nl.unwrap_or(rest.len());
        let line = rest[..line_len].trim_end_matches('\r');
        let trimmed = line.trim();
        let line_end = offset + line_len + usize::from(next_nl.is_some());

        if let Some(fence_ch) = in_fence {
            if trimmed.starts_with(fence_ch)
                && trimmed.chars().take_while(|&c| c == fence_ch).count() >= 3
            {
                in_fence = None;
            }
        } else if in_comment {
            if line.contains("-->") {
                in_comment = false;
            }
        } else {
            if trimmed.starts_with("```") {
                in_fence = Some('`');
            } else if trimmed.starts_with("~~~") {
                in_fence = Some('~');
            } else if line.contains("<!--") && !line.contains("-->") {
                in_comment = true;
            } else if is_slide_separator(trimmed) {
                ranges.push((slide_start, offset));
                slide_start = line_end;
            }
        }

        if next_nl.is_none() {
            break;
        }
        offset = line_end;
    }

    if slide_start <= source.len() {
        ranges.push((slide_start, source.len()));
    }
    ranges
}

fn is_slide_separator(trimmed: &str) -> bool {
    trimmed.len() >= 3 && trimmed.bytes().all(|b| b == b'-')
}

fn extract_comments_and_directives(
    raw: &str,
    global: &mut Directives,
    local: &mut Directives,
    body_lines: &mut Vec<String>,
    notes: &mut Vec<String>,
) {
    let mut rest = raw;
    let mut cleaned = String::with_capacity(raw.len());

    while let Some(open) = rest.find("<!--") {
        cleaned.push_str(&rest[..open]);
        let after_open = &rest[open + 4..];
        if let Some(close) = after_open.find("-->") {
            let comment = after_open[..close].trim();
            if !try_parse_directives(comment, global, local) && !comment.is_empty() {
                notes.push(comment.to_owned());
            }
            rest = &after_open[close + 3..];
        } else {
            cleaned.push_str(&rest[open..]);
            rest = "";
            break;
        }
    }
    cleaned.push_str(rest);

    for line in cleaned.lines() {
        body_lines.push(line.to_owned());
    }
}

fn try_parse_directives(comment: &str, global: &mut Directives, local: &mut Directives) -> bool {
    let mut found = false;
    let mut all_directives = true;

    for line in comment.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((raw_key, raw_val)) = trimmed.split_once(':') else {
            all_directives = false;
            break;
        };
        let key = raw_key.trim();
        let (is_scoped, base_key) = match key.strip_prefix('_') {
            Some(stripped) => (true, stripped),
            None => (false, key),
        };
        if !matches!(
            base_key,
            "theme" | "size" | "paginate" | "header" | "footer" | "class" | "backgroundColor" | "color"
        ) {
            all_directives = false;
            break;
        }
        found = true;
        let val = unquote(raw_val.trim());
        apply_directive(base_key, val, local);
        if !is_scoped {
            apply_directive(base_key, val, global);
        }
    }

    found && all_directives
}

fn summarize_slide(body: &str, number: usize) -> String {
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let clean = trimmed
            .trim_start_matches('#')
            .trim_start_matches(['-', '*', '>', ' '])
            .trim();
        if !clean.is_empty() {
            return clean.chars().take(48).collect();
        }
    }
    format!("Slide {number}")
}

fn normalize_theme(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "gaia" => "gaia".to_owned(),
        "uncover" => "uncover".to_owned(),
        "dark" => "dark".to_owned(),
        _ => "default".to_owned(),
    }
}

fn normalize_size(raw: &str) -> String {
    match raw.trim() {
        "4:3" => "4:3".to_owned(),
        _ => "16:9".to_owned(),
    }
}

fn parse_bool(val: &str) -> Option<bool> {
    match val.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

fn unquote(val: &str) -> &str {
    val.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_marp_deck_with_directives_and_notes() {
        let md = "\
---
marp: true
theme: gaia
paginate: true
footer: RefMD Deck
---

<!-- _class: lead -->
# Welcome to RefMD

Subtitle line

<!-- Speaker note: smile and say hello -->

---

## Code Slide

```yaml
---
not_a_separator: true
---
```

---
<!-- _paginate: false -->
## Final Slide
";

        let deck = parse(md);
        assert_eq!(deck.theme, "gaia");
        assert_eq!(deck.footer, "RefMD Deck");
        assert_eq!(deck.slides.len(), 3);

        assert_eq!(deck.slides[0].number, 1);
        assert!(deck.slides[0].classes.contains(&"lead".to_owned()));
        assert_eq!(deck.slides[0].notes, "Speaker note: smile and say hello");
        assert_eq!(deck.slides[0].summary, "Welcome to RefMD");
        assert!(deck.slides[0].paginate);

        assert_eq!(deck.slides[1].summary, "Code Slide");
        assert!(deck.slides[1].body.contains("not_a_separator: true"));
        assert!(deck.slides[1].classes.is_empty());

        assert_eq!(deck.slides[2].summary, "Final Slide");
        assert!(!deck.slides[2].paginate);
    }

    #[test]
    fn cursor_offset_maps_to_active_slide() {
        let md = "---\nmarp: true\n---\n\n# One\n\n---\n\n# Two\n\n---\n\n# Three\n";
        let deck = parse(md);
        assert_eq!(deck.slides.len(), 3);
        let pos_two = md.find("# Two").unwrap();
        let pos_three = md.find("# Three").unwrap();
        assert_eq!(slide_for_offset(&deck, 0), 0);
        assert_eq!(slide_for_offset(&deck, pos_two), 1);
        assert_eq!(slide_for_offset(&deck, pos_three), 2);
    }
}
