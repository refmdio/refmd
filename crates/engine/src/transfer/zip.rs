//! Reading a ZIP archive as a [`TreeSource`] without touching the file system.
//!
//! Works identically on desktop, CLI, and inside the browser's WebAssembly
//! engine worker. Defends against path traversal (Zip Slip) and oversized
//! archives (Zip Bomb), and decompresses entries lazily when requested via
//! [`refmd_model::zip`].

use std::collections::BTreeMap;

use refmd_model::zip::{self, Entry, ZipError};

use crate::attachments::MAX_ATTACHMENT;

use super::{TreeSource, is_hidden};

/// Maximum number of entries read from a single ZIP archive.
const MAX_ENTRIES: usize = 20_000;
/// Maximum total uncompressed size across all entries in a ZIP archive (512 MiB).
const MAX_TOTAL_UNCOMPRESSED: u64 = 512 * 1024 * 1024;

/// A ZIP archive held in memory, implementing [`TreeSource`].
pub struct ZipSource {
    bytes: Vec<u8>,
    entries: BTreeMap<Vec<String>, Entry>,
    skipped: Vec<(String, String)>,
}

impl ZipSource {
    /// Parses the central directory of a ZIP archive.
    ///
    /// Hidden entries (such as `.git/` or `.DS_Store`) and macOS
    /// `__MACOSX/` metadata are ignored. Unsafe paths or oversized entries are
    /// recorded in [`TreeSource::skipped`].
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, String> {
        let raw_entries =
            zip::parse_central_directory(&bytes, MAX_ENTRIES).map_err(|err| match err {
                ZipError::TooLarge => format!("ZIP archive has more than {MAX_ENTRIES} entries"),
                ZipError::Unreadable | ZipError::Entry(_) => "not a valid ZIP archive".to_owned(),
            })?;

        let mut entries = BTreeMap::new();
        let mut skipped = Vec::new();
        let mut total_uncompressed = 0u64;

        for raw in raw_entries {
            let Ok(name) = std::str::from_utf8(raw.raw_name) else {
                skipped.push((
                    String::from_utf8_lossy(raw.raw_name).into_owned(),
                    "non-UTF-8 file name".into(),
                ));
                continue;
            };

            // Directory entries have no content.
            if name.ends_with('/') {
                continue;
            }

            // Reject path traversal and Windows-style backslashes.
            if zip::is_unsafe_path(name) {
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

            if raw.flags & 1 != 0 {
                skipped.push((segments.join("/"), "encrypted ZIP entry".into()));
                continue;
            }
            if raw.start_disk != 0
                || raw.compressed == u32::MAX
                || raw.size == u32::MAX
                || raw.offset == u32::MAX
            {
                skipped.push((segments.join("/"), "ZIP64 entry not supported".into()));
                continue;
            }
            if !matches!(raw.method, 0 | 8) {
                skipped.push((
                    segments.join("/"),
                    format!("unsupported ZIP compression method {}", raw.method),
                ));
                continue;
            }
            if raw.size as usize > MAX_ATTACHMENT {
                skipped.push((segments.join("/"), "larger than 100 MiB".into()));
                continue;
            }
            total_uncompressed = total_uncompressed.saturating_add(u64::from(raw.size));
            if total_uncompressed > MAX_TOTAL_UNCOMPRESSED {
                return Err("ZIP archive exceeds 512 MiB uncompressed limit".into());
            }

            let joined = segments.join("/");
            entries.insert(segments, raw.into_entry(joined));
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
        zip::read(&self.bytes, entry).map_err(|err| err.to_string())
    }

    fn skipped(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.skipped)
    }
}

#[cfg(test)]
pub(crate) fn build_test_zip(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
    zip::write_entries(entries).expect("test ZIP archive within limits")
}
