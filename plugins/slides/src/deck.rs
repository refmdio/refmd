//! Markdown slide deck parser.
//!
//! Splits a Markdown document on horizontal rules (`---`) outside fenced code
//! blocks and HTML comments, extracts front-matter options (`theme`,
//! `paginate`, `header`, `footer`, `size`, `class`), handles per-slide
//! directives (`<!-- _class: lead -->`, `<!-- _paginate: false -->`, etc.),
//! and collects remaining HTML comments as presenter notes.

/// Parsed presentation deck.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deck {
    pub theme: Option<String>,
    pub size: Option<String>,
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
    /// Explicit paginate directive (`None` = inherit plugin default setting).
    pub paginate: Option<bool>,
    /// Effective slide classes (e.g. `lead`, `invert`).
    pub classes: Vec<String>,
    /// Optional Marp background image (`![bg](url)` / `![bg left](url)` / `![bg right](url)`).
    pub bg_image: Option<String>,
    /// Background placement: `"cover"`, `"left"`, `"right"`, or `"contain"`.
    pub bg_position: String,
}

#[derive(Clone, Debug, Default)]
struct Directives {
    theme: Option<String>,
    size: Option<String>,
    paginate: Option<bool>,
    header: String,
    footer: String,
    classes: Vec<String>,
}

/// Parses `source` into a [`Deck`].
pub fn parse(source: &str) -> Deck {
    let mut global = Directives::default();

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

        extract_comments_and_directives(raw, &mut global, &mut local, &mut body_lines, &mut notes);

        let (body_lines, bg_image, bg_position) = extract_bg_directives(body_lines);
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
            bg_image,
            bg_position,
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
            bg_image: None,
            bg_position: "cover".to_owned(),
        });
    }

    Deck {
        theme: global.theme.as_deref().map(normalize_theme),
        size: global.size.as_deref().map(normalize_size),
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
    let split = refmd_plugin_sdk::split_frontmatter(source);
    if split.frontmatter.is_some() {
        (split.body_offset, split.frontmatter)
    } else {
        (0, None)
    }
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
        "theme" => directives.theme = Some(normalize_theme(val)),
        "size" => directives.size = Some(normalize_size(val)),
        "paginate" => {
            if let Some(b) = parse_bool(val) {
                directives.paginate = Some(b);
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
    let mut in_fence: Option<char> = None;
    let mut in_comment = false;
    let mut comment_buf = String::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(fence_ch) = in_fence {
            if trimmed.starts_with(fence_ch)
                && trimmed.chars().take_while(|&c| c == fence_ch).count() >= 3
            {
                in_fence = None;
            }
            body_lines.push(line.to_owned());
            continue;
        }
        if !in_comment && (trimmed.starts_with("```") || trimmed.starts_with("~~~")) {
            in_fence = Some(trimmed.chars().next().unwrap_or('`'));
            body_lines.push(line.to_owned());
            continue;
        }

        let mut rest = line;
        let mut out_line = String::with_capacity(line.len());
        let mut stripped_any = false;

        loop {
            if in_comment {
                if let Some(close) = rest.find("-->") {
                    if !comment_buf.is_empty() {
                        comment_buf.push('\n');
                    }
                    comment_buf.push_str(&rest[..close]);
                    let comment = comment_buf.trim();
                    if !try_parse_directives(comment, global, local) && !comment.is_empty() {
                        notes.push(comment.to_owned());
                    }
                    comment_buf.clear();
                    in_comment = false;
                    stripped_any = true;
                    rest = &rest[close + 3..];
                } else {
                    if !comment_buf.is_empty() {
                        comment_buf.push('\n');
                    }
                    comment_buf.push_str(rest);
                    stripped_any = true;
                    break;
                }
            } else if let Some(open) = rest.find("<!--") {
                out_line.push_str(&rest[..open]);
                rest = &rest[open + 4..];
                in_comment = true;
                stripped_any = true;
            } else {
                out_line.push_str(rest);
                break;
            }
        }

        if !stripped_any || !out_line.trim().is_empty() {
            body_lines.push(out_line);
        }
    }
}

/// Extracts Marp background image syntax `![bg ...](url)` from non-fenced
/// lines of a slide, returning remaining lines plus `(bg_image, bg_position)`.
fn extract_bg_directives(lines: Vec<String>) -> (Vec<String>, Option<String>, String) {
    let mut out = Vec::with_capacity(lines.len());
    let mut bg_image = None;
    let mut bg_position = "cover".to_owned();
    let mut in_fence: Option<char> = None;

    for line in lines {
        let trimmed = line.trim();
        if let Some(fence_ch) = in_fence {
            if trimmed.starts_with(fence_ch)
                && trimmed.chars().take_while(|&c| c == fence_ch).count() >= 3
            {
                in_fence = None;
            }
            out.push(line);
            continue;
        }
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = Some(trimmed.chars().next().unwrap_or('`'));
            out.push(line);
            continue;
        }
        if let Some((pos, url)) = parse_marp_bg_line(trimmed) {
            bg_image = Some(url);
            bg_position = pos;
            continue;
        }
        out.push(line);
    }
    (out, bg_image, bg_position)
}

fn parse_marp_bg_line(trimmed: &str) -> Option<(String, String)> {
    let rest = trimmed.strip_prefix("![")?;
    let (alt, url_part) = rest.split_once("](")?;
    let url = url_part.strip_suffix(')')?.trim();
    if url.is_empty() {
        return None;
    }
    let tokens: Vec<&str> = alt.split_whitespace().collect();
    if !tokens.first().is_some_and(|t| t.eq_ignore_ascii_case("bg")) {
        return None;
    }
    let mut position = "cover";
    for token in &tokens[1..] {
        match token.to_ascii_lowercase().as_str() {
            "left" => position = "left",
            "right" => position = "right",
            "contain" | "fit" => position = "contain",
            _ => {}
        }
    }
    Some((position.to_owned(), url.to_owned()))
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
            "theme" | "size" | "paginate" | "header" | "footer" | "class"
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
    fn parses_deck_with_directives_and_notes() {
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
        assert_eq!(deck.theme.as_deref(), Some("gaia"));
        assert_eq!(deck.slides.len(), 3);
        assert_eq!(deck.slides[0].footer, "RefMD Deck");

        assert_eq!(deck.slides[0].number, 1);
        assert!(deck.slides[0].classes.contains(&"lead".to_owned()));
        assert_eq!(deck.slides[0].notes, "Speaker note: smile and say hello");
        assert_eq!(deck.slides[0].summary, "Welcome to RefMD");
        assert_eq!(deck.slides[0].paginate, Some(true));

        assert_eq!(deck.slides[1].summary, "Code Slide");
        assert!(deck.slides[1].body.contains("not_a_separator: true"));
        assert!(deck.slides[1].classes.is_empty());

        assert_eq!(deck.slides[2].summary, "Final Slide");
        assert_eq!(deck.slides[2].paginate, Some(false));
    }

    #[test]
    fn preserves_html_comments_inside_code_blocks_and_parses_bg_images() {
        let md = "\
---
slides: true
theme: default
paginate: false
---

![bg right](https://example.com/hero.png)

# HTML Example

```html
<!-- keep me in code -->
<div>hello</div>
```
";
        let deck = parse(md);
        assert_eq!(deck.theme.as_deref(), Some("default"));
        assert_eq!(deck.slides.len(), 1);
        assert_eq!(deck.slides[0].paginate, Some(false));
        assert_eq!(
            deck.slides[0].bg_image.as_deref(),
            Some("https://example.com/hero.png")
        );
        assert_eq!(deck.slides[0].bg_position, "right");
        assert!(deck.slides[0].body.contains("<!-- keep me in code -->"));
        assert!(deck.slides[0].notes.is_empty());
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
