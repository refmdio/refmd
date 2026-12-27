//! The engine worker as the guest of a share link: opening the link, its
//! own store and key apart from any account, and the document requests
//! answered from what the link shares.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use super::guest::{GuestSession, SharedGuest};
use super::messages::{
    Call, Document, Guest, Hit, Reply, ShareLevel, WorkerMessage, Workspace, decode_id, encode_id,
};
use super::session::{SessionEvent, now};
use super::worker::{engine_error, post};
use super::{http, keys, opfs, tabs};
use crate::guest::{GuestEngine, LinkSecret};
use crate::store::Store;
use crate::{Error, Id};

thread_local! {
    static GUEST: RefCell<Option<GuestSession>> = const { RefCell::new(None) };
}

/// Whether a share link is open in this worker.
pub fn active() -> bool {
    GUEST.with(|guest| guest.borrow().is_some())
}

/// Backoff delays (ms) when acquiring a guest share-link Web Lock so a
/// single-tab page reload waits out the previous page's closing worker.
const GUEST_LOCK_BACKOFF_MS: [u64; 5] = [20, 40, 80, 150, 250];

fn guest_lock_name(workspace: Id, link: Id) -> String {
    format!("refmd-guest-{}-{}", encode_id(&workspace), encode_id(&link))
}

fn guest_pool_directory(workspace: Id, link: Id) -> String {
    format!("refmd-guest-{}-{}", encode_id(&workspace), encode_id(&link))
}

struct GuestSetupGuard {
    lock_name: Option<String>,
}

impl GuestSetupGuard {
    fn new(lock_name: String) -> Self {
        Self {
            lock_name: Some(lock_name),
        }
    }

    fn disarm(&mut self) {
        self.lock_name = None;
    }
}

impl Drop for GuestSetupGuard {
    fn drop(&mut self) {
        if let Some(lock_name) = self.lock_name.take() {
            opfs::pause();
            tabs::release_named(&lock_name);
        }
    }
}
/// The database file of a link's guest.
fn database(workspace: Id, link: Id) -> String {
    format!("/guest-{}-{}.db", encode_id(&workspace), encode_id(&link))
}

/// The name of the database key of a link's guest.
fn key_name(workspace: Id, link: Id) -> String {
    format!("guest.{}.{}", encode_id(&workspace), encode_id(&link))
}

fn with_guest<T>(body: impl FnOnce(&mut GuestEngine) -> Result<T, Error>) -> Result<T, String> {
    GUEST.with(|guest| {
        let guest = guest.borrow();
        let guest = guest.as_ref().ok_or("no link is open")?;
        let result = body(&mut guest.engine().borrow_mut()).map_err(engine_error);
        Ok::<_, String>(result)
    })?
}

fn with_presence(body: impl FnOnce(&super::presence::WebPresence, Id)) -> Result<Reply, String> {
    GUEST.with(|guest| {
        let guest = guest.borrow();
        let guest = guest.as_ref().ok_or("no link is open")?;
        let workspace = guest.engine().borrow().workspace();
        body(guest.presence(), workspace);
        Ok(Reply::Done)
    })
}

fn changed() {
    GUEST.with(|guest| {
        if let Some(guest) = guest.borrow().as_ref() {
            guest.changed();
        }
    });
}

fn level(level: crate::ShareLevel) -> ShareLevel {
    match level {
        crate::ShareLevel::View => ShareLevel::View,
        crate::ShareLevel::Comment => ShareLevel::Comment,
        crate::ShareLevel::Edit => ShareLevel::Edit,
    }
}

fn id(text: &str) -> Result<Id, String> {
    decode_id(text).ok_or_else(|| "invalid identifier".to_owned())
}

/// The state of the open link.
fn info() -> Result<Reply, String> {
    with_guest(|guest| {
        let names = guest
            .guest_names()?
            .into_iter()
            .filter(|(certificate, _)| *certificate != guest.certificate_hash())
            .map(|(_, name)| name)
            .collect();
        Ok(Reply::Guest {
            guest: Guest {
                workspace: encode_id(&guest.workspace()),
                link: encode_id(&guest.link()),
                resource: guest.shared_resource().as_ref().map(encode_id),
                level: level(guest.level()),
                display_name: guest.display_name()?,
                names,
                revoked: guest.revoked(),
                can_comment: guest.can_comment(),
            },
        })
    })
}

/// Opens the share link of `url` as its guest: registers it the first time,
/// in a store of its own, and starts its session.
async fn open_link(url: &str) -> Result<Reply, String> {
    // The page drops the secret from its address after reading it, so a
    // reloaded page names only the link, which this browser holds already.
    let link = LinkSecret::from_url(url);
    let (workspace, link_id) = match &link {
        Some(link) => (link.workspace, link.link),
        None => link_path(url).ok_or("This isn't a share link.")?,
    };
    if let Some(open) = GUEST.with(|guest| {
        guest.borrow().as_ref().map(|guest| {
            let engine = guest.engine().borrow();
            (engine.workspace(), engine.link())
        })
    }) {
        if open == (workspace, link_id) {
            return info();
        }
        stop();
    }
    let lock_name = guest_lock_name(workspace, link_id);
    let mut acquired = tabs::acquire_named(&lock_name, false).await?;
    if !acquired {
        for delay_ms in GUEST_LOCK_BACKOFF_MS {
            gloo_timers::future::sleep(std::time::Duration::from_millis(delay_ms)).await;
            if tabs::acquire_named(&lock_name, false).await? {
                acquired = true;
                break;
            }
        }
    }
    if !acquired {
        return Err("This link is open in another tab.".into());
    }
    let mut setup_guard = GuestSetupGuard::new(lock_name);
    opfs::install_in(&guest_pool_directory(workspace, link_id)).await?;
    let path = database(workspace, link_id);
    let name = key_name(workspace, link_id);
    let existing = match keys::load(&name).await.map_err(|error| error.to_string())? {
        Some(key) if opfs::exists(&path) => Some(key),
        _ => None,
    };
    let engine = match existing {
        Some(key) => GuestEngine::open(
            Store::open(&PathBuf::from(&path), &key).map_err(|error| error.to_string())?,
        )
        .map_err(engine_error)?,
        None => {
            let link = link
                .ok_or("This link is missing its last part. Open the whole link you were given.")?;
            let access_token = link.access_token().map_err(engine_error)?;
            let info = http::link_info(link.workspace, link.link, &access_token).await?;
            let key = keys::load_or_create(&name)
                .await
                .map_err(|error| error.to_string())?;
            opfs::reserve(2).await?;
            let store =
                Store::open(&PathBuf::from(&path), &key).map_err(|error| error.to_string())?;
            GuestEngine::create(store, &link, info.level, info.expires).map_err(engine_error)?
        }
    };
    let engine: SharedGuest = Rc::new(RefCell::new(engine));
    if engine.borrow().token().map_err(engine_error)?.is_none() {
        super::guest::register(&engine).await?;
    }
    let session = GuestSession::start(
        engine,
        Rc::new(|event| {
            post(&match event {
                SessionEvent::Status(status) => WorkerMessage::Status { status },
                SessionEvent::Changed(changes) => super::messages::changed(&changes),
                SessionEvent::Rejected(reason) => WorkerMessage::Rejected { reason },
                SessionEvent::Warning(message) => WorkerMessage::Warning { message },
                SessionEvent::Presence(event) => super::presence::message(event),
                _ => return,
            });
        }),
    );
    GUEST.with(|slot| *slot.borrow_mut() = Some(session));
    setup_guard.disarm();
    info()
}

/// The workspace and link of a share link URL's path, without its secret.
fn link_path(url: &str) -> Option<(Id, Id)> {
    let path = url.split('#').next()?;
    let rest = &path[path.find("/s/")? + 3..];
    let (workspace, link) = rest.trim_end_matches('/').split_once('/')?;
    Some((decode_id(workspace)?, decode_id(link)?))
}

/// Stops the open link's session, closes its SQLite store and OPFS pool,
/// and releases its guest lock.
pub fn stop() {
    let lock_name = GUEST.with(|guest| {
        guest.borrow_mut().take().map(|session| {
            let ids = if let Ok(mut engine) = session.engine().try_borrow_mut() {
                let name = guest_lock_name(engine.workspace(), engine.link());
                engine.store_mut().close_for_shutdown();
                Some(name)
            } else {
                None
            };
            session.stop();
            ids
        })
    });
    if let Some(lock_name) = lock_name {
        opfs::pause();
        match lock_name {
            Some(lock_name) => tabs::release_named(&lock_name),
            None => tabs::release(),
        }
    }
}

fn document(summary: crate::DocumentSummary) -> Document {
    Document {
        id: encode_id(&summary.resource),
        title: summary.title,
        kind: summary.kind,
        parent: summary.parent.as_ref().map(encode_id),
        trashed: summary.trashed,
    }
}

/// Whether the guest answers `call`: the link requests always, and the
/// document requests while a link is open.
pub fn handles(call: &Call) -> bool {
    match call {
        Call::OpenLink { .. }
        | Call::UnlockLink { .. }
        | Call::GuestInfo
        | Call::SetDisplayName { .. }
        | Call::GuestComments { .. }
        | Call::GuestComment { .. }
        | Call::GuestEditComment { .. }
        | Call::GuestDeleteComment { .. }
        | Call::GuestResolveThread { .. } => true,
        Call::Workspaces
        | Call::Documents { .. }
        | Call::DocumentText { .. }
        | Call::SetText { .. }
        | Call::Rename { .. }
        | Call::Attach { .. }
        | Call::DocumentAttachments { .. }
        | Call::Attachment { .. }
        | Call::AttachmentStatus { .. }
        | Call::Search { .. }
        | Call::Setting { .. }
        | Call::SetSetting { .. }
        | Call::OpenPresence { .. }
        | Call::SendPresence { .. }
        | Call::SendViewPresence { .. }
        | Call::ClosePresence { .. } => active(),
        _ => false,
    }
}

/// Answers a request as the guest of the open link.
pub async fn answer(call: Call) -> Result<Reply, String> {
    match call {
        Call::OpenLink { url } => open_link(&url).await,
        Call::UnlockLink { url, password } => {
            refmd_protocol::keys::ShareLinkUrl::parse_with_password(&url, &password)
                .map(|parsed| Reply::Url {
                    url: Some((*parsed.to_url()).clone()),
                })
                .map_err(|_| "wrong password".into())
        }
        Call::GuestInfo => info(),
        Call::SetDisplayName { name } => {
            let name = name.trim().to_owned();
            if name.is_empty() {
                return Err("Enter a name.".into());
            }
            let result = with_guest(|guest| guest.set_display_name(&name, now()));
            changed();
            result.map(|()| Reply::Done)
        }
        Call::GuestComments { resource } => {
            let resource = id(&resource)?;
            with_guest(|guest| {
                let threads = guest
                    .comments(resource)?
                    .into_iter()
                    .map(|thread| super::messages::GuestThread {
                        id: encode_id(&thread.thread),
                        resolved: thread.resolved,
                        range: thread
                            .range
                            .map(|range| range.start as u64..range.end as u64),
                        comments: thread
                            .comments
                            .into_iter()
                            .map(|comment| super::messages::GuestComment {
                                id: encode_id(&comment.comment),
                                guest_name: comment.guest_name,
                                member: comment.member,
                                text: comment.text,
                                created: comment.created,
                                edited: comment.edited,
                                deleted: comment.deleted,
                                mine: comment.mine,
                                pending: comment.pending,
                            })
                            .collect(),
                    })
                    .collect();
                Ok(Reply::Comments { threads })
            })
        }
        Call::GuestComment {
            resource,
            thread,
            range,
            text,
        } => {
            let resource = id(&resource)?;
            let thread = thread.as_deref().map(id).transpose()?;
            let range = range.map(|range| range.start as usize..range.end as usize);
            let result =
                with_guest(|guest| guest.post_comment(resource, thread, range, &text, now()));
            changed();
            result.map(|comment| Reply::Created {
                id: encode_id(&comment),
            })
        }
        Call::GuestEditComment {
            resource,
            comment,
            text,
        } => {
            let (resource, comment) = (id(&resource)?, id(&comment)?);
            let result = with_guest(|guest| guest.edit_comment(resource, comment, &text, now()));
            changed();
            result.map(|()| Reply::Done)
        }
        Call::GuestDeleteComment { resource, comment } => {
            let (resource, comment) = (id(&resource)?, id(&comment)?);
            let result = with_guest(|guest| guest.delete_comment(resource, comment, now()));
            changed();
            result.map(|()| Reply::Done)
        }
        Call::GuestResolveThread {
            resource,
            thread,
            resolved,
        } => {
            let (resource, thread) = (id(&resource)?, id(&thread)?);
            let result =
                with_guest(|guest| guest.resolve_thread(resource, thread, resolved, now()));
            changed();
            result.map(|()| Reply::Done)
        }
        Call::Workspaces => with_guest(|guest| {
            Ok(Reply::Workspaces {
                workspaces: vec![Workspace {
                    id: encode_id(&guest.workspace()),
                    name: None,
                    pending: false,
                    can_edit: guest.level() == refmd_protocol::authorization::ShareLevel::Edit,
                    personal: false,
                    permissions: if guest.level() == refmd_protocol::authorization::ShareLevel::Edit
                    {
                        refmd_model::Permission::Edit.bit()
                    } else {
                        0
                    },
                    owned_by_other: true,
                    owner_name: None,
                }],
            })
        }),
        Call::Documents { .. } => with_guest(|guest| {
            Ok(Reply::Documents {
                documents: guest.documents()?.into_iter().map(document).collect(),
            })
        }),
        Call::DocumentText { resource, .. } => {
            let resource = id(&resource)?;
            with_guest(|guest| {
                Ok(Reply::Text {
                    text: guest.document_text(resource)?,
                    pending: false,
                })
            })
        }
        Call::SetText { resource, text, .. } => {
            let resource = id(&resource)?;
            let changed_text = with_guest(|guest| guest.set_document_text(resource, &text, now()))?;
            if changed_text {
                changed();
            }
            Ok(Reply::Done)
        }
        Call::Rename {
            resource, title, ..
        } => {
            let resource = id(&resource)?;
            let result = with_guest(|guest| guest.rename_document(resource, &title, now()));
            changed();
            result.map(|()| Reply::Done)
        }
        Call::Attach {
            resource,
            name,
            data,
            ..
        } => {
            let resource = id(&resource)?;
            let data = super::messages::decode_bytes(&data).ok_or("invalid attachment data")?;
            let (attachment, path) =
                with_guest(|guest| guest.add_named_attachment(resource, &name, &data, now()))?;
            changed();
            Ok(Reply::Attached {
                id: encode_id(&attachment),
                path,
            })
        }
        Call::DocumentAttachments { resource, .. } => {
            let resource = id(&resource)?;
            let entries = with_guest(|guest| {
                Ok(guest
                    .document_attachments(resource)?
                    .into_iter()
                    .map(|(path, attachment)| (path, encode_id(&attachment)))
                    .collect())
            })?;
            Ok(Reply::DocumentAttachments { entries })
        }
        Call::AttachmentStatus { attachment, .. } => {
            let attachment = id(&attachment)?;
            let status = with_guest(|guest| guest.attachment_status(attachment))?;
            Ok(Reply::AttachmentStatus {
                status: status.map(|status| super::messages::AttachmentStatus {
                    chunks: status.chunks,
                    held: status.held,
                    size: status.size,
                }),
            })
        }
        Call::Attachment { attachment, .. } => {
            let attachment = id(&attachment)?;
            guest_attachment_data(attachment).await
        }
        Call::Search { query } => with_guest(|guest| {
            let hits = guest
                .search(&query)?
                .into_iter()
                .map(|hit| Hit {
                    workspace: encode_id(&hit.workspace),
                    resource: encode_id(&hit.resource),
                    title: hit.title,
                    snippet: hit.snippet,
                    line: hit.line,
                })
                .collect();
            let unindexed = guest.index_pending_count()?;
            Ok(Reply::Hits { hits, unindexed })
        }),
        // A guest's interface keeps its settings for the page only.
        Call::Setting { .. } => Ok(Reply::Setting { value: None }),
        Call::SetSetting { .. } => Ok(Reply::Done),
        Call::OpenPresence { resource, .. } => {
            let resource = id(&resource)?;
            with_presence(|presence, workspace| presence.open(workspace, resource))
        }
        Call::SendPresence {
            resource,
            anchor,
            head,
            ..
        } => {
            let resource = id(&resource)?;
            with_presence(|presence, workspace| {
                presence.update(workspace, resource, anchor as usize, head as usize)
            })
        }
        Call::SendViewPresence {
            resource,
            plugin,
            view,
            state,
            ..
        } => {
            let resource = id(&resource)?;
            with_presence(|presence, workspace| {
                presence.send_view_presence(workspace, resource, plugin, view, state)
            })
        }
        Call::ClosePresence { resource, .. } => {
            let resource = id(&resource)?;
            with_presence(|presence, workspace| presence.close(workspace, resource))
        }
        _ => Err("A guest of a link can't do this.".into()),
    }
}

/// Synchronously stops any open guest session and closes its OPFS database
/// connection so `opfs::pause()` can release all access handles immediately.
pub(super) fn shutdown() {
    GUEST.with(|guest| {
        if let Some(session) = guest.borrow_mut().take() {
            if let Ok(mut engine) = session.engine().try_borrow_mut() {
                engine.store_mut().close_for_shutdown();
            }
            session.stop();
        }
    });
}

async fn guest_attachment_data(attachment: Id) -> Result<Reply, String> {
    let (workspace, missing, token) = with_guest(|guest| {
        Ok((
            guest.workspace(),
            guest.missing_chunks(attachment)?,
            guest.token()?,
        ))
    })?;
    if !missing.is_empty()
        && let Some(token) = token
    {
        for index in missing {
            let bytes = http::download_guest_chunk(&token, workspace, attachment, index)
                .await
                .map_err(|error| error.to_string())?;
            with_guest(|guest| guest.store_downloaded_chunk(attachment, index, &bytes, now()))?;
        }
    }
    let data = with_guest(|guest| {
        let data = guest.attachment_data(attachment)?;
        if data.is_some() {
            guest.touch_attachment(attachment, now())?;
        }
        Ok(data)
    })?;
    Ok(Reply::Attachment {
        data: data.map(|bytes| super::messages::encode_bytes(&bytes)),
    })
}
