use refmd_engine::DocumentSummary;
use refmd_engine::document::{KIND_FOLDER, KIND_MARKDOWN};
use serde_json::{Value, json};

use crate::error::CliError;
use crate::path::{self, Path, Target};
use crate::remote::Remote;

use super::{
    Report, collect, create_item, document, format_time, id_text, item, item_json, now, parent_of,
    relative_path, workspace_list,
};

/// `ls [PATH]`: the workspaces, or the items of a workspace or folder.
pub fn ls(
    remote: &dyn Remote,
    target: Option<&str>,
    long: bool,
    recursive: bool,
) -> Result<Report, CliError> {
    let Some(target) = target else {
        return workspace_list(remote);
    };
    let engine = remote.lock()?;
    let parsed = Path::parse(target)?;
    let resolved = path::resolve(&engine, &parsed)?;
    let workspace = resolved.workspace();
    let documents = engine.documents(workspace)?;
    let listed: Vec<DocumentSummary> = match &resolved {
        Target::Item { item, .. } if item.kind != KIND_FOLDER => vec![item.clone()],
        _ => {
            let parent = resolved.as_folder().flatten();
            let mut listed = Vec::new();
            collect(&documents, parent, recursive, &mut listed);
            listed
        }
    };
    let base = match &resolved {
        Target::Item { item, .. } if item.kind == KIND_FOLDER => Some(item.resource),
        _ => None,
    };
    let lines: Vec<String> = listed
        .iter()
        .map(|item| {
            let shown = if recursive {
                relative_path(&documents, item, base)
            } else {
                path::escape(&item.title)
            };
            let suffix = if item.kind == KIND_FOLDER { "/" } else { "" };
            if long {
                format!(
                    "{}\t@{}\t{shown}{suffix}",
                    item.kind,
                    id_text(&item.resource)
                )
            } else {
                format!("{shown}{suffix}")
            }
        })
        .collect();
    let json = Value::Array(
        listed
            .iter()
            .map(|item| item_json(&engine, workspace, &documents, item))
            .collect(),
    );
    Ok(Report::new(lines.join("\n"), json))
}

/// `cat PATH`.
pub fn cat(remote: &dyn Remote, target: &str) -> Result<Report, CliError> {
    let engine = remote.lock()?;
    let (workspace, item) = document(&engine, target)?;
    let text = engine.document_text(workspace, item.resource)?;
    let documents = engine.documents(workspace)?;
    let mut json = item_json(&engine, workspace, &documents, &item);
    json["text"] = Value::String(text.clone());
    Ok(Report {
        text,
        json,
        raw: true,
        ..Report::default()
    })
}

/// `mkdir PATH`.
pub fn mkdir(remote: &dyn Remote, target: &str, parents: bool) -> Result<Report, CliError> {
    let parsed = Path::parse(target)?;
    let mut engine = remote.lock()?;
    let (workspace, parent, last) = parent_of(&mut engine, &parsed, parents)?;
    let documents = engine.documents(workspace)?;
    let folder = match path::find_child(&documents, parent, last)? {
        Some(item) if item.kind == KIND_FOLDER && parents => item.resource,
        Some(_) => return Err(CliError::usage(format!("{target} already exists"))),
        None => create_item(&mut engine, workspace, last, KIND_FOLDER, parent)?,
    };
    Ok(Report::new(
        format!("Created folder {target}"),
        json!({ "id": id_text(&folder), "workspace": id_text(&workspace) }),
    ))
}

/// `write PATH`: replaces a document's text, creating the document if it
/// does not exist.
#[cfg(test)]
pub fn write(
    remote: &dyn Remote,
    target: &str,
    text: &str,
    parents: bool,
) -> Result<Report, CliError> {
    write_typed(remote, target, text, None, parents)
}

/// Like [`write`], with an optional document type (`doc_type`) used when
/// creating a new document (defaults to `markdown`).
pub fn write_typed(
    remote: &dyn Remote,
    target: &str,
    text: &str,
    doc_type: Option<&str>,
    parents: bool,
) -> Result<Report, CliError> {
    let parsed = Path::parse(target)?;
    let mut engine = remote.lock()?;
    let (workspace, parent, last) = parent_of(&mut engine, &parsed, parents)?;
    let documents = engine.documents(workspace)?;
    let kind = doc_type
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(KIND_MARKDOWN);
    let (resource, created) = match path::find_child(&documents, parent, last)? {
        Some(item) if item.kind == KIND_FOLDER => {
            return Err(CliError::usage(format!("{target} is a folder")));
        }
        Some(item) => (item.resource, false),
        None => (
            create_item(&mut engine, workspace, last, kind, parent)?,
            true,
        ),
    };
    let changed = engine.set_document_text(workspace, resource, text, now())?;
    let verb = if created {
        "Created"
    } else if changed {
        "Updated"
    } else {
        "Unchanged:"
    };
    Ok(Report::new(
        format!("{verb} {target}"),
        json!({ "id": id_text(&resource), "workspace": id_text(&workspace), "created": created, "changed": changed || created }),
    ))
}

/// `edit PATH`: opens the text in `editor`, which returns the new text, and
/// stores it if it changed.
pub fn edit(
    remote: &dyn Remote,
    target: &str,
    editor: impl FnOnce(&str) -> Result<String, CliError>,
) -> Result<Report, CliError> {
    let (workspace, item, before) = {
        let engine = remote.lock()?;
        let (workspace, item) = document(&engine, target)?;
        let text = engine.document_text(workspace, item.resource)?;
        (workspace, item, text)
    };
    // The engine is not locked while the editor runs, so that the session
    // keeps synchronizing.
    let after = editor(&before)?;
    let changed = remote
        .lock()?
        .set_document_text(workspace, item.resource, &after, now())?;
    let text = if changed {
        format!("Updated {target}")
    } else {
        format!("Unchanged: {target}")
    };
    Ok(Report::new(
        text,
        json!({ "id": id_text(&item.resource), "changed": changed }),
    ))
}

/// `search QUERY`.
pub fn search(
    remote: &dyn Remote,
    query: &str,
    workspace: Option<&str>,
) -> Result<Report, CliError> {
    let engine = remote.lock()?;
    let only = workspace
        .map(|name| path::resolve_workspace(&engine, &Path::parse(name)?.workspace))
        .transpose()?;
    let mut lines = Vec::new();
    let mut results = Vec::new();
    // A command runs once, so it indexes every changed document first.
    engine.index_documents()?;
    for hit in engine.search(query)? {
        if only.is_some_and(|only| only != hit.workspace) {
            continue;
        }
        let documents = engine.documents(hit.workspace)?;
        let Some(item) = documents.iter().find(|item| item.resource == hit.resource) else {
            continue;
        };
        let mut json = item_json(&engine, hit.workspace, &documents, item);
        if let Some(snippet) = &hit.snippet {
            json["snippet"] = json!(snippet);
        }
        if let Some(line) = hit.line {
            json["line"] = json!(line);
        }
        lines.push(json["path"].as_str().unwrap_or_default().to_owned());
        results.push(json);
    }
    Ok(Report::new(lines.join("\n"), Value::Array(results)))
}

/// `mv PATH DESTINATION`: moves a document or folder into a folder, or to the
/// top of its workspace when `destination` is `None` or names the
/// workspace.
pub fn mv(
    remote: &dyn Remote,
    source: &str,
    destination: Option<&str>,
) -> Result<Report, CliError> {
    let mut engine = remote.lock()?;
    let (workspace, moved) = item(&engine, source, false)?;
    let parent = match destination {
        None => None,
        Some(destination) => match path::resolve(&engine, &Path::parse(destination)?)? {
            target if target.workspace() != workspace => {
                return Err(CliError::usage(
                    "documents move only within their workspace",
                ));
            }
            target => target
                .as_folder()
                .ok_or_else(|| CliError::usage(format!("{destination} is not a folder")))?,
        },
    };
    engine.move_document(workspace, moved.resource, parent, now())?;
    let documents = engine.documents(workspace)?;
    let mut report = Report::new(String::new(), Value::Null);
    if let Some(item) = documents
        .iter()
        .find(|item| item.resource == moved.resource)
    {
        let name = engine.workspace_name(workspace).unwrap_or_default();
        let shown = path::item_path(&name, &documents, item);
        report.text = format!("Moved {source} to {shown}");
        report.json = item_json(&engine, workspace, &documents, item);
        let siblings = documents
            .iter()
            .filter(|other| other.parent == item.parent && other.title == item.title)
            .count();
        if siblings > 1 {
            report.warnings.push(format!(
                "another item is titled {:?} there; name this one @{}",
                item.title,
                id_text(&item.resource)
            ));
        }
    }
    Ok(report)
}

/// `rename PATH TITLE`.
pub fn rename(remote: &dyn Remote, target: &str, title: &str) -> Result<Report, CliError> {
    if title.trim().is_empty() {
        return Err(CliError::usage("give a title"));
    }
    let mut engine = remote.lock()?;
    let (workspace, renamed) = item(&engine, target, false)?;
    engine.rename_document(workspace, renamed.resource, title, now())?;
    let documents = engine.documents(workspace)?;
    let item = documents
        .iter()
        .find(|item| item.resource == renamed.resource)
        .cloned()
        .unwrap_or(DocumentSummary {
            title: title.to_owned(),
            ..renamed
        });
    Ok(Report::new(
        format!("Renamed {target} to {}", path::escape(title)),
        item_json(&engine, workspace, &documents, &item),
    ))
}

/// `rm PATH`: moves a document or folder, with everything in it, to the
/// trash.
pub fn rm(remote: &dyn Remote, target: &str) -> Result<Report, CliError> {
    let mut engine = remote.lock()?;
    let (workspace, trashed) = item(&engine, target, false)?;
    engine.trash_document(workspace, trashed.resource, now())?;
    Ok(Report::new(
        format!("Moved {target} to the trash"),
        json!({ "id": id_text(&trashed.resource), "workspace": id_text(&workspace) }),
    ))
}

/// `trash list [WORKSPACE]`.
pub fn trash_list(remote: &dyn Remote, workspace: Option<&str>) -> Result<Report, CliError> {
    let engine = remote.lock()?;
    let workspaces = match workspace {
        Some(name) => vec![path::resolve_workspace(
            &engine,
            &Path::parse(name)?.workspace,
        )?],
        None => engine
            .workspaces()?
            .into_iter()
            .map(|summary| summary.workspace)
            .collect(),
    };
    let mut lines = Vec::new();
    let mut items = Vec::new();
    for workspace in workspaces {
        let all = engine.all_documents(workspace)?;
        for item in engine.trashed_documents(workspace)? {
            let mut json = item_json(&engine, workspace, &all, &item);
            let trashed = item.trashed.unwrap_or_default();
            json["trashed"] = json!(trashed);
            lines.push(format!(
                "{}{}\t{}",
                json["path"].as_str().unwrap_or_default(),
                if item.kind == KIND_FOLDER { "/" } else { "" },
                format_time(trashed)
            ));
            items.push(json);
        }
    }
    Ok(Report::new(lines.join("\n"), Value::Array(items)))
}

/// `trash restore PATH`.
pub fn trash_restore(remote: &dyn Remote, target: &str) -> Result<Report, CliError> {
    let mut engine = remote.lock()?;
    let (workspace, item) = item(&engine, target, true)?;
    if item.trashed.is_none() {
        return Err(CliError::usage(format!(
            "{target} is not in the trash itself; restore the folder that is"
        )));
    }
    engine.restore_document(workspace, item.resource, now())?;
    Ok(Report::new(
        format!("Restored {target}"),
        json!({ "id": id_text(&item.resource), "workspace": id_text(&workspace) }),
    ))
}

/// `trash purge PATH`: asks the server to delete a document or folder in the
/// trash, with everything in it, permanently.
pub fn trash_purge(remote: &dyn Remote, target: &str) -> Result<Report, CliError> {
    let mut engine = remote.lock()?;
    let (workspace, item) = item(&engine, target, true)?;
    if item.trashed.is_none() {
        return Err(CliError::usage(format!(
            "{target} is not in the trash itself"
        )));
    }
    engine.purge_document(workspace, item.resource)?;
    Ok(Report::new(
        format!("Asked the server to delete {target} permanently"),
        json!({ "id": id_text(&item.resource), "workspace": id_text(&workspace) }),
    ))
}
