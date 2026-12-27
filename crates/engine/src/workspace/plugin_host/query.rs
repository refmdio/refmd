//! Structured document querying (`documents.query`), full-text search
//! (`search`), and SQLite `document_query_cache` management for the plugin host.

use std::collections::{BTreeMap, BTreeSet};

use refmd_protocol::wire::Id;
use serde_json::{Map, Value, json};

use super::{
    HostAnswer, HostError, PluginScope, beneath, document_id, listed, parse_document,
    parse_workspace, path, text, workspace_id,
};
use crate::document::KIND_FOLDER;
use crate::transfer::item_reference;
use crate::transfer::markdown::{Link, rewrite_links};
use crate::{DocumentSummary, Engine};

/// The most results of a search.
const MAX_SEARCH: usize = 1000;
/// The characters of a search result's excerpt.
const EXCERPT: usize = 160;

impl Engine {
    /// `documents.query` (section 2.6): the documents of `documents.list`
    /// that pass the filter, each with the fields asked for.
    pub(super) fn plugin_query(
        &self,
        scope: &PluginScope,
        params: &Value,
    ) -> Result<HostAnswer, HostError> {
        let (workspaces, own) = scope.listed(params.get("workspace").and_then(Value::as_str))?;
        let fields: BTreeSet<&str> = params["fields"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        for field in &fields {
            if !matches!(
                *field,
                "tags"
                    | "links"
                    | "embeds"
                    | "block_ids"
                    | "headings"
                    | "front_matter"
                    | "tasks"
                    | "created"
                    | "modified"
                    | "length"
            ) {
                return Err(HostError::invalid(format!("no field {field}")));
            }
        }
        let filter = &params["filter"];
        let filter_tag = filter["tag"]
            .as_str()
            .map(|tag| tag.trim_start_matches('#'));
        let filter_type = filter["type"].as_str();
        let filter_folder = filter["folder"].as_str().map(parse_document).transpose()?;
        let filter_front: Option<&Map<String, Value>> = filter["front_matter"].as_object();
        let needs_body_ast = fields.iter().any(|field| {
            matches!(
                *field,
                "links" | "embeds" | "block_ids" | "headings" | "tasks"
            )
        });
        let wants_tags = filter_tag.is_some() || fields.contains("tags");
        let wants_front = filter_front.is_some() || fields.contains("front_matter");
        let wants_times = fields.contains("created") || fields.contains("modified");
        let wants_length = fields.contains("length");
        let needs_document =
            needs_body_ast || wants_tags || wants_front || wants_times || wants_length;
        let (_, certificate, _, _) = self.identity()?;
        let conn = self.store().connection();
        let mut out = Vec::new();
        for workspace in workspaces {
            let documents = self.plugin_documents(workspace)?;
            let titles: BTreeMap<String, Id> = if fields.contains("links") {
                documents
                    .values()
                    .filter(|document| document.kind != KIND_FOLDER)
                    .map(|document| (document.title.to_lowercase(), document.resource))
                    .collect()
            } else {
                BTreeMap::new()
            };
            let cached_rows = if needs_document {
                load_workspace_query_cache(conn, workspace)
            } else {
                BTreeMap::new()
            };
            let mut new_cache_rows: Vec<CachedQueryEntry> = Vec::new();
            for document in documents.values() {
                if document.kind == KIND_FOLDER || (own && !scope.owns(&document.kind)) {
                    continue;
                }
                if filter_type.is_some_and(|kind| kind != document.kind) {
                    continue;
                }
                if let Some((folder_workspace, folder)) = filter_folder
                    && (folder_workspace != workspace || !beneath(&documents, document, folder))
                {
                    continue;
                }
                let mut entry = listed(&documents, workspace, document, false);
                if !needs_document {
                    out.push(entry);
                    continue;
                }

                if let Some(cached) = cached_rows.get(&document.resource) {
                    let tags: Vec<String> = if wants_tags {
                        serde_json::from_str(&cached.tags).unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    if filter_tag.is_some_and(|wanted| !tags.iter().any(|tag| tag == wanted)) {
                        continue;
                    }
                    let front: Value = if wants_front {
                        serde_json::from_str(&cached.front_matter).unwrap_or(Value::Null)
                    } else {
                        Value::Null
                    };
                    if let Some(wanted) = filter_front
                        && !wanted
                            .iter()
                            .all(|(key, value)| matches_value(&front[key], value))
                    {
                        continue;
                    }
                    let body = if needs_body_ast {
                        crate::document::load(conn, workspace, document.resource, &certificate)?
                            .body()
                            .to_string()
                    } else {
                        String::new()
                    };
                    for field in &fields {
                        let value = match *field {
                            "tags" => json!(tags),
                            "front_matter" => front.clone(),
                            "created" => json!(cached.created_ms),
                            "modified" => json!(cached.modified_ms),
                            "length" => json!(cached.body_len),
                            other => body_ast_field(other, &body, workspace, &documents, &titles),
                        };
                        entry[*field] = value;
                    }
                    out.push(entry);
                    continue;
                }

                let loaded =
                    crate::document::load(conn, workspace, document.resource, &certificate)?;
                if !needs_body_ast {
                    let body = loaded.body().to_string();
                    let tags = merged_document_tags(&loaded, &body);
                    let front = front_matter_json(&body);
                    let (created_ms, modified_ms) = doc_timestamps(&loaded);
                    let body_len = body.len();
                    new_cache_rows.push(CachedQueryEntry {
                        resource: document.resource,
                        front_matter: serde_json::to_string(&front)
                            .unwrap_or_else(|_| "null".to_owned()),
                        tags: serde_json::to_string(&tags).unwrap_or_else(|_| "[]".to_owned()),
                        created_ms,
                        modified_ms,
                        body_len,
                    });
                    if filter_tag.is_some_and(|wanted| !tags.iter().any(|tag| tag == wanted)) {
                        continue;
                    }
                    if let Some(wanted) = filter_front
                        && !wanted
                            .iter()
                            .all(|(key, value)| matches_value(&front[key], value))
                    {
                        continue;
                    }
                    for field in &fields {
                        let value = match *field {
                            "tags" => json!(tags),
                            "front_matter" => front.clone(),
                            "created" => json!(created_ms),
                            "modified" => json!(modified_ms),
                            "length" => json!(body_len),
                            _ => Value::Null,
                        };
                        entry[*field] = value;
                    }
                    out.push(entry);
                    continue;
                }

                // Fallback path when uncached body-AST fields (`links`, `embeds`,
                // `block_ids`, `headings`, `tasks`) are requested: skip
                // `front_matter_json` when neither requested nor filtered, and
                // traverse `loaded.changes()` at most once per document.
                let body = loaded.body().to_string();
                let tags = if wants_tags {
                    merged_document_tags(&loaded, &body)
                } else {
                    Vec::new()
                };
                if filter_tag.is_some_and(|wanted| !tags.iter().any(|tag| tag == wanted)) {
                    continue;
                }
                let front = wants_front.then(|| front_matter_json(&body));
                if let (Some(wanted), Some(front_val)) = (filter_front, front.as_ref())
                    && !wanted
                        .iter()
                        .all(|(key, value)| matches_value(&front_val[key], value))
                {
                    continue;
                }
                let times = wants_times.then(|| doc_timestamps(&loaded));
                if let (true, Some(front_val), Some((created_ms, modified_ms))) =
                    (wants_tags, front.as_ref(), times)
                {
                    new_cache_rows.push(CachedQueryEntry {
                        resource: document.resource,
                        front_matter: serde_json::to_string(front_val)
                            .unwrap_or_else(|_| "null".to_owned()),
                        tags: serde_json::to_string(&tags).unwrap_or_else(|_| "[]".to_owned()),
                        created_ms,
                        modified_ms,
                        body_len: body.len(),
                    });
                }
                for field in &fields {
                    let value = match *field {
                        "tags" => json!(tags),
                        "front_matter" => front.clone().unwrap_or(Value::Null),
                        "created" => json!(times.and_then(|(c, _)| c)),
                        "modified" => json!(times.and_then(|(_, m)| m)),
                        "length" => json!(body.len()),
                        other => body_ast_field(other, &body, workspace, &documents, &titles),
                    };
                    entry[*field] = value;
                }
                out.push(entry);
            }
            store_workspace_query_cache(conn, workspace, &new_cache_rows);
        }
        Ok(HostAnswer::read(Value::Array(out)))
    }

    /// `search`: the documents the client's search finds, best first, in
    /// the workspaces the plugin may read, with an excerpt of each.
    pub(super) fn plugin_search(
        &self,
        scope: &PluginScope,
        params: &Value,
    ) -> Result<HostAnswer, HostError> {
        if !scope.reads {
            return Err(HostError::denied("documents:read is not granted"));
        }
        let query = text(params, "query")?.trim();
        let limit = params["limit"]
            .as_u64()
            .map_or(50, |limit| limit as usize)
            .min(MAX_SEARCH);
        let only = params
            .get("workspace")
            .and_then(Value::as_str)
            .map(|workspace| scope.allowed(parse_workspace(workspace)?))
            .transpose()?;
        if query.is_empty() {
            return Ok(HostAnswer::read(json!([])));
        }
        let mut documents: BTreeMap<Id, BTreeMap<Id, DocumentSummary>> = BTreeMap::new();
        let mut out = Vec::new();
        for hit in self.search(query)? {
            if out.len() >= limit {
                break;
            }
            if !scope.workspaces.contains(&hit.workspace)
                || only.is_some_and(|only| only != hit.workspace)
            {
                continue;
            }
            if let std::collections::btree_map::Entry::Vacant(entry) =
                documents.entry(hit.workspace)
            {
                entry.insert(self.plugin_documents(hit.workspace)?);
            }
            let Some(document) = documents[&hit.workspace].get(&hit.resource) else {
                continue;
            };
            let body = if document.kind == KIND_FOLDER {
                String::new()
            } else {
                self.document_text(hit.workspace, hit.resource)
                    .unwrap_or_default()
            };
            out.push(json!({
                "workspace": workspace_id(hit.workspace),
                "document": document_id(hit.workspace, hit.resource),
                "title": hit.title,
                "path": path(&documents[&hit.workspace], document),
                "excerpt": excerpt(&body, query),
            }));
        }
        Ok(HostAnswer::read(Value::Array(out)))
    }
}

/// The front matter of a text as a JSON object, or `null` without one:
/// text as strings, lists as arrays of strings, `true` and `false` as
/// booleans, and empty values as `null`.
fn front_matter_json(text: &str) -> Value {
    use refmd_markdown::front_matter::{Value as Property, of};
    let Some(properties) = of(text) else {
        return Value::Null;
    };
    let mut object = Map::new();
    for property in properties
        .into_iter()
        .filter(|property| !property.key.is_empty())
    {
        object.insert(
            property.key,
            match property.value {
                Property::Text(text) => Value::String(text),
                Property::List(items) => json!(items),
                Property::Flag(flag) => Value::Bool(flag),
                Property::Empty => Value::Null,
            },
        );
    }
    Value::Object(object)
}

/// Whether a front matter value matches a filter's: equal, or a list that
/// holds it; text compares with numbers and booleans as written.
fn matches_value(value: &Value, wanted: &Value) -> bool {
    let text = |value: &Value| match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    };
    match (value, wanted) {
        (Value::Array(items), wanted) if !wanted.is_array() => items
            .iter()
            .any(|item| text(item).is_some() && text(item) == text(wanted)),
        (value, wanted) if value == wanted => true,
        (value, wanted) => text(value).is_some() && text(value) == text(wanted),
    }
}

/// The links of a text to documents, with `null` for a link to a document
/// the workspace does not have: links by address, and `[[title]]` links by
/// title.
fn links_json(
    text: &str,
    workspace: Id,
    documents: &BTreeMap<Id, DocumentSummary>,
    titles: &BTreeMap<String, Id>,
) -> Value {
    let mut out = Vec::new();
    rewrite_links(text, |link| {
        match link {
            Link::Markdown {
                image: false,
                text,
                url,
                ..
            } => {
                if let Some((linked, item)) = item_reference(url) {
                    let known = linked == workspace && documents.contains_key(&item);
                    out.push(json!({
                        "document": known.then(|| document_id(workspace, item)),
                        "text": text,
                    }));
                }
            }
            Link::Wiki {
                embed: false,
                target,
                label,
            } => {
                let title = target.split(['#', '|']).next().unwrap_or(target).trim();
                out.push(json!({
                    "document": titles.get(&title.to_lowercase()).map(|item| document_id(workspace, *item)),
                    "text": label.unwrap_or(target),
                }));
            }
            _ => {}
        }
        None
    });
    Value::Array(out)
}

/// The line around the first match of `query` in `text`, at most
/// [`EXCERPT`] characters, or the text's start without a match.
fn excerpt(text: &str, query: &str) -> String {
    let body = refmd_markdown::front_matter::split(text).1;
    let lower = body.to_lowercase();
    let at = if lower.len() == body.len() {
        lower.find(&query.to_lowercase()).unwrap_or(0)
    } else {
        body.find(query).unwrap_or(0)
    };
    let line_start = body[..at].rfind('\n').map_or(0, |index| index + 1);
    let line_end = body[at..].find('\n').map_or(body.len(), |index| at + index);
    let line = &body[line_start..line_end];
    let offset = body[line_start..at].chars().count();
    let skip = offset.saturating_sub(EXCERPT / 3);
    let mut out: String = line.chars().skip(skip).take(EXCERPT).collect();
    if skip > 0 {
        out.insert(0, '…');
    }
    if line.chars().count() > skip + EXCERPT {
        out.push('…');
    }
    out.trim().to_owned()
}

struct CachedQueryEntry {
    resource: Id,
    front_matter: String,
    tags: String,
    created_ms: Option<u64>,
    modified_ms: Option<u64>,
    body_len: usize,
}

fn load_workspace_query_cache(
    connection: &rusqlite::Connection,
    workspace: Id,
) -> BTreeMap<Id, CachedQueryEntry> {
    let Ok(mut stmt) = connection.prepare_cached(
        "SELECT resource, front_matter, tags, created_ms, modified_ms, body_len
         FROM document_query_cache
         WHERE workspace = ?1",
    ) else {
        return BTreeMap::new();
    };
    let Ok(rows) = stmt.query_map([workspace.0.as_slice()], |row| {
        Ok((
            row.get::<_, Vec<u8>>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<i64>>(3)?,
            row.get::<_, Option<i64>>(4)?,
            row.get::<_, i64>(5)?,
        ))
    }) else {
        return BTreeMap::new();
    };
    let mut map = BTreeMap::new();
    for row in rows.flatten() {
        let (raw_res, front_matter, tags, created_ms, modified_ms, body_len) = row;
        if let Ok(res_arr) = <[u8; 16]>::try_from(raw_res.as_slice()) {
            let resource = Id(res_arr);
            map.insert(
                resource,
                CachedQueryEntry {
                    resource,
                    front_matter,
                    tags,
                    created_ms: created_ms.and_then(|v| u64::try_from(v).ok()),
                    modified_ms: modified_ms.and_then(|v| u64::try_from(v).ok()),
                    body_len: usize::try_from(body_len).unwrap_or(0),
                },
            );
        }
    }
    map
}

fn store_workspace_query_cache(
    connection: &rusqlite::Connection,
    workspace: Id,
    entries: &[CachedQueryEntry],
) {
    if entries.is_empty() {
        return;
    }
    let use_savepoint = connection.is_autocommit() && entries.len() > 1;
    if use_savepoint
        && connection
            .execute_batch("SAVEPOINT doc_query_cache")
            .is_err()
    {
        return;
    }
    let res = (|| -> rusqlite::Result<()> {
        let mut stmt = connection.prepare_cached(
            "INSERT OR REPLACE INTO document_query_cache
                 (workspace, resource, front_matter, tags, created_ms, modified_ms, body_len)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        for entry in entries {
            stmt.execute(rusqlite::params![
                workspace.0.as_slice(),
                entry.resource.0.as_slice(),
                entry.front_matter,
                entry.tags,
                entry.created_ms.map(|v| v as i64),
                entry.modified_ms.map(|v| v as i64),
                entry.body_len as i64,
            ])?;
        }
        Ok(())
    })();
    if use_savepoint {
        match res {
            Ok(()) => {
                let _ = connection.execute_batch("RELEASE SAVEPOINT doc_query_cache");
            }
            Err(_) => {
                let _ = connection.execute_batch(
                    "ROLLBACK TO SAVEPOINT doc_query_cache; RELEASE SAVEPOINT doc_query_cache",
                );
            }
        }
    }
}

fn merged_document_tags(loaded: &crate::document::Document, body: &str) -> Vec<String> {
    let mut tags = loaded.tags();
    for inline in refmd_markdown::references::inline_tags(body) {
        if !tags.iter().any(|t| t == &inline) {
            tags.push(inline);
        }
    }
    tags.sort();
    tags
}

fn doc_timestamps(loaded: &crate::document::Document) -> (Option<u64>, Option<u64>) {
    let mut min_ts: Option<i64> = None;
    let mut max_ts: Option<i64> = None;
    for (_, _, timestamp, _) in loaded.changes() {
        if timestamp > 0 {
            min_ts = Some(min_ts.map_or(timestamp, |cur| cur.min(timestamp)));
            max_ts = Some(max_ts.map_or(timestamp, |cur| cur.max(timestamp)));
        }
    }
    (
        min_ts.map(|time| time as u64 * 1000),
        max_ts.map(|time| time as u64 * 1000),
    )
}

fn body_ast_field(
    field: &str,
    body: &str,
    workspace: Id,
    documents: &BTreeMap<Id, DocumentSummary>,
    titles: &BTreeMap<String, Id>,
) -> Value {
    match field {
        "links" => links_json(body, workspace, documents, titles),
        "embeds" => Value::Array(
            refmd_markdown::references::embeds(body)
                .into_iter()
                .map(|embed| {
                    json!({
                        "target": embed.target,
                        "heading": embed.heading,
                        "block_id": embed.block_id,
                        "alias": embed.alias,
                        "width": embed.width,
                        "offset": embed.offset,
                    })
                })
                .collect(),
        ),
        "block_ids" => Value::Array(
            refmd_markdown::references::block_ids(body)
                .into_iter()
                .map(|bid| {
                    json!({
                        "id": bid.id,
                        "line": bid.line,
                        "offset": bid.offset,
                    })
                })
                .collect(),
        ),
        "headings" => Value::Array(
            refmd_markdown::outline::headings(body)
                .into_iter()
                .map(|heading| {
                    json!({ "level": heading.level, "text": heading.text, "offset": heading.offset })
                })
                .collect(),
        ),
        "tasks" => Value::Array(
            refmd_markdown::outline::tasks(body)
                .into_iter()
                .map(|task| {
                    json!({ "text": task.text, "done": task.done, "offset": task.offset, "line": task.line })
                })
                .collect(),
        ),
        _ => Value::Null,
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod query_cache_tests {
    use std::collections::BTreeSet;

    use serde_json::{Value, json};

    use super::{PluginScope, document_id};
    use crate::document::KIND_MARKDOWN;
    use crate::store::{DatabaseKey, Store};
    use crate::testing::LocalServer;
    use crate::{Engine, Id};

    fn cache_count(engine: &Engine, workspace: Id, resource: Id) -> i64 {
        engine
            .store()
            .connection()
            .query_row(
                "SELECT count(*) FROM document_query_cache WHERE workspace = ?1 AND resource = ?2",
                rusqlite::params![workspace.0.as_slice(), resource.0.as_slice()],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn poison_cached_modified(engine: &Engine, workspace: Id, resource: Id, fake_ms: i64) {
        engine
            .store()
            .connection()
            .execute(
                "UPDATE document_query_cache SET modified_ms = ?3
                 WHERE workspace = ?1 AND resource = ?2",
                rusqlite::params![workspace.0.as_slice(), resource.0.as_slice(), fake_ms],
            )
            .unwrap();
    }

    #[test]
    fn document_query_cache_invalidates_on_text_edit_tags_remote_ingest_trash_and_forget() {
        let mut server = LocalServer::default();
        let mut alice =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        let alice_acct = alice.create_account(1).unwrap().account;
        server.sync(&mut alice).unwrap();

        let mut bob =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        let bob_acct = bob.create_account(2).unwrap().account;
        server.sync(&mut bob).unwrap();

        for rec in bob.account_records(bob_acct).unwrap() {
            alice.add_account_record(bob_acct, &rec).unwrap();
        }
        for rec in alice.account_records(alice_acct).unwrap() {
            bob.add_account_record(alice_acct, &rec).unwrap();
        }

        let workspace = alice.create_workspace("CacheTest", 3).unwrap();
        server.sync(&mut alice).unwrap();
        let editor_role = alice
            .roles(workspace)
            .unwrap()
            .into_iter()
            .find(|(_, name, _)| name == "Editor")
            .unwrap()
            .0;
        let bob_log = alice.account_log(&bob_acct).unwrap().clone();
        alice
            .add_member(workspace, &bob_log, editor_role, 4)
            .unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();

        let doc = alice
            .create_document(workspace, "Spec", KIND_MARKDOWN, None, 5)
            .unwrap();
        let body_v1 = "---\nstatus: draft\nowner: alice\n---\n# Spec\n\nInitial body #inline1.\n";
        alice.set_document_text(workspace, doc, body_v1, 6).unwrap();
        alice
            .set_document_tags(workspace, doc, &["alpha".to_owned()], 7)
            .unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();

        let scope = PluginScope {
            plugin: "org.refmd.bases".into(),
            types: vec!["base".into()],
            workspaces: BTreeSet::from([workspace]),
            reads: true,
            writes: true,
            writes_comments: false,
            personal: false,
            context: BTreeSet::new(),
        };
        let query = |engine: &mut Engine| -> Value {
            engine
                .plugin_host_call(
                    &scope,
                    "documents.query",
                    &json!({
                        "fields": ["front_matter", "tags", "created", "modified", "length"]
                    }),
                    10,
                )
                .unwrap()
                .value
        };

        // 1. Initial query populates `document_query_cache`.
        assert_eq!(cache_count(&alice, workspace, doc), 0);
        let q1 = query(&mut alice);
        assert_eq!(cache_count(&alice, workspace, doc), 1);
        assert_eq!(q1.as_array().unwrap().len(), 1);
        assert_eq!(
            q1[0]["front_matter"],
            json!({ "status": "draft", "owner": "alice" })
        );
        assert_eq!(q1[0]["tags"], json!(["alpha", "inline1"]));
        assert_eq!(q1[0]["length"], body_v1.len());
        let real_mod = q1[0]["modified"].as_u64().expect("recorded modified_ms");
        assert!(real_mod > 1_000);

        // 2. Local `set_document_text` invalidates cache immediately and updates
        //    `front_matter`, inline `tags`, `modified`, and `length`.
        poison_cached_modified(&alice, workspace, doc, 1_000);
        let body_v2 = "---\nstatus: review\npriority: high\n---\n# Spec v2\n\nLonger updated body #inline2.\n";
        alice
            .set_document_text(workspace, doc, body_v2, 20)
            .unwrap();
        assert_eq!(cache_count(&alice, workspace, doc), 0);
        let q2 = query(&mut alice);
        assert_eq!(cache_count(&alice, workspace, doc), 1);
        assert_eq!(
            q2[0]["front_matter"],
            json!({ "status": "review", "priority": "high" })
        );
        assert_eq!(q2[0]["tags"], json!(["alpha", "inline2"]));
        assert_eq!(q2[0]["length"], body_v2.len());
        assert!(q2[0]["modified"].as_u64().unwrap() >= real_mod);

        // 3. Local `set_document_tags` invalidates cache immediately and updates
        //    `tags` and `modified`.
        poison_cached_modified(&alice, workspace, doc, 1_000);
        alice
            .set_document_tags(workspace, doc, &["beta".to_owned(), "gamma".to_owned()], 30)
            .unwrap();
        assert_eq!(cache_count(&alice, workspace, doc), 0);
        let q3 = query(&mut alice);
        assert_eq!(cache_count(&alice, workspace, doc), 1);
        assert_eq!(q3[0]["tags"], json!(["beta", "gamma", "inline2"]));
        assert!(q3[0]["modified"].as_u64().unwrap() >= real_mod);

        // 4. Remote sync `ingest` invalidates Alice's cache immediately and
        //    returns Bob's updated `front_matter`, `tags`, `modified`, and `length`.
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        let _ = query(&mut alice);
        assert_eq!(cache_count(&alice, workspace, doc), 1);
        poison_cached_modified(&alice, workspace, doc, 1_000);

        let body_v3 = "---\nstatus: shipped\nreviewer: bob\n---\n# Shipped\n\nRemote peer body with extra text #remote.\n";
        bob.set_document_text(workspace, doc, body_v3, 40).unwrap();
        bob.set_document_tags(workspace, doc, &["shipped".to_owned()], 41)
            .unwrap();
        server.sync(&mut bob).unwrap();
        server.sync(&mut alice).unwrap();

        assert_eq!(cache_count(&alice, workspace, doc), 0);
        let q4 = query(&mut alice);
        assert_eq!(cache_count(&alice, workspace, doc), 1);
        assert_eq!(
            q4[0]["front_matter"],
            json!({ "status": "shipped", "reviewer": "bob" })
        );
        assert_eq!(q4[0]["tags"], json!(["remote", "shipped"]));
        assert_eq!(q4[0]["length"], body_v3.len());
        assert!(q4[0]["modified"].as_u64().unwrap() >= real_mod);

        // 5. Trashing hides document & invalidates cache; forgetting & workspace
        //    forget clean `document_query_cache` completely.
        alice.trash_document(workspace, doc, 50).unwrap();
        assert_eq!(cache_count(&alice, workspace, doc), 0);
        assert!(query(&mut alice).as_array().unwrap().is_empty());

        alice.restore_document(workspace, doc, 51).unwrap();
        let q5 = query(&mut alice);
        assert_eq!(q5.as_array().unwrap().len(), 1);
        assert_eq!(q5[0]["document"], document_id(workspace, doc));
        assert_eq!(cache_count(&alice, workspace, doc), 1);

        alice.forget_document(workspace, doc).unwrap();
        assert_eq!(cache_count(&alice, workspace, doc), 0);
        assert!(query(&mut alice).as_array().unwrap().is_empty());

        let doc2 = alice
            .create_document(workspace, "Ephemeral", KIND_MARKDOWN, None, 60)
            .unwrap();
        let _ = query(&mut alice);
        assert_eq!(cache_count(&alice, workspace, doc2), 1);
        alice.forget_workspace(workspace, 61).unwrap();
        assert_eq!(cache_count(&alice, workspace, doc2), 0);
    }
}
