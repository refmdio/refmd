//! Markdown rendering shared by the clients and the server: GitHub Flavored
//! Markdown through Comrak, without raw HTML.

use comrak::{Options, markdown_to_html};

/// The options of every rendering: GitHub Flavored Markdown extensions, raw
/// HTML omitted, and links to unsafe schemes removed.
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
pub fn to_html(markdown: &str) -> String {
    markdown_to_html(markdown, &options())
}

#[cfg(test)]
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
