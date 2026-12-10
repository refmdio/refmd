//! Markdown shared by the clients and the server: rendering GitHub Flavored
//! Markdown through Comrak, without raw HTML, for the server; and reading
//! front matter, headings, and tasks, and the types of attached files,
//! which the clients and the engine share without Comrak.

pub mod front_matter;
pub mod media;
pub mod outline;
pub mod references;

#[cfg(feature = "html")]
use comrak::{
    Options,
    adapters::{SyntaxHighlightMeta, SyntaxHighlighterAdapter},
    markdown_to_html_with_plugins,
    options::Plugins,
};

/// A table-of-contents entry for a rendered publication.
#[cfg(feature = "html")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TocEntry {
    pub level: u8,
    pub id: String,
    pub text: String,
}

/// The rendered HTML and metadata of a published Markdown document.
#[cfg(feature = "html")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderedPublication {
    pub html: String,
    pub description: Option<String>,
    pub toc: Vec<TocEntry>,
}

/// The options of every rendering: GitHub Flavored Markdown extensions, raw
/// HTML omitted, and links to unsafe schemes removed.
#[cfg(feature = "html")]
fn options() -> Options<'static> {
    let mut options = Options::default();
    options.extension.strikethrough = true;
    options.extension.table = true;
    options.extension.autolink = true;
    options.extension.tasklist = true;
    options.extension.footnotes = true;
    options.extension.math_dollars = true;
    options.extension.header_id_prefix = Some(String::new());
    options.render.r#unsafe = false;
    options.render.escape = false;
    options
}

#[cfg(feature = "html")]
struct SyntectClassAdapter;

#[cfg(feature = "html")]
impl SyntectClassAdapter {
    fn syntax_set() -> &'static syntect::parsing::SyntaxSet {
        static SET: std::sync::OnceLock<syntect::parsing::SyntaxSet> = std::sync::OnceLock::new();
        SET.get_or_init(syntect::parsing::SyntaxSet::load_defaults_newlines)
    }
}

#[cfg(feature = "html")]
impl SyntaxHighlighterAdapter for SyntectClassAdapter {
    fn write_highlighted(
        &self,
        output: &mut dyn std::fmt::Write,
        highlight: &SyntaxHighlightMeta<'_>,
    ) -> std::fmt::Result {
        let ss = Self::syntax_set();
        let token = highlight.lang.trim();
        let syntax = (!token.is_empty())
            .then(|| {
                ss.find_syntax_by_token(token)
                    .or_else(|| ss.find_syntax_by_extension(token))
            })
            .flatten();
        if let Some(syntax) = syntax {
            let mut generator = syntect::html::ClassedHTMLGenerator::new_with_class_style(
                syntax,
                ss,
                syntect::html::ClassStyle::SpacedPrefixed { prefix: "hl-" },
            );
            for line in syntect::util::LinesWithEndings::from(highlight.code) {
                if generator
                    .parse_html_for_line_which_includes_newline(line)
                    .is_err()
                {
                    return write_escaped(output, highlight.code);
                }
            }
            output.write_str(&generator.finalize())
        } else {
            write_escaped(output, highlight.code)
        }
    }

    fn write_pre_tag(
        &self,
        output: &mut dyn std::fmt::Write,
        _highlight: &SyntaxHighlightMeta<'_>,
        attributes: std::collections::BTreeMap<&str, std::borrow::Cow<'_, str>>,
    ) -> std::fmt::Result {
        write_opening_tag(output, "pre", &attributes)
    }

    fn write_code_tag(
        &self,
        output: &mut dyn std::fmt::Write,
        _highlight: &SyntaxHighlightMeta<'_>,
        attributes: std::collections::BTreeMap<&str, std::borrow::Cow<'_, str>>,
    ) -> std::fmt::Result {
        write_opening_tag(output, "code", &attributes)
    }
}

#[cfg(feature = "html")]
fn write_escaped(output: &mut dyn std::fmt::Write, text: &str) -> std::fmt::Result {
    for ch in text.chars() {
        match ch {
            '&' => output.write_str("&amp;")?,
            '<' => output.write_str("&lt;")?,
            '>' => output.write_str("&gt;")?,
            '"' => output.write_str("&quot;")?,
            _ => output.write_char(ch)?,
        }
    }
    Ok(())
}

#[cfg(feature = "html")]
fn write_opening_tag(
    output: &mut dyn std::fmt::Write,
    tag: &str,
    attributes: &std::collections::BTreeMap<&str, std::borrow::Cow<'_, str>>,
) -> std::fmt::Result {
    output.write_str("<")?;
    output.write_str(tag)?;
    for (key, value) in attributes {
        output.write_str(" ")?;
        output.write_str(key)?;
        output.write_str("=\"")?;
        write_escaped(output, value)?;
        output.write_str("\"")?;
    }
    output.write_str(">")
}

/// Renders Markdown to HTML. Front matter is stripped, raw HTML in the input
/// is omitted, code blocks are highlighted with semantic CSS classes, and
/// links and images with unsafe schemes are removed by Comrak's safe rendering.
#[cfg(feature = "html")]
pub fn to_html(markdown: &str) -> String {
    let (_, body) = front_matter::split(markdown);
    let mut plugins = Plugins::default();
    let adapter = SyntectClassAdapter;
    plugins.render.codefence_syntax_highlighter = Some(&adapter);
    markdown_to_html_with_plugins(body, &options(), &plugins)
}

/// Renders a published Markdown document along with its description and table of
/// contents extracted from headings.
#[cfg(feature = "html")]
pub fn render_publication(markdown: &str) -> RenderedPublication {
    let (front, body) = front_matter::split(markdown);
    let front_description = front.and_then(|fm| {
        front_matter::parse(fm).into_iter().find_map(|prop| {
            if matches!(
                prop.key.to_ascii_lowercase().as_str(),
                "description" | "summary" | "excerpt"
            ) {
                match prop.value {
                    front_matter::Value::Text(t) if !t.trim().is_empty() => {
                        Some(truncate_description(t.trim()))
                    }
                    _ => None,
                }
            } else {
                None
            }
        })
    });

    let html = to_html(markdown);
    let toc = extract_toc(&html);
    let description = front_description.or_else(|| extract_description(body));
    RenderedPublication {
        html,
        description,
        toc,
    }
}

/// Extracts heading entries (`h1`–`h4`) and their Comrak-generated anchor IDs
/// from rendered HTML so TOC links always match the rendered DOM.
#[cfg(feature = "html")]
fn extract_toc(html: &str) -> Vec<TocEntry> {
    let mut entries = Vec::new();
    let mut rest = html;
    while let Some(pos) = rest.find("<h") {
        rest = &rest[pos + 2..];
        let mut chars = rest.chars();
        let Some(level_ch) = chars.next() else {
            break;
        };
        let Some(level) = level_ch.to_digit(10).map(|d| d as u8) else {
            continue;
        };
        let after_level = &rest[1..];
        if !(1..=4).contains(&level)
            || !(after_level.starts_with('>') || after_level.starts_with(' '))
        {
            continue;
        }
        let Some(open_end) = after_level.find('>') else {
            continue;
        };
        let attrs = &after_level[..open_end];
        let after_open = &after_level[open_end + 1..];
        let closing = format!("</h{level}>");
        let Some(end) = after_open.find(&closing) else {
            continue;
        };
        let inner = &after_open[..end];
        rest = &after_open[end + closing.len()..];
        let id = extract_attr(attrs, "id").or_else(|| extract_attr(inner, "id"));
        let Some(id) = id else {
            continue;
        };
        let text = strip_tags(inner).trim().to_owned();
        if !id.is_empty() && !text.is_empty() {
            entries.push(TocEntry { level, id, text });
        }
    }
    entries
}

#[cfg(feature = "html")]
fn extract_attr(text: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = text.find(&needle)?;
    let after = &text[start + needle.len()..];
    let end = after.find('"')?;
    Some(unescape_html(&after[..end]))
}

#[cfg(feature = "html")]
fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    unescape_html(&out)
}

#[cfg(feature = "html")]
fn unescape_html(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

#[cfg(feature = "html")]
fn extract_description(body: &str) -> Option<String> {
    let mut in_fence = false;
    let mut paragraph = String::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if trimmed.is_empty() {
            if !paragraph.is_empty() {
                break;
            }
            continue;
        }
        if trimmed.starts_with('#')
            || trimmed.starts_with("![")
            || trimmed.starts_with("---")
            || trimmed.starts_with("***")
            || trimmed.starts_with('|')
        {
            if !paragraph.is_empty() {
                break;
            }
            continue;
        }
        let cleaned = trimmed.trim_start_matches(['>', '-', '*', '+', ' ']);
        if !cleaned.is_empty() {
            if !paragraph.is_empty() {
                paragraph.push(' ');
            }
            paragraph.push_str(cleaned);
            if paragraph.chars().count() >= 180 {
                break;
            }
        }
    }
    let plain = strip_markdown_inline(&paragraph);
    let trimmed = plain.trim();
    (!trimmed.is_empty()).then(|| truncate_description(trimmed))
}

#[cfg(feature = "html")]
fn strip_markdown_inline(text: &str) -> String {
    // Strip simple inline Markdown syntax (`[label](url)`, `**`, `*`, `` ` ``, `~~`).
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(after_bang) = rest.strip_prefix("![")
            && let Some(close_bracket) = after_bang.find("](")
            && let Some(close_paren) = after_bang[close_bracket + 2..].find(')')
        {
            rest = &after_bang[close_bracket + 2 + close_paren + 1..];
            continue;
        }
        if let Some(after_bracket) = rest.strip_prefix('[')
            && let Some(close_bracket) = after_bracket.find("](")
            && let Some(close_paren) = after_bracket[close_bracket + 2..].find(')')
        {
            out.push_str(&after_bracket[..close_bracket]);
            rest = &after_bracket[close_bracket + 2 + close_paren + 1..];
            continue;
        }
        let ch = rest.chars().next().unwrap();
        if !matches!(ch, '*' | '_' | '`' | '~') {
            out.push(ch);
        }
        rest = &rest[ch.len_utf8()..];
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(feature = "html")]
fn truncate_description(text: &str) -> String {
    let count = text.chars().count();
    if count <= 160 {
        return text.to_owned();
    }
    let mut truncated: String = text.chars().take(159).collect();
    truncated.push('…');
    truncated
}

#[cfg(all(test, feature = "html"))]
mod tests {
    use super::*;

    #[test]
    fn raw_html_and_unsafe_links_are_not_rendered() {
        let html = to_html(
            "# Title\n\n<script>alert(1)</script>\n\n[x](javascript:alert(2)) ~~gone~~\n\n- [x] done\n",
        );
        assert!(html.contains("<h1"));
        assert!(html.contains("Title"));
        assert!(!html.contains("<script"));
        assert!(!html.contains("javascript:"));
        assert!(html.contains("<del>gone</del>"));
        assert!(html.contains("checkbox"));
    }

    #[test]
    fn renders_publication_with_front_matter_toc_and_syntax_highlight() {
        let md = "---\ntitle: Guide\ndescription: A concise overview.\n---\n\n# Intro\n\n## Setup\n\n```rust\nfn main() { let x = 1; }\n```\n";
        let rendered = render_publication(md);
        assert!(!rendered.html.contains("description: A concise overview."));
        assert_eq!(rendered.description.as_deref(), Some("A concise overview."));
        assert_eq!(rendered.toc.len(), 2);
        assert_eq!(rendered.toc[0].level, 1);
        assert_eq!(rendered.toc[0].id, "intro");
        assert_eq!(rendered.toc[0].text, "Intro");
        assert_eq!(rendered.toc[1].level, 2);
        assert_eq!(rendered.toc[1].id, "setup");
        assert!(rendered.html.contains("class=\"hl-"));
    }
}
