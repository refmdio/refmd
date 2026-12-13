//! Paths of workspaces, folders, and documents (docs/cli.md, section 3).
//!
//! A path is a workspace followed by the titles of folders and a document,
//! separated by `/`. A segment may instead name an item by its identifier as
//! `@` followed by the identifier in base64url. A backslash escapes `/`, `@`,
//! and itself in titles.

use refmd_engine::document::KIND_FOLDER;
use refmd_engine::session::auth::{decode_id, encode_id};
use refmd_engine::{DocumentSummary, Engine, Id, WorkspaceSummary};

use crate::error::CliError;

/// One segment of a path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Segment {
    Title(String),
    Id(Id),
}

/// A parsed path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Path {
    pub workspace: Segment,
    pub items: Vec<Segment>,
}

/// What a path names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Workspace(Id),
    Item {
        workspace: Id,
        item: DocumentSummary,
    },
}

impl Target {
    pub fn workspace(&self) -> Id {
        match self {
            Self::Workspace(workspace) | Self::Item { workspace, .. } => *workspace,
        }
    }

    /// The folder this target is, or `None` for a workspace's top level;
    /// `Err` if it is a document.
    pub fn as_folder(&self) -> Option<Option<Id>> {
        match self {
            Self::Workspace(_) => Some(None),
            Self::Item { item, .. } if item.kind == KIND_FOLDER => Some(Some(item.resource)),
            Self::Item { .. } => None,
        }
    }
}

impl Path {
    /// Parses a path.
    pub fn parse(text: &str) -> Result<Self, CliError> {
        let mut segments = Vec::new();
        let mut current = String::new();
        let mut identifier = false;
        let mut escaped = false;
        let mut started = false;
        for character in text.chars() {
            if escaped {
                current.push(character);
                escaped = false;
                started = true;
                continue;
            }
            match character {
                '\\' => escaped = true,
                '/' => {
                    if started || !current.is_empty() {
                        segments.push(segment(&current, identifier, text)?);
                    }
                    current.clear();
                    identifier = false;
                    started = false;
                }
                '@' if !started && current.is_empty() => {
                    identifier = true;
                    started = true;
                }
                other => {
                    current.push(other);
                    started = true;
                }
            }
        }
        if escaped {
            return Err(CliError::usage(format!(
                "the path {text:?} ends with a backslash"
            )));
        }
        if started || !current.is_empty() {
            segments.push(segment(&current, identifier, text)?);
        }
        let mut segments = segments.into_iter();
        let workspace = segments
            .next()
            .ok_or_else(|| CliError::usage("give a path that starts with a workspace"))?;
        Ok(Self {
            workspace,
            items: segments.collect(),
        })
    }

    /// The path without its last item, and that item; `None` for a
    /// workspace's path.
    pub fn split_last(&self) -> Option<(Path, &Segment)> {
        let (last, parents) = self.items.split_last()?;
        Some((
            Path {
                workspace: self.workspace.clone(),
                items: parents.to_vec(),
            },
            last,
        ))
    }
}

fn segment(text: &str, identifier: bool, path: &str) -> Result<Segment, CliError> {
    if identifier {
        return decode_id(text)
            .map(Segment::Id)
            .ok_or_else(|| CliError::usage(format!("@{text} in {path:?} is not an identifier")));
    }
    if text.is_empty() {
        return Err(CliError::usage(format!(
            "the path {path:?} has an empty title"
        )));
    }
    Ok(Segment::Title(text.to_owned()))
}

/// Decodes a 16-byte base64url identifier, accepting an optional leading `@`.
pub fn parse_id(raw: &str) -> Result<Id, CliError> {
    let bare = raw.strip_prefix('@').unwrap_or(raw);
    decode_id(bare).ok_or_else(|| CliError::usage(format!("invalid identifier `{raw}`")))
}

/// Escapes a title for use in a path.
pub fn escape(title: &str) -> String {
    let mut escaped = String::with_capacity(title.len());
    for (index, character) in title.chars().enumerate() {
        if matches!(character, '/' | '\\') || (index == 0 && character == '@') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// Resolves the workspace `segment` names among `workspaces`, calling
/// `missing` to produce the error message when no workspace matches.
pub fn resolve_workspace_from(
    workspaces: &[WorkspaceSummary],
    segment: &Segment,
    missing: impl FnOnce() -> String,
) -> Result<Id, CliError> {
    match segment {
        Segment::Id(id) => workspaces
            .iter()
            .find(|summary| summary.workspace == *id)
            .map(|summary| summary.workspace)
            .ok_or_else(|| CliError::not_found(missing())),
        Segment::Title(name) => {
            let matches: Vec<Id> = workspaces
                .iter()
                .filter(|summary| summary.name.as_deref() == Some(name.as_str()))
                .map(|summary| summary.workspace)
                .collect();
            match matches.as_slice() {
                [workspace] => Ok(*workspace),
                [] => Err(CliError::not_found(missing())),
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

/// Resolves the workspace a segment names among the account's workspaces.
pub fn resolve_workspace(engine: &Engine, segment: &Segment) -> Result<Id, CliError> {
    let workspaces = engine.workspaces()?;
    resolve_workspace_from(&workspaces, segment, || match segment {
        Segment::Id(id) => format!("no workspace @{}", encode_id(id)),
        Segment::Title(name) => format!("no workspace named {name:?}"),
    })
}

/// The items of a workspace with the given parent folder.
pub fn children(documents: &[DocumentSummary], parent: Option<Id>) -> Vec<DocumentSummary> {
    documents
        .iter()
        .filter(|item| item.parent == parent)
        .cloned()
        .collect()
}

/// Finds the item a segment names among the children of `parent`.
pub fn find_child(
    documents: &[DocumentSummary],
    parent: Option<Id>,
    segment: &Segment,
) -> Result<Option<DocumentSummary>, CliError> {
    match segment {
        Segment::Id(id) => Ok(documents
            .iter()
            .find(|item| item.resource == *id && item.parent == parent)
            .cloned()),
        Segment::Title(title) => {
            let matches: Vec<DocumentSummary> = children(documents, parent)
                .into_iter()
                .filter(|item| item.title == *title)
                .collect();
            if matches.len() > 1 {
                return Err(CliError::not_found(format!(
                    "several items are titled {title:?}; use one of {}",
                    matches
                        .iter()
                        .map(|item| format!("@{}", encode_id(&item.resource)))
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
            Ok(matches.into_iter().next())
        }
    }
}

/// Resolves a path to a workspace, folder, or document, leaving out what is
/// in the trash.
pub fn resolve(engine: &Engine, path: &Path) -> Result<Target, CliError> {
    resolve_among(engine, path, false)
}

/// Resolves a path among every item of its workspace, including those in
/// the trash and beneath folders in the trash.
pub fn resolve_with_trash(engine: &Engine, path: &Path) -> Result<Target, CliError> {
    resolve_among(engine, path, true)
}

fn resolve_among(engine: &Engine, path: &Path, trash: bool) -> Result<Target, CliError> {
    let workspace = resolve_workspace(engine, &path.workspace)?;
    if path.items.is_empty() {
        return Ok(Target::Workspace(workspace));
    }
    let documents = if trash {
        engine.all_documents(workspace)?
    } else {
        engine.documents(workspace)?
    };
    let mut parent = None;
    let mut found = None;
    for (index, segment) in path.items.iter().enumerate() {
        let item = find_child(&documents, parent, segment)?.ok_or_else(|| {
            CliError::not_found(format!(
                "{} does not exist",
                display_prefix(path, index + 1)
            ))
        })?;
        if index + 1 < path.items.len() && item.kind != KIND_FOLDER {
            return Err(CliError::not_found(format!(
                "{} is not a folder",
                display_prefix(path, index + 1)
            )));
        }
        parent = Some(item.resource);
        found = Some(item);
    }
    Ok(Target::Item {
        workspace,
        item: found.expect("a path with items"),
    })
}

pub(crate) fn display_segment(segment: &Segment) -> String {
    match segment {
        Segment::Title(title) => escape(title),
        Segment::Id(id) => format!("@{}", encode_id(id)),
    }
}

fn display_prefix(path: &Path, items: usize) -> String {
    std::iter::once(&path.workspace)
        .chain(path.items.iter().take(items))
        .map(display_segment)
        .collect::<Vec<_>>()
        .join("/")
}

/// The path of an item, from its workspace's name and its parents' titles.
pub fn item_path(
    workspace_name: &str,
    documents: &[DocumentSummary],
    item: &DocumentSummary,
) -> String {
    let mut parts = vec![escape(&item.title)];
    let mut parent = item.parent;
    let mut depth = 0;
    while let Some(id) = parent {
        let Some(folder) = documents.iter().find(|candidate| candidate.resource == id) else {
            break;
        };
        parts.push(escape(&folder.title));
        parent = folder.parent;
        depth += 1;
        if depth > documents.len() {
            break;
        }
    }
    parts.push(escape(workspace_name));
    parts.reverse();
    parts.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn title(text: &str) -> Segment {
        Segment::Title(text.to_owned())
    }

    #[test]
    fn parses_titles_identifiers_and_escapes() {
        let path = Path::parse("Notes/Projects/Plan").unwrap();
        assert_eq!(path.workspace, title("Notes"));
        assert_eq!(path.items, vec![title("Projects"), title("Plan")]);

        let id = Id([7; 16]);
        let path = Path::parse(&format!("@{}/a\\/b/\\@home", encode_id(&id))).unwrap();
        assert_eq!(path.workspace, Segment::Id(id));
        assert_eq!(path.items, vec![title("a/b"), title("@home")]);

        assert_eq!(Path::parse("Notes/").unwrap().items, Vec::new());
        assert_eq!(
            Path::parse("/Notes//Plan").unwrap().items,
            vec![title("Plan")]
        );
        assert!(Path::parse("").is_err());
        assert!(Path::parse("Notes/@nope").is_err());
        assert!(Path::parse("Notes\\").is_err());
    }

    #[test]
    fn escapes_round_trip() {
        for text in ["a/b", "\\x", "@start", "mid@dle", "plain"] {
            let parsed = Path::parse(&format!("W/{}", escape(text))).unwrap();
            assert_eq!(parsed.items, vec![title(text)]);
        }
    }

    #[test]
    fn builds_item_paths_from_parents() {
        let folder = DocumentSummary {
            resource: Id([1; 16]),
            title: "A/B".into(),
            kind: KIND_FOLDER.into(),
            parent: None,
            trashed: None,
        };
        let document = DocumentSummary {
            resource: Id([2; 16]),
            title: "Plan".into(),
            kind: "markdown".into(),
            parent: Some(folder.resource),
            trashed: None,
        };
        let documents = vec![folder, document.clone()];
        assert_eq!(
            item_path("Notes", &documents, &document),
            "Notes/A\\/B/Plan"
        );
    }
}
