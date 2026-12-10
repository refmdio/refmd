//! Reading a ZIP archive as a [`TreeSource`] without touching the file system.
//!
//! Works identically on desktop, CLI, and inside the browser's WebAssembly
//! engine worker. Defends against path traversal (Zip Slip) and oversized
//! archives (Zip Bomb), and decompresses entries lazily when requested.

use std::collections::BTreeMap;

use crate::attachments::MAX_ATTACHMENT;

use super::{TreeSource, is_hidden};

const LOCAL_HEADER: u32 = 0x0403_4b50;
const CENTRAL_HEADER: u32 = 0x0201_4b50;
const EOCD_SIGNATURE: u32 = 0x0605_4b50;

/// Maximum number of entries read from a single ZIP archive.
const MAX_ENTRIES: usize = 20_000;
/// Maximum total uncompressed size across all entries in a ZIP archive (512 MiB).
const MAX_TOTAL_UNCOMPRESSED: u64 = 512 * 1024 * 1024;

#[derive(Clone, Debug)]
struct Entry {
    path: Vec<String>,
    method: u16,
    crc: u32,
    compressed: usize,
    size: usize,
    offset: usize,
}

/// A ZIP archive held in memory, implementing [`TreeSource`].
pub struct ZipSource {
    bytes: Vec<u8>,
    entries: BTreeMap<Vec<String>, Entry>,
    skipped: Vec<(String, String)>,
}

impl ZipSource {
    /// Parses the central directory of a ZIP archive.
    ///
    /// Hidden entries (such as `.obsidian/` or `.DS_Store`) and macOS
    /// `__MACOSX/` metadata are ignored. Unsafe paths or oversized entries are
    /// recorded in [`TreeSource::skipped`].
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, String> {
        let eocd = find_eocd(&bytes).ok_or_else(|| "not a valid ZIP archive".to_owned())?;
        let disk = u16_at(&bytes, eocd + 4)?;
        let cd_disk = u16_at(&bytes, eocd + 6)?;
        if disk != 0 || cd_disk != 0 {
            return Err("multi-disk ZIP archives are not supported".into());
        }
        let count = u16_at(&bytes, eocd + 10)? as usize;
        if count > MAX_ENTRIES {
            return Err(format!("ZIP archive has more than {MAX_ENTRIES} entries"));
        }
        let cd_size = u32_at(&bytes, eocd + 12)? as usize;
        let cd_offset = u32_at(&bytes, eocd + 16)? as usize;
        let cd_end = cd_offset
            .checked_add(cd_size)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| "truncated ZIP central directory".to_owned())?;

        let mut entries = BTreeMap::new();
        let mut skipped = Vec::new();
        let mut total_uncompressed = 0u64;
        let mut at = cd_offset;

        for _ in 0..count {
            if at + 46 > cd_end || u32_at(&bytes, at)? != CENTRAL_HEADER {
                return Err("corrupt ZIP central directory".into());
            }
            let flags = u16_at(&bytes, at + 8)?;
            let method = u16_at(&bytes, at + 10)?;
            let crc = u32_at(&bytes, at + 16)?;
            let compressed = u32_at(&bytes, at + 20)?;
            let size = u32_at(&bytes, at + 24)?;
            let name_len = u16_at(&bytes, at + 28)? as usize;
            let extra_len = u16_at(&bytes, at + 30)? as usize;
            let comment_len = u16_at(&bytes, at + 32)? as usize;
            let start_disk = u16_at(&bytes, at + 34)?;
            let offset = u32_at(&bytes, at + 42)?;

            let name_end = at + 46 + name_len;
            let next = name_end
                .checked_add(extra_len)
                .and_then(|v| v.checked_add(comment_len))
                .filter(|v| *v <= cd_end)
                .ok_or_else(|| "truncated ZIP entry header".to_owned())?;
            let raw_name = &bytes[at + 46..name_end];
            at = next;

            let Ok(name) = std::str::from_utf8(raw_name) else {
                skipped.push((
                    String::from_utf8_lossy(raw_name).into_owned(),
                    "non-UTF-8 file name".into(),
                ));
                continue;
            };

            // Directory entries have no content.
            if name.ends_with('/') {
                continue;
            }

            // Reject path traversal and Windows-style backslashes.
            if name.starts_with('/')
                || name.contains('\\')
                || name.split('/').any(|part| part == "..")
            {
                skipped.push((name.to_owned(), "unsafe path in archive".into()));
                continue;
            }

            let segments: Vec<String> = name
                .split('/')
                .filter(|part| !part.is_empty() && *part != ".")
                .map(str::to_owned)
                .collect();
            if segments.is_empty() {
                continue;
            }

            // Ignore macOS archive metadata and hidden files/directories.
            if segments[0] == "__MACOSX" || segments.iter().any(|s| is_hidden(s)) {
                continue;
            }

            if flags & 1 != 0 {
                skipped.push((segments.join("/"), "encrypted ZIP entry".into()));
                continue;
            }
            if start_disk != 0 || compressed == u32::MAX || size == u32::MAX || offset == u32::MAX {
                skipped.push((segments.join("/"), "ZIP64 entry not supported".into()));
                continue;
            }
            if !matches!(method, 0 | 8) {
                skipped.push((
                    segments.join("/"),
                    format!("unsupported ZIP compression method {method}"),
                ));
                continue;
            }
            if size as usize > MAX_ATTACHMENT {
                skipped.push((segments.join("/"), "larger than 100 MiB".into()));
                continue;
            }
            total_uncompressed = total_uncompressed.saturating_add(size as u64);
            if total_uncompressed > MAX_TOTAL_UNCOMPRESSED {
                return Err("ZIP archive exceeds 512 MiB uncompressed limit".into());
            }

            entries.insert(
                segments.clone(),
                Entry {
                    path: segments,
                    method,
                    crc,
                    compressed: compressed as usize,
                    size: size as usize,
                    offset: offset as usize,
                },
            );
        }

        Ok(Self {
            bytes,
            entries,
            skipped,
        })
    }
}

impl TreeSource for ZipSource {
    fn paths(&mut self) -> Vec<Vec<String>> {
        self.entries.keys().cloned().collect()
    }

    fn read(&mut self, path: &[String]) -> Result<Vec<u8>, String> {
        let entry = self
            .entries
            .get(path)
            .ok_or_else(|| "missing entry in ZIP archive".to_owned())?;
        decompress_entry(&self.bytes, entry)
    }

    fn skipped(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.skipped)
    }
}

fn decompress_entry(bytes: &[u8], entry: &Entry) -> Result<Vec<u8>, String> {
    let at = entry.offset;
    if at + 30 > bytes.len() || u32_at(bytes, at)? != LOCAL_HEADER {
        return Err("corrupt ZIP local file header".into());
    }
    let name_len = u16_at(bytes, at + 26)? as usize;
    let extra_len = u16_at(bytes, at + 28)? as usize;
    let start = at
        .checked_add(30)
        .and_then(|v| v.checked_add(name_len))
        .and_then(|v| v.checked_add(extra_len))
        .ok_or_else(|| "corrupt ZIP entry offset".to_owned())?;
    let end = start
        .checked_add(entry.compressed)
        .filter(|v| *v <= bytes.len())
        .ok_or_else(|| "truncated ZIP entry data".to_owned())?;
    let data = &bytes[start..end];
    let content = match entry.method {
        0 => data.to_vec(),
        8 => miniz_oxide::inflate::decompress_to_vec_with_limit(data, entry.size)
            .map_err(|_| "failed to decompress ZIP entry".to_owned())?,
        other => return Err(format!("unsupported ZIP compression method {other}")),
    };
    if content.len() != entry.size {
        return Err("ZIP entry size mismatch".into());
    }
    if crc32fast::hash(&content) != entry.crc {
        return Err("ZIP entry CRC-32 mismatch".into());
    }
    let _ = &entry.path;
    Ok(content)
}

fn find_eocd(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 22 {
        return None;
    }
    let min_pos = bytes.len().saturating_sub(22 + 65_535);
    let mut pos = bytes.len() - 22;
    loop {
        if u32_at(bytes, pos).ok() == Some(EOCD_SIGNATURE) {
            let comment_len = u16_at(bytes, pos + 20).ok()? as usize;
            if pos + 22 + comment_len == bytes.len() {
                return Some(pos);
            }
        }
        if pos == min_pos {
            return None;
        }
        pos -= 1;
    }
}

fn u16_at(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| "unexpected end of ZIP archive".to_owned())?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn u32_at(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| "unexpected end of ZIP archive".to_owned())?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[cfg(test)]
pub(crate) fn build_test_zip(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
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
            let mut h = Vec::new();
            h.extend_from_slice(&signature.to_le_bytes());
            if central {
                h.extend_from_slice(&20u16.to_le_bytes());
            }
            h.extend_from_slice(&20u16.to_le_bytes());
            h.extend_from_slice(&0x0800u16.to_le_bytes());
            h.extend_from_slice(&method.to_le_bytes());
            h.extend_from_slice(&[0; 4]);
            h.extend_from_slice(&crc.to_le_bytes());
            h.extend_from_slice(&(data.len() as u32).to_le_bytes());
            h.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            h.extend_from_slice(&(name.len() as u16).to_le_bytes());
            h.extend_from_slice(&0u16.to_le_bytes());
            if central {
                h.extend_from_slice(&[0; 6]);
                h.extend_from_slice(&0u32.to_le_bytes());
                h.extend_from_slice(&offset.to_le_bytes());
            }
            h.extend_from_slice(name.as_bytes());
            h
        };
        out.extend_from_slice(&header(LOCAL_HEADER, false));
        out.extend_from_slice(&data);
        directory.extend_from_slice(&header(CENTRAL_HEADER, true));
    }
    let cd_offset = out.len() as u32;
    let cd_size = directory.len() as u32;
    out.extend_from_slice(&directory);
    out.extend_from_slice(&EOCD_SIGNATURE.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}
