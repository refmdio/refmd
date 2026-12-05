//! References to workspaces, folders, and documents: resource URIs and paths
//! (docs/mcp.md, section 3).

use refmd_engine::document::{KIND_FOLDER, KIND_MARKDOWN};
use refmd_engine::session::auth::{decode_id, encode_id};
use refmd_engine::{DocumentSummary, Engine, Id, ShareLevel};
use serde_json::{Value, json};

use super::access::{Access, Action};
use crate::error::CliError;
use crate::path::{self, Path, Segment, Target};

/// The prefix of item URIs: `refmd://items/{workspace}/{item}`.
pub const URI_PREFIX: &str = "refmd://items/";

/// The URI of an item.
pub fn uri(workspace: Id, item: Id) -> String {
    format!("{URI_PREFIX}{}/{}", encode_id(&workspace), encode_id(&item))
}

/// Parses an item URI into its workspace and item.
pub fn parse_uri(text: &str) -> Option<(Id, Id)> {
    let rest = text.strip_prefix(URI_PREFIX)?;
    let (workspace, item) = rest.split_once('/')?;
    Some((decode_id(workspace)?, decode_id(item)?))
}

/// The media type of a document's text.
pub fn mime_type(kind: &str) -> &'static str {
    if kind == KIND_MARKDOWN {
        "text/markdown"
    } else {
        "text/plain"
    }
}

/// The share level of the most permissive active share link that covers
/// `resource`: a link to it or to a folder above it.
pub fn shared_by(
    engine: &Engine,
    workspace: Id,
    documents: &[DocumentSummary],
    resource: Option<Id>,
) -> Option<ShareLevel> {
    let resource = resource?;
    let now = crate::commands::now();
    let links: Vec<_> = engine
        .share_links(workspace)
        .ok()?
        .into_iter()
        .filter(|link| link.expires.is_none_or(|expires| expires > now))
        .collect();
    if links.is_empty() {
        return None;
    }
    let mut level = None;
    let mut current = Some(resource);
    let mut steps = 0;
    while let Some(id) = current {
        for link in links.iter().filter(|link| link.resource == id) {
            level = level.max(Some(link.level));
        }
        current = documents
            .iter()
            .find(|document| document.resource == id)
            .and_then(|document| document.parent);
        steps += 1;
        if steps > documents.len() {
            break;
        }
    }
    level
}

/// The name of a share level in results.
pub fn level_name(level: ShareLevel) -> &'static str {
    match level {
        ShareLevel::View => "view",
        ShareLevel::Comment => "comment",
        ShareLevel::Edit => "edit",
    }
}

/// An item as tools and resources describe it, with the level of the share
/// link that exposes it, if any.
pub fn describe(
    engine: &Engine,
    workspace: Id,
    documents: &[DocumentSummary],
    item: &DocumentSummary,
) -> Value {
    let name = engine.workspace_name(workspace).unwrap_or_default();
    let mut value = json!({
        "uri": uri(workspace, item.resource),
        "id": encode_id(&item.resource),
        "workspace": encode_id(&workspace),
        "path": path::item_path(&name, documents, item),
        "title": item.title,
        "kind": item.kind,
    });
    if let Some(level) = shared_by(engine, workspace, documents, Some(item.resource)) {
        value["share_link"] = json!(level_name(level));
    }
    value
}

/// The deepest folder on a new item's path that exists already: the folder
/// that the new item and any folders created for it end up in.
pub fn existing_parent(
    engine: &Engine,
    workspace: Id,
    parsed: &Path,
) -> Result<Option<Id>, CliError> {
    let documents = engine.documents(workspace)?;
    let mut parent = None;
    let folders = parsed.items.len().saturating_sub(1);
    for segment in &parsed.items[..folders] {
        match path::find_child(&documents, parent, segment)? {
            Some(item) if item.kind == KIND_FOLDER => parent = Some(item.resource),
            _ => break,
        }
    }
    Ok(parent)
}

/// Checks `action` in `workspace`, or on `resource`, for `reference`,
/// reporting what lies outside the scope as the reference not existing, so
/// that the scope does not reveal it.
pub(crate) fn check(
    engine: &Engine,
    access: &Access,
    workspace: Id,
    resource: Option<Id>,
    action: Action,
    reference: &str,
) -> Result<(), CliError> {
    access
        .check(engine, workspace, resource, action)
        .map_err(|error| match error.kind {
            crate::error::ErrorKind::NotFound => {
                CliError::not_found(format!("{reference} does not exist"))
            }
            _ => error,
        })
}

/// Resolves the workspace a path starts with among the visible workspaces
/// only, so that names outside the scope neither resolve nor make a name
/// ambiguous.
pub(crate) fn visible_workspace(
    engine: &Engine,
    access: &Access,
    parsed: &Path,
    reference: &str,
) -> Result<Id, CliError> {
    let missing = || CliError::not_found(format!("{reference} does not exist"));
    let visible = access.workspaces(engine)?;
    match &parsed.workspace {
        Segment::Id(id) => visible
            .iter()
            .find(|summary| summary.workspace == *id)
            .map(|summary| summary.workspace)
            .ok_or_else(missing),
        Segment::Title(name) => {
            let matches: Vec<Id> = visible
                .iter()
                .filter(|summary| summary.name.as_deref() == Some(name.as_str()))
                .map(|summary| summary.workspace)
                .collect();
            match matches.as_slice() {
                [workspace] => Ok(*workspace),
                [] => Err(missing()),
                _ => Err(CliError::not_found(format!(
                    "several workspaces are named {name:?}; use one of {}",
                    matches
                        .iter()
                        .map(|id| format!("@{}", encode_id(id)))
                        .collect::<Vec<_>>()
                        .join(", ")
                ))),
            }
        }
    }
}

/// The path with its workspace given by identifier, once resolved.
pub(crate) fn anchored(parsed: &Path, workspace: Id) -> Path {
    Path {
        workspace: Segment::Id(workspace),
        items: parsed.items.clone(),
    }
}

/// Resolves a workspace given by name, `@id`, or path within the scope.
pub fn workspace(
    engine: &Engine,
    access: &Access,
    reference: &str,
    action: Action,
) -> Result<Id, CliError> {
    let parsed = Path::parse(reference)?;
    let workspace = visible_workspace(engine, access, &parsed, reference)?;
    check(engine, access, workspace, None, action, reference)?;
    Ok(workspace)
}

/// Resolves a document or folder given by its URI or path within the scope.
pub fn item(
    engine: &Engine,
    access: &Access,
    reference: &str,
    action: Action,
) -> Result<(Id, DocumentSummary), CliError> {
    let (workspace, found) = if let Some((workspace, id)) = parse_uri(reference) {
        check(engine, access, workspace, None, Action::Read, reference)?;
        let found = engine
            .documents(workspace)?
            .into_iter()
            .find(|item| item.resource == id)
            .ok_or_else(|| {
                CliError::not_found(format!("{reference} does not exist or is in the trash"))
            })?;
        (workspace, found)
    } else {
        if reference.contains("://") {
            return Err(CliError::usage(format!(
                "{reference} is not a RefMD URI; give a URI from a previous result or a path"
            )));
        }
        let parsed = Path::parse(reference)?;
        let workspace = visible_workspace(engine, access, &parsed, reference)?;
        check(engine, access, workspace, None, Action::Read, reference)?;
        match path::resolve(engine, &anchored(&parsed, workspace))? {
            Target::Item { workspace, item } => (workspace, item),
            Target::Workspace(_) => {
                return Err(CliError::usage(format!(
                    "{reference} is a workspace; give a document or folder"
                )));
            }
        }
    };
    check(
        engine,
        access,
        workspace,
        Some(found.resource),
        action,
        reference,
    )?;
    Ok((workspace, found))
}

/// Resolves a document, not a folder.
pub fn document(
    engine: &Engine,
    access: &Access,
    reference: &str,
    action: Action,
) -> Result<(Id, DocumentSummary), CliError> {
    let (workspace, item) = item(engine, access, reference, action)?;
    if item.kind == KIND_FOLDER {
        return Err(CliError::usage(format!(
            "{reference} is a folder, not a document"
        )));
    }
    Ok((workspace, item))
}

/// Resolves the folder a reference names: `None` for a workspace's top
/// level. `action` is checked in the folder, or in the workspace for its top
/// level.
pub fn folder(
    engine: &Engine,
    access: &Access,
    reference: &str,
    action: Action,
) -> Result<(Id, Option<Id>), CliError> {
    if parse_uri(reference).is_some() {
        let (workspace, item) = item(engine, access, reference, action)?;
        if item.kind != KIND_FOLDER {
            return Err(CliError::usage(format!("{reference} is not a folder")));
        }
        return Ok((workspace, Some(item.resource)));
    }
    let parsed = Path::parse(reference)?;
    let workspace = visible_workspace(engine, access, &parsed, reference)?;
    check(engine, access, workspace, None, Action::Read, reference)?;
    let target = path::resolve(engine, &anchored(&parsed, workspace))?;
    let folder = target
        .as_folder()
        .ok_or_else(|| CliError::usage(format!("{reference} is not a folder")))?;
    check(engine, access, workspace, folder, action, reference)?;
    Ok((workspace, folder))
}

/// An excerpt of `text` around the first case-insensitive occurrence of
/// `query`, or its beginning.
pub fn snippet(text: &str, query: &str) -> String {
    const BEFORE: usize = 60;
    const LENGTH: usize = 200;
    let characters: Vec<char> = text.chars().collect();
    let needle: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    let found = (!needle.is_empty())
        .then(|| {
            (0..characters.len()).find(|start| {
                let mut lowered = characters[*start..]
                    .iter()
                    .flat_map(|character| character.to_lowercase());
                needle
                    .iter()
                    .all(|expected| lowered.next() == Some(*expected))
            })
        })
        .flatten();
    let start = found.map_or(0, |index| index.saturating_sub(BEFORE));
    let end = (start + LENGTH).min(characters.len());
    let mut excerpt: String = characters[start..end]
        .iter()
        .map(|character| {
            if character.is_whitespace() {
                ' '
            } else {
                *character
            }
        })
        .collect();
    excerpt = excerpt.split_whitespace().collect::<Vec<_>>().join(" ");
    if start > 0 {
        excerpt.insert(0, '…');
    }
    if end < characters.len() {
        excerpt.push('…');
    }
    excerpt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_and_parses_uris() {
        let (workspace, item) = (Id([1; 16]), Id([250; 16]));
        let text = uri(workspace, item);
        assert!(text.starts_with("refmd://items/"));
        assert_eq!(parse_uri(&text), Some((workspace, item)));
        assert_eq!(parse_uri("refmd://items/x/y"), None);
        assert_eq!(parse_uri("file:///tmp/x"), None);
    }

    #[test]
    fn makes_snippets_around_matches() {
        assert_eq!(snippet("Hello\nWorld", "world"), "Hello World");
        let long = format!("{}needle{}", "a".repeat(100), "b".repeat(300));
        let excerpt = snippet(&long, "NEEDLE");
        assert!(excerpt.starts_with('…') && excerpt.ends_with('…'));
        assert!(excerpt.contains("needle"));
        assert_eq!(snippet("会議の議事録です", "議事録"), "会議の議事録です");
        assert_eq!(snippet("", "x"), "");
    }
}
