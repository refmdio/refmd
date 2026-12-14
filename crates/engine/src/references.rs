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
use crate::transfer::markdown::{
    Link, normalize_tag, rewrite_links, split_front_matter, take_front_matter_tags,
};
use crate::{Engine, Error};

/// Every tag associated with `document`: explicit Loro metadata tags plus
/// front-matter `tags:` and inline `#tag` spans in the Markdown body.
pub(crate) fn all_document_tags(document: &Document) -> Vec<String> {
    let mut tags: BTreeSet<String> = document.tags().into_iter().collect();
    let body = document.body().to_string();
    let (front, content) = split_front_matter(&body);
    if let Some(front) = front {
        let (fm_tags, _) = take_front_matter_tags(front);
        for tag in fm_tags {
            if let Some(normalized) = normalize_tag(&tag) {
                tags.insert(normalized);
            }
        }
    }
    for inline in refmd_markdown::references::inline_tags(content) {
        if let Some(normalized) = normalize_tag(&inline) {
            tags.insert(normalized);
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

/// Documents matching a `#tag` query in `connection`; returns `None` for
/// non-tag queries. Shared by both [`Engine`] and [`crate::guest::GuestEngine`].
pub(crate) fn search_tags_in(
    connection: &rusqlite::Connection,
    query: &str,
) -> Result<Option<Vec<SearchHit>>, Error> {
    let Some(tag) = query.trim().strip_prefix('#') else {
        return Ok(None);
    };
    let Some(tag) = normalize_tag(tag) else {
        return Ok(Some(Vec::new()));
    };
    let prefix = format!("{tag}/");
    let mut statement = connection.prepare(
        "SELECT DISTINCT t.workspace, t.resource, d.title FROM document_tags t
         JOIN documents d ON d.workspace = t.workspace AND d.resource = t.resource
         WHERE (t.tag = ?1 OR substr(t.tag, 1, length(?2)) = ?2) AND d.trashed_at IS NULL
         ORDER BY d.title LIMIT 200",
    )?;
    let rows = statement.query_map(params![tag, prefix], |row| {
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

impl Engine {
    /// The documents with a tag, for a search that starts with `#`; `None`
    /// for other searches.
    pub fn search_tags(&self, query: &str) -> Result<Option<Vec<SearchHit>>, Error> {
        search_tags_in(self.store().connection(), query)
    }

    /// The tags used in a workspace, with how many documents carry each, by
    /// name; for suggesting tags.
    pub fn workspace_tags(&self, workspace: Id) -> Result<Vec<(String, usize)>, Error> {
        self.index_documents()?;
        let connection = self.store().connection();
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
