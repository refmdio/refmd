//! Markdown publication rendering and SVG-to-PNG rasterization helpers used by
//! `Refmd.Protocol` NIF entry points.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

/// Renders published Markdown along with its extracted description and TOC
/// entries (`{html, description, [{level, id, text}]}`).
pub(crate) fn render_publication_markdown(
    markdown: &str,
) -> (String, Option<String>, Vec<(u8, String, String)>) {
    let rendered = refmd_markdown::render_publication(markdown);
    let toc = rendered
        .toc
        .into_iter()
        .map(|entry| (entry.level, entry.id, entry.text))
        .collect();
    (rendered.html, rendered.description, toc)
}

fn load_fonts_from_dir(db: &mut usvg::fontdb::Database, dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            load_fonts_from_dir(db, &path);
        } else if let Some(ext) = path.extension().and_then(|e| e.to_str())
            && (ext.eq_ignore_ascii_case("ttf") || ext.eq_ignore_ascii_case("otf"))
            && let Ok(bytes) = std::fs::read(&path)
        {
            db.load_font_data(bytes);
        }
    }
}

/// Returns a font resolver cached per `fonts_dir` so different font directories
/// (e.g. across tests or configurations) never silently reuse an earlier cache.
fn font_resolver(fonts_dir: &str) -> &'static usvg::FontdbResolver {
    static CACHE: OnceLock<Mutex<HashMap<String, &'static usvg::FontdbResolver>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&resolver) = map.get(fonts_dir) {
        return resolver;
    }
    let dir = fonts_dir.to_owned();
    let resolver: &'static usvg::FontdbResolver = Box::leak(Box::new(usvg::FontdbResolver::new(
        move || {
            let mut db = usvg::fontdb::Database::new();
            if !dir.is_empty() {
                load_fonts_from_dir(&mut db, Path::new(&dir));
            }
            db.set_sans_serif_family("IBM Plex Sans");
            db
        },
    )));
    map.insert(fonts_dir.to_owned(), resolver);
    resolver
}

/// Renders an SVG document to PNG bytes using bundled fonts in `fonts_dir`.
pub(crate) fn svg_to_png(svg: &str, fonts_dir: &str) -> Result<Vec<u8>, String> {
    let options = usvg::Options {
        font_family: "IBM Plex Sans".to_owned(),
        ..Default::default()
    };
    let resolvers = usvg::Resolvers {
        font: font_resolver(fonts_dir),
        ..Default::default()
    };
    let tree = usvg::Tree::from_data(svg.as_bytes(), &options, &resolvers)
        .map_err(|error| error.to_string())?;
    let size = tree.size();
    let width = size.width().ceil().clamp(1.0, 2400.0) as u32;
    let height = size.height().ceil().clamp(1.0, 2400.0) as u32;
    let mut pixmap =
        resvg::tiny_skia::Pixmap::new(width, height).ok_or_else(|| "invalid dimensions".to_owned())?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::identity(),
        &mut pixmap.as_mut(),
    );
    pixmap.encode_png().map_err(|error| error.to_string())
}
