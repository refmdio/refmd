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

/// Internal seam abstracting a guest share-link session so both CLI share
/// commands and the share-scoped MCP server can run against either a live
/// [`GuestLinkSession`] or an in-memory test adapter.
pub(crate) trait GuestSession {
    fn engine(&self) -> &GuestEngine;
    fn engine_mut(&mut self) -> &mut GuestEngine;
    fn sync_session(&mut self, timeout: Duration) -> Result<(), CliError>;
}

impl GuestSession for GuestLinkSession {
    fn engine(&self) -> &GuestEngine {
        GuestLinkSession::engine(self)
    }

    fn engine_mut(&mut self) -> &mut GuestEngine {
        GuestLinkSession::engine_mut(self)
    }

    fn sync_session(&mut self, timeout: Duration) -> Result<(), CliError> {
        block(GuestLinkSession::sync(self, timeout))
    }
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
    session: &mut dyn GuestSession,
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
    session.sync_session(timeout)?;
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
    session: &mut dyn GuestSession,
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
    session: &mut dyn GuestSession,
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
    session: &mut dyn GuestSession,
    timeout: Duration,
    item: &DocumentSummary,
    text: &str,
) -> Result<Report, CliError> {
    let changed = session
        .engine_mut()
        .set_document_text(item.resource, text, now())
        .map_err(|error| CliError::failure(error.to_string()))?;
    if changed {
        session.sync_session(timeout)?;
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
    session: &mut dyn GuestSession,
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
    session.sync_session(timeout)?;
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
    use refmd_engine::document::KIND_MARKDOWN;

    use super::*;
    use crate::commands::{links_create, mkdir, write};
    use crate::error::ErrorKind;
    use crate::path::{self, Segment};
    use crate::remote::Remote;
    use crate::testing::{LocalGuest, device};

    fn setup_shared_folder(level: &str) -> (crate::testing::Local, LocalGuest) {
        let mut owner = device();
        mkdir(&owner, "Notes/Shared", false).unwrap();
        write(&owner, "Notes/Shared/Alpha", "Hello Alpha", false).unwrap();
        write(&owner, "Notes/Shared/Beta", "Hello Beta", false).unwrap();
        owner.sync().unwrap();

        let created = links_create(
            &owner,
            "Notes/Shared",
            level,
            None,
            None,
            "https://refmd.example",
        )
        .unwrap();
        owner.sync().unwrap();
        let workspace =
            path::resolve_workspace(&owner.lock().unwrap(), &Segment::Title("Notes".into()))
                .unwrap();
        let link = path::parse_id(created.json["id"].as_str().unwrap()).unwrap();
        let guest = LocalGuest::join(&mut owner, workspace, link);
        (owner, guest)
    }

    fn setup_single_doc(level: &str) -> (crate::testing::Local, LocalGuest) {
        let mut owner = device();
        write(&owner, "Notes/Readme", "Initial body", false).unwrap();
        owner.sync().unwrap();

        let created = links_create(
            &owner,
            "Notes/Readme",
            level,
            None,
            None,
            "https://refmd.example",
        )
        .unwrap();
        owner.sync().unwrap();
        let workspace =
            path::resolve_workspace(&owner.lock().unwrap(), &Segment::Title("Notes".into()))
                .unwrap();
        let link = path::parse_id(created.json["id"].as_str().unwrap()).unwrap();
        let guest = LocalGuest::join(&mut owner, workspace, link);
        (owner, guest)
    }

    #[test]
    fn single_replacement_requires_unique_match() {
        let updated = apply_single_replacement("hello world", "world", "RefMD").unwrap();
        assert_eq!(updated, "hello RefMD");
        assert!(apply_single_replacement("a a", "a", "b").is_err());
        assert!(apply_single_replacement("hello", "missing", "x").is_err());
        assert!(apply_single_replacement("hello", "", "x").is_err());
    }

    #[test]
    fn parse_link_handles_plain_password_and_invalid_urls() {
        let (_owner, guest) = setup_single_doc("view");
        let parsed = parse_link(&guest.url, None).unwrap();
        assert_eq!(parsed.workspace, guest.engine().workspace());
        assert_eq!(parsed.link, guest.engine().link());

        let pw_url = parsed.to_password_url("s3cret").unwrap();
        // Missing or empty password fails with Usage.
        assert_eq!(
            parse_link(&pw_url, None).unwrap_err().kind,
            ErrorKind::Usage
        );
        assert_eq!(
            parse_link(&pw_url, Some("")).unwrap_err().kind,
            ErrorKind::Usage
        );
        // Wrong password fails with Failure.
        assert_eq!(
            parse_link(&pw_url, Some("wrong")).unwrap_err().kind,
            ErrorKind::Failure
        );
        // Correct password succeeds.
        let parsed_pw = parse_link(&pw_url, Some("s3cret")).unwrap();
        assert_eq!(parsed_pw.workspace, parsed.workspace);
        assert_eq!(parsed_pw.link, parsed.link);

        // Invalid URL fails with Usage.
        assert_eq!(
            parse_link("https://refmd.example/not-a-share-link", None)
                .unwrap_err()
                .kind,
            ErrorKind::Usage
        );
    }

    #[test]
    fn guest_edit_link_reads_edits_replaces_comments_and_sets_display_name() {
        let (_owner, mut guest) = setup_single_doc("edit");
        let timeout = Duration::from_secs(5);

        let info = info_report(guest.engine()).unwrap();
        assert_eq!(info.json["level"], "edit");
        assert_eq!(info.json["can_comment"], true);
        assert_eq!(info.json["can_edit"], true);
        assert!(info.text.contains("Level: edit"));
        assert!(info.text.contains("Readme"));

        // Single-doc link does not require explicit doc argument.
        let read = read_report(guest.engine(), None).unwrap();
        assert_eq!(read.text, "Initial body");

        // Display name sets once and skips redundant sync when unchanged.
        maybe_set_display_name(&mut guest, "Guest Agent", timeout).unwrap();
        maybe_set_display_name(&mut guest, "Guest Agent", timeout).unwrap();
        assert_eq!(
            guest.engine().display_name().unwrap().as_deref(),
            Some("Guest Agent")
        );

        // Edit via unique replacement.
        let edited = edit_report(&mut guest, timeout, None, "Initial", "Updated").unwrap();
        assert_eq!(edited.json["changed"], true);
        assert_eq!(
            read_report(guest.engine(), None).unwrap().text,
            "Updated body"
        );

        // Replace with identical text reports changed = false.
        let noop = replace_report(&mut guest, timeout, None, "Updated body").unwrap();
        assert_eq!(noop.json["changed"], false);
        assert!(noop.text.contains("No changes"));

        // Replace with new text.
        let replaced = replace_report(&mut guest, timeout, None, "Replaced all").unwrap();
        assert_eq!(replaced.json["changed"], true);
        assert_eq!(
            read_report(guest.engine(), None).unwrap().text,
            "Replaced all"
        );

        // Comments: empty -> post -> reply -> list.
        let empty_comments = comments_report(guest.engine(), None).unwrap();
        assert_eq!(empty_comments.text, "No comments.");
        let first = comment_report(&mut guest, timeout, None, "Hello thread", None).unwrap();
        let thread_id = first.json["thread"].as_str().unwrap().to_owned();
        let _reply =
            comment_report(&mut guest, timeout, None, "Follow-up", Some(&thread_id)).unwrap();
        let listed = comments_report(guest.engine(), None).unwrap();
        assert!(listed.text.contains("Hello thread"));
        assert!(listed.text.contains("Follow-up"));
        assert_eq!(listed.json["threads"].as_array().unwrap().len(), 1);
        assert_eq!(
            listed.json["threads"][0]["comments"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn view_and_comment_links_enforce_share_level_permissions() {
        let (_owner, mut view_guest) = setup_single_doc("view");
        let timeout = Duration::from_secs(5);
        assert_eq!(
            info_report(view_guest.engine()).unwrap().json["can_comment"],
            false
        );
        assert_eq!(
            info_report(view_guest.engine()).unwrap().json["can_edit"],
            false
        );
        assert!(
            edit_report(&mut view_guest, timeout, None, "Initial", "X")
                .unwrap_err()
                .message
                .contains("does not allow editing")
        );
        assert!(
            replace_report(&mut view_guest, timeout, None, "X")
                .unwrap_err()
                .message
                .contains("does not allow editing")
        );
        assert!(
            comment_report(&mut view_guest, timeout, None, "hi", None)
                .unwrap_err()
                .message
                .contains("does not allow commenting")
        );

        let (_owner2, mut comment_guest) = setup_single_doc("comment");
        assert!(comment_report(&mut comment_guest, timeout, None, "nice", None).is_ok());
        assert!(edit_report(&mut comment_guest, timeout, None, "Initial", "X").is_err());
    }

    #[test]
    fn resolve_document_handles_multi_doc_exact_case_insensitive_id_and_errors() {
        let (_owner, guest) = setup_shared_folder("view");
        // Omitting doc on multi-doc folder link fails with Usage listing options.
        let err = resolve_document(guest.engine(), None).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Usage);
        assert!(err.message.contains("multiple documents"));

        // Exact title match.
        let alpha = resolve_document(guest.engine(), Some("Alpha")).unwrap();
        assert_eq!(alpha.title, "Alpha");
        assert_eq!(alpha.kind, KIND_MARKDOWN);

        // Case-insensitive title match.
        let beta = resolve_document(guest.engine(), Some("beta")).unwrap();
        assert_eq!(beta.title, "Beta");

        // @id and bare id match.
        let alpha_id = encode_id(&alpha.resource);
        assert_eq!(
            resolve_document(guest.engine(), Some(&format!("@{alpha_id}")))
                .unwrap()
                .resource,
            alpha.resource
        );
        assert_eq!(
            resolve_document(guest.engine(), Some(&alpha_id))
                .unwrap()
                .resource,
            alpha.resource
        );

        // Unknown doc fails.
        assert!(resolve_document(guest.engine(), Some("Missing")).is_err());
    }
}
