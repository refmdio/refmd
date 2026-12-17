//! `refmd share`: read, edit, comment on, or serve via MCP the documents of a
//! share link as a guest, decrypting and signing locally in an isolated store.

use std::io::{self, Read};
use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Subcommand};
use refmd_engine::DocumentSummary;
use refmd_engine::document::KIND_FOLDER;
use refmd_engine::guest::GuestEngine;
use refmd_engine::keystore::{KeyStorage, load_or_create};
use refmd_engine::session::auth::encode_id;
use refmd_engine::session::guest::GuestLinkSession;
use refmd_engine::session::run_blocking;
use refmd_protocol::authorization::ShareLevel;
use refmd_protocol::keys::ShareLinkUrl;
use serde_json::json;

use crate::commands::{Report, now};
use crate::error::CliError;

#[derive(Args)]
pub struct ShareArgs {
    /// The share link URL (`https://host/s/<workspace>/<link>#<secret>`).
    #[arg(long, global = true, env = "REFMD_SHARE_LINK")]
    pub link: Option<String>,

    /// Password for a password-protected share link (`#p....`).
    #[arg(long, global = true, env = "REFMD_SHARE_PASSWORD")]
    pub password: Option<String>,

    /// Guest display name recorded with edits or comments (e.g. "AI Agent").
    #[arg(long, global = true, env = "REFMD_SHARE_NAME")]
    pub name: Option<String>,

    #[command(subcommand)]
    pub command: ShareCommand,
}

#[derive(Subcommand)]
pub enum ShareCommand {
    /// Shows the link's permission level, shared documents, and folders.
    Info,
    /// Prints a shared document's Markdown text.
    Read {
        /// Document title, path, or `@id` (optional for single-document links).
        doc: Option<String>,
    },
    /// Edits a shared document (requires an edit-level share link).
    Edit {
        /// Document title, path, or `@id` (optional for single-document links).
        doc: Option<String>,
        /// Exact text to replace (must occur once in the document).
        #[arg(long, requires = "new")]
        old: Option<String>,
        /// Replacement text for `--old`.
        #[arg(long, requires = "old")]
        new: Option<String>,
        /// Replaces the whole document with this text.
        #[arg(long, conflicts_with_all = ["old", "new", "replace_stdin"])]
        replace: Option<String>,
        /// Replaces the whole document with text read from standard input.
        #[arg(long, conflicts_with_all = ["old", "new", "replace"])]
        replace_stdin: bool,
    },
    /// Lists comment threads on a shared document.
    Comments {
        /// Document title, path, or `@id` (optional for single-document links).
        doc: Option<String>,
    },
    /// Posts a new comment or replies to a thread (requires comment or edit level).
    Comment {
        /// Comment text.
        text: String,
        /// Document title, path, or `@id` (optional for single-document links).
        #[arg(long)]
        doc: Option<String>,
        /// Thread identifier to reply to; omit to start a new thread.
        #[arg(long)]
        thread: Option<String>,
    },
    /// Serves this share link's documents over Model Context Protocol (stdio,
    /// or Streamable HTTP with `--http`).
    Mcp {
        #[command(flatten)]
        http: crate::mcp::http::HttpTransportArgs,
    },
}

pub fn run(
    args: ShareArgs,
    guest_root: PathBuf,
    keys: &dyn KeyStorage,
    timeout: Duration,
) -> Result<Report, CliError> {
    let raw_link = args
        .link
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            CliError::usage("give the share link with --link <URL> or REFMD_SHARE_LINK")
        })?;
    let parsed = parse_link(raw_link, args.password.as_deref())?;
    let mut session = open_and_sync(&guest_root, keys, &parsed, timeout)?;
    if let Some(name) = args
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        maybe_set_display_name(&mut session, name, timeout)?;
    }

    match args.command {
        ShareCommand::Info => info_report(session.engine()),
        ShareCommand::Read { doc } => read_report(session.engine(), doc.as_deref()),
        ShareCommand::Edit {
            doc,
            old,
            new,
            replace,
            replace_stdin,
        } => {
            if let (Some(old), Some(new)) = (old, new) {
                edit_report(&mut session, timeout, doc.as_deref(), &old, &new)
            } else if let Some(text) = replace {
                replace_report(&mut session, timeout, doc.as_deref(), &text)
            } else if replace_stdin {
                let mut text = String::new();
                io::stdin().read_to_string(&mut text)?;
                replace_report(&mut session, timeout, doc.as_deref(), &text)
            } else {
                Err(CliError::usage(
                    "give --old and --new, --replace <TEXT>, or --replace-stdin",
                ))
            }
        }
        ShareCommand::Comments { doc } => comments_report(session.engine(), doc.as_deref()),
        ShareCommand::Comment { text, doc, thread } => comment_report(
            &mut session,
            timeout,
            doc.as_deref(),
            &text,
            thread.as_deref(),
        ),
        ShareCommand::Mcp { http } => {
            if let Some(http_config) = http.into_config("guest share link".to_owned()) {
                crate::mcp::http::serve_share(&mut session, timeout, &http_config)?;
            } else {
                crate::mcp::share::serve(&mut session, timeout)?;
            }
            Ok(Report {
                silent: true,
                ..Report::default()
            })
        }
    }
}

fn parse_link(raw: &str, password: Option<&str>) -> Result<ShareLinkUrl, CliError> {
    if ShareLinkUrl::is_password_protected(raw) {
        let password = password.filter(|pw| !pw.is_empty()).ok_or_else(|| {
            CliError::usage(
                "this share link is password-protected; pass --password or REFMD_SHARE_PASSWORD",
            )
        })?;
        ShareLinkUrl::parse_with_password(raw, password)
            .map_err(|_| CliError::failure("wrong password or invalid share link"))
    } else {
        ShareLinkUrl::parse(raw).map_err(|_| CliError::usage("invalid share link URL"))
    }
}

pub(crate) fn block<T>(
    future: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, CliError> {
    run_blocking(future)
        .map_err(|error| CliError::failure(error.to_string()))?
        .map_err(CliError::failure)
}

fn open_and_sync(
    guest_root: &std::path::Path,
    keys: &dyn KeyStorage,
    url: &ShareLinkUrl,
    timeout: Duration,
) -> Result<GuestLinkSession, CliError> {
    std::fs::create_dir_all(guest_root)?;
    let link_id = encode_id(&url.link);
    let db_path = guest_root.join(format!("{link_id}.sqlite"));
    let key_name = format!("guest.{link_id}");
    let db_key = load_or_create(keys, &key_name)
        .map_err(|error| CliError::failure(format!("database key: {error}")))?;
    let mut session = block(GuestLinkSession::open_path(&db_path, &db_key, url))?;
    block(session.sync(timeout))?;
    Ok(session)
}

fn maybe_set_display_name(
    session: &mut GuestLinkSession,
    name: &str,
    timeout: Duration,
) -> Result<(), CliError> {
    let current = session
        .engine()
        .display_name()
        .map_err(|error| CliError::failure(error.to_string()))?;
    if current.as_deref() == Some(name) {
        return Ok(());
    }
    session
        .engine_mut()
        .set_display_name(name, now())
        .map_err(|error| CliError::failure(error.to_string()))?;
    block(session.sync(timeout))?;
    Ok(())
}

pub(crate) fn info_report(engine: &GuestEngine) -> Result<Report, CliError> {
    let items = engine
        .documents()
        .map_err(|error| CliError::failure(error.to_string()))?;
    let docs: Vec<&DocumentSummary> = items
        .iter()
        .filter(|item| item.trashed.is_none() && item.kind != KIND_FOLDER)
        .collect();
    let folders: Vec<&DocumentSummary> = items
        .iter()
        .filter(|item| item.trashed.is_none() && item.kind == KIND_FOLDER)
        .collect();
    let level = crate::mcp::items::level_name(engine.level());
    let mut lines = vec![format!("Level: {level}")];
    for doc in &docs {
        lines.push(format!("  {}  @{}", doc.title, encode_id(&doc.resource)));
    }
    let json = json!({
        "workspace": encode_id(&engine.workspace()),
        "link": encode_id(&engine.link()),
        "level": level,
        "can_comment": engine.can_comment(),
        "can_edit": engine.level() == ShareLevel::Edit,
        "documents": docs.iter().map(|doc| json!({
            "id": encode_id(&doc.resource),
            "title": doc.title,
            "kind": doc.kind,
        })).collect::<Vec<_>>(),
        "folders": folders.iter().map(|folder| json!({
            "id": encode_id(&folder.resource),
            "title": folder.title,
        })).collect::<Vec<_>>(),
    });
    Ok(Report {
        text: lines.join("\n"),
        json,
        ..Report::default()
    })
}

pub(crate) fn read_report(engine: &GuestEngine, doc: Option<&str>) -> Result<Report, CliError> {
    let item = resolve_document(engine, doc)?;
    let text = engine
        .document_text(item.resource)
        .map_err(|error| CliError::failure(error.to_string()))?;
    Ok(Report {
        text: text.clone(),
        json: json!({
            "id": encode_id(&item.resource),
            "title": item.title,
            "text": text,
        }),
        ..Report::default()
    })
}

pub(crate) fn comments_report(engine: &GuestEngine, doc: Option<&str>) -> Result<Report, CliError> {
    let item = resolve_document(engine, doc)?;
    let threads = engine
        .comments(item.resource)
        .map_err(|error| CliError::failure(error.to_string()))?;
    let mut lines = Vec::new();
    let mut json_threads = Vec::new();
    for thread in &threads {
        let status = if thread.resolved { "resolved" } else { "open" };
        lines.push(format!("Thread @{} ({status}):", encode_id(&thread.thread)));
        let mut json_comments = Vec::new();
        for comment in &thread.comments {
            let author = comment.guest_name.as_deref().unwrap_or(if comment.mine {
                "you"
            } else {
                "member"
            });
            lines.push(format!("  [{author}] {}", comment.text));
            json_comments.push(json!({
                "id": encode_id(&comment.comment),
                "author": author,
                "mine": comment.mine,
                "text": comment.text,
                "created": comment.created,
            }));
        }
        json_threads.push(json!({
            "thread": encode_id(&thread.thread),
            "resolved": thread.resolved,
            "comments": json_comments,
        }));
    }
    Ok(Report {
        text: if lines.is_empty() {
            "No comments.".to_owned()
        } else {
            lines.join("\n")
        },
        json: json!({
            "document_id": encode_id(&item.resource),
            "title": item.title,
            "threads": json_threads,
        }),
        ..Report::default()
    })
}

pub(crate) fn edit_report(
    session: &mut GuestLinkSession,
    timeout: Duration,
    doc: Option<&str>,
    old: &str,
    new: &str,
) -> Result<Report, CliError> {
    if session.engine().level() != ShareLevel::Edit {
        return Err(CliError::failure("this share link does not allow editing"));
    }
    let item = resolve_document(session.engine(), doc)?;
    let current = session
        .engine()
        .document_text(item.resource)
        .map_err(|error| CliError::failure(error.to_string()))?;
    let next_text = apply_single_replacement(&current, old, new)?;
    write_document_text(session, timeout, &item, &next_text)
}

pub(crate) fn replace_report(
    session: &mut GuestLinkSession,
    timeout: Duration,
    doc: Option<&str>,
    text: &str,
) -> Result<Report, CliError> {
    if session.engine().level() != ShareLevel::Edit {
        return Err(CliError::failure("this share link does not allow editing"));
    }
    let item = resolve_document(session.engine(), doc)?;
    write_document_text(session, timeout, &item, text)
}

fn write_document_text(
    session: &mut GuestLinkSession,
    timeout: Duration,
    item: &DocumentSummary,
    text: &str,
) -> Result<Report, CliError> {
    let changed = session
        .engine_mut()
        .set_document_text(item.resource, text, now())
        .map_err(|error| CliError::failure(error.to_string()))?;
    if changed {
        block(session.sync(timeout))?;
    }
    Ok(Report {
        text: if changed {
            format!("Updated {}", item.title)
        } else {
            format!("No changes to {}", item.title)
        },
        json: json!({
            "id": encode_id(&item.resource),
            "title": item.title,
            "changed": changed,
        }),
        ..Report::default()
    })
}

pub(crate) fn comment_report(
    session: &mut GuestLinkSession,
    timeout: Duration,
    doc: Option<&str>,
    text: &str,
    thread: Option<&str>,
) -> Result<Report, CliError> {
    if !session.engine().can_comment() {
        return Err(CliError::failure(
            "this share link does not allow commenting",
        ));
    }
    let item = resolve_document(session.engine(), doc)?;
    let thread_id = match thread {
        Some(raw) => Some(crate::path::parse_id(raw)?),
        None => None,
    };
    let comment_id = session
        .engine_mut()
        .post_comment(item.resource, thread_id, None, text, now())
        .map_err(|error| CliError::failure(error.to_string()))?;
    let resolved_thread = thread_id.unwrap_or(comment_id);
    block(session.sync(timeout))?;
    Ok(Report {
        text: format!(
            "Posted comment {} on thread {}",
            encode_id(&comment_id),
            encode_id(&resolved_thread)
        ),
        json: json!({
            "document_id": encode_id(&item.resource),
            "thread": encode_id(&resolved_thread),
            "comment": encode_id(&comment_id),
        }),
        ..Report::default()
    })
}

pub(crate) fn resolve_document(
    engine: &GuestEngine,
    query: Option<&str>,
) -> Result<DocumentSummary, CliError> {
    let docs: Vec<DocumentSummary> = engine
        .documents()
        .map_err(|error| CliError::failure(error.to_string()))?
        .into_iter()
        .filter(|item| item.trashed.is_none() && item.kind != KIND_FOLDER)
        .collect();
    if docs.is_empty() {
        return Err(CliError::failure(
            "no documents are available through this share link",
        ));
    }
    let Some(query) = query.map(str::trim).filter(|q| !q.is_empty()) else {
        if docs.len() == 1 {
            return Ok(docs.into_iter().next().expect("checked length 1"));
        }
        let listing = docs
            .iter()
            .map(|doc| format!("{} (@{})", doc.title, encode_id(&doc.resource)))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(CliError::usage(format!(
            "multiple documents are shared; specify one of: {listing}"
        )));
    };
    let bare_id = query.strip_prefix('@').unwrap_or(query);
    if let Some(found) = docs.iter().find(|doc| encode_id(&doc.resource) == bare_id) {
        return Ok(found.clone());
    }
    if let Some(found) = docs.iter().find(|doc| doc.title == query) {
        return Ok(found.clone());
    }
    let lower = query.to_lowercase();
    let matches: Vec<&DocumentSummary> = docs
        .iter()
        .filter(|doc| doc.title.to_lowercase() == lower)
        .collect();
    if matches.len() == 1 {
        return Ok(matches[0].clone());
    }
    Err(CliError::failure(format!(
        "no shared document matched `{query}`"
    )))
}

pub(crate) fn apply_single_replacement(
    current: &str,
    old: &str,
    new: &str,
) -> Result<String, CliError> {
    if old.is_empty() {
        return Err(CliError::usage("`--old` must not be empty"));
    }
    let count = current.matches(old).count();
    match count {
        0 => Err(CliError::failure(
            "`--old` text was not found in the document",
        )),
        1 => Ok(current.replacen(old, new, 1)),
        n => Err(CliError::failure(format!(
            "`--old` text matched {n} places; include more surrounding context so it matches once"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_replacement_requires_unique_match() {
        let updated = apply_single_replacement("hello world", "world", "RefMD").unwrap();
        assert_eq!(updated, "hello RefMD");
        assert!(apply_single_replacement("a a", "a", "b").is_err());
        assert!(apply_single_replacement("hello", "missing", "x").is_err());
        assert!(apply_single_replacement("hello", "", "x").is_err());
    }
}
