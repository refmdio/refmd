//! Tags (requirement F-ORG-2) and links between documents (F-ORG-3), indexed
//! from each document when its search entry is, so that searches cover tags
//! (F-ORG-4) and each document lists the documents that link to it.
//!
//! A document's tags are keys of a map in its collaborative metadata. A link
//! to another document is a Markdown link to
//! `refmd://items/{workspace}/{item}`, which names the item by its
//! identifier, so links survive renames and moves; text after `#` names a
//! heading. Only links within the same workspace count as backlinks.

use std::collections::BTreeSet;

use refmd_protocol::wire::Id;
use rusqlite::{Connection, params};

use crate::document::Document;
use crate::queries::{DocumentSummary, SearchHit};
use crate::transfer::item_reference;
use crate::transfer::markdown::{Link, normalize_tag, rewrite_links};
use crate::{Engine, Error};

fn ensure_tables(connection: &Connection) -> rusqlite::Result<()> {
    let existed: bool = connection.query_row(
        "SELECT count(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'document_links'",
        [],
        |row| row.get(0),
    )?;
    if existed {
        return Ok(());
    }
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS document_tags (
             workspace BLOB NOT NULL,
             resource BLOB NOT NULL,
             tag TEXT NOT NULL COLLATE NOCASE,
             PRIMARY KEY (workspace, resource, tag)
         );
         CREATE INDEX IF NOT EXISTS document_tags_by_tag ON document_tags (tag, workspace);
         CREATE TABLE IF NOT EXISTS document_links (
             workspace BLOB NOT NULL,
             source BLOB NOT NULL,
             target BLOB NOT NULL,
             PRIMARY KEY (workspace, source, target)
         );
         CREATE INDEX IF NOT EXISTS document_links_by_target ON document_links (workspace, target);",
    )?;
    // Documents indexed before tags and links were are indexed again.
    connection.execute(
        "INSERT OR IGNORE INTO search_pending (workspace, resource)
         SELECT workspace, resource FROM documents",
        [],
    )?;
    Ok(())
}

/// The tags of a document as text for the search index.
pub fn tag_text(document: &Document) -> String {
    document.tags().join(" ")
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
    ensure_tables(connection)?;
    forget(connection, workspace, resource)?;
    let key = (workspace.0.to_vec(), resource.0.to_vec());
    for tag in document.tags() {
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
    ensure_tables(connection)?;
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

impl Engine {
    /// The documents with a tag, for a search that starts with `#`; `None`
    /// for other searches.
    pub fn search_tags(&self, query: &str) -> Result<Option<Vec<SearchHit>>, Error> {
        let Some(tag) = query.trim().strip_prefix('#') else {
            return Ok(None);
        };
        let Some(tag) = normalize_tag(tag) else {
            return Ok(Some(Vec::new()));
        };
        let connection = self.store().connection();
        ensure_tables(connection)?;
        let mut statement = connection.prepare(
            "SELECT t.workspace, t.resource, d.title FROM document_tags t
             JOIN documents d ON d.workspace = t.workspace AND d.resource = t.resource
             WHERE t.tag = ?1 AND d.trashed_at IS NULL
             ORDER BY d.title LIMIT 200",
        )?;
        let rows = statement.query_map([tag], |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, Vec<u8>>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut hits = Vec::new();
        for row in rows {
            let (workspace, resource, title) = row?;
            if let (Some(workspace), Some(resource)) = (id(workspace), id(resource)) {
                hits.push(SearchHit {
                    workspace,
                    resource,
                    title,
                });
            }
        }
        Ok(Some(hits))
    }

    /// The tags used in a workspace, with how many documents carry each, by
    /// name; for suggesting tags.
    pub fn workspace_tags(&self, workspace: Id) -> Result<Vec<(String, usize)>, Error> {
        self.index_documents()?;
        let connection = self.store().connection();
        ensure_tables(connection)?;
        let mut statement = connection.prepare(
            "SELECT t.tag, count(*) FROM document_tags t
             JOIN documents d ON d.workspace = t.workspace AND d.resource = t.resource
             WHERE t.workspace = ?1 AND d.trashed_at IS NULL
             GROUP BY t.tag ORDER BY t.tag",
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
        ensure_tables(connection)?;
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
}

#[cfg(test)]
#[path = "references_tests.rs"]
mod tests;
