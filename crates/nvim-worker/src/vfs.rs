//! In-memory virtual filesystem for the Neovim WASI guest in the browser.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;

use flate2::read::GzDecoder;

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

    /// Unpacks a gzipped tar archive (e.g. `nvim-runtime-min.tar.gz`) into the VFS.
    pub fn unpack_tar_gz(&mut self, bytes: &[u8]) -> Result<(), String> {
        let decoder = GzDecoder::new(bytes);
        let mut archive = tar::Archive::new(decoder);
        let entries = archive.entries().map_err(|e| e.to_string())?;
        for entry in entries {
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
                let mut data = Vec::new();
                entry.read_to_end(&mut data).map_err(|e| e.to_string())?;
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
