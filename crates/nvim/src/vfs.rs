//! In-memory virtual filesystem for the Neovim WASI guest in the browser.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;

use flate2::read::GzDecoder;

/// Default maximum number of tar entries accepted by [`Vfs::unpack_tar_gz`].
pub const MAX_ARCHIVE_ENTRIES: usize = 8_192;

/// Default maximum cumulative unpacked file bytes accepted by [`Vfs::unpack_tar_gz`] (64 MiB).
pub const MAX_ARCHIVE_UNPACK_BYTES: usize = 64 * 1024 * 1024;

/// Normalized virtual filesystem rooted at `/nvim`.
#[derive(Default)]
pub struct Vfs {
    files: BTreeMap<String, Vec<u8>>,
    dirs: BTreeSet<String>,
}

impl Vfs {
    pub fn new() -> Self {
        let mut vfs = Self::default();
        for dir in [
            "",
            "runtime",
            "home",
            "home/.config",
            "home/.config/nvim",
            "home/.local",
            "home/.local/share",
            "home/.local/state",
            "home/.local/state/nvim",
            "tmp",
        ] {
            vfs.dirs.insert(dir.to_owned());
        }
        vfs
    }

    /// Unpacks a gzipped tar archive (e.g. `nvim-runtime-min.tar.gz`) into the VFS,
    /// enforcing [`MAX_ARCHIVE_ENTRIES`] and [`MAX_ARCHIVE_UNPACK_BYTES`].
    pub fn unpack_tar_gz(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.unpack_tar_gz_bounded(bytes, MAX_ARCHIVE_ENTRIES, MAX_ARCHIVE_UNPACK_BYTES)
    }

    /// Unpacks a gzipped tar archive into the VFS while enforcing explicit entry-count
    /// and cumulative unpacked-byte limits to reject gzip/tar decompression bombs.
    pub fn unpack_tar_gz_bounded(
        &mut self,
        bytes: &[u8],
        max_entries: usize,
        max_unpacked_bytes: usize,
    ) -> Result<(), String> {
        // Bound total decompressed stream bytes (file payloads + 512-byte tar headers/padding)
        // so zero-filled tar-header gzip bombs cannot spin unbounded decompression.
        let stream_cap = (max_unpacked_bytes as u64)
            .saturating_add((max_entries as u64).saturating_mul(1024))
            .saturating_add(65_536);
        let decoder = GzDecoder::new(bytes).take(stream_cap);
        let mut archive = tar::Archive::new(decoder);
        let entries = archive.entries().map_err(|e| e.to_string())?;
        let mut seen_entries = 0usize;
        let mut unpacked_bytes = 0usize;

        for entry in entries {
            seen_entries += 1;
            if seen_entries > max_entries {
                return Err(format!(
                    "tar archive exceeds maximum entry count ({max_entries})"
                ));
            }
            let mut entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path().map_err(|e| e.to_string())?;
            let norm = normalize(&path.to_string_lossy());
            if norm.is_empty() {
                continue;
            }
            if entry.header().entry_type().is_dir() {
                self.mkdir_all(&norm);
            } else if entry.header().entry_type().is_file() {
                if let Some((parent, _)) = norm.rsplit_once('/') {
                    self.mkdir_all(parent);
                }
                let remaining = max_unpacked_bytes.saturating_sub(unpacked_bytes);
                let mut data = Vec::new();
                entry
                    .by_ref()
                    .take((remaining as u64).saturating_add(1))
                    .read_to_end(&mut data)
                    .map_err(|e| e.to_string())?;
                if data.len() > remaining {
                    return Err(format!(
                        "tar archive exceeds maximum unpacked size ({max_unpacked_bytes} bytes)"
                    ));
                }
                unpacked_bytes += data.len();
                self.files.insert(norm, data);
            }
        }
        Ok(())
    }

    pub fn mkdir_all(&mut self, path: &str) {
        let norm = normalize(path);
        if norm.is_empty() {
            return;
        }
        let mut cur = String::new();
        for part in norm.split('/') {
            if !cur.is_empty() {
                cur.push('/');
            }
            cur.push_str(part);
            self.dirs.insert(cur.clone());
        }
    }

    pub fn is_dir(&self, path: &str) -> bool {
        self.dirs.contains(&normalize(path))
    }

    pub fn is_file(&self, path: &str) -> bool {
        self.files.contains_key(&normalize(path))
    }

    pub fn file_len(&self, path: &str) -> Option<usize> {
        self.files.get(&normalize(path)).map(Vec::len)
    }

    pub fn read_file(&self, path: &str) -> Option<&[u8]> {
        self.files.get(&normalize(path)).map(Vec::as_slice)
    }

    pub fn write_file(&mut self, path: &str, data: Vec<u8>) {
        let norm = normalize(path);
        if let Some((parent, _)) = norm.rsplit_once('/') {
            self.mkdir_all(parent);
        }
        self.files.insert(norm, data);
    }

    pub fn file_mut(&mut self, path: &str) -> Option<&mut Vec<u8>> {
        self.files.get_mut(&normalize(path))
    }

    pub fn remove_file(&mut self, path: &str) -> bool {
        self.files.remove(&normalize(path)).is_some()
    }

    pub fn remove_dir(&mut self, path: &str) -> bool {
        let norm = normalize(path);
        if norm.is_empty() {
            return false;
        }
        self.dirs.remove(&norm)
    }

    pub fn rename(&mut self, old: &str, new: &str) -> bool {
        let old = normalize(old);
        let new = normalize(new);
        if let Some(data) = self.files.remove(&old) {
            self.write_file(&new, data);
            return true;
        }
        false
    }

    /// Direct children of `dir`: `(name, is_dir)`.
    pub fn list_dir(&self, dir: &str) -> Vec<(String, bool)> {
        let prefix = normalize(dir);
        let mut out = BTreeMap::<String, bool>::new();
        for d in &self.dirs {
            if let Some(child) = direct_child(&prefix, d) {
                out.insert(child.to_owned(), true);
            }
        }
        for f in self.files.keys() {
            if let Some(child) = direct_child(&prefix, f) {
                out.entry(child.to_owned()).or_insert(false);
            }
        }
        out.into_iter().collect()
    }
}

fn direct_child<'a>(prefix: &str, path: &'a str) -> Option<&'a str> {
    if path.is_empty() || path == prefix {
        return None;
    }
    let rest = if prefix.is_empty() {
        path
    } else {
        path.strip_prefix(prefix)?.strip_prefix('/')?
    };
    if rest.is_empty() || rest.contains('/') {
        None
    } else {
        Some(rest)
    }
}

pub fn normalize(path: &str) -> String {
    let mut parts = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

pub fn join_path(base: &str, rel: &str) -> String {
    let rel = rel.trim_start_matches('/');
    if base.is_empty() {
        normalize(rel)
    } else {
        normalize(&format!("{base}/{rel}"))
    }
}

#[cfg(test)]
mod tests {
    use flate2::{Compression, write::GzEncoder};
    use rstest::rstest;
    use std::io::Write as _;

    use super::Vfs;

    fn build_tar_gz(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar_buf = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_buf);
            for (path, body) in files {
                let mut header = tar::Header::new_gnu();
                header.set_size(body.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder
                    .append_data(&mut header, path, &body[..])
                    .expect("append tar entry");
            }
            builder.finish().expect("finish tar");
        }
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        gz.write_all(&tar_buf).expect("gzip write");
        gz.finish().expect("gzip finish")
    }

    #[rstest]
    #[case(15, 16, true)]
    #[case(16, 16, true)]
    #[case(17, 16, false)]
    fn unpack_tar_gz_bounded_enforces_exact_byte_cap(
        #[case] payload_len: usize,
        #[case] max_bytes: usize,
        #[case] expected_ok: bool,
    ) {
        let payload = vec![b'a'; payload_len];
        let archive = build_tar_gz(&[("runtime/init.lua", &payload)]);
        let mut vfs = Vfs::new();
        let res = vfs.unpack_tar_gz_bounded(&archive, 8, max_bytes);
        assert_eq!(res.is_ok(), expected_ok, "result={res:?}");
        if expected_ok {
            assert_eq!(vfs.read_file("runtime/init.lua"), Some(payload.as_slice()));
        }
    }

    #[rstest]
    #[case(2, 3, true)]
    #[case(3, 3, true)]
    #[case(4, 3, false)]
    fn unpack_tar_gz_bounded_enforces_exact_entry_cap(
        #[case] entry_count: usize,
        #[case] max_entries: usize,
        #[case] expected_ok: bool,
    ) {
        let names: Vec<String> = (0..entry_count)
            .map(|i| format!("runtime/f{i}.lua"))
            .collect();
        let entries: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
        let archive = build_tar_gz(&entries);
        let mut vfs = Vfs::new();
        let res = vfs.unpack_tar_gz_bounded(&archive, max_entries, 1024);
        assert_eq!(res.is_ok(), expected_ok, "result={res:?}");
    }
}
