//! Files for export and import (docs/cli.md, section 6): portable names,
//! and reading and writing that never follows symbolic links within the
//! trees being exported or imported.

use std::collections::BTreeSet;
use std::fs::{self, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

use crate::error::CliError;

/// Names that Windows reserves for devices, in any case and with any
/// extension.
const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// A file name for a title that is valid on every platform: characters that
/// file systems reserve become `_`, trailing dots and spaces are removed,
/// and reserved device names, with any extension, get `_` before the extension.
pub fn file_name(title: &str) -> String {
    let mut name: String = title
        .chars()
        .map(|character| match character {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            character if character.is_control() => '_',
            character => character,
        })
        .collect();
    while name.ends_with(['.', ' ']) {
        name.pop();
    }
    let name = name.trim_start().to_owned();
    if name.is_empty() {
        return "Untitled".into();
    }
    // Windows reserves the names with any extension.
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    if RESERVED
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
    {
        let end = name.find('.').unwrap_or(name.len());
        return format!("{}_{}", &name[..end], &name[end..]);
    }
    name
}

/// Picks `name`, or `name (2)`, `name (3)`, ..., so that names within one
/// directory differ regardless of case.
pub fn unique(name: String, used: &mut BTreeSet<String>) -> String {
    let mut candidate = name.clone();
    let mut counter = 2;
    while !used.insert(candidate.to_lowercase()) {
        candidate = format!("{name} ({counter})");
        counter += 1;
    }
    candidate
}

/// Whether a file holds Markdown, by its extension.
pub fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("md") || extension.eq_ignore_ascii_case("markdown")
        })
}

/// Whether an imported directory entry is hidden, such as an editor's
/// settings directory.
pub fn is_hidden(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with('.'))
}

/// Creates a directory inside an export, or accepts an existing one, but
/// refuses a symbolic link, which could lead outside the export.
pub fn create_directory(path: &Path) -> Result<(), CliError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(CliError::failure(format!(
            "{} is a symbolic link; refusing to write through it",
            path.display()
        ))),
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(CliError::usage(format!(
            "{} exists and is not a directory",
            path.display()
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(fs::create_dir(path)?),
        Err(error) => Err(error.into()),
    }
}

/// Writes a new file. An existing regular file is replaced only with
/// `force`; a symbolic link, even a dangling one, is never written through.
pub fn write_file(path: &Path, contents: &[u8], force: bool) -> Result<(), CliError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(CliError::failure(format!(
                "{} is a symbolic link; refusing to write through it",
                path.display()
            )));
        }
        Ok(metadata) if !metadata.is_file() => {
            return Err(CliError::usage(format!(
                "{} exists and is not a file",
                path.display()
            )));
        }
        Ok(_) if !force => {
            return Err(CliError::usage(format!(
                "{} exists; use --force to overwrite",
                path.display()
            )));
        }
        // Replaced by a new file rather than written into, so that a link
        // put in its place meanwhile is not followed.
        Ok(_) => fs::remove_file(path)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    // `create_new` fails on any existing entry, including a link.
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(contents)?;
    Ok(())
}

/// Reads a regular file found by `symlink_metadata`, checking that the file
/// opened is the one examined, so that one replaced by a link meanwhile is
/// not read.
pub fn read_file(path: &Path, examined: &Metadata) -> io::Result<Vec<u8>> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_portable_file_names() {
        assert_eq!(file_name("Plan: Q3/Q4?"), "Plan_ Q3_Q4_");
        assert_eq!(file_name("notes. "), "notes");
        assert_eq!(file_name("  "), "Untitled");
        assert_eq!(file_name("con"), "con_");
        assert_eq!(file_name("Aux.notes"), "Aux_.notes");
        assert_eq!(file_name("Console"), "Console");
        assert_eq!(file_name("会議メモ"), "会議メモ");
        let mut used = BTreeSet::new();
        assert_eq!(unique("Plan".into(), &mut used), "Plan");
        assert_eq!(unique("plan".into(), &mut used), "plan (2)");
        assert_eq!(unique("Plan".into(), &mut used), "Plan (3)");
    }

    #[test]
    fn recognizes_markdown_and_hidden_entries() {
        assert!(is_markdown(Path::new("a/Plan.MD")));
        assert!(is_markdown(Path::new("x.markdown")));
        assert!(!is_markdown(Path::new("image.png")));
        assert!(is_hidden(Path::new("vault/.obsidian")));
        assert!(!is_hidden(Path::new("vault/notes")));
    }
}
