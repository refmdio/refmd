//! The commands that read and change workspaces (docs/cli.md, section 2).
//! They work on the local engine; synchronizing before and after them is the
//! caller's choice.

mod documents;
mod metadata;
mod transfer;
mod workspace;

use refmd_engine::document::KIND_FOLDER;
#[cfg(test)]
use refmd_engine::document::KIND_MARKDOWN;
use refmd_engine::session::auth::encode_id;
use refmd_engine::{DocumentSummary, Engine, Id};
use serde_json::{Value, json};

use crate::error::CliError;
use crate::path::{self, Path, Segment, Target};
#[cfg(test)]
use crate::remote::Remote;

#[cfg(test)]
pub use documents::write;
pub use documents::{
    cat, edit, ls, mkdir, mv, rename, rm, search, trash_list, trash_purge, trash_restore,
    write_typed,
};
pub use metadata::{
    attach, attachments_delete, attachments_get, attachments_list, comments_list, comments_post,
    comments_resolve, history_list, history_restore, history_show, links_create, links_list,
    links_revoke, tags_get, tags_list, tags_set,
};
#[cfg(test)]
pub use transfer::export;
pub use transfer::{export_with_mode, import};
pub use workspace::{
    workspace_create, workspace_delete, workspace_leave, workspace_list, workspace_members,
    workspace_promote_owner, workspace_remove_member, workspace_set_role, workspace_transfer_owner,
};

/// How deep `import` descends into directories.
#[cfg(test)]
const IMPORT_DEPTH: usize = refmd_engine::transfer::disk::DEPTH;

/// The result of a command, as text for people and JSON for programs.
#[derive(Debug, Default)]
pub struct Report {
    pub text: String,
    pub json: Value,
    /// Printed exactly, without a trailing newline, as the body of `cat`.
    pub raw: bool,
    pub warnings: Vec<String>,
    /// Prints nothing, for commands that own standard output.
    pub silent: bool,
}

impl Report {
    pub(crate) fn new(text: impl Into<String>, json: Value) -> Self {
        Self {
            text: text.into(),
            json,
            ..Self::default()
        }
    }
}

/// The current time in milliseconds since the Unix epoch.
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn id_text(id: &Id) -> String {
    encode_id(id)
}

fn item_json(
    engine: &Engine,
    workspace: Id,
    documents: &[DocumentSummary],
    item: &DocumentSummary,
) -> Value {
    let name = engine.workspace_name(workspace).unwrap_or_default();
    json!({
        "id": id_text(&item.resource),
        "title": item.title,
        "kind": item.kind,
        "parent": item.parent.as_ref().map(id_text),
        "path": path::item_path(&name, documents, item),
    })
}

fn decode_cli_id(text: &str) -> Result<Id, CliError> {
    path::parse_id(text)
}

/// The items under `parent`, folders first, depth-first when recursive.
pub(crate) fn collect(
    documents: &[DocumentSummary],
    parent: Option<Id>,
    recursive: bool,
    out: &mut Vec<DocumentSummary>,
) {
    let mut children = path::children(documents, parent);
    children.sort_by(|a, b| {
        (a.kind != KIND_FOLDER)
            .cmp(&(b.kind != KIND_FOLDER))
            .then(a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
    for child in children {
        let folder = child.kind == KIND_FOLDER;
        let resource = child.resource;
        out.push(child);
        if recursive && folder {
            collect(documents, Some(resource), true, out);
        }
    }
}

/// The path of `item` below the folder `base`.
fn relative_path(
    documents: &[DocumentSummary],
    item: &DocumentSummary,
    base: Option<Id>,
) -> String {
    let mut parts = vec![path::escape(&item.title)];
    let mut parent = item.parent;
    while let Some(id) = parent {
        if Some(id) == base {
            break;
        }
        let Some(folder) = documents.iter().find(|candidate| candidate.resource == id) else {
            break;
        };
        parts.push(path::escape(&folder.title));
        parent = folder.parent;
    }
    parts.reverse();
    parts.join("/")
}

fn document(engine: &Engine, target: &str) -> Result<(Id, DocumentSummary), CliError> {
    match path::resolve(engine, &Path::parse(target)?)? {
        Target::Item { workspace, item } if item.kind != KIND_FOLDER => Ok((workspace, item)),
        Target::Item { .. } => Err(CliError::usage(format!("{target} is a folder"))),
        Target::Workspace(_) => Err(CliError::usage(format!("{target} is a workspace"))),
    }
}

/// Resolves the parent folder of a new item, creating missing folders when
/// `parents` is set. Returns the workspace, the parent, and the new item's
/// last segment.
pub(crate) fn parent_of<'p>(
    engine: &mut Engine,
    parsed: &'p Path,
    parents: bool,
) -> Result<(Id, Option<Id>, &'p Segment), CliError> {
    let (parent_path, last) = parsed
        .split_last()
        .ok_or_else(|| CliError::usage("give a path inside a workspace"))?;
    let workspace = path::resolve_workspace(engine, &parent_path.workspace)?;
    let mut parent = None;
    for segment in &parent_path.items {
        let documents = engine.documents(workspace)?;
        parent = match path::find_child(&documents, parent, segment)? {
            Some(item) if item.kind == KIND_FOLDER => Some(item.resource),
            Some(item) => return Err(CliError::usage(format!("{} is not a folder", item.title))),
            None if parents => Some(create_item(
                engine,
                workspace,
                segment,
                KIND_FOLDER,
                parent,
            )?),
            None => {
                return Err(CliError::not_found(format!(
                    "the folder {} does not exist; use --parents to create it",
                    path::display_segment(segment)
                )));
            }
        };
    }
    Ok((workspace, parent, last))
}

fn create_item(
    engine: &mut Engine,
    workspace: Id,
    segment: &Segment,
    kind: &str,
    parent: Option<Id>,
) -> Result<Id, CliError> {
    let Segment::Title(title) = segment else {
        return Err(CliError::not_found(format!(
            "{} does not exist",
            path::display_segment(segment)
        )));
    };
    Ok(engine.create_document(workspace, title, kind, parent, now())?)
}

/// Resolves a path to a document or folder, not a workspace.
fn item(engine: &Engine, target: &str, trash: bool) -> Result<(Id, DocumentSummary), CliError> {
    let parsed = Path::parse(target)?;
    let resolved = if trash {
        path::resolve_with_trash(engine, &parsed)?
    } else {
        path::resolve(engine, &parsed)?
    };
    match resolved {
        Target::Item { workspace, item } => Ok((workspace, item)),
        Target::Workspace(_) => Err(CliError::usage(format!(
            "{target} is a workspace; give a document or folder"
        ))),
    }
}

/// A time in milliseconds since the Unix epoch, as `YYYY-MM-DD hh:mm UTC`.
pub fn format_time(milliseconds: u64) -> String {
    let seconds = milliseconds / 1000;
    let (days, of_day) = (seconds / 86_400, seconds % 86_400);
    let (year, month, day) = refmd_engine::civil_from_days(days as i64);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        of_day / 3600,
        (of_day % 3600) / 60
    )
}

/// This device's kind and, for a restricted device, the workspaces and
/// resources its certificate grants with their permissions.
pub fn device_access(engine: &Engine) -> (String, Value) {
    let Some(scope) = engine.device_scope() else {
        return ("full device".into(), json!({ "kind": "full" }));
    };
    let mut parts = Vec::new();
    let mut entries = Vec::new();
    for entry in &scope {
        let workspace = engine
            .workspace_name(entry.workspace)
            .map(|name| path::escape(&name))
            .unwrap_or_else(|| format!("@{}", id_text(&entry.workspace)));
        let target = match entry.resource {
            None => workspace,
            Some(resource) => {
                let title = engine
                    .all_documents(entry.workspace)
                    .ok()
                    .and_then(|documents| {
                        documents
                            .into_iter()
                            .find(|item| item.resource == resource)
                            .map(|item| path::escape(&item.title))
                    })
                    .unwrap_or_else(|| format!("@{}", id_text(&resource)));
                format!("{workspace}/{title}")
            }
        };
        let permissions: Vec<&str> = entry
            .permissions
            .iter()
            .map(|permission| permission.name())
            .collect();
        parts.push(format!("{target} ({})", permissions.join(", ")));
        entries.push(json!({
            "workspace": id_text(&entry.workspace),
            "resource": entry.resource.as_ref().map(id_text),
            "permissions": permissions,
        }));
    }
    (
        format!("restricted device: {}", parts.join("; ")),
        json!({ "kind": "restricted", "scope": entries }),
    )
}

#[cfg(test)]
mod tests;
