//! Shared `.refmd-theme` package limits and archive-entry / manifest rules,
//! reused by both the GUI theme parser (`app`) and the CLI (`refmd-cli`).

/// The largest `.refmd-theme` archive in bytes (20 MiB).
pub const THEME_MAX_PACKAGE: usize = 20 * 1024 * 1024;
/// The most bytes all archive entries may hold once decompressed (64 MiB).
pub const THEME_MAX_CONTENT: usize = 64 * 1024 * 1024;
/// The most entries allowed in a `.refmd-theme` archive.
pub const THEME_MAX_ENTRIES: usize = 256;
/// The largest manifest or stylesheet in bytes (1 MiB).
pub const THEME_MAX_TEXT: usize = 1024 * 1024;
/// The most design token sets allowed in a package.
pub const THEME_MAX_THEMES: usize = 16;
/// The largest compression ratio of an entry in a `.refmd-theme` archive.
pub const THEME_MAX_COMPRESSION_RATIO: u64 = 100;
/// The most pixels allowed in a theme image (16 megapixels).
pub const THEME_MAX_IMAGE_PIXELS: u64 = 16 * 1024 * 1024;
/// The newest version of the list of names this client knows.
pub const THEME_NAMES_VERSION: u64 = 1;

/// Normalizes a theme tag to the canonical wire representation shared by
/// Desktop, Web, and CLI (`"default"`, `"high-contrast"`, or bare `<id>`),
/// accepting legacy `"high_contrast"` and `"installed:<id>"` aliases.
pub fn canonicalize_theme_tag(tag: &str) -> String {
    match tag.trim() {
        "" | "default" => "default".to_owned(),
        "high-contrast" | "high_contrast" => "high-contrast".to_owned(),
        other => other.strip_prefix("installed:").unwrap_or(other).to_owned(),
    }
}

/// Where an allowed `.refmd-theme` archive entry belongs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThemeEntryPlace {
    Manifest,
    Style,
    Font(String),
    Image(String),
    Directory,
}

/// Classifies an archive entry path, or returns `None` if disallowed.
pub fn classify_theme_entry(path: &str) -> Option<ThemeEntryPlace> {
    match path {
        "theme.json" => return Some(ThemeEntryPlace::Manifest),
        "style.css" => return Some(ThemeEntryPlace::Style),
        "fonts/" | "images/" => return Some(ThemeEntryPlace::Directory),
        _ => {}
    }
    let (directory, name) = path.split_once('/')?;
    let plain = !name.is_empty()
        && name != "."
        && name != ".."
        && !name.starts_with('.')
        && name.len() <= 128
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' '));
    if !plain {
        return None;
    }
    let extension = name.rsplit_once('.')?.1.to_ascii_lowercase();
    match (directory, extension.as_str()) {
        ("fonts", "otf" | "ttf") => Some(ThemeEntryPlace::Font(name.to_owned())),
        ("images", "png" | "jpg" | "jpeg" | "webp") => {
            Some(ThemeEntryPlace::Image(name.to_owned()))
        }
        _ => None,
    }
}

/// Whether `data` begins with an OpenType or TrueType font magic signature.
pub fn is_theme_font_signature(data: &[u8]) -> bool {
    matches!(
        data.get(..4),
        Some([0x00, 0x01, 0x00, 0x00] | b"OTTO" | b"true" | b"ttcf")
    )
}

/// Whether a theme identifier is a reverse domain name of at most 255 bytes.
pub fn is_valid_theme_id(id: &str) -> bool {
    id.len() <= 255
        && id.split('.').count() >= 2
        && id.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}
