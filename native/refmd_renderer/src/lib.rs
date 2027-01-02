//! Plaintext publication Markdown rendering and Open Graph SVG-to-PNG
//! rasterization NIF exposed to Elixir as `Refmd.Renderer`.
//!
//! Kept separate from `refmd_nif` (`Refmd.Protocol`) so the zero-knowledge
//! cryptographic protocol verification NIF carries no HTML, Markdown, SVG, or
//! font-rendering dependencies.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use rustler::{Encoder, Env, OwnedBinary, Term};

mod atoms {
    rustler::atoms! {
        ok,
        error,
    }
}

fn binary<'a>(env: Env<'a>, bytes: &[u8]) -> Term<'a> {
    let mut owned = OwnedBinary::new(bytes.len());
    owned.as_mut_slice().copy_from_slice(bytes);
    owned.release(env).encode(env)
}

fn load_fonts_from_dir(db: &mut usvg::fontdb::Database, dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            // Skip `fonts/web/` (client-only 600-glyph subset chunks).
            if path.file_name().and_then(|n| n.to_str()) == Some("web") {
                continue;
            }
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
    let resolver: &'static usvg::FontdbResolver =
        Box::leak(Box::new(usvg::FontdbResolver::new(move || {
            let mut db = usvg::fontdb::Database::new();
            if !dir.is_empty() {
                load_fonts_from_dir(&mut db, Path::new(&dir));
                let web_dir = Path::new(&dir).join("web");
                if web_dir.is_dir() {
                    load_fonts_from_dir(&mut db, &web_dir);
                }
            }
            db.set_sans_serif_family("IBM Plex Sans");
            db
        })));
    map.insert(fonts_dir.to_owned(), resolver);
    resolver
}

fn svg_to_png(svg: &str, fonts_dir: &str) -> Result<Vec<u8>, String> {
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
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)
        .ok_or_else(|| "invalid dimensions".to_owned())?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::identity(),
        &mut pixmap.as_mut(),
    );
    pixmap.encode_png().map_err(|error| error.to_string())
}

/// Renders published Markdown along with its extracted description and TOC
/// entries (`{html, description, [{level, id, text}]}`).
#[rustler::nif(schedule = "DirtyCpu")]
fn render_publication(markdown: String) -> (String, Option<String>, Vec<(u8, String, String)>) {
    let rendered = refmd_markdown::render_publication(&markdown);
    let toc = rendered
        .toc
        .into_iter()
        .map(|entry| (entry.level, entry.id, entry.text))
        .collect();
    (rendered.html, rendered.description, toc)
}

/// Renders an SVG document (such as an Open Graph card) to PNG bytes using the
/// bundled fonts in `fonts_dir` plus system fonts.
#[rustler::nif(schedule = "DirtyCpu")]
fn render_svg_to_png<'a>(env: Env<'a>, svg: String, fonts_dir: String) -> Term<'a> {
    match svg_to_png(&svg, &fonts_dir) {
        Ok(png) => (atoms::ok(), binary(env, &png)).encode(env),
        Err(error) => (atoms::error(), error).encode(env),
    }
}

rustler::init!("Elixir.Refmd.Renderer");
