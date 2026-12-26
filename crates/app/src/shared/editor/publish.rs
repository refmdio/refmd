//! Finishing a document for publication (sync, section 8.4). Published pages
//! run no plugins and show no SVG, so the diagrams and formulas this client's
//! plugins draw, and SVG images, become PNG images in the published Markdown.
//! Blocks that cannot be drawn, or that would make the text too large, stay
//! as code, and the person publishing is told which.

use std::ops::Range;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use base64ct::{Base64, Encoding as _};
use gpui_kit::{AppContext as _, AsyncApp, ImageFormat};

use crate::shared::preview::{BlockRenderer, Rendered};

/// The largest Markdown text the server publishes.
pub const MAX_MARKDOWN: usize = 4 * 1024 * 1024;

/// Room left for the server's limit after the images: the title and the
/// request travel beside the text, and are not part of it, but a margin
/// keeps a text just under the limit from failing on rounding.
const MARGIN: usize = 16 * 1024;

/// Images are drawn at twice their size for sharp text on dense screens,
/// but no wider than twice the page's text column, and within 16 megapixels.
const SCALE: f32 = 2.0;
const MAX_WIDTH: f32 = 1472.0;
const MAX_PIXELS: f32 = 16_000_000.0;

/// How long the client waits for its plugins to draw the blocks.
const RENDER_STEP: Duration = Duration::from_millis(100);
const RENDER_STEPS: usize = 600;

/// A fenced code block of the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeBlock {
    /// The bytes of the block, from its opening fence to its closing fence.
    pub range: Range<usize>,
    /// The language of its info string, in lowercase, as the preview reads it.
    pub language: String,
    pub source: String,
    /// The line of its opening fence, counted from 1.
    pub line: usize,
}

/// A block that stays as code in the publication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptBlock {
    pub language: String,
    pub line: usize,
}

/// The finished Markdown of a publication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finished {
    pub markdown: String,
    pub kept: Vec<KeptBlock>,
}

/// The fenced code blocks of `text` with a language, anywhere in it, such
/// as in lists and block quotes.
pub fn code_blocks(text: &str) -> Vec<CodeBlock> {
    use markdown::mdast::Node;

    fn walk(node: &Node, text: &str, blocks: &mut Vec<CodeBlock>) {
        if let Node::Code(code) = node
            && let (Some(language), Some(position)) = (&code.lang, &code.position)
            && text
                .get(position.start.offset..position.end.offset)
                .is_some()
        {
            blocks.push(CodeBlock {
                range: position.start.offset..position.end.offset,
                language: language.to_ascii_lowercase(),
                source: code.value.clone(),
                line: position.start.line,
            });
        }
        if let Some(children) = node.children() {
            for child in children {
                walk(child, text, blocks);
            }
        }
    }

    let mut options = markdown::ParseOptions::gfm();
    options.constructs.math_flow = true;
    let mut blocks = Vec::new();
    if let Ok(root) = markdown::to_mdast(text, &options) {
        walk(&root, text, &mut blocks);
    }
    blocks.sort_by_key(|block| block.range.start);
    blocks
}

/// The text alternative of a block drawn as an image: its language and its
/// first line, as Markdown image text.
pub fn alt_text(language: &str, source: &str) -> String {
    let first = source.lines().map(str::trim).find(|line| !line.is_empty());
    let text = match first {
        Some(line) => {
            let line: String = line.chars().take(100).collect();
            format!("{language}: {line}")
        }
        None => format!("{language} diagram"),
    };
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '[' | ']' | '*' | '_' | '`' | '<' | '>') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// A Markdown image of PNG bytes.
fn image_markdown(alt: &str, png: &[u8]) -> String {
    format!(
        "![{alt}](data:image/png;base64,{})",
        Base64::encode_string(png)
    )
}

/// The fonts that SVG text is drawn with: on the desktop the installed ones,
/// and in the browser the bundled font (the web client's renderers already
/// turn other scripts into outlines).
fn font_database() -> Arc<usvg::fontdb::Database> {
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut db = usvg::fontdb::Database::new();
            #[cfg(not(target_arch = "wasm32"))]
            db.load_system_fonts();
            db.load_font_source(usvg::fontdb::Source::Binary(Arc::new(crate::LATIN_FONT)));
            #[cfg(target_arch = "wasm32")]
            {
                db.set_serif_family("IBM Plex Sans");
                db.set_sans_serif_family("IBM Plex Sans");
            }
            Arc::new(db)
        })
        .clone()
}

/// Draws an SVG as a PNG on white, at twice its size within the limits.
pub fn svg_to_png(svg: &[u8]) -> Result<Vec<u8>, String> {
    svg_to_png_on(svg, [255, 255, 255])
}

/// Draws an SVG as a PNG on `bg_rgb`, at twice its size within the limits.
pub fn svg_to_png_on(svg: &[u8], bg_rgb: [u8; 3]) -> Result<Vec<u8>, String> {
    let mut options = usvg::Options::default();
    if svg
        .windows(5)
        .any(|w| w.eq_ignore_ascii_case(b"<text") || w.eq_ignore_ascii_case(b":text"))
    {
        options.font_family = "IBM Plex Sans".to_owned();
        options.fontdb = font_database();
    }
    let tree = usvg::Tree::from_data(svg, &options).map_err(|error| error.to_string())?;
    let size = tree.size();
    let (width, height) = (size.width(), size.height());
    if !(width > 0.0 && height > 0.0) {
        return Err("the drawing has no size".to_owned());
    }
    let scale = SCALE
        .min(MAX_WIDTH / width)
        .min((MAX_PIXELS / (width * height)).sqrt());
    let (pixels_wide, pixels_high) = (
        (width * scale).ceil().max(1.0) as u32,
        (height * scale).ceil().max(1.0) as u32,
    );
    let mut pixmap = resvg::tiny_skia::Pixmap::new(pixels_wide, pixels_high)
        .ok_or("the drawing is too large")?;
    pixmap.fill(resvg::tiny_skia::Color::from_rgba8(
        bg_rgb[0], bg_rgb[1], bg_rgb[2], 255,
    ));
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap.encode_png().map_err(|error| error.to_string())
}

/// Replaces the drawn blocks with their images, in order, as long as the
/// text stays within the server's limit; the others stay as code.
pub fn finish(text: &str, drawn: Vec<(CodeBlock, Result<Vec<u8>, String>)>) -> Finished {
    let mut size = text.len();
    let mut replacements = Vec::new();
    let mut kept = Vec::new();
    for (block, png) in drawn {
        let image = png.map(|png| image_markdown(&alt_text(&block.language, &block.source), &png));
        match image {
            Ok(image) if size - block.range.len() + image.len() + MARGIN <= MAX_MARKDOWN => {
                size = size - block.range.len() + image.len();
                replacements.push((block.range, image));
            }
            _ => kept.push(KeptBlock {
                language: block.language,
                line: block.line,
            }),
        }
    }
    let mut markdown = text.to_owned();
    for (range, image) in replacements.into_iter().rev() {
        markdown.replace_range(range, &image);
    }
    Finished { markdown, kept }
}

/// Replaces SVG images inlined as `data:` URLs, such as attached SVG files,
/// with PNG drawings of them; an SVG that cannot be drawn stays, and the
/// page shows nothing for it.
pub fn rasterize_svg_images(text: &str) -> String {
    const PREFIX: &str = "](data:image/svg+xml;base64,";
    refmd_markdown::syntax::map_outside_code(text, |chunk| {
        let mut out = String::with_capacity(chunk.len());
        let mut rest = chunk;
        while let Some(index) = rest.find(PREFIX) {
            let (before, after) = rest.split_at(index);
            out.push_str(before);
            let data = &after[PREFIX.len()..];
            let end = data.find(')').unwrap_or(data.len());
            let png = Base64::decode_vec(&data[..end])
                .ok()
                .and_then(|svg| svg_to_png(&svg).ok());
            match png {
                Some(png) => {
                    out.push_str("](data:image/png;base64,");
                    out.push_str(&Base64::encode_string(&png));
                }
                None => out.push_str(&after[..PREFIX.len() + end]),
            }
            rest = &data[end..];
        }
        out.push_str(rest);
        out
    })
}

/// A block rendered by a plugin as either vector SVG or raster PNG bytes.
pub enum RenderedAsset {
    Svg(Vec<u8>),
    Png(Vec<u8>),
}

/// Polls `renderer` until every block in `blocks` finishes rendering or
/// `max_steps` ticks of `step_delay` elapse.
#[allow(clippy::too_many_arguments)]
pub async fn wait_for_rendered_blocks(
    blocks: &[CodeBlock],
    renderer: &Arc<dyn BlockRenderer>,
    theme: &str,
    diagram_bg: [u8; 3],
    prefer_svg: bool,
    max_steps: usize,
    step_delay: Duration,
    cx: &AsyncApp,
) -> Vec<Result<RenderedAsset, String>> {
    let mut drawn: Vec<Option<Result<RenderedAsset, String>>> =
        (0..blocks.len()).map(|_| None).collect();
    for step in 0..=max_steps {
        let mut waiting = false;
        for (block, slot) in blocks.iter().zip(drawn.iter_mut()) {
            if slot.is_some() {
                continue;
            }
            match renderer.get(&block.language, &block.source, theme) {
                Rendered::Pending if step < max_steps => waiting = true,
                Rendered::Pending => *slot = Some(Err("the plugin took too long".to_owned())),
                Rendered::Failed(error) => *slot = Some(Err(error)),
                Rendered::View { .. } => {
                    *slot = Some(Err(
                        "interactive views are not published as images".to_owned()
                    ))
                }
                Rendered::Image(image, _, _) => {
                    let asset = if prefer_svg && image.format() == ImageFormat::Svg {
                        Ok(RenderedAsset::Svg(image.bytes().to_vec()))
                    } else if image.format() == ImageFormat::Png {
                        Ok(RenderedAsset::Png(image.bytes().to_vec()))
                    } else if image.format() == ImageFormat::Svg {
                        let image = image.clone();
                        cx.background_spawn(async move {
                            svg_to_png_on(image.bytes(), diagram_bg).map(RenderedAsset::Png)
                        })
                        .await
                    } else {
                        Err("the drawing isn't SVG or PNG".to_owned())
                    };
                    *slot = Some(asset);
                }
            }
        }
        if !waiting {
            break;
        }
        cx.background_executor().timer(step_delay).await;
    }
    drawn
        .into_iter()
        .map(|slot| slot.unwrap_or_else(|| Err("not drawn".to_owned())))
        .collect()
}

/// Draws the blocks of `text` that `renderer` renders with `theme`, waiting
/// for the plugins, and finishes the text for publication.
pub async fn prepare_with_theme(
    text: String,
    renderer: Option<Arc<dyn BlockRenderer>>,
    theme: String,
    diagram_bg: [u8; 3],
    cx: &AsyncApp,
) -> Finished {
    let blocks: Vec<CodeBlock> = match &renderer {
        Some(renderer) => code_blocks(&text)
            .into_iter()
            .filter(|block| renderer.renders(&block.language))
            .collect(),
        None => Vec::new(),
    };
    let drawn = match &renderer {
        Some(renderer) if !blocks.is_empty() => wait_for_rendered_blocks(
            &blocks,
            renderer,
            &theme,
            diagram_bg,
            false,
            RENDER_STEPS,
            RENDER_STEP,
            cx,
        )
        .await
        .into_iter()
        .map(|res| {
            res.and_then(|asset| match asset {
                RenderedAsset::Png(png) => Ok(png),
                RenderedAsset::Svg(_) => Err("the drawing isn't PNG".to_owned()),
            })
        })
        .collect(),
        _ => vec![Err("not drawn".to_owned()); blocks.len()],
    };
    let drawn = blocks.into_iter().zip(drawn).collect();
    // Rasterizing SVG images moves the blocks, so blocks are replaced in the
    // original text and its SVG images are rasterized after.
    let finished = finish(&text, drawn);
    Finished {
        markdown: rasterize_svg_images(&finished.markdown),
        kept: finished.kept,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20" fill="#0969da"/></svg>"##;

    #[test]
    fn finds_fenced_blocks_anywhere_with_their_lines() {
        let text = "# Plan\n\n```mermaid\ngraph TD\nA-->B\n```\n\n- item\n\n  ```math\n  E = mc^2\n  ```\n\n```\nno language\n```\n";
        let blocks = code_blocks(text);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].language, "mermaid");
        assert_eq!(blocks[0].source, "graph TD\nA-->B");
        assert_eq!(blocks[0].line, 3);
        assert_eq!(
            &text[blocks[0].range.clone()],
            "```mermaid\ngraph TD\nA-->B\n```"
        );
        assert_eq!(blocks[1].language, "math");
        assert_eq!(blocks[1].line, 10);
    }

    #[test]
    fn drawn_blocks_become_images_and_failed_ones_stay_code() {
        let text = "Intro\n\n```mermaid\ngraph TD\n```\n\n```math\nbad\n```\n";
        let blocks = code_blocks(text);
        let png = svg_to_png(SVG.as_bytes()).unwrap();
        assert!(png.starts_with(b"\x89PNG"));
        let finished = finish(
            text,
            vec![
                (blocks[0].clone(), Ok(png)),
                (
                    blocks[1].clone(),
                    Err("the formula doesn't parse".to_owned()),
                ),
            ],
        );
        assert!(
            finished
                .markdown
                .starts_with("Intro\n\n![mermaid: graph TD](data:image/png;base64,iVBORw0K")
        );
        assert!(finished.markdown.ends_with("\n\n```math\nbad\n```\n"));
        assert_eq!(
            finished.kept,
            vec![KeptBlock {
                language: "math".to_owned(),
                line: 7
            }]
        );
    }

    #[test]
    fn images_that_would_exceed_the_limit_stay_code() {
        let text = format!(
            "{}\n\n```mermaid\ngraph TD\n```\n",
            "x".repeat(MAX_MARKDOWN - 1000)
        );
        let blocks = code_blocks(&text);
        let finished = finish(&text, vec![(blocks[0].clone(), Ok(vec![0; 4096]))]);
        assert_eq!(finished.markdown, text);
        assert_eq!(finished.kept.len(), 1);
    }

    #[test]
    fn alternative_text_names_the_language_and_escapes_markdown() {
        assert_eq!(
            alt_text("mermaid", "\n  graph [TD]\nA"),
            "mermaid: graph \\[TD\\]"
        );
        assert_eq!(alt_text("math", "  \n"), "math diagram");
    }

    #[test]
    fn svg_images_become_png_and_others_stay() {
        let svg = Base64::encode_string(SVG.as_bytes());
        let text = format!(
            "![a](data:image/svg+xml;base64,{svg}) ![b](data:image/png;base64,AAAA) ![c](data:image/svg+xml;base64,bm90IHN2Zw==)"
        );
        let out = rasterize_svg_images(&text);
        assert!(out.starts_with("![a](data:image/png;base64,iVBORw0K"));
        assert!(out.contains(" ![b](data:image/png;base64,AAAA) "));
        assert!(out.ends_with("![c](data:image/svg+xml;base64,bm90IHN2Zw==)"));
    }

    #[test]
    fn large_drawings_are_scaled_to_fit() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="3000" height="100"><rect width="3000" height="100"/></svg>"#;
        let png = svg_to_png(svg.as_bytes()).unwrap();
        let width = u32::from_be_bytes(png[16..20].try_into().unwrap());
        assert_eq!(width, MAX_WIDTH as u32);
    }

    #[test]
    fn xml_namespaced_svg_text_loads_fonts() {
        let empty = r##"<svg:svg xmlns:svg="http://www.w3.org/2000/svg" width="120" height="40"></svg:svg>"##;
        let with_text = r##"<svg:svg xmlns:svg="http://www.w3.org/2000/svg" width="120" height="40"><svg:text x="10" y="28" font-size="20" fill="#000000">RefMD</svg:text></svg:svg>"##;
        let empty_png = svg_to_png(empty.as_bytes()).unwrap();
        let text_png = svg_to_png(with_text.as_bytes()).unwrap();
        assert_ne!(empty_png, text_png);
    }
}
