//! Collaborative index, revision history, and comment host methods for plugins:
//! `links.outgoing`, `links.backlinks`, `history.list`, `history.get`,
//! `comments.list`, `comments.create`, and `comments.resolve`.

use std::collections::{BTreeMap, BTreeSet};

use base64ct::{Base64UrlUnpadded, Encoding as _};
use refmd_protocol::authorization::Permission;
use refmd_protocol::wire::{Id, Timestamp};
use serde_json::{Value, json};

use super::{
    HostAnswer, HostError, PluginScope, decode, document_id, listed, parse_document, path, text,
};
use crate::document::KIND_FOLDER;
use crate::history::DocumentVersion;
use crate::transfer::item_reference;
use crate::transfer::markdown::{Link, rewrite_links};
use crate::{DocumentSummary, Engine};

/// Maximum number of history entries returned by a single `history.list` call.
const MAX_HISTORY_LIST: usize = 500;
/// Default number of history entries returned by `history.list`.
const DEFAULT_HISTORY_LIST: usize = 100;
/// Maximum UTF-8 byte length of a comment created via `comments.create` (16 KiB).
const MAX_COMMENT_TEXT_BYTES: usize = 16 * 1024;

fn encode_token(id: &Id) -> String {
    Base64UrlUnpadded::encode_string(&id.0)
}

fn format_version_token(version: &DocumentVersion) -> String {
    format!("{:016x}:{}", version.peer, version.counter)
}

fn parse_version_token(token: &str) -> Option<(u64, i32)> {
    let (peer_hex, counter_str) = token.split_once(':')?;
    if peer_hex.len() != 16 || !peer_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let peer = u64::from_str_radix(peer_hex, 16).ok()?;
    let counter = counter_str.parse::<i32>().ok()?;
    Some((peer, counter))
}

impl Engine {
    /// Resolves a workspace document that requires `documents:read` and belongs
    /// to one of the plugin's user-approved workspaces (`scope.workspaces`).
    fn readable_with_read_grant(
        &self,
        scope: &PluginScope,
        params: &Value,
    ) -> Result<(Id, Id, String, DocumentSummary), HostError> {
        if !scope.reads {
            return Err(HostError::denied("documents:read is not granted"));
        }
        let doc_str = text(params, "document")?.to_owned();
        let (workspace, resource) = parse_document(&doc_str)?;
        scope.allowed(workspace)?;
        let summary = self.plugin_summary(workspace, resource)?;
        if summary.kind == KIND_FOLDER {
            return Err(HostError::invalid("a folder is not a document"));
        }
        Ok((workspace, resource, doc_str, summary))
    }

    /// Resolves a target document for `comments.create` / `comments.resolve`,
    /// enforcing `comments:write`, workspace scope, and `Permission::Comment`.
    fn commentable_document(
        &self,
        scope: &PluginScope,
        params: &Value,
    ) -> Result<(Id, Id, String), HostError> {
        if !scope.writes_comments {
            return Err(HostError::denied("comments:write is not granted"));
        }
        let doc_str = text(params, "document")?.to_owned();
        let (workspace, resource) = parse_document(&doc_str)?;
        if !scope.context.contains(&doc_str) {
            scope.allowed(workspace)?;
        }
        let summary = self.plugin_summary(workspace, resource)?;
        if summary.kind == KIND_FOLDER {
            return Err(HostError::invalid("a folder cannot hold comments"));
        }
        let can_comment = self
            .permissions(workspace)
            .is_some_and(|perms| perms.contains(Permission::Comment));
        if !can_comment {
            return Err(HostError::denied(
                "the account does not have comment permission in this workspace",
            ));
        }
        Ok((workspace, resource, doc_str))
    }

    /// Returns a privacy-preserving display name for `author` (voluntarily
    /// published profile name only — NEVER private email addresses or raw IDs).
    fn safe_author_display_name(
        &self,
        author: Option<Id>,
        own_account: Option<Id>,
    ) -> Option<String> {
        let author_id = author?;
        if Some(author_id) == own_account
            && let Ok(Some(own)) = self.own_display_name()
            && !own.trim().is_empty()
        {
            return Some(own);
        }
        self.member_display_name(author_id)
            .filter(|n| !n.trim().is_empty())
    }

    /// `links.outgoing`: resolves outgoing `refmd://items/{ws}/{res}` and
    /// `[[Title]]` wikilinks from `document` within the same workspace.
    pub(super) fn plugin_links_outgoing(
        &self,
        scope: &PluginScope,
        params: &Value,
    ) -> Result<HostAnswer, HostError> {
        let (workspace, resource, _, _) = self.readable_with_read_grant(scope, params)?;
        self.index_documents()?;
        let documents = self.plugin_documents(workspace)?;
        let titles: BTreeMap<String, Id> = documents
            .values()
            .filter(|doc| doc.kind != KIND_FOLDER)
            .map(|doc| (doc.title.to_lowercase(), doc.resource))
            .collect();
        let body = self.document_text(workspace, resource)?;
        let mut out = Vec::new();
        rewrite_links(&body, |link| {
            match link {
                Link::Markdown {
                    image: false,
                    text: label,
                    url,
                    ..
                } => {
                    if let Some((linked_ws, item)) = item_reference(url) {
                        if linked_ws == workspace && item == resource {
                            return None;
                        }
                        let resolved = (linked_ws == workspace)
                            .then(|| documents.get(&item))
                            .flatten()
                            .filter(|doc| doc.kind != KIND_FOLDER);
                        out.push(json!({
                            "document": resolved.map(|doc| document_id(workspace, doc.resource)),
                            "title": resolved.map(|doc| doc.title.clone()),
                            "path": resolved.map(|doc| path(&documents, doc)),
                            "text": label,
                        }));
                    }
                }
                Link::Wiki {
                    embed: false,
                    target,
                    label,
                } => {
                    let title_part = target.split(['#', '|']).next().unwrap_or(target).trim();
                    let resolved_id = titles.get(&title_part.to_lowercase()).copied();
                    if resolved_id == Some(resource) {
                        return None;
                    }
                    let resolved = resolved_id
                        .and_then(|id| documents.get(&id))
                        .filter(|doc| doc.kind != KIND_FOLDER);
                    out.push(json!({
                        "document": resolved.map(|doc| document_id(workspace, doc.resource)),
                        "title": resolved.map(|doc| doc.title.clone()),
                        "path": resolved.map(|doc| path(&documents, doc)),
                        "text": label.unwrap_or(target),
                    }));
                }
                _ => {}
            }
            None
        });
        Ok(HostAnswer::read(Value::Array(out)))
    }

    /// `links.backlinks`: lists non-trashed documents in `workspace` that link
    /// to `document` via `refmd://items/{ws}/{res}` or `[[Title]]` wikilinks.
    pub(super) fn plugin_links_backlinks(
        &self,
        scope: &PluginScope,
        params: &Value,
    ) -> Result<HostAnswer, HostError> {
        let (workspace, resource, _, target_summary) =
            self.readable_with_read_grant(scope, params)?;
        let mut sources: BTreeSet<Id> = self
            .backlinks(workspace, resource)?
            .into_iter()
            .map(|doc| doc.resource)
            .collect();
        let documents = self.plugin_documents(workspace)?;
        let wanted_title = target_summary.title.trim().to_lowercase();
        if !wanted_title.is_empty() {
            for candidate in documents.values() {
                if candidate.resource == resource
                    || candidate.kind == KIND_FOLDER
                    || sources.contains(&candidate.resource)
                {
                    continue;
                }
                let Ok(body) = self.document_text(workspace, candidate.resource) else {
                    continue;
                };
                if !body.contains("[[") {
                    continue;
                }
                let mut matched = false;
                rewrite_links(&body, |link| {
                    if !matched
                        && let Link::Wiki {
                            embed: false,
                            target,
                            ..
                        } = link
                    {
                        let title_part = target.split(['#', '|']).next().unwrap_or(target).trim();
                        if title_part.to_lowercase() == wanted_title {
                            matched = true;
                        }
                    }
                    None
                });
                if matched {
                    sources.insert(candidate.resource);
                }
            }
        }
        let mut linking: Vec<&DocumentSummary> = documents
            .values()
            .filter(|doc| doc.kind != KIND_FOLDER && sources.contains(&doc.resource))
            .collect();
        linking.sort_by(|a, b| a.title.cmp(&b.title).then(a.resource.cmp(&b.resource)));
        let out: Vec<Value> = linking
            .into_iter()
            .map(|doc| listed(&documents, workspace, doc, false))
            .collect();
        Ok(HostAnswer::read(Value::Array(out)))
    }

    /// `history.list`: lists available CRDT revisions of `document`, newest first.
    pub(super) fn plugin_history_list(
        &self,
        scope: &PluginScope,
        params: &Value,
    ) -> Result<HostAnswer, HostError> {
        let (workspace, resource, _, _) = self.readable_with_read_grant(scope, params)?;
        let limit = params
            .get("limit")
            .and_then(Value::as_u64)
            .map_or(DEFAULT_HISTORY_LIST, |n| {
                (n as usize).clamp(1, MAX_HISTORY_LIST)
            });
        let own_account = self.account().ok().flatten();
        let versions = self.document_versions(workspace, resource)?;
        let out: Vec<Value> = versions
            .into_iter()
            .take(limit)
            .map(|ver| {
                json!({
                    "version": format_version_token(&ver),
                    "at": ver.at,
                    "mine": ver.own_account,
                    "author": self.safe_author_display_name(ver.author, own_account),
                })
            })
            .collect();
        Ok(HostAnswer::read(Value::Array(out)))
    }

    /// `history.get`: reconstructs the text of `document` at `version`.
    pub(super) fn plugin_history_get(
        &self,
        scope: &PluginScope,
        params: &Value,
    ) -> Result<HostAnswer, HostError> {
        let (workspace, resource, doc_str, _) = self.readable_with_read_grant(scope, params)?;
        let version_str = text(params, "version")?;
        let (peer, counter) = parse_version_token(version_str)
            .ok_or_else(|| HostError::invalid("invalid version token"))?;
        let versions = self.document_versions(workspace, resource)?;
        let ver = versions
            .into_iter()
            .find(|v| v.peer == peer && v.counter == counter)
            .ok_or_else(|| HostError::not_found("no such version"))?;
        let snapshot_text = self
            .document_text_at(workspace, resource, &ver)?
            .ok_or_else(|| HostError::not_found("version text is unavailable"))?;
        let own_account = self.account().ok().flatten();
        Ok(HostAnswer::read(json!({
            "document": doc_str,
            "version": version_str,
            "at": ver.at,
            "mine": ver.own_account,
            "author": self.safe_author_display_name(ver.author, own_account),
            "text": snapshot_text,
        })))
    }

    /// `comments.list`: lists comment threads on `document` with UTF-8 byte ranges.
    pub(super) fn plugin_comments_list(
        &self,
        scope: &PluginScope,
        params: &Value,
    ) -> Result<HostAnswer, HostError> {
        let (workspace, resource, _, _) = self.readable_with_read_grant(scope, params)?;
        let body = self.document_text(workspace, resource)?;
        let char_to_byte: Vec<usize> = body
            .char_indices()
            .map(|(b, _)| b)
            .chain(std::iter::once(body.len()))
            .collect();
        let max_char = char_to_byte.len().saturating_sub(1);
        let own_account = self.account().ok().flatten();
        let threads = self.comments(workspace, resource)?;
        let out: Vec<Value> = threads
            .into_iter()
            .map(|thread| {
                let range = thread.range.map(|r| {
                    let start_c = r.start.min(max_char);
                    let end_c = r.end.min(max_char).max(start_c);
                    json!({
                        "start": char_to_byte[start_c],
                        "end": char_to_byte[end_c],
                    })
                });
                let comments: Vec<Value> = thread
                    .comments
                    .into_iter()
                    .map(|entry| {
                        json!({
                            "comment": encode_token(&entry.comment),
                            "author": self.safe_author_display_name(entry.author, own_account),
                            "mine": entry.mine,
                            "text": entry.text,
                            "created": entry.created,
                            "edited": entry.edited,
                            "deleted": entry.deleted,
                        })
                    })
                    .collect();
                json!({
                    "thread": encode_token(&thread.thread),
                    "resolved": thread.resolved,
                    "range": range,
                    "comments": comments,
                })
            })
            .collect();
        Ok(HostAnswer::read(Value::Array(out)))
    }

    /// `comments.create`: creates a new comment thread (whole-document or on a
    /// UTF-8 byte `range`) or replies to an existing `thread`.
    pub(super) fn plugin_comments_create(
        &mut self,
        scope: &PluginScope,
        params: &Value,
        created: Timestamp,
    ) -> Result<HostAnswer, HostError> {
        let (workspace, resource, _) = self.commentable_document(scope, params)?;
        let comment_text = text(params, "text")?;
        if comment_text.trim().is_empty() {
            return Err(HostError::invalid("comment text must not be empty"));
        }
        if comment_text.len() > MAX_COMMENT_TEXT_BYTES {
            return Err(HostError::new("limit", "comment text exceeds 16 KiB"));
        }
        let thread = match params.get("thread") {
            None | Some(Value::Null) => None,
            Some(Value::String(raw)) => Some(
                decode(raw)
                    .ok_or_else(|| HostError::not_found(format!("no comment thread {raw}")))?,
            ),
            _ => return Err(HostError::invalid("thread must be a string or null")),
        };
        if let Some(thread_id) = thread {
            let exists = self
                .comments(workspace, resource)?
                .iter()
                .any(|t| t.thread == thread_id);
            if !exists {
                return Err(HostError::not_found("no such comment thread"));
            }
        }
        let char_range = match params.get("range") {
            None | Some(Value::Null) => None,
            Some(Value::Object(obj)) => {
                if thread.is_some() {
                    return Err(HostError::invalid(
                        "replies to an existing thread cannot specify a text range",
                    ));
                }
                let (Some(start_u64), Some(end_u64)) = (
                    obj.get("start").and_then(Value::as_u64),
                    obj.get("end").and_then(Value::as_u64),
                ) else {
                    return Err(HostError::invalid(
                        "range requires non-negative integer \"start\" and \"end\" byte offsets",
                    ));
                };
                let start = usize::try_from(start_u64)
                    .map_err(|_| HostError::invalid("range start out of bounds"))?;
                let end = usize::try_from(end_u64)
                    .map_err(|_| HostError::invalid("range end out of bounds"))?;
                if start >= end {
                    return Err(HostError::invalid(
                        "range \"start\" must be strictly less than \"end\"",
                    ));
                }
                let body = self.document_text(workspace, resource)?;
                if end > body.len() || !body.is_char_boundary(start) || !body.is_char_boundary(end)
                {
                    return Err(HostError::invalid(
                        "comment range must lie on UTF-8 character boundaries within the document",
                    ));
                }
                let char_start = body[..start].chars().count();
                let char_end = char_start + body[start..end].chars().count();
                Some(char_start..char_end)
            }
            _ => return Err(HostError::invalid("range must be an object or null")),
        };
        let comment = self.post_comment(
            workspace,
            resource,
            thread,
            char_range,
            comment_text,
            created,
        )?;
        let thread_id = thread.unwrap_or(comment);
        Ok(HostAnswer::written(json!({
            "thread": encode_token(&thread_id),
            "comment": encode_token(&comment),
        })))
    }

    /// `comments.resolve`: resolves or reopens an existing comment thread.
    pub(super) fn plugin_comments_resolve(
        &mut self,
        scope: &PluginScope,
        params: &Value,
        created: Timestamp,
    ) -> Result<HostAnswer, HostError> {
        let (workspace, resource, _) = self.commentable_document(scope, params)?;
        let thread_str = text(params, "thread")?;
        let thread_id = decode(thread_str)
            .ok_or_else(|| HostError::not_found(format!("no comment thread {thread_str}")))?;
        let resolved = params
            .get("resolved")
            .and_then(Value::as_bool)
            .ok_or_else(|| HostError::invalid("resolved boolean is required"))?;
        let exists = self
            .comments(workspace, resource)?
            .iter()
            .any(|t| t.thread == thread_id);
        if !exists {
            return Err(HostError::not_found("no such comment thread"));
        }
        self.resolve_thread(workspace, resource, thread_id, resolved, created)?;
        Ok(HostAnswer::written(json!({
            "thread": thread_str,
            "resolved": resolved,
        })))
    }
}
