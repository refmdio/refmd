use std::path::Path as FilePath;

use refmd_engine::Id;
use refmd_engine::session::auth::encode_id;
use serde_json::{Value, json};

use crate::error::CliError;
use crate::path::{self, Path};
use crate::remote::Remote;

use super::{Report, document, format_time, id_text, item, now};

/// Attaches a file to an existing document (encrypted end-to-end) and reports
/// its relative Markdown path (`./attachments/...`).
pub fn attach(
    remote: &dyn Remote,
    target: &str,
    name: &str,
    bytes: &[u8],
) -> Result<Report, CliError> {
    let mut engine = remote.lock()?;
    let (workspace, item) = document(&engine, target)?;
    let (attachment, relative_path) =
        engine.add_named_attachment(workspace, item.resource, name, bytes, now())?;
    Ok(Report::new(
        relative_path.clone(),
        json!({
            "workspace": encode_id(&workspace),
            "document": encode_id(&item.resource),
            "attachment": encode_id(&attachment),
            "path": relative_path,
            "name": name,
            "bytes": bytes.len(),
        }),
    ))
}

/// `tags list [WORKSPACE]`.
pub fn tags_list(remote: &dyn Remote, workspace: Option<&str>) -> Result<Report, CliError> {
    let engine = remote.lock()?;
    let workspaces = match workspace {
        Some(name) => vec![path::resolve_workspace(
            &engine,
            &Path::parse(name)?.workspace,
        )?],
        None => engine
            .workspaces()?
            .into_iter()
            .map(|summary| summary.workspace)
            .collect(),
    };
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for ws in workspaces {
        for (tag, count) in engine.workspace_tags(ws)? {
            *counts.entry(tag).or_insert(0) += count;
        }
    }
    let text = counts
        .iter()
        .map(|(tag, count)| format!("#{tag}\t{count}"))
        .collect::<Vec<_>>()
        .join("\n");
    let json = Value::Array(
        counts
            .into_iter()
            .map(|(tag, count)| json!({ "tag": tag, "count": count }))
            .collect(),
    );
    Ok(Report::new(text, json))
}

/// `tags get DOCUMENT`.
pub fn tags_get(remote: &dyn Remote, target: &str) -> Result<Report, CliError> {
    let engine = remote.lock()?;
    let (workspace, doc) = document(&engine, target)?;
    let tags = engine.document_tags(workspace, doc.resource)?;
    let text = tags
        .iter()
        .map(|t| format!("#{t}"))
        .collect::<Vec<_>>()
        .join("\n");
    Ok(Report::new(
        text,
        json!({ "id": id_text(&doc.resource), "tags": tags }),
    ))
}

/// `tags set DOCUMENT TAGS...`.
pub fn tags_set(remote: &dyn Remote, target: &str, tags: &[String]) -> Result<Report, CliError> {
    let mut engine = remote.lock()?;
    let (workspace, doc) = document(&engine, target)?;
    engine.set_document_tags(workspace, doc.resource, tags, now())?;
    let saved = engine.document_tags(workspace, doc.resource)?;
    let text = if saved.is_empty() {
        format!("Cleared tags on {target}")
    } else {
        format!(
            "Updated tags on {target}: {}",
            saved
                .iter()
                .map(|t| format!("#{t}"))
                .collect::<Vec<_>>()
                .join(" ")
        )
    };
    Ok(Report::new(
        text,
        json!({ "id": id_text(&doc.resource), "tags": saved }),
    ))
}

/// `comments list DOCUMENT`.
pub fn comments_list(remote: &dyn Remote, target: &str) -> Result<Report, CliError> {
    let engine = remote.lock()?;
    let (workspace, doc) = document(&engine, target)?;
    let threads = engine.comments(workspace, doc.resource)?;
    let mut lines = Vec::new();
    let mut json_threads = Vec::new();
    for thread in threads {
        let status = if thread.resolved { "resolved" } else { "open" };
        lines.push(format!("Thread @{} [{status}]", id_text(&thread.thread)));
        let mut json_comments = Vec::new();
        for c in thread.comments {
            let author_name = c.author.and_then(|acct| {
                engine
                    .member_display_name(acct)
                    .or_else(|| engine.member_email(acct))
            });
            let who = author_name
                .clone()
                .or_else(|| c.author.as_ref().map(|a| format!("@{}", id_text(a))))
                .unwrap_or_else(|| "Guest".to_owned());
            let body = if c.deleted {
                "(deleted)"
            } else {
                c.text.as_str()
            };
            lines.push(format!(
                "  @{}  {}  ({}): {}",
                id_text(&c.comment),
                who,
                format_time(c.created),
                body
            ));
            json_comments.push(json!({
                "id": id_text(&c.comment),
                "author": c.author.as_ref().map(id_text),
                "author_name": author_name,
                "mine": c.mine,
                "created": c.created,
                "edited": c.edited,
                "deleted": c.deleted,
                "text": c.text,
            }));
        }
        json_threads.push(json!({
            "id": id_text(&thread.thread),
            "resolved": thread.resolved,
            "comments": json_comments,
        }));
    }
    Ok(Report::new(lines.join("\n"), Value::Array(json_threads)))
}

/// `comments post DOCUMENT TEXT [--thread ID]`.
pub fn comments_post(
    remote: &dyn Remote,
    target: &str,
    text: &str,
    thread: Option<&str>,
) -> Result<Report, CliError> {
    let thread_id = thread.map(path::parse_id).transpose()?;
    let mut engine = remote.lock()?;
    let (workspace, doc) = document(&engine, target)?;
    let comment = engine.post_comment(workspace, doc.resource, thread_id, None, text, now())?;
    let effective_thread = thread_id.unwrap_or(comment);
    Ok(Report::new(
        format!(
            "Posted comment @{} on thread @{}",
            id_text(&comment),
            id_text(&effective_thread)
        ),
        json!({
            "comment": id_text(&comment),
            "thread": id_text(&effective_thread),
        }),
    ))
}

/// `comments resolve DOCUMENT THREAD [--reopen]`.
pub fn comments_resolve(
    remote: &dyn Remote,
    target: &str,
    thread: &str,
    resolved: bool,
) -> Result<Report, CliError> {
    let thread_id = path::parse_id(thread)?;
    let mut engine = remote.lock()?;
    let (workspace, doc) = document(&engine, target)?;
    engine.resolve_thread(workspace, doc.resource, thread_id, resolved, now())?;
    let verb = if resolved { "Resolved" } else { "Reopened" };
    Ok(Report::new(
        format!("{verb} thread @{}", id_text(&thread_id)),
        json!({ "thread": id_text(&thread_id), "resolved": resolved }),
    ))
}

fn parse_version_arg(spec: &str) -> Result<(u64, i32), CliError> {
    let (peer, counter) = spec.trim().split_once(':').ok_or_else(|| {
        CliError::usage(format!(
            "invalid version {spec:?}; expected `<peer>:<counter>` from `refmd history list`"
        ))
    })?;
    let peer = peer
        .parse::<u64>()
        .map_err(|_| CliError::usage(format!("invalid peer in version {spec:?}")))?;
    let counter = counter
        .parse::<i32>()
        .map_err(|_| CliError::usage(format!("invalid counter in version {spec:?}")))?;
    Ok((peer, counter))
}

/// `history list DOCUMENT [--limit N]`.
pub fn history_list(remote: &dyn Remote, target: &str, limit: usize) -> Result<Report, CliError> {
    let engine = remote.lock()?;
    let (workspace, doc) = document(&engine, target)?;
    let versions: Vec<_> = engine
        .document_versions(workspace, doc.resource)?
        .into_iter()
        .take(limit)
        .collect();
    let lines: Vec<String> = versions
        .iter()
        .map(|v| {
            let when = v.at.map(format_time).unwrap_or_else(|| "-".to_owned());
            let author = v
                .author
                .map(|a| format!("@{}", id_text(&a)))
                .unwrap_or_else(|| "-".to_owned());
            format!("{}:{}\t{when}\t{author}", v.peer, v.counter)
        })
        .collect();
    let json = Value::Array(
        versions
            .iter()
            .map(|v| {
                json!({
                    "version": format!("{}:{}", v.peer, v.counter),
                    "peer": v.peer,
                    "counter": v.counter,
                    "at": v.at,
                    "author": v.author.as_ref().map(id_text),
                    "mine": v.mine,
                })
            })
            .collect(),
    );
    Ok(Report::new(lines.join("\n"), json))
}

/// `history show DOCUMENT VERSION`.
pub fn history_show(
    remote: &dyn Remote,
    target: &str,
    version_spec: &str,
) -> Result<Report, CliError> {
    let (peer, counter) = parse_version_arg(version_spec)?;
    let engine = remote.lock()?;
    let (workspace, doc) = document(&engine, target)?;
    let version = engine
        .document_versions(workspace, doc.resource)?
        .into_iter()
        .find(|v| v.peer == peer && v.counter == counter)
        .ok_or_else(|| CliError::not_found(format!("no version {version_spec}")))?;
    let text = engine
        .document_text_at(workspace, doc.resource, &version)?
        .ok_or_else(|| CliError::not_found(format!("no version {version_spec}")))?;
    Ok(Report {
        text: text.clone(),
        json: json!({
            "id": id_text(&doc.resource),
            "version": version_spec,
            "at": version.at,
            "text": text,
        }),
        raw: true,
        ..Report::default()
    })
}

/// `history restore DOCUMENT VERSION`.
pub fn history_restore(
    remote: &dyn Remote,
    target: &str,
    version_spec: &str,
) -> Result<Report, CliError> {
    let (peer, counter) = parse_version_arg(version_spec)?;
    let mut engine = remote.lock()?;
    let (workspace, doc) = document(&engine, target)?;
    let version = engine
        .document_versions(workspace, doc.resource)?
        .into_iter()
        .find(|v| v.peer == peer && v.counter == counter)
        .ok_or_else(|| CliError::not_found(format!("no version {version_spec}")))?;
    let changed = engine.restore_version(workspace, doc.resource, &version, now())?;
    Ok(Report::new(
        if changed {
            format!("Restored {target} to version {version_spec}")
        } else {
            format!("{target} already matches version {version_spec}")
        },
        json!({
            "id": id_text(&doc.resource),
            "version": version_spec,
            "changed": changed,
        }),
    ))
}

fn find_document_attachment(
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

/// `attachments list DOCUMENT`.
pub fn attachments_list(remote: &dyn Remote, target: &str) -> Result<Report, CliError> {
    let engine = remote.lock()?;
    let (workspace, doc) = document(&engine, target)?;
    let map = engine.document_attachments(workspace, doc.resource)?;
    let mut lines = Vec::new();
    let mut items = Vec::new();
    for (rel_path, id) in map {
        let status = engine.attachment_status(workspace, id).ok().flatten();
        let size = status.as_ref().and_then(|s| s.size);
        let chunks = status.as_ref().map_or(0, |s| s.chunks);
        let size_str = size
            .map(|b| format!("{b} B"))
            .unwrap_or_else(|| "-".to_owned());
        lines.push(format!("@{}\t{rel_path}\t{size_str}", id_text(&id)));
        items.push(json!({
            "id": id_text(&id),
            "path": rel_path,
            "chunks": chunks,
            "size": size,
        }));
    }
    Ok(Report::new(lines.join("\n"), Value::Array(items)))
}

/// `attachments get DOCUMENT ATTACHMENT -o OUTPUT`.
pub fn attachments_get(
    remote: &dyn Remote,
    target: &str,
    wanted: &str,
    output: &FilePath,
) -> Result<Report, CliError> {
    let engine = remote.lock()?;
    let (workspace, doc) = document(&engine, target)?;
    let map = engine.document_attachments(workspace, doc.resource)?;
    let (rel_path, id) = find_document_attachment(&map, wanted)?;
    let data = engine.attachment_data(workspace, id)?.ok_or_else(|| {
        CliError::not_found(
            "attachment bytes are not cached locally yet; run with `--sync` or `refmd sync` first",
        )
    })?;
    if output == FilePath::new("-") {
        use std::io::Write as _;
        let mut stdout = std::io::stdout().lock();
        stdout
            .write_all(data.as_slice())
            .map_err(|e| CliError::failure(e.to_string()))?;
        return Ok(Report {
            silent: true,
            ..Report::default()
        });
    }
    std::fs::write(output, data.as_slice())
        .map_err(|e| CliError::failure(format!("{}: {e}", output.display())))?;
    Ok(Report::new(
        format!(
            "Wrote {} ({} bytes) to {}",
            rel_path,
            data.len(),
            output.display()
        ),
        json!({
            "id": id_text(&id),
            "path": rel_path,
            "bytes": data.len(),
            "output": output.display().to_string(),
        }),
    ))
}

/// `attachments delete DOCUMENT ATTACHMENT`.
pub fn attachments_delete(
    remote: &dyn Remote,
    target: &str,
    wanted: &str,
) -> Result<Report, CliError> {
    let mut engine = remote.lock()?;
    let (workspace, doc) = document(&engine, target)?;
    let map = engine.document_attachments(workspace, doc.resource)?;
    let (rel_path, id) = find_document_attachment(&map, wanted)?;
    let deleted = engine.delete_attachment(workspace, doc.resource, id, now())?;
    Ok(Report::new(
        format!("Removed attachment {rel_path} (@{})", id_text(&id)),
        json!({
            "id": id_text(&id),
            "path": rel_path,
            "deleted": deleted,
        }),
    ))
}

/// `links list WORKSPACE`.
pub fn links_list(
    remote: &dyn Remote,
    workspace_target: &str,
    server: &str,
) -> Result<Report, CliError> {
    let engine = remote.lock()?;
    let workspace = path::resolve_workspace(&engine, &Path::parse(workspace_target)?.workspace)?;
    let documents = engine.all_documents(workspace)?;
    let links = engine.share_links(workspace)?;
    let mut lines = Vec::new();
    let mut items = Vec::new();
    for link in links {
        let title = documents
            .iter()
            .find(|d| d.resource == link.resource)
            .map(|d| d.title.clone())
            .unwrap_or_else(|| format!("@{}", id_text(&link.resource)));
        let level = match link.level {
            refmd_engine::ShareLevel::View => "view",
            refmd_engine::ShareLevel::Comment => "comment",
            refmd_engine::ShareLevel::Edit => "edit",
        };
        let url = engine
            .share_link_url(workspace, link.link, server)?
            .map(|u| u.to_string());
        let exp = link
            .expires
            .map(format_time)
            .unwrap_or_else(|| "never".to_owned());
        lines.push(format!(
            "@{}\t{level}\t{title}\texpires={exp}{}",
            id_text(&link.link),
            url.as_deref().map(|u| format!("\t{u}")).unwrap_or_default()
        ));
        items.push(json!({
            "id": id_text(&link.link),
            "resource": id_text(&link.resource),
            "title": title,
            "level": level,
            "expires": link.expires,
            "guest_limit": link.guest_limit,
            "url": url,
        }));
    }
    Ok(Report::new(lines.join("\n"), Value::Array(items)))
}

/// `links create PATH [--level view|comment|edit] [--expires-hours N] [--guest-limit N]`.
pub fn links_create(
    remote: &dyn Remote,
    target: &str,
    level_str: &str,
    expires_hours: Option<u64>,
    guest_limit: Option<u32>,
    server: &str,
) -> Result<Report, CliError> {
    let level = match level_str.trim().to_ascii_lowercase().as_str() {
        "view" | "read" => refmd_engine::ShareLevel::View,
        "comment" => refmd_engine::ShareLevel::Comment,
        "edit" | "write" => refmd_engine::ShareLevel::Edit,
        other => {
            return Err(CliError::usage(format!(
                "invalid share level {other:?}; expected `view`, `comment`, or `edit`"
            )));
        }
    };
    let created = now();
    let expires = expires_hours.map(|h| created.saturating_add(h.saturating_mul(3_600_000)));
    let mut engine = remote.lock()?;
    let (workspace, item) = item(&engine, target, false)?;
    let link_id = engine.create_share_link_with(
        workspace,
        item.resource,
        level,
        refmd_engine::LinkOptions {
            expires,
            guest_limit,
            invitee_name: None,
        },
        created,
    )?;
    let url = engine
        .share_link_url(workspace, link_id, server)?
        .map(|u| u.to_string())
        .unwrap_or_default();
    Ok(Report::new(
        format!("Created {level_str} link @{}: {url}", id_text(&link_id)),
        json!({
            "id": id_text(&link_id),
            "workspace": id_text(&workspace),
            "resource": id_text(&item.resource),
            "level": level_str,
            "expires": expires,
            "guest_limit": guest_limit,
            "url": url,
        }),
    ))
}

/// `links revoke WORKSPACE LINK`.
pub fn links_revoke(
    remote: &dyn Remote,
    workspace_target: &str,
    link_str: &str,
) -> Result<Report, CliError> {
    let link_id = path::parse_id(link_str)?;
    let mut engine = remote.lock()?;
    let workspace = path::resolve_workspace(&engine, &Path::parse(workspace_target)?.workspace)?;
    engine.revoke_share_link(workspace, link_id, now())?;
    Ok(Report::new(
        format!("Revoked share link @{}", id_text(&link_id)),
        json!({
            "workspace": id_text(&workspace),
            "id": id_text(&link_id),
            "revoked": true,
        }),
    ))
}
