//! Theme packages (themes section 2): ZIP archives with the extension
//! `.refmd-theme` holding a manifest with design tokens, an optional
//! stylesheet, fonts, and images. A package is data: it is read with strict
//! limits, and anything unexpected makes it invalid rather than ignored.

use gpui_kit::component::ThemeConfig;
use refmd_plugins::sanitize::raster_size;
use serde_json::Value;

use crate::shared::theme_settings::{Setting, parse_settings};

/// The largest package (themes section 2).
pub const MAX_PACKAGE: usize = refmd_model::THEME_MAX_PACKAGE;
/// The most bytes all entries may hold once decompressed.
pub const MAX_CONTENT: usize = refmd_model::THEME_MAX_CONTENT;
/// The most entries of a package.
pub const MAX_ENTRIES: usize = refmd_model::THEME_MAX_ENTRIES;
/// The largest compression ratio of an entry (themes section 2).
const MAX_RATIO: u64 = 100;
/// The largest manifest and stylesheet.
const MAX_TEXT: usize = refmd_model::THEME_MAX_TEXT;
/// The most design token sets of a package.
const MAX_THEMES: usize = refmd_model::THEME_MAX_THEMES;
/// The most pixels of an image (themes section 7).
pub const MAX_IMAGE_PIXELS: u64 = 16 * 1024 * 1024;
/// The newest version of the list of names (themes section 4.3) this client
/// knows.
pub const NAMES_VERSION: u64 = refmd_model::THEME_NAMES_VERSION;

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

impl From<refmd_model::zip::ZipError> for PackageError {
    fn from(error: refmd_model::zip::ZipError) -> Self {
        match error {
            refmd_model::zip::ZipError::TooLarge => Self::TooLarge,
            refmd_model::zip::ZipError::Unreadable => Self::Unreadable,
            refmd_model::zip::ZipError::Entry(path) => Self::Entry(path),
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
    crate::shared::text::sha384_hex(bytes)
}

/// Reads and checks a package.
pub fn parse(bytes: &[u8]) -> Result<ThemePackage, PackageError> {
    if bytes.len() > MAX_PACKAGE {
        return Err(PackageError::TooLarge);
    }
    let entries = refmd_model::zip::entries_up_to(bytes, MAX_ENTRIES)?;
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
        let data = refmd_model::zip::read(bytes, entry)?;
        match place {
            Place::Manifest => manifest_text = Some(text(data, &entry.name)?),
            Place::Style => style = Some(text(data, &entry.name)?),
            Place::Font(name) => {
                if !is_font(&data) {
                    return Err(PackageError::Font(entry.name.clone()));
                }
                // Only the font as written out again reaches a text system.
                let checked =
                    crate::shared::theme_fonts::check(&data).map_err(|error| match error {
                        crate::shared::theme_fonts::FontError::Unreadable => {
                            PackageError::Font(entry.name.clone())
                        }
                        crate::shared::theme_fonts::FontError::Reserved(_) => {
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
    refmd_model::is_theme_font_signature(data)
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

use refmd_model::ThemeEntryPlace as Place;

/// Where an entry belongs, or `None` if the format does not allow it.
fn place(path: &str) -> Option<Place> {
    refmd_model::classify_theme_entry(path)
}

/// Whether a theme identifier is a reverse domain name of at most 255 bytes.
pub fn valid_id(id: &str) -> bool {
    refmd_model::is_valid_theme_id(id)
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
                Ok::<_, PackageError>(FontLicense {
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

/// A writer of ZIP archives for tests and for exporting themes later.
#[cfg(test)]
pub(crate) mod testing {
    /// An archive of `(name, bytes, deflated)` entries.
    pub fn archive(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
        refmd_model::zip::write_entries(entries).expect("test ZIP archive within limits")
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
        let bundled = crate::LATIN_FONT;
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

    #[rstest::rstest]
    #[case::parent_traversal("../theme.json")]
    #[case::nested_parent_traversal("fonts/../evil.ttf")]
    #[case::absolute_path("/etc/passwd")]
    #[case::backslash_path("fonts\\evil.ttf")]
    fn path_traversal_entries_are_rejected(#[case] path: &str) {
        let bytes = archive(&[
            ("theme.json", manifest("org.example.nord").as_bytes(), false),
            (path, b"payload", false),
        ]);
        assert!(matches!(parse(&bytes), Err(PackageError::Entry(_))));
    }

    #[test]
    fn invalid_utf8_stylesheet_is_rejected() {
        let bytes = archive(&[
            ("theme.json", manifest("org.example.nord").as_bytes(), false),
            ("style.css", &[0xff, 0xfe, 0x00, 0x80], false),
        ]);
        assert!(parse(&bytes).is_err());
    }

    #[rstest::rstest]
    #[case::below_limit(refmd_model::THEME_MAX_TEXT - 1, true)]
    #[case::at_limit(refmd_model::THEME_MAX_TEXT, true)]
    #[case::above_limit(refmd_model::THEME_MAX_TEXT + 1, false)]
    fn stylesheet_text_size_bva(#[case] css_len: usize, #[case] should_succeed: bool) {
        // Fill with valid ASCII whitespace/comment-safe spaces so CSS is valid UTF-8.
        let css = vec![b' '; css_len];
        let bytes = archive(&[
            ("theme.json", manifest("org.example.nord").as_bytes(), false),
            ("style.css", &css, false),
        ]);
        let res = parse(&bytes);
        if should_succeed {
            assert!(res.is_ok(), "expected Ok at len {css_len}, got {res:?}");
        } else {
            assert_eq!(res.unwrap_err(), PackageError::TooLarge);
        }
    }

    #[rstest::rstest]
    #[case::below_package_limit(refmd_model::THEME_MAX_PACKAGE - 1, false)]
    #[case::at_package_limit(refmd_model::THEME_MAX_PACKAGE, false)]
    #[case::above_package_limit(refmd_model::THEME_MAX_PACKAGE + 1, true)]
    fn package_size_bva(#[case] len: usize, #[case] is_too_large: bool) {
        let bytes = vec![0u8; len];
        let err = parse(&bytes).unwrap_err();
        if is_too_large {
            assert_eq!(err, PackageError::TooLarge);
        } else {
            assert_eq!(err, PackageError::Unreadable);
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]

        #[test]
        fn theme_package_and_zip_parsers_never_panic(
            bytes in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..512),
        ) {
            let _ = parse(&bytes);
            if let Ok(entries) = refmd_model::zip::entries_up_to(&bytes, 64) {
                for entry in entries.iter().take(4) {
                    let _ = refmd_model::zip::read(&bytes, entry);
                }
            }
        }

        #[test]
        fn mutated_valid_theme_package_never_panics(
            flips in proptest::collection::vec((0usize..512, proptest::prelude::any::<u8>()), 1..12),
        ) {
            let mut bytes = archive(&[
                ("theme.json", manifest("org.example.nord").as_bytes(), false),
                ("style.css", b"window { padding: 4px }", false),
            ]);
            let len = bytes.len();
            for (pos, xor) in flips {
                bytes[pos % len] ^= xor;
            }
            let _ = parse(&bytes);
        }
    }
}
