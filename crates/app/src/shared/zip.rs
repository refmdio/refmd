//! Strict single-disk, unencrypted, non-ZIP64 reader for stored or deflated
//! ZIP archives (used by theme packages and Neovim Pure Lua plugin archives).

const END: u32 = 0x0605_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const LOCAL: u32 = 0x0403_4b50;

/// Why a ZIP archive or entry was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZipError {
    TooLarge,
    Unreadable,
    Entry(String),
}

/// One central-directory entry in a ZIP archive.
pub struct Entry {
    pub name: String,
    method: u16,
    crc: u32,
    pub compressed: u64,
    pub size: u64,
    offset: usize,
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

/// Reads the central directory of `bytes`, refusing archives with more than
/// `max_entries` entries or unsafe entry paths.
pub fn entries_up_to(bytes: &[u8], max_entries: usize) -> Result<Vec<Entry>, ZipError> {
    let lowest = bytes.len().saturating_sub(22 + 0xffff);
    let end = (lowest..=bytes.len().saturating_sub(22))
        .rev()
        .find(|&at| u32_at(bytes, at) == Ok(END))
        .ok_or(ZipError::Unreadable)?;
    let comment = u16_at(bytes, end + 20)? as usize;
    if end + 22 + comment != bytes.len() {
        return Err(ZipError::Unreadable);
    }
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
    if directory_offset + directory_size as usize != end {
        return Err(ZipError::Unreadable);
    }
    let mut entries = Vec::with_capacity(total as usize);
    let mut at = directory_offset;
    for _ in 0..total {
        if u32_at(bytes, at)? != CENTRAL {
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
        // Encrypted entries, and sizes deferred to ZIP64 records.
        if flags & 1 != 0
            || start_disk != 0
            || compressed == u32::MAX
            || size == u32::MAX
            || offset == u32::MAX
            || !matches!(method, 0 | 8)
        {
            return Err(ZipError::Unreadable);
        }
        let name = bytes
            .get(at + 46..at + 46 + name_length)
            .ok_or(ZipError::Unreadable)?;
        let name = String::from_utf8(name.to_vec()).map_err(|_| ZipError::Unreadable)?;
        if name.contains('\\')
            || name.starts_with('/')
            || name.split('/').any(|part| part == "..")
        {
            return Err(ZipError::Entry(name));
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
        return Err(ZipError::Unreadable);
    }
    Ok(entries)
}

/// Decompresses `entry` from `bytes`, verifying its uncompressed length and
/// CRC-32 checksum.
pub fn read(bytes: &[u8], entry: &Entry) -> Result<Vec<u8>, ZipError> {
    let at = entry.offset;
    if u32_at(bytes, at)? != LOCAL {
        return Err(ZipError::Unreadable);
    }
    let name_length = u16_at(bytes, at + 26)? as usize;
    let extra_length = u16_at(bytes, at + 28)? as usize;
    let start = at + 30 + name_length + extra_length;
    let data = bytes
        .get(start..start + entry.compressed as usize)
        .ok_or(ZipError::Unreadable)?;
    let size = entry.size as usize;
    let content = match entry.method {
        0 => data.to_vec(),
        _ => miniz_oxide::inflate::decompress_to_vec_with_limit(data, size)
            .map_err(|_| ZipError::Unreadable)?,
    };
    if content.len() != size || crc32fast::hash(&content) != entry.crc {
        return Err(ZipError::Unreadable);
    }
    Ok(content)
}
