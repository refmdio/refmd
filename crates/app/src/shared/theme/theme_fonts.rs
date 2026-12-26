//! Checking the fonts of theme packages before any text system sees them
//! (themes sections 7 and 8). A font is read in full by allsorts, a parser
//! written in safe Rust, and written out again with all of its glyphs; only
//! the written-out font is given to the platform's text system, so that a
//! damaged or hostile font cannot reach CoreText or DirectWrite as it came.
//! A font that does not survive this, or that names itself after a face the
//! client relies on, is refused.

use allsorts::binary::read::ReadScope;
use allsorts::subset::{CmapTarget, SubsetProfile, subset};
use allsorts::tables::cmap::Cmap;
use allsorts::tables::{FontTableProvider, MaxpTable, NameTable, OpenTypeFont};
use allsorts::tag;

/// The families the client bundles and draws protected surfaces with, and
/// those the web client loads (lib/mix/tasks/refmd.web_fonts.ex). A theme
/// font must not take their names, or it would replace them.
pub const BUNDLED_FAMILIES: [&str; 3] = ["IBM Plex Sans", "IBM Plex Mono", "Noto Sans JP"];

/// The PostScript names of the bundled faces.
const BUNDLED_POSTSCRIPT: [&str; 4] = ["IBMPlexSans", "IBMPlexMono", "NotoSansJP", "NotoSansCJK"];

/// Why a font is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontError {
    /// The font could not be read, or written out again.
    Unreadable,
    /// The font takes the name of a face the client relies on, given here.
    Reserved(String),
}

/// A checked font: written out again from what allsorts read, with the
/// names it gives itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckedFont {
    pub bytes: Vec<u8>,
    pub family: Option<String>,
}

/// Whether a name is one the client relies on: a bundled family, alone or
/// with a style (`IBM Plex Sans Bold`), a bundled PostScript name, or a
/// system alias, which starts with a dot (`.SystemUIFont`).
pub fn reserved(name: &str) -> bool {
    let name = name.trim();
    let lower = name.to_lowercase();
    name.starts_with('.')
        || BUNDLED_FAMILIES.iter().any(|family| {
            let family = family.to_lowercase();
            lower == family || lower.starts_with(&format!("{family} "))
        })
        || BUNDLED_POSTSCRIPT.iter().any(|prefix| {
            let prefix = prefix.to_lowercase();
            lower == prefix || lower.starts_with(&format!("{prefix}-"))
        })
}

/// The names a font gives itself: its family, full, PostScript,
/// typographic family, and WWS family names.
fn names(provider: &impl FontTableProvider) -> Result<Vec<String>, FontError> {
    let data = provider
        .read_table_data(tag::NAME)
        .map_err(|_| FontError::Unreadable)?;
    let table = ReadScope::new(&data)
        .read::<NameTable<'_>>()
        .map_err(|_| FontError::Unreadable)?;
    Ok([
        NameTable::FONT_FAMILY_NAME,
        NameTable::FULL_FONT_NAME,
        NameTable::POSTSCRIPT_NAME,
        NameTable::TYPOGRAPHIC_FAMILY_NAME,
        NameTable::WWS_FAMILY_NAME,
    ]
    .into_iter()
    .filter_map(|id| table.string_for_id(id))
    .collect())
}

/// Reads a font in full and writes it out again with all of its glyphs.
/// Only the first face of a collection is kept.
pub fn check(bytes: &[u8]) -> Result<CheckedFont, FontError> {
    let data = ReadScope::new(bytes)
        .read::<OpenTypeFont<'_>>()
        .map_err(|_| FontError::Unreadable)?;
    let provider = data.table_provider(0).map_err(|_| FontError::Unreadable)?;
    let names = names(&provider)?;
    if let Some(name) = names.iter().find(|name| reserved(name)) {
        return Err(FontError::Reserved(name.clone()));
    }
    let maxp = provider
        .read_table_data(tag::MAXP)
        .map_err(|_| FontError::Unreadable)?;
    let glyphs = ReadScope::new(&maxp)
        .read::<MaxpTable>()
        .map_err(|_| FontError::Unreadable)?
        .num_glyphs;
    if glyphs == 0 {
        return Err(FontError::Unreadable);
    }
    let all: Vec<u16> = (0..glyphs).collect();
    let written = subset(
        &provider,
        &all,
        &SubsetProfile::Minimal,
        CmapTarget::Unicode,
    )
    .map_err(|_| FontError::Unreadable)?;
    // What was written must read back, with a Unicode cmap and the same
    // glyphs.
    let reread = ReadScope::new(&written)
        .read::<OpenTypeFont<'_>>()
        .map_err(|_| FontError::Unreadable)?;
    let provider = reread
        .table_provider(0)
        .map_err(|_| FontError::Unreadable)?;
    let cmap = provider
        .read_table_data(tag::CMAP)
        .map_err(|_| FontError::Unreadable)?;
    let cmap = ReadScope::new(&cmap)
        .read::<Cmap<'_>>()
        .map_err(|_| FontError::Unreadable)?;
    allsorts::font::read_cmap_subtable(&cmap)
        .map_err(|_| FontError::Unreadable)?
        .ok_or(FontError::Unreadable)?;
    let maxp = provider
        .read_table_data(tag::MAXP)
        .map_err(|_| FontError::Unreadable)?;
    let reread_glyphs = ReadScope::new(&maxp)
        .read::<MaxpTable>()
        .map_err(|_| FontError::Unreadable)?
        .num_glyphs;
    if reread_glyphs != glyphs {
        return Err(FontError::Unreadable);
    }
    let family = self::names(&provider)
        .ok()
        .and_then(|names| names.into_iter().next());
    Ok(CheckedFont {
        bytes: written,
        family,
    })
}

#[cfg(test)]
pub(crate) mod testing {
    /// A small real font of a family the client does not bundle: a few
    /// glyphs of IBM Plex Mono, renamed.
    pub fn font() -> Vec<u8> {
        use allsorts::binary::read::ReadScope;
        use allsorts::subset::{CmapTarget, SubsetProfile, subset};
        use allsorts::tables::OpenTypeFont;
        let source = crate::MONO_FONT;
        let data = ReadScope::new(source).read::<OpenTypeFont<'_>>().unwrap();
        let provider = data.table_provider(0).unwrap();
        let glyphs: Vec<u16> = (0..40).collect();
        let mut bytes = subset(
            &provider,
            &glyphs,
            &SubsetProfile::Minimal,
            CmapTarget::Unicode,
        )
        .unwrap();
        // Rename it in place, in both encodings of the name table.
        let replace = |bytes: &mut Vec<u8>, from: &[u8], to: &[u8]| {
            let mut at = 0;
            while let Some(found) = bytes[at..].windows(from.len()).position(|w| w == from) {
                let start = at + found;
                bytes[start..start + to.len()].copy_from_slice(to);
                at = start + from.len();
            }
        };
        replace(&mut bytes, b"IBM", b"Tst");
        replace(&mut bytes, b"\0I\0B\0M", b"\0T\0s\0t");
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::{FontError, check, reserved};

    #[test]
    fn fonts_are_written_out_again_before_use() {
        let font = super::testing::font();
        let checked = check(&font).unwrap();
        assert!(
            checked
                .family
                .as_deref()
                .unwrap()
                .starts_with("Tst Plex Mono")
        );
        // What is written out reads back the same way.
        assert_eq!(
            check(&checked.bytes).unwrap().bytes.len(),
            checked.bytes.len()
        );
    }

    #[test]
    fn damaged_fonts_are_refused() {
        let font = super::testing::font();
        assert_eq!(check(&font[..font.len() / 3]), Err(FontError::Unreadable));
        assert_eq!(check(b"OTTO not a font"), Err(FontError::Unreadable));
        let mut scrambled = font.clone();
        for byte in scrambled.iter_mut().skip(12).step_by(7) {
            *byte ^= 0x5a;
        }
        assert!(check(&scrambled).is_err());
    }

    #[test]
    fn fonts_cannot_take_the_names_of_bundled_faces() {
        let bundled = crate::LATIN_FONT;
        assert!(matches!(check(bundled), Err(FontError::Reserved(_))));
        for name in [
            "IBM Plex Sans",
            "ibm plex mono",
            "IBM Plex Sans SemiBold",
            "Noto Sans JP",
            "IBMPlexSans-Regular",
            ".SystemUIFont",
        ] {
            assert!(reserved(name), "{name}");
        }
        for name in ["Inter", "IBM Plexus", "Noto Serif", "Plex Sans"] {
            assert!(!reserved(name), "{name}");
        }
    }

    #[rstest::rstest]
    #[case::empty(Vec::new())]
    #[case::single_byte(vec![0x00])]
    #[case::sfnt_magic_only(vec![0x00, 0x01, 0x00, 0x00])]
    #[case::sfnt_header_only(vec![0x00, 0x01, 0x00, 0x00, 0x00, 0x04, 0x00, 0x40, 0x00, 0x02, 0x00, 0x00])]
    #[case::oversized_garbage(vec![0xAB; 256 * 1024])]
    fn malformed_or_boundary_font_bytes_return_unreadable(#[case] bytes: Vec<u8>) {
        assert_eq!(check(&bytes), Err(FontError::Unreadable));
    }

    #[rstest::rstest]
    #[case::header_cutoff(12)]
    #[case::half_font(512)]
    #[case::missing_last_byte(usize::MAX)]
    fn truncated_valid_font_never_panics(#[case] cut: usize) {
        let font = super::testing::font();
        let len = if cut == usize::MAX {
            font.len() - 1
        } else {
            cut.min(font.len())
        };
        assert!(check(&font[..len]).is_err());
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(32))]

        #[test]
        fn mutated_sfnt_directory_and_tables_never_panic(
            mutations in proptest::collection::vec((0usize..4096, proptest::prelude::any::<u8>()), 1..16),
            truncate_at in 0usize..4096,
        ) {
            let mut font = super::testing::font();
            let len = font.len();
            for (pos, xor) in mutations {
                let idx = pos % len;
                font[idx] ^= xor;
            }
            let cut = truncate_at.min(len);
            let _ = check(&font[..cut]);
            let _ = check(&font);
        }
    }
}
