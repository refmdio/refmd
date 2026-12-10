//! Installs or prints the embedded AI agent skill (`SKILL.md`) for `refmd`.

use std::fs;
use std::path::{Path, PathBuf};

use clap::Subcommand;
use serde_json::json;

use crate::commands::Report;
use crate::error::CliError;

/// The canonical RefMD agent skill embedded into the binary.
pub const SKILL_MD: &str = include_str!("../assets/SKILL.md");

#[derive(Subcommand)]
pub enum SkillCommand {
    /// Installs the RefMD agent skill (`SKILL.md`) into an agent skills directory
    /// (defaults to `~/.agents/skills/refmd/SKILL.md`).
    Install {
        /// Installs into the current directory's `.agents/skills/refmd/SKILL.md`
        /// instead of the user's home directory.
        #[arg(long, conflicts_with = "dir")]
        project: bool,
        /// Installs into `<DIR>/refmd/SKILL.md` instead of the default location.
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
        /// Overwrites an existing `SKILL.md` without error.
        #[arg(long)]
        force: bool,
    },
    /// Prints the embedded `SKILL.md` to standard output.
    Print,
}

pub fn run(command: SkillCommand) -> Result<Report, CliError> {
    match command {
        SkillCommand::Print => Ok(Report {
            text: SKILL_MD.to_owned(),
            json: json!({ "skill": SKILL_MD }),
            raw: true,
            ..Report::default()
        }),
        SkillCommand::Install {
            project,
            dir,
            force,
        } => {
            let base = resolve_base_dir(project, dir)?;
            let target = install_to(&base, force)?;
            let display = target.display().to_string();
            Ok(Report {
                text: format!("Installed RefMD agent skill to {display}"),
                json: json!({
                    "installed": true,
                    "path": display,
                }),
                ..Report::default()
            })
        }
    }
}

fn resolve_base_dir(project: bool, dir: Option<PathBuf>) -> Result<PathBuf, CliError> {
    if let Some(dir) = dir {
        return Ok(dir);
    }
    if project {
        let cwd = std::env::current_dir()
            .map_err(|e| CliError::failure(format!("cannot determine current directory: {e}")))?;
        return Ok(cwd.join(".agents").join("skills"));
    }
    let home = dirs::home_dir()
        .ok_or_else(|| CliError::failure("cannot determine home directory; pass --dir"))?;
    Ok(home.join(".agents").join("skills"))
}

pub fn install_to(skills_root: &Path, force: bool) -> Result<PathBuf, CliError> {
    let dest_dir = skills_root.join("refmd");
    let dest = dest_dir.join("SKILL.md");
    if dest.exists() && !force {
        let existing = fs::read_to_string(&dest).ok();
        if existing.as_deref() != Some(SKILL_MD) {
            return Err(CliError::usage(format!(
                "{} already exists with different content (pass --force to overwrite)",
                dest.display()
            )));
        }
    }
    fs::create_dir_all(&dest_dir)
        .map_err(|e| CliError::failure(format!("cannot create {}: {e}", dest_dir.display())))?;
    fs::write(&dest, SKILL_MD)
        .map_err(|e| CliError::failure(format!("cannot write {}: {e}", dest.display())))?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::{SKILL_MD, install_to};

    #[test]
    fn installs_and_respects_force_flag() {
        let dir = tempfile::tempdir().unwrap();
        let path = install_to(dir.path(), false).unwrap();
        assert_eq!(path, dir.path().join("refmd").join("SKILL.md"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SKILL_MD);

        // Re-installing identical content succeeds without --force.
        install_to(dir.path(), false).unwrap();

        // Modified file requires --force.
        std::fs::write(&path, "custom").unwrap();
        assert!(install_to(dir.path(), false).is_err());
        install_to(dir.path(), true).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SKILL_MD);
    }
}
