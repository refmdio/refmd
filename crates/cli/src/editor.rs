//! `refmd edit`: the document in the user's editor (docs/cli.md, section 7).
//!
//! The text is written to a file readable only by the user, in a directory
//! with a random name in the per-user runtime or cache directory, and both
//! are removed when the command ends, whether it succeeds or fails.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::error::CliError;

/// The prefix of the directories of edits.
const PREFIX: &str = "refmd-edit-";

/// Directories of edits older than this were left by a process that was
/// killed, and are removed.
const STALE: Duration = Duration::from_secs(24 * 60 * 60);

/// The editor command: `$VISUAL`, `$EDITOR`, or the platform's default.
pub fn command() -> String {
    std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .ok()
        .filter(|command| !command.trim().is_empty())
        .unwrap_or_else(|| {
            if cfg!(windows) {
                "notepad".into()
            } else {
                "vi".into()
            }
        })
}

/// The directory for files being edited: the per-user runtime directory,
/// which only the user can read and the system clears, or else a directory
/// in the user's cache.
pub fn base_directory() -> Result<PathBuf, CliError> {
    if let Some(runtime) = dirs::runtime_dir().filter(|directory| directory.is_dir()) {
        return Ok(runtime);
    }
    let base = dirs::cache_dir()
        .ok_or_else(|| CliError::failure("no cache directory for the file being edited"))?
        .join("refmd-cli");
    fs::create_dir_all(&base)?;
    restrict(&base, 0o700)?;
    Ok(base)
}

/// Opens `text` in `command`, run with the file's path as its last argument,
/// and returns the edited text.
pub fn edit(command: &str, base: &Path, text: &str) -> Result<String, CliError> {
    let mut parts = command.split_whitespace();
    let program = parts
        .next()
        .ok_or_else(|| CliError::usage("set $VISUAL or $EDITOR"))?;
    remove_stale(base);
    // Removed when dropped, on every return and on unwinding.
    let directory = tempfile::Builder::new().prefix(PREFIX).tempdir_in(base)?;
    restrict(directory.path(), 0o700)?;
    let file = directory.path().join("document.md");
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&file)?.write_all(text.as_bytes())?;
    let status = std::process::Command::new(program)
        .args(parts)
        .arg(&file)
        .status()
        .map_err(|error| CliError::failure(format!("could not run {program}: {error}")))?;
    if !status.success() {
        return Err(CliError::failure(format!(
            "{command} exited with {status}; nothing was changed"
        )));
    }
    let edited = fs::read_to_string(&file)?;
    directory.close()?;
    Ok(edited)
}

#[cfg(unix)]
fn restrict(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn restrict(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

/// Removes directories of edits that a killed process left behind.
fn remove_stale(base: &Path) {
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with(PREFIX) {
            continue;
        }
        let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        let old = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > STALE);
        if metadata.is_dir() && old {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// An editor that records where it was given the file, and the modes of
    /// the file and its directory, and appends a line.
    fn editor(directory: &Path) -> PathBuf {
        let script = directory.join("editor.sh");
        let log = directory.join("log");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$1\" > {log}\nstat -c %a \"$1\" >> {log}\nstat -c %a \"$(dirname \"$1\")\" >> {log}\nprintf 'edited\\n' >> \"$1\"\n",
                log = log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        script
    }

    #[test]
    fn edits_in_a_private_file_that_is_removed() {
        let work = tempfile::tempdir().unwrap();
        let base = work.path().join("base");
        fs::create_dir(&base).unwrap();
        let script = editor(work.path());
        let edited = edit(script.to_str().unwrap(), &base, "text\n").unwrap();
        assert_eq!(edited, "text\nedited\n");
        let log = fs::read_to_string(work.path().join("log")).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        let file = Path::new(lines[0]);
        assert!(file.starts_with(&base));
        let directory = file
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(
            directory.starts_with(PREFIX) && directory.len() > PREFIX.len() + 4,
            "{directory}"
        );
        assert!(!directory.contains(&std::process::id().to_string()));
        assert_eq!(&lines[1..], ["600", "700"]);
        assert!(
            fs::read_dir(&base).unwrap().next().is_none(),
            "removed afterwards"
        );

        // A failing editor leaves nothing behind either.
        let failing = work.path().join("fail.sh");
        fs::write(&failing, "#!/bin/sh\nexit 3\n").unwrap();
        fs::set_permissions(&failing, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(edit(failing.to_str().unwrap(), &base, "text").is_err());
        assert!(edit("/nonexistent/editor", &base, "text").is_err());
        assert!(fs::read_dir(&base).unwrap().next().is_none());
    }
}
