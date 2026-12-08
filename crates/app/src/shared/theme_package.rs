//! Theme packages (themes section 2): ZIP archives with the extension
//! `.refmd-theme` holding a manifest with design tokens, an optional
//! stylesheet, fonts, and images. A package is data: it is read with strict
//! limits, and anything unexpected makes it invalid rather than ignored.

use gpui_kit::component::ThemeConfig;
use refmd_plugins::sanitize::raster_size;
use serde_json::Value;
use sha2::{Digest as _, Sha384};

use super::theme_settings::{Setting, parse_settings};

/// The largest package (themes section 2).
pub const MAX_PACKAGE: usize = 20 * 1024 * 1024;
/// The most bytes all entries may hold once decompressed.
pub const MAX_CONTENT: usize = 64 * 1024 * 1024;
/// The most entries of a package.
pub const MAX_ENTRIES: usize = 256;
/// The largest compression ratio of an entry (themes section 2).
const MAX_RATIO: u64 = 100;
/// The largest manifest and stylesheet.
const MAX_TEXT: usize = 1024 * 1024;
/// The most design token sets of a package.
const MAX_THEMES: usize = 16;
/// The most pixels of an image (themes section 7).
pub const MAX_IMAGE_PIXELS: u64 = 16 * 1024 * 1024;
/// The newest version of the list of names (themes section 4.3) this client
/// knows.
pub const NAMES_VERSION: u64 = 1;

/// Why a package is refused. Each kind has a message for people
/// (`theme.invalid.*` in the catalog).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackageError {
    /// Larger than [`MAX_PACKAGE`] or [`MAX_CONTENT`], or with too many
    /// entries.
    TooLarge,
    /// Not a ZIP archive this client reads: damaged, encrypted, split, ZIP64,
    /// or compressed other than stored or deflated.
    Unreadable,
    /// An entry the format does not allow, with its path.
    Entry(String),
    /// An entry compressed more than 100 times, with its path.
    Ratio(String),
    /// A manifest that is missing or wrong, with the field.
    Manifest(String),
    /// A font that is not OpenType or TrueType, or that cannot be read in
    /// full and written out again, with its path.
    Font(String),
    /// A font named after a face the client relies on, with its path.
    FontName(String),
    /// An image that is not of its kind, is animated, or is larger than
    /// [`MAX_IMAGE_PIXELS`], with its path.
    Image(String),
}

impl PackageError {
    /// The catalog key of the message, and its value.
    pub fn message_key(&self) -> (&'static str, &str) {
        match self {
            Self::TooLarge => ("theme.invalid.too_large", ""),
            Self::Unreadable => ("theme.invalid.unreadable", ""),
            Self::Entry(path) => ("theme.invalid.entry", path),
            Self::Ratio(path) => ("theme.invalid.ratio", path),
            Self::Manifest(field) => ("theme.invalid.manifest", field),
            Self::Font(path) => ("theme.invalid.font", path),
            Self::FontName(path) => ("theme.invalid.font_name", path),
            Self::Image(path) => ("theme.invalid.image", path),
        }
    }
}

/// A file of a package: a font or an image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageFile {
    /// The file's name within its directory, such as `Inter.otf`.
    pub name: String,
    pub bytes: Vec<u8>,
}

/// A font the manifest declares, with its license (themes section 7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontLicense {
    pub file: String,
    pub family: Option<String>,
    pub license: Option<String>,
}

/// The manifest's description of the theme.
#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    /// A reverse domain name of at most 255 bytes.
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: Option<String>,
    /// The version of the list of names the stylesheet was written for.
    pub names: u64,
    /// The declared settings (themes section 6).
    pub settings: Vec<Setting>,
    pub fonts: Vec<FontLicense>,
}

/// A package that passed every check.
#[derive(Clone, Debug)]
pub struct ThemePackage {
    pub manifest: Manifest,
    /// The design token sets, typically a light and a dark one.
    pub themes: Vec<ThemeConfig>,
    pub style: Option<String>,
    pub fonts: Vec<PackageFile>,
    pub images: Vec<PackageFile>,
    /// The package's SHA-384 hash in hexadecimal, as it is recorded.
    pub hash: String,
}

/// The SHA-384 hash of bytes in hexadecimal.
pub fn hash_hex(bytes: &[u8]) -> String {
    Sha384::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Reads and checks a package.
pub fn parse(bytes: &[u8]) -> Result<ThemePackage, PackageError> {
    if bytes.len() > MAX_PACKAGE {
        return Err(PackageError::TooLarge);
    }
    let entries = zip::entries(bytes)?;
    let mut manifest_text = None;
    let mut style = None;
    let mut fonts = Vec::new();
    let mut images = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut content = 0usize;
    for entry in &entries {
        if !seen.insert(entry.name.as_str()) {
            return Err(PackageError::Entry(entry.name.clone()));
        }
        let place = place(&entry.name).ok_or_else(|| PackageError::Entry(entry.name.clone()))?;
        if place == Place::Directory {
            continue;
        }
        if entry.compressed == 0 && entry.size > 0
            || entry.compressed > 0 && entry.size / entry.compressed > MAX_RATIO
        {
            return Err(PackageError::Ratio(entry.name.clone()));
        }
        content = content.saturating_add(entry.size as usize);
        if content > MAX_CONTENT {
            return Err(PackageError::TooLarge);
        }
        let data = zip::read(bytes, entry)?;
        match place {
            Place::Manifest => manifest_text = Some(text(data, &entry.name)?),
            Place::Style => style = Some(text(data, &entry.name)?),
            Place::Font(name) => {
                if !is_font(&data) {
                    return Err(PackageError::Font(entry.name.clone()));
                }
                // Only the font as written out again reaches a text system.
                let checked = super::theme_fonts::check(&data).map_err(|error| match error {
                    super::theme_fonts::FontError::Unreadable => {
                        PackageError::Font(entry.name.clone())
                    }
                    super::theme_fonts::FontError::Reserved(_) => {
                        PackageError::FontName(entry.name.clone())
                    }
                })?;
                fonts.push(PackageFile {
                    name,
                    bytes: checked.bytes,
                })
            }
            Place::Image(name) => {
                if !is_image(&name, &data) {
                    return Err(PackageError::Image(entry.name.clone()));
                }
                images.push(PackageFile { name, bytes: data })
            }
            Place::Directory => {}
        }
    }
    let manifest_text =
        manifest_text.ok_or_else(|| PackageError::Manifest("theme.json".to_owned()))?;
    let value: Value = serde_json::from_str(&manifest_text)
        .map_err(|_| PackageError::Manifest("theme.json".to_owned()))?;
    let (manifest, themes) = manifest(&value)?;
    // A declared font is in the package (themes section 7).
    for font in &manifest.fonts {
        if !fonts.iter().any(|file| file.name == font.file) {
            return Err(PackageError::Manifest(format!("fonts: {}", font.file)));
        }
    }
    Ok(ThemePackage {
        manifest,
        themes,
        style,
        fonts,
        images,
        hash: hash_hex(bytes),
    })
}

/// Whether a font file is OpenType or TrueType, by its signature: the only
/// formats the clients' text systems read.
fn is_font(data: &[u8]) -> bool {
    matches!(
        data.get(..4),
        Some([0x00, 0x01, 0x00, 0x00] | b"OTTO" | b"true" | b"ttcf")
    )
}

/// Whether an image is of the kind its extension says, has one frame, and
/// is small enough, read from its header before anything decodes it, as for
/// attachments.
fn is_image(name: &str, data: &[u8]) -> bool {
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    let kind_matches = match extension.as_str() {
        "png" => data.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpg" | "jpeg" => data.starts_with(&[0xff, 0xd8]),
        "webp" => data.len() > 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP",
        _ => false,
    };
    kind_matches
        && raster_size(data).is_some_and(|size| {
            size.fits() && size.frames <= 1 && size.pixels() <= MAX_IMAGE_PIXELS
        })
}

fn text(data: Vec<u8>, name: &str) -> Result<String, PackageError> {
    if data.len() > MAX_TEXT {
        return Err(PackageError::TooLarge);
    }
    String::from_utf8(data).map_err(|_| PackageError::Entry(name.to_owned()))
}

#[derive(Debug, PartialEq, Eq)]
enum Place {
    Manifest,
    Style,
    Font(String),
    Image(String),
    Directory,
}

/// Where an entry belongs, or `None` if the format does not allow it.
fn place(path: &str) -> Option<Place> {
    match path {
        "theme.json" => return Some(Place::Manifest),
        "style.css" => return Some(Place::Style),
        "fonts/" | "images/" => return Some(Place::Directory),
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
        ("fonts", "otf" | "ttf") => Some(Place::Font(name.to_owned())),
        ("images", "png" | "jpg" | "jpeg" | "webp") => Some(Place::Image(name.to_owned())),
        _ => None,
    }
}

/// Whether a theme identifier is a reverse domain name of at most 255 bytes.
pub fn valid_id(id: &str) -> bool {
    id.len() <= 255
        && id.split('.').count() >= 2
        && id.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

fn manifest(value: &Value) -> Result<(Manifest, Vec<ThemeConfig>), PackageError> {
    let field = |name: &str| PackageError::Manifest(name.to_owned());
    let string = |name: &str, max: usize| -> Result<String, PackageError> {
        value[name]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty() && text.chars().count() <= max)
            .map(str::to_owned)
            .ok_or_else(|| field(name))
    };
    let id = string("id", 255)?;
    if !valid_id(&id) {
        return Err(field("id"));
    }
    let name = string("name", 100)?;
    let version = string("version", 64)?;
    let author = match &value["author"] {
        Value::Null => None,
        Value::String(author) if author.chars().count() <= 100 => Some(author.trim().to_owned()),
        _ => return Err(field("author")),
    };
    let names = value["names"]
        .as_u64()
        .filter(|names| *names >= 1)
        .ok_or_else(|| field("names"))?;
    let entries = value["themes"]
        .as_array()
        .filter(|themes| !themes.is_empty() && themes.len() <= MAX_THEMES)
        .ok_or_else(|| field("themes"))?;
    let mut themes = Vec::new();
    for entry in entries {
        let mut config: ThemeConfig =
            serde_json::from_value(entry.clone()).map_err(|_| field("themes"))?;
        if config.name.trim().is_empty() || entry["mode"].as_str().is_none() {
            return Err(field("themes"));
        }
        config.is_default = false;
        themes.push(config);
    }
    let settings = parse_settings(&value["settings"]).map_err(|_| field("settings"))?;
    let fonts = match &value["fonts"] {
        Value::Null => Vec::new(),
        Value::Array(fonts) => fonts
            .iter()
            .map(|font| {
                let part = |name: &str| match &font[name] {
                    Value::Null => Ok(None),
                    Value::String(text) if !text.trim().is_empty() && text.len() <= 255 => {
                        Ok(Some(text.trim().to_owned()))
                    }
                    _ => Err(field("fonts")),
                };
                Ok(FontLicense {
                    file: part("file")?.ok_or_else(|| field("fonts"))?,
                    family: part("family")?,
                    license: part("license")?,
                })
            })
            .collect::<Result<_, _>>()?,
        _ => return Err(field("fonts")),
    };
    Ok((
        Manifest {
            id,
            name,
            version,
            author,
            names,
            settings,
            fonts,
        },
        themes,
    ))
}

/// A reader of the ZIP archives packages are: one disk, no encryption, no
/// ZIP64, entries stored or deflated.
/// Reads `.lua` text files from a ZIP archive (e.g. a GitHub repository ZIP
/// of a Pure Lua Neovim plugin), skipping non-Lua entries.
pub(crate) fn read_zip_lua_files(bytes: &[u8]) -> Result<Vec<(String, String)>, PackageError> {
    const MAX_LUA_ZIP_ENTRIES: usize = 2048;
    const MAX_LUA_TOTAL: usize = 4 * 1024 * 1024;
    if bytes.len() > MAX_PACKAGE {
        return Err(PackageError::TooLarge);
    }
    let entries = zip::entries_up_to(bytes, MAX_LUA_ZIP_ENTRIES)?;
    let mut out = Vec::new();
    let mut total = 0usize;
    for entry in &entries {
        if entry.name.ends_with('/') || !entry.name.ends_with(".lua") {
            continue;
        }
        if entry.size > MAX_TEXT as u64 {
            return Err(PackageError::TooLarge);
        }
        let data = zip::read(bytes, entry)?;
        total = total.saturating_add(data.len());
        if total > MAX_LUA_TOTAL {
            return Err(PackageError::TooLarge);
        }
        let text = String::from_utf8(data).map_err(|_| PackageError::Unreadable)?;
        out.push((entry.name.clone(), text));
    }
    Ok(out)
}

mod zip {
    use super::{MAX_ENTRIES, PackageError};

    const END: u32 = 0x0605_4b50;
    const CENTRAL: u32 = 0x0201_4b50;
    const LOCAL: u32 = 0x0403_4b50;

    pub struct Entry {
        pub name: String,
        method: u16,
        crc: u32,
        pub compressed: u64,
        pub size: u64,
        offset: usize,
    }

    fn u16_at(bytes: &[u8], at: usize) -> Result<u16, PackageError> {
        bytes
            .get(at..at + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .ok_or(PackageError::Unreadable)
    }

    fn u32_at(bytes: &[u8], at: usize) -> Result<u32, PackageError> {
        bytes
            .get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .ok_or(PackageError::Unreadable)
    }

    /// The entries of the central directory.
    pub fn entries(bytes: &[u8]) -> Result<Vec<Entry>, PackageError> {
        entries_up_to(bytes, MAX_ENTRIES)
    }

    pub fn entries_up_to(bytes: &[u8], max_entries: usize) -> Result<Vec<Entry>, PackageError> {
        // The end of central directory record, followed by a comment of at
        // most 65535 bytes.
        let lowest = bytes.len().saturating_sub(22 + 0xffff);
        let end = (lowest..=bytes.len().saturating_sub(22))
            .rev()
            .find(|&at| u32_at(bytes, at) == Ok(END))
            .ok_or(PackageError::Unreadable)?;
        let comment = u16_at(bytes, end + 20)? as usize;
        if end + 22 + comment != bytes.len() {
            return Err(PackageError::Unreadable);
        }
        let disk = u16_at(bytes, end + 4)?;
        let directory_disk = u16_at(bytes, end + 6)?;
        let on_disk = u16_at(bytes, end + 8)?;
        let total = u16_at(bytes, end + 10)?;
        let directory_size = u32_at(bytes, end + 12)?;
        let directory_offset = u32_at(bytes, end + 16)?;
        if disk != 0 || directory_disk != 0 || on_disk != total {
            return Err(PackageError::Unreadable);
        }
        if total == 0xffff || directory_size == u32::MAX || directory_offset == u32::MAX {
            return Err(PackageError::Unreadable);
        }
        if total as usize > max_entries {
            return Err(PackageError::TooLarge);
        }
        let directory_offset = directory_offset as usize;
        if directory_offset + directory_size as usize != end {
            return Err(PackageError::Unreadable);
        }
        let mut entries = Vec::with_capacity(total as usize);
        let mut at = directory_offset;
        for _ in 0..total {
            if u32_at(bytes, at)? != CENTRAL {
                return Err(PackageError::Unreadable);
            }
            let flags = u16_at(bytes, at + 8)?;
            let method = u16_at(bytes, at + 10)?;
            let crc = u32_at(bytes, at + 16)?;
            let compressed = u32_at(bytes, at + 20)?;
            let size = u32_at(bytes, at + 24)?;
            let name_length = u16_at(bytes, at + 28)? as usize;
            let extra_length = u16_at(bytes, at + 30)? as usize;
            let comment_length = u16_at(bytes, at + 32)? as usize;
            let start_disk = u16_at(bytes, at + 34)?;
            let offset = u32_at(bytes, at + 42)?;
            // Encrypted entries, and sizes deferred to ZIP64 records.
            if flags & 1 != 0
                || start_disk != 0
                || compressed == u32::MAX
                || size == u32::MAX
                || offset == u32::MAX
                || !matches!(method, 0 | 8)
            {
                return Err(PackageError::Unreadable);
            }
            let name = bytes
                .get(at + 46..at + 46 + name_length)
                .ok_or(PackageError::Unreadable)?;
            let name = String::from_utf8(name.to_vec()).map_err(|_| PackageError::Unreadable)?;
            if name.contains('\\')
                || name.starts_with('/')
                || name.split('/').any(|part| part == "..")
            {
                return Err(PackageError::Entry(name));
            }
            entries.push(Entry {
                name,
                method,
                crc,
                compressed: compressed as u64,
                size: size as u64,
                offset: offset as usize,
            });
            at += 46 + name_length + extra_length + comment_length;
        }
        if at != end {
            return Err(PackageError::Unreadable);
        }
        Ok(entries)
    }

    /// The decompressed bytes of an entry, checked against its size and
    /// CRC-32.
    pub fn read(bytes: &[u8], entry: &Entry) -> Result<Vec<u8>, PackageError> {
        let at = entry.offset;
        if u32_at(bytes, at)? != LOCAL {
            return Err(PackageError::Unreadable);
        }
        let name_length = u16_at(bytes, at + 26)? as usize;
        let extra_length = u16_at(bytes, at + 28)? as usize;
        let start = at + 30 + name_length + extra_length;
        let data = bytes
            .get(start..start + entry.compressed as usize)
            .ok_or(PackageError::Unreadable)?;
        let size = entry.size as usize;
        let content = match entry.method {
            0 => data.to_vec(),
            _ => miniz_oxide::inflate::decompress_to_vec_with_limit(data, size)
                .map_err(|_| PackageError::Unreadable)?,
        };
        if content.len() != size || crc32fast::hash(&content) != entry.crc {
            return Err(PackageError::Unreadable);
        }
        Ok(content)
    }
}

/// A writer of ZIP archives for tests and for exporting themes later.
#[cfg(test)]
pub(crate) mod testing {
    /// An archive of `(name, bytes, deflated)` entries.
    pub fn archive(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut directory = Vec::new();
        for (name, bytes, deflated) in entries {
            let data = if *deflated {
                miniz_oxide::deflate::compress_to_vec(bytes, 6)
            } else {
                bytes.to_vec()
            };
            let crc = crc32fast::hash(bytes);
            let offset = out.len() as u32;
            let method: u16 = if *deflated { 8 } else { 0 };
            let header = |signature: u32, central: bool| {
                let mut header = Vec::new();
                header.extend_from_slice(&signature.to_le_bytes());
                if central {
                    header.extend_from_slice(&20u16.to_le_bytes());
                }
                header.extend_from_slice(&20u16.to_le_bytes());
                header.extend_from_slice(&0x0800u16.to_le_bytes());
                header.extend_from_slice(&method.to_le_bytes());
                header.extend_from_slice(&[0; 4]);
                header.extend_from_slice(&crc.to_le_bytes());
                header.extend_from_slice(&(data.len() as u32).to_le_bytes());
                header.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                header.extend_from_slice(&(name.len() as u16).to_le_bytes());
                header.extend_from_slice(&0u16.to_le_bytes());
                if central {
                    // Comment length, disk, internal and external attributes.
                    header.extend_from_slice(&[0; 6]);
                    header.extend_from_slice(&0u32.to_le_bytes());
                    header.extend_from_slice(&offset.to_le_bytes());
                }
                header.extend_from_slice(name.as_bytes());
                header
            };
            out.extend_from_slice(&header(0x0403_4b50, false));
            out.extend_from_slice(&data);
            directory.extend_from_slice(&header(0x0201_4b50, true));
        }
        let directory_offset = out.len() as u32;
        out.extend_from_slice(&directory);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(directory.len() as u32).to_le_bytes());
        out.extend_from_slice(&directory_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    /// The header of a PNG image of the given size; enough for the checks,
    /// which read only the header.
    pub fn png(width: u32, height: u32) -> Vec<u8> {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend_from_slice(&width.to_be_bytes());
        png.extend_from_slice(&height.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        png
    }

    /// A valid manifest for `id`.
    pub fn manifest(id: &str) -> String {
        format!(
            r##"{{"id": "{id}", "name": "Nord", "version": "1.0.0", "author": "Example",
               "names": 1,
               "themes": [
                 {{"name": "Nord Light", "mode": "light", "colors": {{"background": "#eceff4"}}}},
                 {{"name": "Nord Dark", "mode": "dark", "colors": {{"background": "#2e3440"}}}}
               ]}}"##
        )
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{self, archive, manifest};
    use super::{PackageError, hash_hex, parse, valid_id};

    #[test]
    fn a_valid_package_is_read() {
        let manifest = manifest("org.example.nord").replacen(
            r#""names": 1,"#,
            r#""names": 1, "fonts": [{"file": "Inter.otf", "family": "Inter", "license": "OFL-1.1"}],"#,
            1,
        );
        let css = b"sidebar { background: #3b4252 }";
        let font = crate::shared::theme_fonts::testing::font();
        let bytes = archive(&[
            ("theme.json", manifest.as_bytes(), true),
            ("style.css", css, false),
            ("fonts/", b"", false),
            ("fonts/Inter.otf", &font, false),
            ("images/back.png", &testing::png(4, 4), true),
        ]);
        let package = parse(&bytes).unwrap();
        assert_eq!(package.manifest.id, "org.example.nord");
        assert_eq!(package.manifest.names, 1);
        assert_eq!(package.themes.len(), 2);
        assert!(package.themes[1].mode.is_dark());
        assert_eq!(
            package.style.as_deref(),
            Some("sidebar { background: #3b4252 }")
        );
        assert_eq!(package.fonts[0].name, "Inter.otf");
        assert_eq!(package.images[0].bytes, testing::png(4, 4));
        assert_eq!(package.hash, hash_hex(&bytes));
        assert_eq!(package.hash.len(), 96);
    }

    #[test]
    fn unexpected_entries_and_paths_are_refused() {
        let manifest = manifest("org.example.nord");
        for name in [
            "script.js",
            "../theme.json",
            "/style.css",
            "fonts/../theme.json",
            "fonts/sub/x.otf",
            "fonts/x.exe",
            "images/.hidden.png",
            "images\\x.png",
            "other/x.png",
        ] {
            let bytes = archive(&[
                ("theme.json", manifest.as_bytes(), false),
                (name, b"x", false),
            ]);
            assert!(
                matches!(parse(&bytes), Err(PackageError::Entry(_))),
                "{name}"
            );
        }
        // A repeated entry.
        let bytes = archive(&[
            ("theme.json", manifest.as_bytes(), false),
            ("theme.json", manifest.as_bytes(), false),
        ]);
        assert!(matches!(parse(&bytes), Err(PackageError::Entry(_))));
    }

    #[test]
    fn highly_compressed_entries_and_large_packages_are_refused() {
        let manifest = manifest("org.example.nord");
        let zeros = vec![0u8; 200_000];
        let bytes = archive(&[
            ("theme.json", manifest.as_bytes(), false),
            ("images/bomb.png", &zeros, true),
        ]);
        assert_eq!(
            parse(&bytes).unwrap_err(),
            PackageError::Ratio("images/bomb.png".into())
        );
        let large = vec![1u8; super::MAX_PACKAGE + 1];
        assert_eq!(parse(&large).unwrap_err(), PackageError::TooLarge);
    }

    #[test]
    fn fonts_and_images_are_checked_before_use() {
        let manifest = manifest("org.example.nord").replacen(
            r#""names": 1,"#,
            r#""names": 1, "fonts": [{"file": "A.ttf", "family": "A", "license": "OFL-1.1"}, {"file": "A.otf", "family": "A", "license": "OFL-1.1"}],"#,
            1,
        );
        let with = |name: &str, bytes: &[u8]| {
            parse(&archive(&[
                ("theme.json", manifest.as_bytes(), false),
                (name, bytes, false),
            ]))
        };
        let font = crate::shared::theme_fonts::testing::font();
        let both = archive(&[
            ("theme.json", manifest.as_bytes(), false),
            ("fonts/A.ttf", &font, false),
            ("fonts/A.otf", &font, false),
        ]);
        assert!(parse(&both).is_ok());
        // A font that only looks like one, and one named after a bundled
        // face, are refused.
        assert_eq!(
            with("fonts/A.ttf", &[0, 1, 0, 0, 9]).unwrap_err(),
            PackageError::Font("fonts/A.ttf".into())
        );
        let bundled = include_bytes!("../../assets/fonts/IBMPlexSans-Regular.ttf");
        assert_eq!(
            with("fonts/A.ttf", bundled).unwrap_err(),
            PackageError::FontName("fonts/A.ttf".into())
        );
        // A font need not be declared, nor its license given.
        let undeclared = archive(&[
            (
                "theme.json",
                super::testing::manifest("org.example.nord").as_bytes(),
                false,
            ),
            ("fonts/B.ttf", &font, false),
        ]);
        assert!(parse(&undeclared).is_ok());
        assert_eq!(
            with("fonts/A.otf", b"wOF2....").unwrap_err(),
            PackageError::Font("fonts/A.otf".into())
        );
        assert!(matches!(
            with("fonts/A.woff2", b"wOF2"),
            Err(PackageError::Entry(_))
        ));
        let plain = super::testing::manifest("org.example.nord");
        let image = archive(&[
            ("theme.json", plain.as_bytes(), false),
            ("images/a.png", &testing::png(4096, 4096), false),
        ]);
        assert!(parse(&image).is_ok());
        for (name, bytes) in [
            // Over 16 megapixels.
            ("images/a.png", testing::png(4097, 4096)),
            // Not what its extension says.
            ("images/a.jpg", testing::png(4, 4)),
            ("images/a.png", b"not an image".to_vec()),
        ] {
            assert_eq!(
                with(name, &bytes).unwrap_err(),
                PackageError::Image(name.into()),
                "{name}"
            );
        }
    }

    #[test]
    fn damaged_archives_are_refused() {
        let manifest = manifest("org.example.nord");
        let mut bytes = archive(&[("theme.json", manifest.as_bytes(), false)]);
        // A changed byte of the content fails the CRC.
        bytes[40] ^= 0xff;
        assert_eq!(parse(&bytes).unwrap_err(), PackageError::Unreadable);
        assert_eq!(parse(b"not a zip").unwrap_err(), PackageError::Unreadable);
        assert_eq!(parse(b"").unwrap_err(), PackageError::Unreadable);
    }

    #[test]
    fn manifests_are_checked() {
        let cases = [
            ("{}", "id"),
            (
                r#"{"id": "nord", "name": "N", "version": "1", "names": 1, "themes": [{"name": "A", "mode": "light"}]}"#,
                "id",
            ),
            (
                r#"{"id": "org.Example.nord", "name": "N", "version": "1", "names": 1, "themes": [{"name": "A", "mode": "light"}]}"#,
                "id",
            ),
            (
                r#"{"id": "org.example.nord", "version": "1", "names": 1, "themes": [{"name": "A", "mode": "light"}]}"#,
                "name",
            ),
            (
                r#"{"id": "org.example.nord", "name": "N", "version": "1", "themes": [{"name": "A", "mode": "light"}]}"#,
                "names",
            ),
            (
                r#"{"id": "org.example.nord", "name": "N", "version": "1", "names": 1, "themes": []}"#,
                "themes",
            ),
            (
                r#"{"id": "org.example.nord", "name": "N", "version": "1", "names": 1, "themes": [{"name": "A"}]}"#,
                "themes",
            ),
            (
                r#"{"id": "org.example.nord", "name": "N", "version": "1", "names": 1, "themes": [{"name": "A", "mode": "light"}], "fonts": [{"file": "Inter.otf", "family": "Inter", "license": "OFL-1.1"}]}"#,
                "fonts: Inter.otf",
            ),
        ];
        for (text, field) in cases {
            let bytes = archive(&[("theme.json", text.as_bytes(), false)]);
            assert_eq!(
                parse(&bytes).unwrap_err(),
                PackageError::Manifest(field.to_owned()),
                "{text}"
            );
        }
        let bytes = archive(&[("style.css", b"", false)]);
        assert_eq!(
            parse(&bytes).unwrap_err(),
            PackageError::Manifest("theme.json".into())
        );
    }

    #[test]
    fn identifiers_are_reverse_domain_names() {
        assert!(valid_id("org.example.nord"));
        assert!(valid_id("io.refmd.high-contrast"));
        for id in [
            "nord",
            "org..nord",
            ".org.nord",
            "org.nord.",
            "org.Nord",
            "org.no rd",
        ] {
            assert!(!valid_id(id), "{id}");
        }
        assert!(!valid_id(&format!("org.{}", "a".repeat(255))));
    }
}
