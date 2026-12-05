//! Builds the font subsets the web client loads on demand (docs/technology.md,
//! section 3.2), from fonts already downloaded and checked
//! (`mix refmd.web_fonts`), as a plan lists them. Each font's code points
//! that the bundled Latin font and the fonts before it do not cover are split
//! into OpenType subsets with allsorts, by the font's groups, most needed
//! first:
//!
//! - `interface`: the characters of the interface's messages in the font's
//!   language, loaded as soon as the interface is in that language;
//! - `symbols`: everything below the CJK ideographs, and the full-width and
//!   half-width forms;
//! - `jis-level-1` and `jis-level-2`: the kanji of JIS X 0208 by level, the
//!   most frequent first;
//! - `rest`: everything else.
//!
//! Each subset is named by the first half of its SHA-384 hash and stored
//! beside a gzip copy; `manifest.json` lists each subset's file, hash, size,
//! code point ranges, and family, and each font's license is copied beside
//! them.
//!
//! Usage: web-fonts --plan PLAN.json, with
//! `{"latin", "out", "fonts": [{"family", "language", "catalog", "source",
//! "url", "sha256", "license", "license_file", "groups"}]}`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use allsorts::binary::read::ReadScope;
use allsorts::font_data::FontData;
use allsorts::subset::{CmapTarget, SubsetProfile, subset};
use allsorts::tables::cmap::Cmap;
use allsorts::tables::{FontTableProvider, NameTable};
use allsorts::tag;
use serde_json::Value;
use sha2::{Digest, Sha384};

/// Code points per subset of the split groups, which keeps each to roughly
/// 100–300 KB.
const CHUNK: usize = 600;

type Failure = Box<dyn std::error::Error>;

fn main() {
    if let Err(error) = run() {
        eprintln!("web-fonts: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Failure> {
    let mut args = std::env::args().skip(1);
    let plan = match (args.next().as_deref(), args.next()) {
        (Some("--plan"), Some(path)) => path,
        _ => return Err("usage: web-fonts --plan PLAN.json".into()),
    };
    let plan: Value = serde_json::from_slice(&std::fs::read(plan)?)?;
    let text = |value: &Value, name: &str| -> Result<String, Failure> {
        value[name]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("the plan has no {name}").into())
    };
    let out = PathBuf::from(text(&plan, "out")?);
    let latin = std::fs::read(text(&plan, "latin")?)?;
    // Code points that the bundled font or an earlier subset covers.
    let mut covered: BTreeSet<u32> = Font::read(&latin)?.mappings()?.into_keys().collect();

    std::fs::create_dir_all(&out)?;
    let mut files: BTreeSet<String> = ["manifest.json".to_owned()].into();
    let mut entries = Vec::new();
    let mut fonts = Vec::new();
    let mut total = 0;
    for spec in plan["fonts"].as_array().ok_or("the plan has no fonts")? {
        let source = std::fs::read(text(spec, "source")?)?;
        let font = Font::read(&source)?;
        let family = font.family().unwrap_or(text(spec, "family")?);
        let available = font.mappings()?;
        let mut remaining: BTreeSet<u32> = available
            .keys()
            .copied()
            .filter(|point| !covered.contains(point))
            .collect();
        let language = spec["language"].as_str();
        for group in spec["groups"].as_array().ok_or("a font has no groups")? {
            let group = group.as_str().ok_or("a group is not a name")?;
            let (parts, interface) = match group {
                "interface" => {
                    let catalog = std::fs::read_to_string(text(spec, "catalog")?)?;
                    let language = language.ok_or("the interface group needs a language")?;
                    let points = take(&mut remaining, interface_code_points(&catalog, language));
                    (vec![points], Some(language))
                }
                "symbols" => {
                    let points: Vec<u32> = remaining
                        .iter()
                        .copied()
                        .filter(|point| *point < 0x3400 || (0xFF00..=0xFFEF).contains(point))
                        .collect();
                    (vec![take(&mut remaining, points)], None)
                }
                "jis-level-1" => (chunks(&take(&mut remaining, jis_levels().0)), None),
                "jis-level-2" => (chunks(&take(&mut remaining, jis_levels().1)), None),
                "rest" => {
                    let points: Vec<u32> = remaining.iter().copied().collect();
                    (chunks(&take(&mut remaining, points)), None)
                }
                other => return Err(format!("unknown group {other}").into()),
            };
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
                    "{family} {group}: {name}, {} code points, {} KB",
                    points.len(),
                    data.len() / 1024
                );
                total += data.len();
                covered.extend(points.iter().copied());
                entries.push(serde_json::json!({
                    "file": name,
                    "sha384": hex(&digest),
                    "size": data.len(),
                    "ranges": ranges(&points),
                    "language": interface,
                    "family": family,
                }));
            }
        }
        let license_file = text(spec, "license_file")?;
        std::fs::copy(text(spec, "license")?, out.join(&license_file))?;
        files.insert(license_file.clone());
        fonts.push(serde_json::json!({
            "family": family,
            "source": { "url": text(spec, "url")?, "sha256": text(spec, "sha256")? },
            "license": license_file,
        }));
    }
    let manifest = serde_json::json!({ "fonts": fonts, "subsets": entries });
    write(&out.join("manifest.json"), manifest.to_string().as_bytes())?;
    for entry in std::fs::read_dir(&out)? {
        let entry = entry?;
        if !files.contains(&entry.file_name().to_string_lossy().into_owned()) {
            std::fs::remove_file(entry.path())?;
        }
    }
    eprintln!("{} subsets, {} KB in all", entries.len(), total / 1024);
    Ok(())
}

/// Removes `points` that are still remaining, and returns them in order.
fn take(remaining: &mut BTreeSet<u32>, points: impl IntoIterator<Item = u32>) -> Vec<u32> {
    let taken: BTreeSet<u32> = points
        .into_iter()
        .filter(|point| remaining.remove(point))
        .collect();
    taken.into_iter().collect()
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

/// The characters of the interface's messages in `language`: the `ja:`
/// values of a catalog of every language, or every value of the language's
/// own catalog file.
fn interface_code_points(catalog: &str, language: &str) -> Vec<u32> {
    let prefix = format!("{language}:");
    let own = !catalog
        .lines()
        .any(|line| line.trim_start().starts_with(&prefix));
    catalog
        .lines()
        .filter_map(|line| {
            let line = line.trim_start();
            match line.strip_prefix(&prefix) {
                Some(value) => Some(value),
                None if own => line.split_once(':').map(|(_, value)| value),
                None => None,
            }
        })
        .filter_map(|value| value.trim().strip_prefix('"')?.strip_suffix('"'))
        .flat_map(str::chars)
        .map(u32::from)
        .collect::<BTreeSet<u32>>()
        .into_iter()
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
