//! The commands that read and change workspaces (docs/cli.md, section 2).
//! They work on the local engine; synchronizing before and after them is the
//! caller's choice.

use std::path::{Path as FilePath, PathBuf};

use refmd_engine::document::{KIND_FOLDER, KIND_MARKDOWN};
use refmd_engine::session::auth::encode_id;
use refmd_engine::{DocumentSummary, Engine, Id};
use serde_json::{Value, json};

use refmd_engine::transfer::disk::{self, WriteError};

use crate::error::CliError;
use crate::path::{self, Path, Segment, Target};
use crate::remote::Remote;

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

/// `workspace list`.
pub fn workspace_list(remote: &dyn Remote) -> Result<Report, CliError> {
    let engine = remote.lock()?;
    let workspaces = engine.workspaces()?;
    let text = workspaces
        .iter()
        .map(|summary| {
            let name = summary.name.as_deref().unwrap_or("(name not available)");
            let pending = if summary.pending {
                "  (not yet stored by the server)"
            } else {
                ""
            };
            format!(
                "{}\t@{}{pending}",
                path::escape(name),
                id_text(&summary.workspace)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let json = Value::Array(
        workspaces
            .iter()
            .map(|summary| {
                json!({
                    "id": id_text(&summary.workspace),
                    "name": summary.name,
                    "pending": summary.pending,
                })
            })
            .collect(),
    );
    Ok(Report::new(text, json))
}

/// `workspace create NAME`.
pub fn workspace_create(remote: &dyn Remote, name: &str) -> Result<Report, CliError> {
    if name.trim().is_empty() {
        return Err(CliError::usage("give the workspace a name"));
    }
    let workspace = remote.lock()?.create_workspace(name, now())?;
    Ok(Report::new(
        format!(
            "Created workspace {} (@{})",
            path::escape(name),
            id_text(&workspace)
        ),
        json!({ "id": id_text(&workspace), "name": name }),
    ))
}

/// `workspace delete WORKSPACE`.
pub fn workspace_delete(remote: &dyn Remote, target: &str) -> Result<Report, CliError> {
    let parsed = Path::parse(target)?;
    if !parsed.items.is_empty() {
        return Err(CliError::usage("give a workspace name or @id"));
    }
    let mut engine = remote.lock()?;
    let workspace = path::resolve_workspace(&engine, &parsed.workspace)?;
    let name = engine.workspace_name(workspace).unwrap_or_default();
    engine.delete_workspace(workspace, now())?;
    Ok(Report::new(
        format!(
            "Deleted workspace {} (@{})",
            path::escape(&name),
            id_text(&workspace)
        ),
        json!({ "id": id_text(&workspace), "deleted": true }),
    ))
}

/// `workspace leave WORKSPACE`.
pub fn workspace_leave(remote: &dyn Remote, target: &str) -> Result<Report, CliError> {
    let parsed = Path::parse(target)?;
    if !parsed.items.is_empty() {
        return Err(CliError::usage("give a workspace name or @id"));
    }
    let mut engine = remote.lock()?;
    let workspace = path::resolve_workspace(&engine, &parsed.workspace)?;
    let own = engine
        .account()?
        .ok_or_else(|| CliError::signed_out("not signed in"))?;
    if engine.is_last_owner(workspace) {
        return Err(CliError::usage(
            "you are the only owner; transfer ownership or delete the workspace instead",
        ));
    }
    let name = engine.workspace_name(workspace).unwrap_or_default();
    engine.change_members(
        workspace,
        refmd_engine::Intent::RemoveMember { account: own },
        now(),
    )?;
    Ok(Report::new(
        format!(
            "Left workspace {} (@{})",
            path::escape(&name),
            id_text(&workspace)
        ),
        json!({ "id": id_text(&workspace), "left": true }),
    ))
}

/// `workspace members WORKSPACE`.
pub fn workspace_members(remote: &dyn Remote, target: &str) -> Result<Report, CliError> {
    let parsed = Path::parse(target)?;
    if !parsed.items.is_empty() {
        return Err(CliError::usage("give a workspace name or @id"));
    }
    let engine = remote.lock()?;
    let workspace = path::resolve_workspace(&engine, &parsed.workspace)?;
    let members = engine.members(workspace)?;
    let text = members
        .iter()
        .map(|m| {
            let name = engine
                .member_display_name(m.account)
                .or_else(|| engine.member_email(m.account))
                .unwrap_or_else(|| "-".to_owned());
            let you = if m.you { " (you)" } else { "" };
            format!("{}\t@{}\t{}{you}", name, id_text(&m.account), m.role_name)
        })
        .collect::<Vec<_>>()
        .join("\n");
    let json = Value::Array(
        members
            .iter()
            .map(|m| {
                json!({
                    "account": id_text(&m.account),
                    "role": m.role_name,
                    "owner": m.owner,
                    "you": m.you,
                    "name": engine.member_display_name(m.account),
                    "email": engine.member_email(m.account),
                })
            })
            .collect(),
    );
    Ok(Report::new(text, json))
}

/// `workspace promote-owner WORKSPACE ACCOUNT`.
pub fn workspace_promote_owner(
    remote: &dyn Remote,
    target: &str,
    account_str: &str,
) -> Result<Report, CliError> {
    let parsed = Path::parse(target)?;
    if !parsed.items.is_empty() {
        return Err(CliError::usage("give a workspace name or @id"));
    }
    let account = decode_cli_id(account_str)?;
    let mut engine = remote.lock()?;
    let workspace = path::resolve_workspace(&engine, &parsed.workspace)?;
    engine.promote_to_owner(workspace, account, now())?;
    Ok(Report::new(
        format!(
            "Promoted @{} to Owner in @{}",
            id_text(&account),
            id_text(&workspace)
        ),
        json!({ "workspace": id_text(&workspace), "account": id_text(&account), "role": "Owner" }),
    ))
}

/// `workspace remove-member WORKSPACE ACCOUNT`.
pub fn workspace_remove_member(
    remote: &dyn Remote,
    target: &str,
    account_str: &str,
) -> Result<Report, CliError> {
    let parsed = Path::parse(target)?;
    if !parsed.items.is_empty() {
        return Err(CliError::usage("give a workspace name or @id"));
    }
    let account = decode_cli_id(account_str)?;
    let mut engine = remote.lock()?;
    let workspace = path::resolve_workspace(&engine, &parsed.workspace)?;
    engine.change_members(
        workspace,
        refmd_engine::Intent::RemoveMember { account },
        now(),
    )?;
    Ok(Report::new(
        format!(
            "Removed @{} from @{}",
            id_text(&account),
            id_text(&workspace)
        ),
        json!({ "workspace": id_text(&workspace), "account": id_text(&account), "removed": true }),
    ))
}

/// `workspace set-role WORKSPACE ACCOUNT ROLE`.
pub fn workspace_set_role(
    remote: &dyn Remote,
    target: &str,
    account_str: &str,
    role_name: &str,
) -> Result<Report, CliError> {
    let parsed = Path::parse(target)?;
    if !parsed.items.is_empty() {
        return Err(CliError::usage("give a workspace name or @id"));
    }
    let account = decode_cli_id(account_str)?;
    let mut engine = remote.lock()?;
    let workspace = path::resolve_workspace(&engine, &parsed.workspace)?;
    let roles = engine.roles(workspace)?;
    let (role_id, resolved_name, _) = roles
        .into_iter()
        .find(|(_, name, _)| name.eq_ignore_ascii_case(role_name))
        .ok_or_else(|| CliError::not_found(format!("no role named {role_name:?}")))?;
    engine.change_members(
        workspace,
        refmd_engine::Intent::ChangeMemberRole {
            account,
            role: role_id,
        },
        now(),
    )?;
    Ok(Report::new(
        format!(
            "Set @{} role to {resolved_name} in @{}",
            id_text(&account),
            id_text(&workspace)
        ),
        json!({ "workspace": id_text(&workspace), "account": id_text(&account), "role": resolved_name }),
    ))
}

/// `workspace transfer-owner WORKSPACE ACCOUNT [--demote-role ROLE]`.
pub fn workspace_transfer_owner(
    remote: &dyn Remote,
    target: &str,
    account_str: &str,
    demote_role: Option<&str>,
) -> Result<Report, CliError> {
    let parsed = Path::parse(target)?;
    if !parsed.items.is_empty() {
        return Err(CliError::usage("give a workspace name or @id"));
    }
    let account = decode_cli_id(account_str)?;
    let mut engine = remote.lock()?;
    let workspace = path::resolve_workspace(&engine, &parsed.workspace)?;
    let roles = engine.roles(workspace)?;
    let target_name = demote_role.unwrap_or("Admin");
    let (demote_id, demote_name) = roles
        .iter()
        .find(|(_, name, _)| name.eq_ignore_ascii_case(target_name))
        .or_else(|| {
            if demote_role.is_none() {
                roles.iter().max_by_key(|(_, _, p)| p.bits().count_ones())
            } else {
                None
            }
        })
        .map(|(id, name, _)| (*id, name.clone()))
        .ok_or_else(|| CliError::not_found(format!("no role named {target_name}")))?;
    engine.transfer_ownership(workspace, account, demote_id, now())?;
    Ok(Report::new(
        format!(
            "Transferred ownership of @{} to @{} (your role is now {})",
            id_text(&workspace),
            id_text(&account),
            demote_name
        ),
        json!({
            "workspace": id_text(&workspace),
            "new_owner": id_text(&account),
            "demoted_to": demote_name,
        }),
    ))
}

fn decode_cli_id(text: &str) -> Result<Id, CliError> {
    path::parse_id(text)
}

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

/// Attaches a file to an existing document (encrypted end-to-end) and reports
/// its relative Markdown path (`./attachments/...`).
pub fn attach(
    remote: &dyn Remote,
    target: &str,
    name: &str,
    bytes: &[u8],
) -> Result<Report, CliError> {
    let mut engine = remote.lock()?;
    let (workspace, item) = document(&engine, target)?;
    let (attachment, relative_path) =
        engine.add_named_attachment(workspace, item.resource, name, bytes, now())?;
    Ok(Report::new(
        relative_path.clone(),
        json!({
            "workspace": encode_id(&workspace),
            "document": encode_id(&item.resource),
            "attachment": encode_id(&attachment),
            "path": relative_path,
            "name": name,
            "bytes": bytes.len(),
        }),
    ))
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
        let json = item_json(&engine, hit.workspace, &documents, item);
        lines.push(json["path"].as_str().unwrap_or_default().to_owned());
        results.push(json);
    }
    Ok(Report::new(lines.join("\n"), Value::Array(results)))
}

/// `export PATH DIRECTORY`: writes documents as Markdown files, folders as
/// directories, and attachments to an `attachments` directory, with links
/// between them as relative paths.
pub fn export(
    remote: &dyn Remote,
    target: &str,
    directory: &FilePath,
    force: bool,
) -> Result<Report, CliError> {
    let engine = remote.lock()?;
    let resolved = path::resolve(&engine, &Path::parse(target)?)?;
    let root = match &resolved {
        Target::Item { item, .. } => Some(item.resource),
        Target::Workspace(_) => None,
    };
    let export = engine.export_tree(resolved.workspace(), root)?;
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

/// How deep `import` descends into directories.
#[cfg(test)]
const IMPORT_DEPTH: usize = disk::DEPTH;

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
