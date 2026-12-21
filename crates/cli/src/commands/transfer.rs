use std::path::{Path as FilePath, PathBuf};

use refmd_engine::transfer::disk::{self, WriteError};
use serde_json::json;

use crate::error::CliError;
use crate::path::{self, Path, Target};
use crate::remote::Remote;

use super::{Report, now};

/// `export PATH DIRECTORY`: writes documents as Markdown files, folders as
/// directories, and attachments to an `attachments` directory, with links
/// between them as relative paths.
#[cfg(test)]
pub fn export(
    remote: &dyn Remote,
    target: &str,
    directory: &FilePath,
    force: bool,
) -> Result<Report, CliError> {
    export_with_mode(remote, target, directory, force, false)
}

/// Like [`export`], with `backup = true` to include plugin documents and
/// `refmd-backup.json` metadata (tags, comments, plugin data).
pub fn export_with_mode(
    remote: &dyn Remote,
    target: &str,
    directory: &FilePath,
    force: bool,
    backup: bool,
) -> Result<Report, CliError> {
    let engine = remote.lock()?;
    let resolved = path::resolve(&engine, &Path::parse(target)?)?;
    let root = match &resolved {
        Target::Item { item, .. } => Some(item.resource),
        Target::Workspace(_) => None,
    };
    let export = if backup {
        engine.export_backup(resolved.workspace(), root)?
    } else {
        engine.export_tree(resolved.workspace(), root)?
    };
    let written =
        disk::write_tree(directory, &export.files, force).map_err(|error| match error {
            WriteError::Exists(path) => CliError::usage(format!(
                "{} exists; use --force to overwrite",
                path.display()
            )),
            WriteError::InTheWay(_) => CliError::usage(error.to_string()),
            WriteError::SymbolicLink(_) | WriteError::Io(..) => {
                CliError::failure(error.to_string())
            }
        })?;
    let mut report = Report::new(
        format!(
            "Exported {} file(s) to {}",
            written.len(),
            directory.display()
        ),
        json!({
            "written": written.iter().map(|path: &PathBuf| path.display().to_string()).collect::<Vec<_>>(),
            "skipped": export.skipped,
            "missing_attachments": export.missing_attachments,
        }),
    );
    report.warnings = export
        .skipped
        .iter()
        .map(|title| format!("skipped {title}: not a Markdown document"))
        .collect();
    if export.missing_attachments > 0 {
        report.warnings.push(format!(
            "{} attachment(s) are not on this device yet; their links are left as they are",
            export.missing_attachments
        ));
    }
    Ok(report)
}

/// `import SOURCE PATH`: Markdown files become documents and directories on
/// the way to them folders; links, wiki links, and embeds between them are
/// kept, embedded files become attachments, and tags in front matter or
/// written as `#tag` become the documents' tags. Hidden entries are left out;
/// symbolic links and files nothing embeds are skipped and reported.
pub fn import(
    remote: &dyn Remote,
    source: &FilePath,
    target: &str,
    overwrite: bool,
) -> Result<Report, CliError> {
    let parsed = Path::parse(target)?;
    let mut engine = remote.lock()?;
    let resolved = path::resolve(&engine, &parsed)?;
    let workspace = resolved.workspace();
    let parent = resolved.as_folder().ok_or_else(|| {
        CliError::usage(format!(
            "{target} is a document; import into a workspace or folder"
        ))
    })?;
    let is_zip_file = source.is_file()
        && source
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(refmd_engine::transfer::is_zip);
    let summary = if is_zip_file {
        let bytes = std::fs::read(source)
            .map_err(|error| CliError::failure(format!("{}: {error}", source.display())))?;
        let mut tree = refmd_engine::transfer::zip::ZipSource::from_bytes(bytes)
            .map_err(|error| CliError::failure(format!("{}: {error}", source.display())))?;
        engine.import_tree(workspace, parent, &mut tree, overwrite, now())?
    } else {
        let mut tree = disk::DirectorySource::open(source)
            .map_err(|error| CliError::failure(format!("{}: {error}", source.display())))?;
        engine.import_tree(workspace, parent, &mut tree, overwrite, now())?
    };
    let mut report = Report::new(
        format!(
            "Imported {} document(s), {} folder(s), and {} attachment(s); skipped {}",
            summary.documents.len(),
            summary.folders,
            summary.attachments,
            summary.skipped.len()
        ),
        json!({
            "documents": summary.documents,
            "folders": summary.folders,
            "attachments": summary.attachments,
            "skipped": summary.skipped,
            "unresolved_links": summary.unresolved_links,
        }),
    );
    report.warnings = summary
        .skipped
        .iter()
        .map(|(path, reason)| format!("skipped {path}: {reason}"))
        .collect();
    for (source_path, target) in &summary.unresolved_links {
        report
            .warnings
            .push(format!("unresolved link in {source_path}: {target}"));
    }
    Ok(report)
}
