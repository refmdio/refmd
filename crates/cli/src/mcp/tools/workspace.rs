//! Workspace listing, search, tag, backlink, and graph MCP tools.

use refmd_engine::Id;
use refmd_engine::document::KIND_FOLDER;
use refmd_engine::session::auth::encode_id;
use serde_json::{Map, Value, json};

use super::registry::{MAX_ITEMS, MAX_RESULTS};
use super::{Arguments, Output, Runner};
use crate::commands::{self, now};
use crate::error::CliError;
use crate::mcp::access::Action;
use crate::mcp::items;

impl Runner<'_> {
    pub(super) fn list_workspaces(&mut self) -> Result<Output, CliError> {
        let engine = self.remote.lock()?;
        let workspaces: Vec<Value> = self
            .access
            .workspaces(&engine)?
            .iter()
            .map(|summary| {
                json!({
                    "id": encode_id(&summary.workspace),
                    "name": summary.name,
                })
            })
            .collect();
        Ok(Output::data(json!({ "workspaces": workspaces })))
    }

    pub(super) fn list_documents(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let limit = arguments.limit(500, MAX_ITEMS)?;
        let recursive = arguments.boolean("recursive", true)?;
        let engine = self.remote.lock()?;
        let roots: Vec<(Id, Option<Id>)> = match (
            arguments.optional_string("folder")?,
            arguments.optional_string("workspace")?,
        ) {
            (Some(folder), _) => vec![items::folder(&engine, self.access, &folder, Action::Read)?],
            (None, Some(workspace)) => {
                vec![(
                    items::workspace(&engine, self.access, &workspace, Action::Read)?,
                    None,
                )]
            }
            (None, None) => self
                .access
                .workspaces(&engine)?
                .into_iter()
                .map(|summary| (summary.workspace, None))
                .collect(),
        };
        let mut listed = Vec::new();
        let mut truncated = false;
        'roots: for (workspace, parent) in roots {
            let documents = engine.documents(workspace)?;
            let mut found = Vec::new();
            commands::collect(&documents, parent, recursive, &mut found);
            for item in found
                .into_iter()
                .filter(|item| self.access.sees_item(workspace, item.resource))
            {
                if listed.len() == limit {
                    truncated = true;
                    break 'roots;
                }
                listed.push(items::describe(&engine, workspace, &documents, &item));
            }
        }
        Ok(Output::data(
            json!({ "items": listed, "truncated": truncated }),
        ))
    }

    pub(super) fn search(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let query = arguments.string("query")?;
        if query.trim().is_empty() {
            return Err(CliError::usage("`query` is empty"));
        }
        let limit = arguments.limit(20, MAX_RESULTS)?;
        let engine = self.remote.lock()?;
        let only = arguments
            .optional_string("workspace")?
            .map(|workspace| items::workspace(&engine, self.access, &workspace, Action::Read))
            .transpose()?;
        let mut results = Vec::new();
        // A tool's caller expects complete results, so every changed
        // document is indexed first.
        engine.index_documents()?;
        for hit in engine.search(query.trim())? {
            if !self.access.sees_item(hit.workspace, hit.resource)
                || only.is_some_and(|only| only != hit.workspace)
            {
                continue;
            }
            let documents = engine.documents(hit.workspace)?;
            let Some(item) = documents.iter().find(|item| item.resource == hit.resource) else {
                continue;
            };
            let mut result = items::describe(&engine, hit.workspace, &documents, item);
            if let Some(snippet) = hit.snippet {
                result["excerpt"] = json!(snippet);
            } else {
                let text = engine
                    .document_text(hit.workspace, item.resource)
                    .unwrap_or_default();
                result["excerpt"] = json!(items::snippet(&text, query.trim()));
            }
            if let Some(line) = hit.line {
                result["line"] = json!(line);
            }
            results.push(result);
            if results.len() == limit {
                break;
            }
        }
        Ok(Output::data(json!({ "results": results })))
    }

    pub(super) fn get_tags(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let engine = self.remote.lock()?;
        let (workspace, item) = items::document(&engine, self.access, &reference, Action::Read)?;
        let tags = engine.document_tags(workspace, item.resource)?;
        Ok(Output::data(json!({
            "uri": items::uri(workspace, item.resource),
            "tags": tags,
        })))
    }

    pub(super) fn set_tags(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let tags: Vec<String> = match arguments.0.get("tags") {
            Some(Value::Array(list)) => list
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| CliError::usage("`tags` entries must be strings"))
                })
                .collect::<Result<Vec<_>, _>>()?,
            _ => return Err(CliError::usage("`tags` must be an array of strings")),
        };
        let (workspace, resource, saved) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) =
                items::document(&engine, self.access, &reference, Action::Edit)?;
            self.check_shared_item(&engine, workspace, item.resource, &reference)?;
            engine.set_document_tags(workspace, item.resource, &tags, now())?;
            let saved = engine.document_tags(workspace, item.resource)?;
            (workspace, item.resource, saved)
        };
        let mut extra = Map::new();
        extra.insert("tags".into(), json!(saved));
        self.changed(workspace, resource, extra)
    }

    pub(super) fn list_workspace_tags(
        &mut self,
        arguments: &Arguments<'_>,
    ) -> Result<Output, CliError> {
        let reference = arguments.string("workspace")?;
        let engine = self.remote.lock()?;
        let workspace = items::workspace(&engine, self.access, &reference, Action::Read)?;
        let tags: Vec<Value> = if self.access.is_restricted() {
            let mut counts: std::collections::BTreeMap<String, usize> =
                std::collections::BTreeMap::new();
            for doc in engine.documents(workspace)? {
                if doc.kind == KIND_FOLDER || !self.access.sees_item(workspace, doc.resource) {
                    continue;
                }
                for tag in engine.document_tags(workspace, doc.resource)? {
                    *counts.entry(tag).or_insert(0) += 1;
                }
            }
            counts
                .into_iter()
                .map(|(tag, count)| json!({ "tag": tag, "count": count }))
                .collect()
        } else {
            engine
                .workspace_tags(workspace)?
                .into_iter()
                .map(|(tag, count)| json!({ "tag": tag, "count": count }))
                .collect()
        };
        Ok(Output::data(json!({
            "workspace": encode_id(&workspace),
            "tags": tags,
        })))
    }

    pub(super) fn get_backlinks(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let engine = self.remote.lock()?;
        let (workspace, item) = items::document(&engine, self.access, &reference, Action::Read)?;
        let documents = engine.documents(workspace)?;
        let backlinks: Vec<Value> = engine
            .backlinks(workspace, item.resource)?
            .into_iter()
            .filter(|doc| self.access.sees_item(workspace, doc.resource))
            .map(|doc| items::describe(&engine, workspace, &documents, &doc))
            .collect();
        Ok(Output::data(json!({
            "uri": items::uri(workspace, item.resource),
            "backlinks": backlinks,
        })))
    }

    pub(super) fn get_workspace_graph(
        &mut self,
        arguments: &Arguments<'_>,
    ) -> Result<Output, CliError> {
        let reference = arguments.string("workspace")?;
        let engine = self.remote.lock()?;
        let workspace = items::workspace(&engine, self.access, &reference, Action::Read)?;
        let graph = engine.workspace_graph(workspace)?;
        let nodes: Vec<Value> = graph
            .nodes
            .into_iter()
            .filter(|n| self.access.sees_item(workspace, n.resource))
            .map(|n| {
                json!({
                    "id": encode_id(&n.resource),
                    "uri": items::uri(workspace, n.resource),
                    "title": n.title,
                    "tags": n.tags,
                })
            })
            .collect();
        let edges: Vec<Value> = graph
            .edges
            .into_iter()
            .filter(|(from, to)| {
                self.access.sees_item(workspace, *from) && self.access.sees_item(workspace, *to)
            })
            .map(|(from, to)| {
                json!({
                    "from": encode_id(&from),
                    "to": encode_id(&to),
                })
            })
            .collect();
        Ok(Output::data(json!({
            "workspace": encode_id(&workspace),
            "nodes": nodes,
            "edges": edges,
        })))
    }
}
