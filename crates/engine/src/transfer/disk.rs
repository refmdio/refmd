//! Reading and writing trees of files on disk, never following symbolic
//! links within them, so that a tree prepared by someone else cannot make an
//! import read files from outside it or an export write outside its
//! directory.

use std::collections::BTreeSet;
use std::fs::{self, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use super::{TreeFile, TreeSource, is_hidden};

/// How deep an import descends into directories.
pub const DEPTH: usize = 64;

/// The files of a directory, or a single file, to import.
pub struct DirectorySource {
    files: Vec<(Vec<String>, PathBuf, Metadata)>,
    skipped: Vec<(String, String)>,
}

impl DirectorySource {
    /// Lists `path`: a directory with what is beneath it, or one file. The
    /// path itself is what the user named, so it may be a symbolic link.
    pub fn open(path: &Path) -> io::Result<Self> {
        let metadata = fs::metadata(path)?;
        let mut source = Self {
            files: Vec::new(),
            skipped: Vec::new(),
        };
        if metadata.is_dir() {
            let mut visited = BTreeSet::new();
            source.walk(path, &[], 0, &mut visited)?;
        } else {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("Untitled")
                .to_owned();
            source
                .files
                .push((vec![name], path.to_path_buf(), metadata));
        }
        Ok(source)
    }

    /// Like [`open`](Self::open), with a directory's own name as the first
    /// segment of every path, so that importing a directory makes a folder of
    /// it.
    pub fn open_named(path: &Path) -> io::Result<Self> {
        let mut source = Self::open(path)?;
        if fs::metadata(path)?.is_dir() {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("Imported")
                .to_owned();
            for (listed, _, _) in &mut source.files {
                listed.insert(0, name.clone());
            }
            for (shown, _) in &mut source.skipped {
                *shown = if shown.is_empty() {
                    name.clone()
                } else {
                    format!("{name}/{shown}")
                };
            }
        }
        Ok(source)
    }

    fn walk(
        &mut self,
        directory: &Path,
        prefix: &[String],
        depth: usize,
        visited: &mut BTreeSet<PathBuf>,
    ) -> io::Result<()> {
        let shown = || prefix.join("/");
        if depth > DEPTH {
            self.skipped
                .push((shown(), format!("deeper than {DEPTH} directories")));
            return Ok(());
        }
        if !visited.insert(fs::canonicalize(directory)?) {
            self.skipped
                .push((shown(), "already imported through another path".into()));
            return Ok(());
        }
        let mut entries: Vec<PathBuf> = fs::read_dir(directory)?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect();
        entries.sort();
        for entry in entries {
            let Some(name) = entry.file_name().and_then(|name| name.to_str()) else {
                self.skipped.push((
                    entry.display().to_string(),
                    "a name that is not text".into(),
                ));
                continue;
            };
            if is_hidden(name) {
                continue;
            }
            let mut path = prefix.to_vec();
            path.push(name.to_owned());
            let Ok(metadata) = fs::symlink_metadata(&entry) else {
                self.skipped.push((path.join("/"), "unreadable".into()));
                continue;
            };
            if metadata.file_type().is_symlink() {
                self.skipped
                    .push((path.join("/"), "a symbolic link".into()));
            } else if metadata.is_dir() {
                self.walk(&entry, &path, depth + 1, visited)?;
            } else if metadata.is_file() {
                self.files.push((path, entry, metadata));
            } else {
                self.skipped
                    .push((path.join("/"), "not a regular file".into()));
            }
        }
        Ok(())
    }
}

impl TreeSource for DirectorySource {
    fn paths(&mut self) -> Vec<Vec<String>> {
        self.files.iter().map(|(path, _, _)| path.clone()).collect()
    }

    fn read(&mut self, path: &[String]) -> Result<Vec<u8>, String> {
        let (_, file, metadata) = self
            .files
            .iter()
            .find(|(listed, _, _)| listed == path)
            .ok_or("not listed")?;
        read_file(file, metadata).map_err(|error| error.to_string())
    }

    fn skipped(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.skipped)
    }
}

/// Why a file of an export was not written.
#[derive(Debug)]
pub enum WriteError {
    /// A file exists where one goes, and replacing was not asked for.
    Exists(PathBuf),
    /// A symbolic link is where a file or directory goes.
    SymbolicLink(PathBuf),
    /// Something other than a directory, or than a file, is in the way.
    InTheWay(PathBuf),
    Io(PathBuf, io::Error),
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exists(path) => write!(formatter, "{} exists", path.display()),
            Self::SymbolicLink(path) => write!(
                formatter,
                "{} is a symbolic link; refusing to write through it",
                path.display()
            ),
            Self::InTheWay(path) => write!(
                formatter,
                "{} exists and is of another kind",
                path.display()
            ),
            Self::Io(path, error) => write!(formatter, "{}: {error}", path.display()),
        }
    }
}

impl std::error::Error for WriteError {}

/// Writes the files of an export beneath `directory`, creating directories
/// as needed. Existing files are replaced only with `replace`; symbolic
/// links are never written through. Returns the paths written.
pub fn write_tree(
    directory: &Path,
    files: &[TreeFile],
    replace: bool,
) -> Result<Vec<PathBuf>, WriteError> {
    fs::create_dir_all(directory).map_err(|error| WriteError::Io(directory.into(), error))?;
    let mut written = Vec::new();
    for file in files {
        let mut path = directory.to_path_buf();
        for segment in &file.path[..file.path.len().saturating_sub(1)] {
            path.push(segment);
            create_directory(&path)?;
        }
        let Some(name) = file.path.last() else {
            continue;
        };
        path.push(name);
        write_file(&path, &file.bytes, replace)?;
        written.push(path);
    }
    Ok(written)
}

/// Creates a directory inside an export, or accepts an existing one, but
/// refuses a symbolic link, which could lead outside the export.
fn create_directory(path: &Path) -> Result<(), WriteError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(WriteError::SymbolicLink(path.into()))
        }
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(WriteError::InTheWay(path.into())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(path).map_err(|error| WriteError::Io(path.into(), error))
        }
        Err(error) => Err(WriteError::Io(path.into(), error)),
    }
}

/// Writes a new file. An existing regular file is replaced only with
/// `replace`; a symbolic link, even a dangling one, is never written through.
fn write_file(path: &Path, contents: &[u8], replace: bool) -> Result<(), WriteError> {
    let io = |error| WriteError::Io(path.into(), error);
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(WriteError::SymbolicLink(path.into()));
        }
        Ok(metadata) if !metadata.is_file() => return Err(WriteError::InTheWay(path.into())),
        Ok(_) if !replace => return Err(WriteError::Exists(path.into())),
        // Replaced by a new file rather than written into, so that a link
        // put in its place meanwhile is not followed.
        Ok(_) => fs::remove_file(path).map_err(io)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(io(error)),
    }
    // `create_new` fails on any existing entry, including a link.
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(io)?;
    file.write_all(contents).map_err(io)
}

/// Reads a regular file found by `symlink_metadata`, checking that the file
/// opened is the one examined, so that one replaced by a link meanwhile is
/// not read.
fn read_file(path: &Path, examined: &Metadata) -> io::Result<Vec<u8>> {
    let mut file = fs::File::open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() || !same_file(examined, &opened) {
        return Err(io::Error::other("changed while it was read"));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(unix)]
fn same_file(a: &Metadata, b: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_file(a: &Metadata, b: &Metadata) -> bool {
    a.len() == b.len() && a.modified().ok() == b.modified().ok()
}
