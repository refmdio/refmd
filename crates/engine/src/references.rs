//! Tags (requirement F-ORG-2) and links between documents (F-ORG-3), indexed
//! from each document when its search entry is, so that searches cover tags
//! (F-ORG-4) and each document lists the documents that link to it.
//!
//! A document's tags are keys of a map in its collaborative metadata. A link
//! to another document is a Markdown link to
//! `refmd://items/{workspace}/{item}`, which names the item by its
//! identifier, so links survive renames and moves; text after `#` names a
//! heading. Only links within the same workspace count as backlinks.

use std::collections::{BTreeMap, BTreeSet};

use refmd_protocol::wire::Id;
use rusqlite::{Connection, params};

/// One document node in a workspace link graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphNode {
    pub resource: Id,
    pub title: String,
    pub tags: Vec<String>,
}

/// Directed link graph of all non-trashed, non-folder documents in a workspace.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceGraph {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<(Id, Id)>,
}

use crate::document::Document;
use crate::queries::DocumentSummary;
use crate::transfer::item_reference;
use crate::transfer::markdown::{
    Link, normalize_tag, rewrite_links, split_front_matter, take_front_matter_tags,
};
use crate::{Engine, Error};

/// Every tag associated with `document`: explicit Loro metadata tags plus
/// front-matter `tags:` and inline `#tag` spans in the Markdown body.
pub(crate) fn all_document_tags(document: &Document) -> Vec<String> {
    let mut seen_lower = BTreeSet::new();
    let mut tags = BTreeSet::new();
    let mut push = |tag: String| {
        if seen_lower.insert(tag.to_ascii_lowercase()) {
            tags.insert(tag);
        }
    };
    for tag in document.tags() {
        push(tag);
    }
    let body = document.body().to_string();
    let (front, content) = split_front_matter(&body);
    if let Some(front) = front {
        let (fm_tags, _) = take_front_matter_tags(front);
        for tag in fm_tags {
            if let Some(normalized) = normalize_tag(&tag) {
                push(normalized);
            }
        }
    }
    for inline in refmd_markdown::references::inline_tags(content) {
        if let Some(normalized) = normalize_tag(&inline) {
            push(normalized);
        }
    }
    tags.into_iter().collect()
}

/// The tags of a document as text for the search index.
pub fn tag_text(document: &Document) -> String {
    all_document_tags(document).join(" ")
}

/// The documents a text links to within `workspace`.
pub fn linked_documents(workspace: Id, text: &str) -> BTreeSet<Id> {
    let mut targets = BTreeSet::new();
    rewrite_links(text, |link| {
        if let Link::Markdown { url, .. } = link
            && let Some((linked, item)) = item_reference(url)
            && linked == workspace
        {
            targets.insert(item);
        }
        None
    });
    targets
}

/// Indexes a document's tags and the documents it links to, replacing what
/// was indexed of it before.
pub(crate) fn index(
    connection: &Connection,
    workspace: Id,
    resource: Id,
    document: &Document,
) -> Result<(), Error> {
    forget(connection, workspace, resource)?;
    let key = (workspace.0.to_vec(), resource.0.to_vec());
    for tag in all_document_tags(document) {
        connection
            .prepare_cached(
                "INSERT OR IGNORE INTO document_tags (workspace, resource, tag) VALUES (?1, ?2, ?3)",
            )?
            .execute(params![key.0, key.1, tag])?;
    }
    for target in linked_documents(workspace, &document.body().to_string()) {
        if target != resource {
            connection
                .prepare_cached(
                    "INSERT OR IGNORE INTO document_links (workspace, source, target)
                     VALUES (?1, ?2, ?3)",
                )?
                .execute(params![key.0, key.1, target.0.to_vec()])?;
        }
    }
    Ok(())
}

/// Forgets what was indexed of a document.
pub(crate) fn forget(connection: &Connection, workspace: Id, resource: Id) -> rusqlite::Result<()> {
    let key = params![workspace.0.to_vec(), resource.0.to_vec()];
    connection
        .prepare_cached("DELETE FROM document_tags WHERE workspace = ?1 AND resource = ?2")?
        .execute(key)?;
    connection
        .prepare_cached("DELETE FROM document_links WHERE workspace = ?1 AND source = ?2")?
        .execute(key)?;
    Ok(())
}

fn id(bytes: Vec<u8>) -> Option<Id> {
    Some(Id(bytes.try_into().ok()?))
}

/// `(workspace, resource)` pairs carrying `normalized_tag` (or a nested
/// `normalized_tag/...` subtag) on non-trashed documents, matched ASCII
/// case-insensitively.
pub(crate) fn tagged_documents_in(
    connection: &rusqlite::Connection,
    normalized_tag: &str,
) -> Result<BTreeSet<(Id, Id)>, Error> {
    let needle = normalized_tag.to_ascii_lowercase();
    let prefix = format!("{needle}/");
    let mut statement = connection.prepare(
        "SELECT DISTINCT t.workspace, t.resource FROM document_tags t
         JOIN documents d ON d.workspace = t.workspace AND d.resource = t.resource
         WHERE (lower(t.tag) = ?1 OR substr(lower(t.tag), 1, length(?2)) = ?2)
           AND d.trashed_at IS NULL",
    )?;
    let rows = statement.query_map(params![needle, prefix], |row| {
        Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
    })?;
    let mut matched = BTreeSet::new();
    for row in rows {
        let (workspace, resource) = row?;
        if let (Some(workspace), Some(resource)) = (id(workspace), id(resource)) {
            matched.insert((workspace, resource));
        }
    }
    Ok(matched)
}

impl Engine {
    /// The tags used in a workspace, with how many documents carry each, by
    /// name; for suggesting tags.
    pub fn workspace_tags(&self, workspace: Id) -> Result<Vec<(String, usize)>, Error> {
        self.index_documents()?;
        let connection = self.store().connection();
        let mut statement = connection.prepare(
            "SELECT MIN(t.tag), COUNT(DISTINCT t.resource) FROM document_tags t
             JOIN documents d ON d.workspace = t.workspace AND d.resource = t.resource
             WHERE t.workspace = ?1 AND d.trashed_at IS NULL
             GROUP BY lower(t.tag) ORDER BY lower(t.tag)",
        )?;
        let rows = statement.query_map([workspace.0.to_vec()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as usize))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The documents of the workspace that link to a document, by title;
    /// documents in the trash are left out.
    pub fn backlinks(&self, workspace: Id, resource: Id) -> Result<Vec<DocumentSummary>, Error> {
        self.index_documents()?;
        let connection = self.store().connection();
        let mut statement = connection.prepare(
            "SELECT l.source FROM document_links l
             JOIN documents d ON d.workspace = l.workspace AND d.resource = l.source
             WHERE l.workspace = ?1 AND l.target = ?2 AND d.trashed_at IS NULL",
        )?;
        let sources: BTreeSet<Id> = statement
            .query_map(params![workspace.0.to_vec(), resource.0.to_vec()], |row| {
                row.get::<_, Vec<u8>>(0)
            })?
            .filter_map(|row| row.ok().and_then(id))
            .collect();
        let mut linking: Vec<DocumentSummary> = self
            .documents(workspace)?
            .into_iter()
            .filter(|document| sources.contains(&document.resource))
            .collect();
        linking.sort_by(|a, b| a.title.cmp(&b.title).then(a.resource.cmp(&b.resource)));
        Ok(linking)
    }

    /// Returns the document link graph of `workspace` (all visible non-folder
    /// documents with their tags, plus every directed document-to-document link).
    pub fn workspace_graph(&self, workspace: Id) -> Result<WorkspaceGraph, Error> {
        self.index_documents()?;
        let docs = self.documents(workspace)?;
        let mut visible: BTreeMap<Id, String> = BTreeMap::new();
        for doc in docs {
            if doc.kind != crate::document::KIND_FOLDER {
                visible.insert(doc.resource, doc.title);
            }
        }
        let connection = self.store().connection();
        let mut tags_by_doc: BTreeMap<Id, Vec<String>> = BTreeMap::new();
        {
            let mut stmt = connection.prepare(
                "SELECT resource, tag FROM document_tags WHERE workspace = ?1 ORDER BY lower(tag)",
            )?;
            let rows = stmt.query_map([workspace.0.to_vec()], |row| {
                Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (raw_id, tag) = row?;
                if let Some(res) = id(raw_id)
                    && visible.contains_key(&res)
                {
                    tags_by_doc.entry(res).or_default().push(tag);
                }
            }
        }
        let mut edges = Vec::new();
        {
            let mut stmt = connection
                .prepare("SELECT source, target FROM document_links WHERE workspace = ?1")?;
            let rows = stmt.query_map([workspace.0.to_vec()], |row| {
                Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
            })?;
            for row in rows {
                let (src_raw, dst_raw) = row?;
                if let (Some(src), Some(dst)) = (id(src_raw), id(dst_raw))
                    && src != dst
                    && visible.contains_key(&src)
                    && visible.contains_key(&dst)
                {
                    edges.push((src, dst));
                }
            }
        }
        edges.sort();
        edges.dedup();
        let mut nodes: Vec<GraphNode> = visible
            .into_iter()
            .map(|(resource, title)| GraphNode {
                tags: tags_by_doc.remove(&resource).unwrap_or_default(),
                resource,
                title,
            })
            .collect();
        nodes.sort_by(|a, b| a.title.cmp(&b.title).then(a.resource.cmp(&b.resource)));
        Ok(WorkspaceGraph { nodes, edges })
    }
}

#[cfg(test)]
#[path = "references_tests.rs"]
mod tests;
