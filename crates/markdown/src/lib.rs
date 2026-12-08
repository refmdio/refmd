//! Markdown shared by the clients and the server: rendering GitHub Flavored
//! Markdown through Comrak, without raw HTML, for the server; and reading
//! front matter, headings, and tasks, and the types of attached files,
//! which the clients and the engine share without Comrak.

pub mod front_matter;
pub mod media;
pub mod outline;
pub mod references;

#[cfg(feature = "html")]
use comrak::{Options, markdown_to_html};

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
    options.render.r#unsafe = false;
    options.render.escape = false;
    options
}

/// Renders Markdown to HTML. Raw HTML in the input is omitted, and links and
/// images with `javascript:`, `vbscript:`, `file:`, or `data:` URLs other than
/// images are removed by Comrak's safe rendering.
#[cfg(feature = "html")]
pub fn to_html(markdown: &str) -> String {
    markdown_to_html(markdown, &options())
}

#[cfg(all(test, feature = "html"))]
mod tests {
    use super::*;

    #[test]
    fn raw_html_and_unsafe_links_are_not_rendered() {
        let html = to_html(
            "# Title\n\n<script>alert(1)</script>\n\n[x](javascript:alert(2)) ~~gone~~\n\n- [x] done\n",
        );
        assert!(html.contains("<h1>Title</h1>"));
        assert!(!html.contains("<script"));
        assert!(!html.contains("javascript:"));
        assert!(html.contains("<del>gone</del>"));
        assert!(html.contains("checkbox"));
    }
}
