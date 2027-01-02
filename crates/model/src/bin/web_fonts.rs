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
//! Each subset takes the bundled font's line metrics, so that a line keeps
//! its baseline whichever of the fonts draw it: GPUI places a line's
//! baseline by the largest ascent and descent among the fonts of its
//! glyphs, and the CJK fonts' metrics, taller above the baseline than the
//! Latin font's, put Japanese text about a pixel lower in its line than
//! English, as in a button.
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
    let line = LineMetrics::read(&latin)?;
    // Code points that the bundled font or an earlier subset covers.
    let mut covered: BTreeSet<u32> = Font::read(&latin)?.mappings()?.into_keys().collect();

    std::fs::create_dir_all(&out)?;
    let mut files: BTreeSet<String> = ["manifest.json".to_owned()].into();

    struct LoadedFont {
        source: Vec<u8>,
        family: String,
        available: BTreeMap<u32, u16>,
        language: Option<String>,
        interface_points: BTreeSet<u32>,
        groups: Vec<String>,
        url: String,
        sha256: String,
        license: String,
        license_file: String,
    }

    struct EmittedSubset {
        file: String,
        sha384: String,
        size: usize,
        points: Vec<u32>,
        family: String,
        language: Option<String>,
        languages: BTreeSet<String>,
    }

    let mut loaded = Vec::new();
    for spec in plan["fonts"].as_array().ok_or("the plan has no fonts")? {
        let source = std::fs::read(text(spec, "source")?)?;
        let font = Font::read(&source)?;
        let family = font.family().unwrap_or(text(spec, "family")?);
        let available = font.mappings()?;
        let language = spec["language"].as_str().map(str::to_owned);
        let groups: Vec<String> = spec["groups"]
            .as_array()
            .ok_or("a font has no groups")?
            .iter()
            .map(|group| {
                group
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| "a group is not a name".into())
            })
            .collect::<Result<_, Failure>>()?;
        let interface_points = if groups.iter().any(|g| g == "interface") {
            let catalog = std::fs::read_to_string(text(spec, "catalog")?)?;
            let lang = language
                .as_deref()
                .ok_or("the interface group needs a language")?;
            interface_code_points(&catalog, lang).into_iter().collect()
        } else {
            BTreeSet::new()
        };
        loaded.push(LoadedFont {
            source,
            family,
            available,
            language,
            interface_points,
            groups,
            url: text(spec, "url")?,
            sha256: text(spec, "sha256")?,
            license: text(spec, "license")?,
            license_file: text(spec, "license_file")?,
        });
    }

    let mut emitted: Vec<EmittedSubset> = Vec::new();
    let mut fonts = Vec::new();
    let mut total = 0;

    let emit_subset = |font: &Font<'_>,
                       available: &BTreeMap<u32, u16>,
                       family: &str,
                       group: &str,
                       points: Vec<u32>,
                       interface: Option<&str>,
                       covered: &mut BTreeSet<u32>,
                       files: &mut BTreeSet<String>,
                       total: &mut usize,
                       emitted: &mut Vec<EmittedSubset>|
     -> Result<(), Failure> {
        if points.is_empty() {
            return Ok(());
        }
        let mut glyphs = vec![0u16];
        for point in &points {
            let glyph = available[point];
            if !glyphs.contains(&glyph) {
                glyphs.push(glyph);
            }
        }
        let mut data = font.subset(&glyphs)?;
        line.apply(&mut data)?;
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
        *total += data.len();
        covered.extend(points.iter().copied());
        let mut languages = BTreeSet::new();
        if let Some(lang) = interface {
            languages.insert(lang.to_owned());
        }
        emitted.push(EmittedSubset {
            file: name,
            sha384: hex(&digest),
            size: data.len(),
            points,
            family: family.to_owned(),
            language: interface.map(str::to_owned),
            languages,
        });
        Ok(())
    };

    // Pass 1: emit every font's `interface` subset before any body groups so
    // shared ideographs (e.g. between `ja` and `zh-CN`) stay in interface
    // subsets rather than getting scattered across body chunks, while keeping
    // all subset ranges strictly disjoint.
    for item in &loaded {
        if !item.groups.iter().any(|g| g == "interface") {
            continue;
        }
        let font = Font::read(&item.source)?;
        let mut remaining: BTreeSet<u32> = item
            .available
            .keys()
            .copied()
            .filter(|point| !covered.contains(point))
            .collect();
        let points = take(&mut remaining, item.interface_points.iter().copied());
        emit_subset(
            &font,
            &item.available,
            &item.family,
            "interface",
            points,
            item.language.as_deref(),
            &mut covered,
            &mut files,
            &mut total,
            &mut emitted,
        )?;
    }

    // Tag every interface subset with every interface language whose catalog
    // uses any of its code points, so `wanted_for_language` preloads 100% of
    // that language's UI characters before first paint.
    for item in &loaded {
        let Some(lang) = item.language.as_deref() else {
            continue;
        };
        if item.interface_points.is_empty() {
            continue;
        }
        for subset in &mut emitted {
            if subset
                .points
                .iter()
                .any(|point| item.interface_points.contains(point))
            {
                subset.languages.insert(lang.to_owned());
            }
        }
    }

    // Pass 2: emit all remaining body groups in font order.
    for item in &loaded {
        let font = Font::read(&item.source)?;
        let mut remaining: BTreeSet<u32> = item
            .available
            .keys()
            .copied()
            .filter(|point| !covered.contains(point))
            .collect();
        for group in &item.groups {
            if group == "interface" {
                continue;
            }
            let parts = match group.as_str() {
                "symbols" => {
                    let points: Vec<u32> = remaining
                        .iter()
                        .copied()
                        .filter(|point| *point < 0x3400 || (0xFF00..=0xFFEF).contains(point))
                        .collect();
                    vec![take(&mut remaining, points)]
                }
                "jis-level-1" => chunks(&take(&mut remaining, jis_levels().0)),
                "jis-level-2" => chunks(&take(&mut remaining, jis_levels().1)),
                "rest" => {
                    let points: Vec<u32> = remaining.iter().copied().collect();
                    chunks(&take(&mut remaining, points))
                }
                other => return Err(format!("unknown group {other}").into()),
            };
            for points in parts {
                emit_subset(
                    &font,
                    &item.available,
                    &item.family,
                    group,
                    points,
                    None,
                    &mut covered,
                    &mut files,
                    &mut total,
                    &mut emitted,
                )?;
            }
        }
        std::fs::copy(&item.license, out.join(&item.license_file))?;
        files.insert(item.license_file.clone());
        fonts.push(serde_json::json!({
            "family": item.family,
            "source": { "url": item.url, "sha256": item.sha256 },
            "license": item.license_file,
        }));
    }

    let entries: Vec<Value> = emitted
        .into_iter()
        .map(|subset| {
            let languages: Vec<String> = subset.languages.into_iter().collect();
            serde_json::json!({
                "file": subset.file,
                "sha384": subset.sha384,
                "size": subset.size,
                "ranges": ranges(&subset.points),
                "language": subset.language,
                "languages": languages,
                "family": subset.family,
            })
        })
        .collect();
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

/// A font's line metrics: its ascent, descent, and line gap, in its units
/// per em, as `hhea` gives them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LineMetrics {
    units_per_em: u16,
    ascent: i16,
    descent: i16,
    line_gap: i16,
}

impl LineMetrics {
    fn read(font: &[u8]) -> Result<Self, Failure> {
        let head = table(font, b"head")?;
        let hhea = table(font, b"hhea")?;
        let i16_at = |table: &[u8], at: usize| i16::from_be_bytes([table[at], table[at + 1]]);
        Ok(Self {
            units_per_em: u16::from_be_bytes([head[18], head[19]]),
            ascent: i16_at(hhea, 4),
            descent: i16_at(hhea, 6),
            line_gap: i16_at(hhea, 8),
        })
    }

    /// Gives `font` these metrics, scaled to its units per em, in `hhea`
    /// and in the Windows metrics of `OS/2`, and its checksums again.
    fn apply(&self, font: &mut [u8]) -> Result<(), Failure> {
        let units = f32::from(LineMetrics::read(font)?.units_per_em);
        let scale =
            |value: i16| (f32::from(value) * units / f32::from(self.units_per_em)).round() as i16;
        let (ascent, descent, line_gap) = (
            scale(self.ascent),
            scale(self.descent),
            scale(self.line_gap),
        );
        let hhea = table_range(font, b"hhea")?;
        font[hhea.start + 4..hhea.start + 6].copy_from_slice(&ascent.to_be_bytes());
        font[hhea.start + 6..hhea.start + 8].copy_from_slice(&descent.to_be_bytes());
        font[hhea.start + 8..hhea.start + 10].copy_from_slice(&line_gap.to_be_bytes());
        if let Ok(os2) = table_range(font, b"OS/2") {
            let win_ascent = ascent.max(0).unsigned_abs();
            let win_descent = descent.min(0).unsigned_abs();
            font[os2.start + 74..os2.start + 76].copy_from_slice(&win_ascent.to_be_bytes());
            font[os2.start + 76..os2.start + 78].copy_from_slice(&win_descent.to_be_bytes());
        }
        checksum(font)
    }
}

/// A record of the table directory: the table's tag, the place of the
/// record, and the bytes the table spans.
type Record = ([u8; 4], usize, std::ops::Range<usize>);

/// The table directory's records.
fn records(font: &[u8]) -> Result<Vec<Record>, Failure> {
    let count = usize::from(u16::from_be_bytes(
        font.get(4..6).ok_or("not a font")?.try_into()?,
    ));
    (0..count)
        .map(|index| {
            let record = 12 + index * 16;
            let bytes = font
                .get(record..record + 16)
                .ok_or("a truncated table directory")?;
            let tag: [u8; 4] = bytes[0..4].try_into()?;
            let offset = u32::from_be_bytes(bytes[8..12].try_into()?) as usize;
            let length = u32::from_be_bytes(bytes[12..16].try_into()?) as usize;
            if offset + length > font.len() {
                return Err("a table past the font's end".into());
            }
            Ok((tag, record, offset..offset + length))
        })
        .collect()
}

fn table_range(font: &[u8], tag: &[u8; 4]) -> Result<std::ops::Range<usize>, Failure> {
    records(font)?
        .into_iter()
        .find(|(found, _, _)| found == tag)
        .map(|(_, _, range)| range)
        .ok_or_else(|| format!("no {} table", String::from_utf8_lossy(tag)).into())
}

fn table<'a>(font: &'a [u8], tag: &[u8; 4]) -> Result<&'a [u8], Failure> {
    Ok(&font[table_range(font, tag)?])
}

/// The OpenType checksum of `bytes`: the sum of their big-endian words,
/// the last padded with zeros.
fn sum(bytes: &[u8]) -> u32 {
    bytes.chunks(4).fold(0u32, |total, word| {
        let mut padded = [0u8; 4];
        padded[..word.len()].copy_from_slice(word);
        total.wrapping_add(u32::from_be_bytes(padded))
    })
}

/// Sets each table's checksum and the font's `head` adjustment again.
fn checksum(font: &mut [u8]) -> Result<(), Failure> {
    let head = table_range(font, b"head")?;
    font[head.start + 8..head.start + 12].copy_from_slice(&[0; 4]);
    for (_, record, range) in records(font)? {
        let checksum = sum(&font[range]);
        font[record + 4..record + 8].copy_from_slice(&checksum.to_be_bytes());
    }
    let adjustment = 0xB1B0_AFBAu32.wrapping_sub(sum(font));
    font[head.start + 8..head.start + 12].copy_from_slice(&adjustment.to_be_bytes());
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::{LineMetrics, checksum, records, sum, table_range};

    /// Builds a minimal valid OpenType font with `head`, `hhea`, and `OS/2`
    /// tables so tests stay self-contained without reading another crate's assets.
    fn latin() -> Vec<u8> {
        let mut head = vec![0u8; 56]; // 54 bytes padded to 4-byte boundary
        head[18..20].copy_from_slice(&1000u16.to_be_bytes()); // unitsPerEm = 1000

        let mut hhea = vec![0u8; 36];
        hhea[4..6].copy_from_slice(&1025i16.to_be_bytes()); // ascent
        hhea[6..8].copy_from_slice(&(-275i16).to_be_bytes()); // descent
        hhea[8..10].copy_from_slice(&0i16.to_be_bytes()); // lineGap

        let mut os2 = vec![0u8; 96];
        os2[68..70].copy_from_slice(&1025i16.to_be_bytes()); // sTypoAscender
        os2[70..72].copy_from_slice(&(-275i16).to_be_bytes()); // sTypoDescender
        os2[72..74].copy_from_slice(&0i16.to_be_bytes()); // sTypoLineGap
        os2[74..76].copy_from_slice(&1025u16.to_be_bytes()); // usWinAscent
        os2[76..78].copy_from_slice(&275u16.to_be_bytes()); // usWinDescent

        let tables: [(&[u8; 4], &[u8]); 3] = [(b"OS/2", &os2), (b"head", &head), (b"hhea", &hhea)];
        let num_tables = tables.len() as u16;
        let header_len = 12 + tables.len() * 16;
        let mut font = Vec::new();
        font.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        font.extend_from_slice(&num_tables.to_be_bytes());
        font.extend_from_slice(&0u16.to_be_bytes());
        font.extend_from_slice(&0u16.to_be_bytes());
        font.extend_from_slice(&0u16.to_be_bytes());

        let mut offset = header_len as u32;
        for (tag, data) in tables {
            font.extend_from_slice(tag);
            font.extend_from_slice(&0u32.to_be_bytes()); // checksum filled below
            font.extend_from_slice(&offset.to_be_bytes());
            font.extend_from_slice(&(data.len() as u32).to_be_bytes());
            offset += data.len() as u32;
        }
        for (_, data) in tables {
            font.extend_from_slice(data);
        }
        checksum(&mut font).unwrap();
        font
    }

    /// Whether every table's checksum and the font's adjustment hold.
    fn checksums_hold(font: &[u8]) -> bool {
        let head = table_range(font, b"head").unwrap();
        let mut zeroed = font.to_vec();
        zeroed[head.start + 8..head.start + 12].copy_from_slice(&[0; 4]);
        let tables = records(font)
            .unwrap()
            .into_iter()
            .all(|(_, record, range)| {
                u32::from_be_bytes(font[record + 4..record + 8].try_into().unwrap())
                    == sum(&zeroed[range])
            });
        let adjustment =
            u32::from_be_bytes(font[head.start + 8..head.start + 12].try_into().unwrap());
        tables && adjustment == 0xB1B0_AFBAu32.wrapping_sub(sum(&zeroed))
    }

    /// A font given another's line metrics reads them back, scaled to its
    /// own units per em, with its checksums whole.
    #[test]
    fn subsets_take_the_latin_fonts_line_metrics() {
        let mut font = latin();
        assert!(checksums_hold(&font));
        let taller = LineMetrics {
            units_per_em: 2000,
            ascent: 2320,
            descent: -576,
            line_gap: 0,
        };
        taller.apply(&mut font).unwrap();
        assert_eq!(
            LineMetrics::read(&font).unwrap(),
            LineMetrics {
                units_per_em: 1000,
                ascent: 1160,
                descent: -288,
                line_gap: 0,
            }
        );
        let os2 = table_range(&font, b"OS/2").unwrap();
        assert_eq!(
            &font[os2.start + 74..os2.start + 78],
            &[0x04, 0x88, 0x01, 0x20]
        );
        assert!(checksums_hold(&font));
        // And back again.
        LineMetrics::read(&latin())
            .unwrap()
            .apply(&mut font)
            .unwrap();
        assert_eq!(
            LineMetrics::read(&font).unwrap(),
            LineMetrics::read(&latin()).unwrap()
        );
        checksum(&mut font).unwrap();
        assert!(checksums_hold(&font));
    }
}
