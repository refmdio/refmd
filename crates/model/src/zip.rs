//! Bounded single-disk, unencrypted, non-ZIP64 reader and writer for stored or
//! deflated ZIP archives.
//!
//! Shared across theme packages, Neovim Lua plugin archives, workspace ZIP
//! import, and browser ZIP export.

use std::fmt;

const END: u32 = 0x0605_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const LOCAL: u32 = 0x0403_4b50;
const UTF8_NAMES: u16 = 1 << 11;

/// Why a ZIP archive or entry was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZipError {
    TooLarge,
    Unreadable,
    Entry(String),
}

impl fmt::Display for ZipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "ZIP archive exceeds size or entry limit"),
            Self::Unreadable => write!(f, "not a valid ZIP archive"),
            Self::Entry(name) => write!(f, "unsafe ZIP entry path: {name}"),
        }
    }
}

impl std::error::Error for ZipError {}

/// A validated central-directory entry in a ZIP archive.
#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    method: u16,
    crc: u32,
    pub compressed: u64,
    pub size: u64,
    offset: usize,
}

/// Raw central-directory entry metadata before caller-specific filtering.
///
/// Used by importers that want to skip individual entries (e.g. non-UTF-8
/// names, encrypted entries, or oversized files) rather than aborting the
/// entire archive.
#[derive(Clone, Copy, Debug)]
pub struct RawEntry<'a> {
    pub raw_name: &'a [u8],
    pub flags: u16,
    pub method: u16,
    pub crc: u32,
    pub compressed: u32,
    pub size: u32,
    pub start_disk: u16,
    pub offset: u32,
}

impl<'a> RawEntry<'a> {
    /// Converts a validated raw entry into an [`Entry`] readable with [`read`].
    pub fn into_entry(self, name: String) -> Entry {
        Entry {
            name,
            method: self.method,
            crc: self.crc,
            compressed: u64::from(self.compressed),
            size: u64::from(self.size),
            offset: self.offset as usize,
        }
    }
}

fn u16_at(bytes: &[u8], at: usize) -> Result<u16, ZipError> {
    bytes
        .get(at..at + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .ok_or(ZipError::Unreadable)
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32, ZipError> {
    bytes
        .get(at..at + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or(ZipError::Unreadable)
}

/// Parses the End-of-Central-Directory record and central directory headers of
/// `bytes`, refusing multi-disk archives or archives with more than
/// `max_entries` entries.
pub fn parse_central_directory<'a>(
    bytes: &'a [u8],
    max_entries: usize,
) -> Result<Vec<RawEntry<'a>>, ZipError> {
    if bytes.len() < 22 {
        return Err(ZipError::Unreadable);
    }
    let lowest = bytes.len().saturating_sub(22 + 0xffff);
    let end = (lowest..=bytes.len() - 22)
        .rev()
        .find(|&at| {
            u32_at(bytes, at) == Ok(END)
                && u16_at(bytes, at + 20)
                    .ok()
                    .is_some_and(|comment| at + 22 + comment as usize == bytes.len())
        })
        .ok_or(ZipError::Unreadable)?;

    let disk = u16_at(bytes, end + 4)?;
    let directory_disk = u16_at(bytes, end + 6)?;
    let on_disk = u16_at(bytes, end + 8)?;
    let total = u16_at(bytes, end + 10)?;
    let directory_size = u32_at(bytes, end + 12)?;
    let directory_offset = u32_at(bytes, end + 16)?;
    if disk != 0 || directory_disk != 0 || on_disk != total {
        return Err(ZipError::Unreadable);
    }
    if total == 0xffff || directory_size == u32::MAX || directory_offset == u32::MAX {
        return Err(ZipError::Unreadable);
    }
    if total as usize > max_entries {
        return Err(ZipError::TooLarge);
    }
    let directory_offset = directory_offset as usize;
    let directory_end = directory_offset
        .checked_add(directory_size as usize)
        .filter(|&e| e == end)
        .ok_or(ZipError::Unreadable)?;

    let mut entries = Vec::with_capacity(total as usize);
    let mut at = directory_offset;
    for _ in 0..total {
        if at + 46 > directory_end || u32_at(bytes, at)? != CENTRAL {
            return Err(ZipError::Unreadable);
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

        let name_end = at + 46 + name_length;
        let next = name_end
            .checked_add(extra_length)
            .and_then(|v| v.checked_add(comment_length))
            .filter(|&v| v <= directory_end)
            .ok_or(ZipError::Unreadable)?;
        let raw_name = &bytes[at + 46..name_end];
        entries.push(RawEntry {
            raw_name,
            flags,
            method,
            crc,
            compressed,
            size,
            start_disk,
            offset,
        });
        at = next;
    }
    if at != directory_end {
        return Err(ZipError::Unreadable);
    }
    Ok(entries)
}

/// Returns whether a ZIP entry path is unsafe (absolute, backslash, or `..`).
pub fn is_unsafe_path(name: &str) -> bool {
    name.contains('\\') || name.starts_with('/') || name.split('/').any(|part| part == "..")
}

/// Strictly reads the central directory of `bytes`, refusing archives with
/// more than `max_entries` entries, encrypted/ZIP64/unsupported entries,
/// non-UTF-8 names, or unsafe entry paths.
pub fn entries_up_to(bytes: &[u8], max_entries: usize) -> Result<Vec<Entry>, ZipError> {
    let raw_entries = parse_central_directory(bytes, max_entries)?;
    let mut entries = Vec::with_capacity(raw_entries.len());
    for raw in raw_entries {
        if raw.flags & 1 != 0
            || raw.start_disk != 0
            || raw.compressed == u32::MAX
            || raw.size == u32::MAX
            || raw.offset == u32::MAX
            || !matches!(raw.method, 0 | 8)
        {
            return Err(ZipError::Unreadable);
        }
        let name = String::from_utf8(raw.raw_name.to_vec()).map_err(|_| ZipError::Unreadable)?;
        if is_unsafe_path(&name) {
            return Err(ZipError::Entry(name));
        }
        entries.push(raw.into_entry(name));
    }
    Ok(entries)
}

/// Decompresses `entry` from `bytes`, verifying its uncompressed length and
/// CRC-32 checksum.
pub fn read(bytes: &[u8], entry: &Entry) -> Result<Vec<u8>, ZipError> {
    let at = entry.offset;
    if at + 30 > bytes.len() || u32_at(bytes, at)? != LOCAL {
        return Err(ZipError::Unreadable);
    }
    let name_length = u16_at(bytes, at + 26)? as usize;
    let extra_length = u16_at(bytes, at + 28)? as usize;
    let start = at
        .checked_add(30)
        .and_then(|v| v.checked_add(name_length))
        .and_then(|v| v.checked_add(extra_length))
        .ok_or(ZipError::Unreadable)?;
    let end = start
        .checked_add(entry.compressed as usize)
        .filter(|&v| v <= bytes.len())
        .ok_or(ZipError::Unreadable)?;
    let data = &bytes[start..end];
    let size = entry.size as usize;
    let content = match entry.method {
        0 => data.to_vec(),
        8 => miniz_oxide::inflate::decompress_to_vec_with_limit(data, size)
            .map_err(|_| ZipError::Unreadable)?,
        _ => return Err(ZipError::Unreadable),
    };
    if content.len() != size || crc32fast::hash(&content) != entry.crc {
        return Err(ZipError::Unreadable);
    }
    Ok(content)
}

/// Writes a ZIP archive of `(name, bytes, deflated)` entries with UTF-8 names
/// (ZIP application note, 4.4.4). Refuses archives exceeding non-ZIP64 limits.
pub fn write_entries(entries: &[(&str, &[u8], bool)]) -> Result<Vec<u8>, ZipError> {
    let count = u16::try_from(entries.len()).map_err(|_| ZipError::TooLarge)?;
    if count == u16::MAX {
        return Err(ZipError::TooLarge);
    }
    let mut out = Vec::new();
    let mut central = Vec::new();
    for &(name, bytes, deflated) in entries {
        let offset = u32::try_from(out.len()).map_err(|_| ZipError::TooLarge)?;
        let raw_size = u32::try_from(bytes.len()).map_err(|_| ZipError::TooLarge)?;
        let name_length = u16::try_from(name.len()).map_err(|_| ZipError::TooLarge)?;
        let (method, data): (u16, Vec<u8>) = if deflated {
            (8, miniz_oxide::deflate::compress_to_vec(bytes, 6))
        } else {
            (0, bytes.to_vec())
        };
        let compressed_size = u32::try_from(data.len()).map_err(|_| ZipError::TooLarge)?;
        if offset == u32::MAX || raw_size == u32::MAX || compressed_size == u32::MAX {
            return Err(ZipError::TooLarge);
        }
        let crc = crc32fast::hash(bytes);

        // Local file header.
        out.extend_from_slice(&LOCAL.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&UTF8_NAMES.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // time
        out.extend_from_slice(&0x21u16.to_le_bytes()); // 1980-01-01
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&compressed_size.to_le_bytes());
        out.extend_from_slice(&raw_size.to_le_bytes());
        out.extend_from_slice(&name_length.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&data);

        // Central directory entry.
        central.extend_from_slice(&CENTRAL.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&UTF8_NAMES.to_le_bytes());
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0x21u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&compressed_size.to_le_bytes());
        central.extend_from_slice(&raw_size.to_le_bytes());
        central.extend_from_slice(&name_length.to_le_bytes());
        central.extend_from_slice(&[0; 12]); // extra, comment, disk, attributes
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }

    let central_offset = u32::try_from(out.len()).map_err(|_| ZipError::TooLarge)?;
    let central_size = u32::try_from(central.len()).map_err(|_| ZipError::TooLarge)?;
    if central_offset == u32::MAX || central_size == u32::MAX {
        return Err(ZipError::TooLarge);
    }
    out.extend_from_slice(&central);
    out.extend_from_slice(&END.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&central_size.to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    Ok(out)
}

/// Writes an uncompressed (stored) ZIP archive of `(path, bytes)` entries with
/// UTF-8 names. Refuses exports exceeding the format's 4 GiB limits.
pub fn write_stored(files: &[(String, Vec<u8>)]) -> Result<Vec<u8>, ZipError> {
    let entries: Vec<(&str, &[u8], bool)> = files
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.as_slice(), false))
        .collect();
    write_entries(&entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_stored_entries_with_their_checksums() {
        assert_eq!(crc32fast::hash(b"123456789"), 0xcbf4_3926);
        let archive = write_stored(&[
            ("Notes/Plan.md".into(), b"plan".to_vec()),
            ("attachments/a b.png".into(), vec![1, 2, 3]),
        ])
        .unwrap();
        assert_eq!(&archive[..4], &[0x50, 0x4b, 0x03, 0x04]);
        let end = archive.len() - 22;
        assert_eq!(&archive[end..end + 4], &[0x50, 0x4b, 0x05, 0x06]);
        assert_eq!(
            u16::from_le_bytes([archive[end + 10], archive[end + 11]]),
            2
        );
        let central = u32::from_le_bytes(archive[end + 16..end + 20].try_into().unwrap()) as usize;
        assert_eq!(&archive[central..central + 4], &[0x50, 0x4b, 0x01, 0x02]);
        // The first entry's data follows its 30-byte header and name.
        assert_eq!(&archive[30 + 13..30 + 17], b"plan");
    }

    #[test]
    fn round_trips_stored_and_deflated_entries() {
        let archive = write_entries(&[
            ("stored.txt", b"hello world", false),
            ("deflated.txt", b"aaaaaaaaaabbbbbbbbbbcccccccccc", true),
        ])
        .unwrap();
        let entries = entries_up_to(&archive, 10).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "stored.txt");
        assert_eq!(read(&archive, &entries[0]).unwrap(), b"hello world");
        assert_eq!(entries[1].name, "deflated.txt");
        assert_eq!(
            read(&archive, &entries[1]).unwrap(),
            b"aaaaaaaaaabbbbbbbbbbcccccccccc"
        );
    }

    #[test]
    fn rejects_unsafe_paths_and_excess_entries() {
        let traversal = write_entries(&[("../escape.txt", b"nope", false)]).unwrap();
        assert_eq!(
            entries_up_to(&traversal, 10).unwrap_err(),
            ZipError::Entry("../escape.txt".into())
        );

        let two = write_entries(&[("a.txt", b"a", false), ("b.txt", b"b", false)]).unwrap();
        assert_eq!(entries_up_to(&two, 1).unwrap_err(), ZipError::TooLarge);
    }
}
