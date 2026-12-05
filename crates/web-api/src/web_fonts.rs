//! Builds the font subsets the web client loads on demand (docs/technology.md,
//! section 3.2), from a font already downloaded and checked
//! (`mix refmd.web_fonts`). Its code points that the bundled Latin font does
//! not cover are split into OpenType subsets with allsorts:
//!
//! 1. the characters of the interface's Japanese messages, loaded as soon as
//!    the interface is in Japanese;
//! 2. kana, punctuation, symbols, and full-width forms;
//! 3. the kanji of JIS X 0208 level 1, then of level 2, the most frequent
//!    first;
//! 4. everything else.
//!
//! Each subset is named by the first half of its SHA-384 hash and stored
//! beside a gzip copy; `manifest.json` lists each subset's file, hash, size,
//! and code point ranges, and the font's license is copied to `OFL.txt`.
//!
//! Usage: web-fonts --source FONT --latin FONT --catalog APP_YML --license
//! FILE --source-url URL --source-sha256 HEX --out DIR

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use allsorts::binary::read::ReadScope;
use allsorts::font_data::FontData;
use allsorts::subset::{CmapTarget, SubsetProfile, subset};
use allsorts::tables::cmap::Cmap;
use allsorts::tables::{FontTableProvider, NameTable};
use allsorts::tag;
use sha2::{Digest, Sha384};

/// Code points per subset, which keeps each to roughly 100–300 KB.
const CHUNK: usize = 600;

type Failure = Box<dyn std::error::Error>;

fn main() {
    if let Err(error) = run() {
        eprintln!("web-fonts: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Failure> {
    let mut options = BTreeMap::new();
    let mut args = std::env::args().skip(1);
    while let Some(name) = args.next() {
        let value = args.next().ok_or(format!("{name} needs a value"))?;
        options.insert(name.trim_start_matches("--").to_owned(), value);
    }
    let option = |name: &str| -> Result<&String, Failure> {
        options
            .get(name)
            .ok_or_else(|| format!("--{name} is missing").into())
    };
    let source = std::fs::read(option("source")?)?;
    let latin = std::fs::read(option("latin")?)?;
    let catalog = std::fs::read_to_string(option("catalog")?)?;
    let out = PathBuf::from(option("out")?);

    let font = Font::read(&source)?;
    let available: BTreeMap<u32, u16> = font.mappings()?;
    let covered: BTreeSet<u32> = Font::read(&latin)?.mappings()?.into_keys().collect();
    let mut remaining: BTreeSet<u32> = available
        .keys()
        .copied()
        .filter(|point| !covered.contains(point))
        .collect();

    let mut groups: Vec<(Option<&str>, Vec<Vec<u32>>)> = Vec::new();
    let interface: Vec<u32> = interface_code_points(&catalog)
        .into_iter()
        .filter(|point| remaining.contains(point))
        .collect();
    for point in &interface {
        remaining.remove(point);
    }
    groups.push((Some("ja"), vec![interface]));
    let (level1, level2) = jis_levels();
    let take = |remaining: &mut BTreeSet<u32>, points: &[u32]| -> Vec<u32> {
        let taken: BTreeSet<u32> = points
            .iter()
            .copied()
            .filter(|point| remaining.contains(point))
            .collect();
        for point in &taken {
            remaining.remove(point);
        }
        taken.into_iter().collect()
    };
    let level1 = take(&mut remaining, &level1);
    let level2 = take(&mut remaining, &level2);
    // Kana and symbols: everything below the CJK ideographs, and the
    // full-width and half-width forms.
    let symbols: Vec<u32> = remaining
        .iter()
        .copied()
        .filter(|point| *point < 0x3400 || (0xFF00..=0xFFEF).contains(point))
        .collect();
    for point in &symbols {
        remaining.remove(point);
    }
    groups.push((None, vec![symbols]));
    groups.push((None, chunks(&level1)));
    groups.push((None, chunks(&level2)));
    groups.push((None, chunks(&remaining.into_iter().collect::<Vec<_>>())));

    std::fs::create_dir_all(&out)?;
    let mut files: BTreeSet<String> = ["manifest.json", "OFL.txt"].map(str::to_owned).into();
    let mut entries = Vec::new();
    let mut total = 0;
    for (language, parts) in groups {
        for points in parts.into_iter().filter(|points| !points.is_empty()) {
            let mut glyphs = vec![0u16];
            for point in &points {
                let glyph = available[point];
                if !glyphs.contains(&glyph) {
                    glyphs.push(glyph);
                }
            }
            let data = font.subset(&glyphs)?;
            let digest = Sha384::digest(&data);
            let name = format!("{}.otf", hex(&digest[..16]));
            write(&out.join(&name), &data)?;
            gzip(&out.join(format!("{name}.gz")), &data)?;
            files.extend([name.clone(), format!("{name}.gz")]);
            eprintln!(
                "{name}: {} code points, {} KB",
                points.len(),
                data.len() / 1024
            );
            total += data.len();
            entries.push(serde_json::json!({
                "file": name,
                "sha384": hex(&digest),
                "size": data.len(),
                "ranges": ranges(&points),
                "language": language,
            }));
        }
    }
    let manifest = serde_json::json!({
        "family": font.family(),
        "source": { "url": option("source-url")?, "sha256": option("source-sha256")? },
        "license": "OFL-1.1",
        "subsets": entries,
    });
    write(&out.join("manifest.json"), manifest.to_string().as_bytes())?;
    std::fs::copy(option("license")?, out.join("OFL.txt"))?;
    for entry in std::fs::read_dir(&out)? {
        let entry = entry?;
        if !files.contains(&entry.file_name().to_string_lossy().into_owned()) {
            std::fs::remove_file(entry.path())?;
        }
    }
    eprintln!("{} subsets, {} KB in all", entries.len(), total / 1024);
    Ok(())
}

/// An OpenType font read with allsorts.
struct Font<'a> {
    data: FontData<'a>,
}

impl<'a> Font<'a> {
    fn read(bytes: &'a [u8]) -> Result<Self, Failure> {
        Ok(Self {
            data: ReadScope::new(bytes).read::<FontData<'_>>()?,
        })
    }

    /// The font's code points and their glyphs.
    fn mappings(&self) -> Result<BTreeMap<u32, u16>, Failure> {
        let provider = self.data.table_provider(0)?;
        let data = provider.read_table_data(tag::CMAP)?;
        let cmap = ReadScope::new(&data).read::<Cmap<'_>>()?;
        let (_, subtable) =
            allsorts::font::read_cmap_subtable(&cmap)?.ok_or("the font has no Unicode cmap")?;
        let mut mappings = BTreeMap::new();
        subtable.mappings_fn(|point, glyph| {
            if glyph != 0 {
                mappings.insert(point, glyph);
            }
        })?;
        Ok(mappings)
    }

    /// The font's family name.
    fn family(&self) -> Option<String> {
        let provider = self.data.table_provider(0).ok()?;
        let data = provider.read_table_data(tag::NAME).ok()?;
        let names = ReadScope::new(&data).read::<NameTable<'_>>().ok()?;
        names.string_for_id(NameTable::FONT_FAMILY_NAME)
    }

    /// A font with only `glyphs`, the first of which is `.notdef`, and a
    /// Unicode cmap of their characters.
    fn subset(&self, glyphs: &[u16]) -> Result<Vec<u8>, Failure> {
        let provider = self.data.table_provider(0)?;
        Ok(subset(
            &provider,
            glyphs,
            &SubsetProfile::Minimal,
            CmapTarget::Unicode,
        )?)
    }
}

/// The characters of the Japanese messages of the interface.
fn interface_code_points(catalog: &str) -> BTreeSet<u32> {
    catalog
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("ja:"))
        .filter_map(|value| {
            let value = value.trim();
            value.strip_prefix('"')?.strip_suffix('"')
        })
        .flat_map(str::chars)
        .map(u32::from)
        .collect()
}

/// The kanji of JIS X 0208 levels 1 and 2, from their EUC-JP codes: rows
/// 16–47 hold level 1, and rows 48–84 level 2.
fn jis_levels() -> (Vec<u32>, Vec<u32>) {
    let mut levels = (Vec::new(), Vec::new());
    for row in 16..=84u8 {
        for cell in 1..=94u8 {
            let bytes = [0xA0 + row, 0xA0 + cell];
            let (text, _, malformed) = encoding_rs::EUC_JP.decode(&bytes);
            let mut chars = text.chars();
            if let (false, Some(char), None) = (malformed, chars.next(), chars.next()) {
                if row < 48 {
                    levels.0.push(u32::from(char));
                } else {
                    levels.1.push(u32::from(char));
                }
            }
        }
    }
    levels
}

/// Sorted code points as compact hexadecimal ranges: `3041-3096,30fc`.
fn ranges(points: &[u32]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut points = points.to_vec();
    points.sort_unstable();
    let mut iter = points.into_iter().peekable();
    while let Some(start) = iter.next() {
        let mut end = start;
        while iter.peek() == Some(&(end + 1)) {
            end = iter.next().unwrap_or(end);
        }
        parts.push(if start == end {
            format!("{start:x}")
        } else {
            format!("{start:x}-{end:x}")
        });
    }
    parts.join(",")
}

fn chunks(points: &[u32]) -> Vec<Vec<u32>> {
    points.chunks(CHUNK).map(<[u32]>::to_vec).collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn write(path: &Path, data: &[u8]) -> Result<(), Failure> {
    std::fs::write(path, data)?;
    Ok(())
}

/// A gzip copy that the server sends to browsers that accept it.
fn gzip(path: &Path, data: &[u8]) -> Result<(), Failure> {
    let file = std::fs::File::create(path)?;
    let mut encoder = flate2::GzBuilder::new()
        .mtime(0)
        .write(file, flate2::Compression::best());
    encoder.write_all(data)?;
    encoder.finish()?;
    Ok(())
}
