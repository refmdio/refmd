//! Comment, attachment, and version-history MCP tools.

use base64ct::{Base64, Encoding as _};
use refmd_engine::Id;
use refmd_engine::session::auth::encode_id;
use serde_json::{Map, Value, json};

use super::{Arguments, Output, Runner};
use crate::commands::now;
use crate::error::CliError;
use crate::mcp::access::Action;
use crate::mcp::items;
use crate::path;

impl Runner<'_> {
    pub(super) fn list_comments(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let engine = self.remote.lock()?;
        let (workspace, item) = items::document(&engine, self.access, &reference, Action::Read)?;
        let threads: Vec<Value> = engine
            .comments(workspace, item.resource)?
            .into_iter()
            .map(|thread| {
                let comments: Vec<Value> = thread
                    .comments
                    .into_iter()
                    .map(|c| {
                        let author_name = c.author.and_then(|acct| {
                            engine
                                .member_display_name(acct)
                                .or_else(|| engine.member_email(acct))
                        });
                        json!({
                            "id": encode_id(&c.comment),
                            "author": c.author.as_ref().map(encode_id),
                            "author_name": author_name,
                            "mine": c.mine,
                            "created": c.created,
                            "edited": c.edited,
                            "deleted": c.deleted,
                            "text": c.text,
                        })
                    })
                    .collect();
                json!({
                    "id": encode_id(&thread.thread),
                    "resolved": thread.resolved,
                    "range": thread.range.map(|r| json!({ "start": r.start, "end": r.end })),
                    "comments": comments,
                })
            })
            .collect();
        Ok(Output::data(json!({
            "uri": items::uri(workspace, item.resource),
            "threads": threads,
        })))
    }

    pub(super) fn post_comment(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let text = arguments.string("text")?;
        let thread = arguments
            .optional_string("thread")?
            .map(|raw| path::parse_id(&raw))
            .transpose()?;
        let (workspace, resource, comment_id, thread_id) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) =
                items::document(&engine, self.access, &reference, Action::Comment)?;
            self.check_shared_item(&engine, workspace, item.resource, &reference)?;
            let comment_id =
                engine.post_comment(workspace, item.resource, thread, None, &text, now())?;
            (
                workspace,
                item.resource,
                comment_id,
                thread.unwrap_or(comment_id),
            )
        };
        let mut extra = Map::new();
        extra.insert("comment_id".into(), json!(encode_id(&comment_id)));
        extra.insert("thread_id".into(), json!(encode_id(&thread_id)));
        self.changed(workspace, resource, extra)
    }

    pub(super) fn resolve_comment_thread(
        &mut self,
        arguments: &Arguments<'_>,
    ) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let thread = path::parse_id(&arguments.string("thread")?)?;
        let resolved = arguments.boolean("resolved", true)?;
        let (workspace, resource) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) =
                items::document(&engine, self.access, &reference, Action::Comment)?;
            self.check_shared_item(&engine, workspace, item.resource, &reference)?;
            engine.resolve_thread(workspace, item.resource, thread, resolved, now())?;
            (workspace, item.resource)
        };
        let mut extra = Map::new();
        extra.insert("thread_id".into(), json!(encode_id(&thread)));
        extra.insert("resolved".into(), json!(resolved));
        self.changed(workspace, resource, extra)
    }

    pub(super) fn list_attachments(
        &mut self,
        arguments: &Arguments<'_>,
    ) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let engine = self.remote.lock()?;
        let (workspace, item) = items::document(&engine, self.access, &reference, Action::Read)?;
        let attachments: Vec<Value> = engine
            .document_attachments(workspace, item.resource)?
            .into_iter()
            .map(|(rel_path, id)| {
                let status = engine.attachment_status(workspace, id).ok().flatten();
                json!({
                    "id": encode_id(&id),
                    "path": rel_path,
                    "chunks": status.as_ref().map_or(0, |s| s.chunks),
                    "size": status.and_then(|s| s.size),
                })
            })
            .collect();
        Ok(Output::data(json!({
            "uri": items::uri(workspace, item.resource),
            "attachments": attachments,
        })))
    }

    pub(super) fn get_attachment(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let wanted = arguments.string("attachment")?;
        let engine = self.remote.lock()?;
        let (workspace, item) = items::document(&engine, self.access, &reference, Action::Read)?;
        let map = engine.document_attachments(workspace, item.resource)?;
        let (rel_path, attachment_id) = resolve_attachment_ref(&map, &wanted)?;
        let data = engine
            .attachment_data(workspace, attachment_id)?
            .ok_or_else(|| {
                CliError::not_found(
                    "attachment bytes are not cached locally yet; run `refmd sync` first",
                )
            })?;
        Ok(Output::data(json!({
            "id": encode_id(&attachment_id),
            "path": rel_path,
            "size": data.len(),
            "content_base64": Base64::encode_string(data.as_slice()),
        })))
    }

    pub(super) fn add_attachment(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let name = arguments.string("name")?;
        let trimmed_name = name.trim();
        if trimmed_name.is_empty()
            || trimmed_name.len() > 255
            || trimmed_name.contains(['/', '\\', '\n', '\r', '\0'])
        {
            return Err(CliError::usage(
                "`name` must be a non-empty filename without path separators or control characters",
            ));
        }
        let content_b64 = arguments.string("content_base64")?;
        let trimmed_b64 = content_b64.trim();
        let max_b64_len = (refmd_engine::MAX_ATTACHMENT / 3 + 2) * 4;
        if trimmed_b64.len() > max_b64_len {
            return Err(CliError::usage("attachment exceeds maximum allowed size"));
        }
        let bytes = Base64::decode_vec(trimmed_b64)
            .map_err(|_| CliError::usage("`content_base64` is not valid base64"))?;
        let (workspace, resource, attachment_id, rel_path) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) =
                items::document(&engine, self.access, &reference, Action::Edit)?;
            self.check_shared_item(&engine, workspace, item.resource, &reference)?;
            let (id, rel_path) = engine.add_named_attachment(
                workspace,
                item.resource,
                trimmed_name,
                &bytes,
                now(),
            )?;
            (workspace, item.resource, id, rel_path)
        };
        let mut extra = Map::new();
        extra.insert("attachment_id".into(), json!(encode_id(&attachment_id)));
        extra.insert("attachment_path".into(), json!(rel_path));
        extra.insert("bytes".into(), json!(bytes.len()));
        self.changed(workspace, resource, extra)
    }

    pub(super) fn delete_attachment(
        &mut self,
        arguments: &Arguments<'_>,
    ) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let wanted = arguments.string("attachment")?;
        let (workspace, resource, attachment_id, deleted) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) =
                items::document(&engine, self.access, &reference, Action::Edit)?;
            self.check_shared_item(&engine, workspace, item.resource, &reference)?;
            let map = engine.document_attachments(workspace, item.resource)?;
            let (_, attachment_id) = resolve_attachment_ref(&map, &wanted)?;
            let deleted =
                engine.delete_attachment(workspace, item.resource, attachment_id, now())?;
            (workspace, item.resource, attachment_id, deleted)
        };
        let mut extra = Map::new();
        extra.insert("attachment_id".into(), json!(encode_id(&attachment_id)));
        extra.insert("deleted".into(), json!(deleted));
        self.changed(workspace, resource, extra)
    }

    pub(super) fn list_versions(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let limit = arguments.limit(50, 200)?;
        let engine = self.remote.lock()?;
        let (workspace, item) = items::document(&engine, self.access, &reference, Action::Read)?;
        let versions: Vec<Value> = engine
            .document_versions(workspace, item.resource)?
            .into_iter()
            .take(limit)
            .map(|v| {
                json!({
                    "version": format!("{}:{}", v.peer, v.counter),
                    "peer": v.peer,
                    "counter": v.counter,
                    "at": v.at,
                    "author": v.author.as_ref().map(encode_id),
                    "mine": v.mine,
                })
            })
            .collect();
        Ok(Output::data(json!({
            "uri": items::uri(workspace, item.resource),
            "versions": versions,
        })))
    }

    pub(super) fn get_version_text(
        &mut self,
        arguments: &Arguments<'_>,
    ) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let version_spec = arguments.string("version")?;
        let (peer, counter) = parse_version_spec(&version_spec)?;
        let engine = self.remote.lock()?;
        let (workspace, item) = items::document(&engine, self.access, &reference, Action::Read)?;
        let version = engine
            .document_versions(workspace, item.resource)?
            .into_iter()
            .find(|v| v.peer == peer && v.counter == counter)
            .ok_or_else(|| CliError::not_found(format!("no version {version_spec}")))?;
        let text = engine
            .document_text_at(workspace, item.resource, &version)?
            .ok_or_else(|| CliError::not_found(format!("no version {version_spec}")))?;
        Ok(Output::data(json!({
            "uri": items::uri(workspace, item.resource),
            "version": version_spec,
            "at": version.at,
            "text": text,
        })))
    }

    pub(super) fn restore_version(
        &mut self,
        arguments: &Arguments<'_>,
    ) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let version_spec = arguments.string("version")?;
        let (peer, counter) = parse_version_spec(&version_spec)?;
        let (workspace, resource, changed) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) =
                items::document(&engine, self.access, &reference, Action::Edit)?;
            self.check_shared_item(&engine, workspace, item.resource, &reference)?;
            let version = engine
                .document_versions(workspace, item.resource)?
                .into_iter()
                .find(|v| v.peer == peer && v.counter == counter)
                .ok_or_else(|| CliError::not_found(format!("no version {version_spec}")))?;
            let changed = engine.restore_version(workspace, item.resource, &version, now())?;
            (workspace, item.resource, changed)
        };
        let mut extra = Map::new();
        extra.insert("version".into(), json!(version_spec));
        extra.insert("restored".into(), json!(changed));
        self.changed(workspace, resource, extra)
    }
}

fn parse_version_spec(spec: &str) -> Result<(u64, i32), CliError> {
    let (peer, counter) = spec.trim().split_once(':').ok_or_else(|| {
        CliError::usage(format!(
            "invalid version {spec:?}; expected `<peer>:<counter>` from list_versions"
        ))
    })?;
    let peer = peer
        .parse::<u64>()
        .map_err(|_| CliError::usage(format!("invalid version peer in {spec:?}")))?;
    let counter = counter
        .parse::<i32>()
        .map_err(|_| CliError::usage(format!("invalid version counter in {spec:?}")))?;
    Ok((peer, counter))
}

pub(super) fn resolve_attachment_ref(
    map: &std::collections::BTreeMap<String, Id>,
    wanted: &str,
) -> Result<(String, Id), CliError> {
    let trimmed = wanted.trim();
    if let Some(id) = map.get(trimmed) {
        return Ok((trimmed.to_owned(), *id));
    }
    if let Some(stripped) = trimmed.strip_prefix("./")
        && let Some(id) = map.get(stripped)
    {
        return Ok((stripped.to_owned(), *id));
    }
    if let Ok(parsed_id) = path::parse_id(trimmed)
        && let Some((rel, id)) = map.iter().find(|(_, id)| **id == parsed_id)
    {
        return Ok((rel.clone(), *id));
    }
    Err(CliError::not_found(format!(
        "no attachment matching {wanted:?}"
    )))
}
