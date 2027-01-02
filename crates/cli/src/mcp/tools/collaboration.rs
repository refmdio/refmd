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
        const MAX_COMMENT_BYTES: usize = 16 * 1024;
        let reference = arguments.string("document")?;
        let text = arguments.string("text")?;
        if text.trim().is_empty() {
            return Err(CliError::usage("comment text must not be empty"));
        }
        if text.len() > MAX_COMMENT_BYTES {
            return Err(CliError::usage("comment text exceeds 16 KiB limit"));
        }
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
        let mut attachments = Vec::new();
        for (rel_path, id) in engine.document_attachments(workspace, item.resource)? {
            let status = engine.attachment_status(workspace, id)?;
            attachments.push(json!({
                "id": encode_id(&id),
                "path": rel_path,
                "chunks": status.as_ref().map_or(0, |s| s.chunks),
                "size": status.and_then(|s| s.size),
            }));
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;
    use crate::mcp::Server;
    use crate::mcp::access::Access;
    use crate::testing::device;

    fn call_mcp(server: &mut Server<'_>, id: u64, tool: &str, arguments: Value) -> Value {
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": tool,
                "arguments": arguments,
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "1" },
                    "io.modelcontextprotocol/clientCapabilities": {},
                }
            }
        });
        let input = format!("{req}\n");
        let mut output = Vec::new();
        server.serve(input.as_bytes(), &mut output).unwrap();
        serde_json::from_slice(&output).unwrap()
    }

    #[test]
    fn parse_version_spec_and_resolve_attachment_ref_boundaries() {
        assert_eq!(parse_version_spec("42:7").unwrap(), (42, 7));
        assert_eq!(parse_version_spec(" 10:-1 ").unwrap(), (10, -1));
        assert_eq!(
            parse_version_spec("no-colon").unwrap_err().kind,
            ErrorKind::Usage
        );
        assert_eq!(
            parse_version_spec("abc:1").unwrap_err().kind,
            ErrorKind::Usage
        );
        assert_eq!(
            parse_version_spec("1:xyz").unwrap_err().kind,
            ErrorKind::Usage
        );

        let mut map = std::collections::BTreeMap::new();
        let id = Id([7u8; 16]);
        map.insert("attachments/pic.png".to_owned(), id);
        assert_eq!(
            resolve_attachment_ref(&map, "attachments/pic.png").unwrap(),
            ("attachments/pic.png".to_owned(), id)
        );
        assert_eq!(
            resolve_attachment_ref(&map, "./attachments/pic.png").unwrap(),
            ("attachments/pic.png".to_owned(), id)
        );
        assert_eq!(
            resolve_attachment_ref(&map, &format!("@{}", encode_id(&id))).unwrap(),
            ("attachments/pic.png".to_owned(), id)
        );
        assert_eq!(
            resolve_attachment_ref(&map, "missing.png")
                .unwrap_err()
                .kind,
            ErrorKind::NotFound
        );
    }

    #[test]
    fn collaboration_tools_cover_comments_attachments_versions_and_errors() {
        let mut local = device();
        let mut server = Server::new(&mut local, Access::default());

        let created = call_mcp(
            &mut server,
            1,
            "create_document",
            json!({ "path": "Notes/Spec", "text": "v1" }),
        );
        assert_eq!(created["result"]["isError"], false);

        // Edit to create a second version.
        let edited = call_mcp(
            &mut server,
            2,
            "edit_document",
            json!({
                "document": "Notes/Spec",
                "edits": [{ "old_text": "v1", "new_text": "v2" }]
            }),
        );
        assert_eq!(edited["result"]["isError"], false);

        // Comments: post, reply, list, resolve, reopen.
        let posted = call_mcp(
            &mut server,
            3,
            "post_comment",
            json!({ "document": "Notes/Spec", "text": "First" }),
        );
        let thread_id = posted["result"]["structuredContent"]["thread_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let reply = call_mcp(
            &mut server,
            4,
            "post_comment",
            json!({ "document": "Notes/Spec", "text": "Reply", "thread": thread_id }),
        );
        assert_eq!(reply["result"]["isError"], false);
        let listed_comments = call_mcp(
            &mut server,
            5,
            "list_comments",
            json!({ "document": "Notes/Spec" }),
        );
        assert_eq!(
            listed_comments["result"]["structuredContent"]["threads"][0]["comments"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let reopened = call_mcp(
            &mut server,
            6,
            "resolve_comment_thread",
            json!({ "document": "Notes/Spec", "thread": thread_id, "resolved": false }),
        );
        assert_eq!(reopened["result"]["structuredContent"]["resolved"], false);

        // Attachments: validation errors + add + list + get by @id + delete.
        let bad_name = call_mcp(
            &mut server,
            7,
            "add_attachment",
            json!({ "document": "Notes/Spec", "name": "../evil.txt", "content_base64": "aGk=" }),
        );
        assert_eq!(bad_name["result"]["isError"], true);
        let bad_b64 = call_mcp(
            &mut server,
            8,
            "add_attachment",
            json!({ "document": "Notes/Spec", "name": "ok.txt", "content_base64": "!!!not-b64!!!" }),
        );
        assert_eq!(bad_b64["result"]["isError"], true);

        let added = call_mcp(
            &mut server,
            9,
            "add_attachment",
            json!({ "document": "Notes/Spec", "name": "ok.txt", "content_base64": "aGk=" }),
        );
        let att_id = added["result"]["structuredContent"]["attachment_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let att_list = call_mcp(
            &mut server,
            10,
            "list_attachments",
            json!({ "document": "Notes/Spec" }),
        );
        assert_eq!(
            att_list["result"]["structuredContent"]["attachments"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let got_by_id = call_mcp(
            &mut server,
            11,
            "get_attachment",
            json!({ "document": "Notes/Spec", "attachment": format!("@{att_id}") }),
        );
        assert_eq!(
            got_by_id["result"]["structuredContent"]["content_base64"],
            "aGk="
        );

        // Versions: list, invalid spec, nonexistent version, restore.
        let bad_ver = call_mcp(
            &mut server,
            12,
            "get_version_text",
            json!({ "document": "Notes/Spec", "version": "99999:999" }),
        );
        assert_eq!(bad_ver["result"]["isError"], true);

        let versions = call_mcp(
            &mut server,
            13,
            "list_versions",
            json!({ "document": "Notes/Spec", "limit": 10 }),
        );
        let v_arr = versions["result"]["structuredContent"]["versions"]
            .as_array()
            .unwrap();
        let oldest = v_arr.last().unwrap()["version"]
            .as_str()
            .unwrap()
            .to_owned();
        let restored = call_mcp(
            &mut server,
            14,
            "restore_version",
            json!({ "document": "Notes/Spec", "version": oldest, "confirm": true }),
        );
        assert_eq!(restored["result"]["isError"], false);
        assert_eq!(restored["result"]["structuredContent"]["restored"], true);
    }
}
