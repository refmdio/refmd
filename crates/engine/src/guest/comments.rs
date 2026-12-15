//! Comment threads and mutations for a share-link guest.

use super::*;

/// A comment as a guest sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestComment {
    pub comment: Id,
    /// The guest's display name for another guest, `None` for a member,
    /// whose name guests do not see.
    pub guest_name: Option<String>,
    /// Whether the author is a member of the workspace.
    pub member: bool,
    pub text: String,
    /// When it was written, by its author's clock, and last edited.
    pub created: Timestamp,
    pub edited: Option<Timestamp>,
    pub deleted: bool,
    /// Whether this guest wrote it.
    pub mine: bool,
    /// Not yet stored by the server.
    pub pending: bool,
}

/// A thread of comments as a guest sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestThread {
    pub thread: Id,
    pub comments: Vec<GuestComment>,
    pub resolved: bool,
    /// The characters of the document the thread comments on now: empty
    /// where all of them were deleted, and `None` for a thread on the whole
    /// document.
    pub range: Option<std::ops::Range<usize>>,
}

impl GuestEngine {
    /// Whether the link lets this guest comment.
    pub fn can_comment(&self) -> bool {
        self.anchored && !self.revoked() && self.level() != ShareLevel::View
    }

    /// The comment threads of a shared document, in the order they started.
    pub fn comments(&self, resource: Id) -> Result<Vec<GuestThread>, Error> {
        use crate::comments::AnyCommentEvent;
        use refmd_protocol::acceptance::Principal;
        use refmd_protocol::content::open_comment_event;
        use refmd_protocol::federation::open_comment_event_v2;
        if !self.anchored {
            return Ok(Vec::new());
        }
        let view = self.view.as_ref().ok_or(Error::NoWorkspace)?;
        let legacy_context = view
            .frozen_legacy_v1()
            .map(|legacy| Context::new(legacy.log(), legacy.directory()));
        let connection = self.store.connection();
        let text = document::load(connection, self.workspace, resource, &self.certificate_hash)?;
        let mut events: Vec<(AnyCommentEvent, bool)> = Vec::new();
        let (kind, id) = Scope::Workspace(self.workspace).key();
        let mut statement = connection.prepare(
            "SELECT object FROM objects
             WHERE scope_kind = ?1 AND scope_id = ?2 AND status = ?3
               AND object_type IN (?4, ?5)
             ORDER BY position, part",
        )?;
        let rows = statement.query_map(
            params![
                kind,
                id.to_vec(),
                Status::Accepted as i64,
                ObjectType::CommentEvent.value() as i64,
                ObjectType::CommentEventV2.value() as i64,
            ],
            |row| row.get::<_, Vec<u8>>(0),
        )?;
        for row in rows {
            let Ok(object) = decode::<Object>(&row?) else {
                continue;
            };
            match object.parse() {
                Ok(AnyObject::CommentEvent(event)) if event.tbs.header.resource == resource => {
                    events.push((AnyCommentEvent::V1(event), false));
                }
                Ok(AnyObject::CommentEventV2(event)) if event.tbs.header.resource == resource => {
                    events.push((AnyCommentEvent::V2(event), false));
                }
                _ => {}
            }
        }
        crate::comments::append_pending_comment_events(
            connection,
            self.workspace,
            resource,
            &mut events,
        )?;
        let names = self.guest_names()?;
        let own_key = SignaturePublicKey(self.signing.verifying_key());
        let folded = crate::comments::fold_comment_events(&text, events, |event| match event {
            AnyCommentEvent::V1(event) => {
                let header = &event.tbs.header;
                let Some(key) = document::resource_key(
                    connection,
                    self.workspace,
                    resource,
                    header.key_version,
                )?
                else {
                    return Ok(None);
                };
                let mine = header.signer.certificate == self.certificate_hash;
                let (signing_key, member, guest_name) = if mine {
                    (own_key.clone(), false, self.display_name()?)
                } else {
                    let Some(context) = legacy_context.as_ref() else {
                        return Ok(None);
                    };
                    match context.signer(&header.signer) {
                        Ok(signer) => match signer.principal {
                            Principal::Account(_) => (signer.signing_key.clone(), true, None),
                            Principal::Guest { certificate, .. } => (
                                signer.signing_key.clone(),
                                false,
                                names.get(&certificate).cloned(),
                            ),
                        },
                        Err(_) => return Ok(None),
                    }
                };
                Ok(open_comment_event(event, &signing_key, &key)
                    .ok()
                    .map(|body| (body, (mine, member, guest_name))))
            }
            AnyCommentEvent::V2(event) => {
                let header = &event.tbs.header;
                let Some(key) = crate::federation::load_resource_key_v2_in(
                    connection,
                    self.workspace,
                    resource,
                    header.resource_key_id,
                )?
                else {
                    return Ok(None);
                };
                let mine = header.signer.certificate == self.certificate_hash;
                let (signing_key, member, guest_name) = if mine {
                    (own_key.clone(), false, self.display_name()?)
                } else {
                    match view.signer_principal_v2(&header.signer) {
                        Some((sk, Some(_))) => (sk, true, None),
                        Some((sk, None)) => {
                            (sk, false, names.get(&header.signer.certificate).cloned())
                        }
                        None => return Ok(None),
                    }
                };
                Ok(open_comment_event_v2(event, &signing_key, &key)
                    .ok()
                    .map(|body| (body, (mine, member, guest_name))))
            }
        })?;
        Ok(folded
            .into_iter()
            .map(|thread| GuestThread {
                thread: thread.thread,
                resolved: thread.resolved,
                range: thread.range,
                comments: thread
                    .comments
                    .into_iter()
                    .map(|entry| {
                        let (mine, member, guest_name) = entry.author;
                        GuestComment {
                            comment: entry.comment,
                            guest_name,
                            member,
                            text: entry.text,
                            created: entry.created,
                            edited: entry.edited,
                            deleted: entry.deleted,
                            mine,
                            pending: entry.pending,
                        }
                    })
                    .collect(),
            })
            .collect())
    }

    /// Posts a comment at the comment or edit level: a new thread anchored at
    /// a character offset of the document, or a reply to `thread`.
    pub fn post_comment(
        &mut self,
        resource: Id,
        thread: Option<Id>,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        created: Timestamp,
    ) -> Result<Id, Error> {
        use refmd_protocol::content::{CommentBody, CommentEventType};
        if !self.can_comment() {
            return Err(Error::Refused("the link does not allow comments"));
        }
        if text.trim().is_empty() {
            return Err(Error::Refused("empty comment"));
        }
        let comment = Id::random()?;
        let (start, end) = match (thread, range) {
            (None, Some(range)) => document::load(
                self.store.connection(),
                self.workspace,
                resource,
                &self.certificate_hash,
            )?
            .range_cursors(range)
            .ok_or(Error::Refused("no text to comment on"))?,
            _ => (Vec::new(), Vec::new()),
        };
        let body = CommentBody {
            thread: thread.unwrap_or(comment),
            start,
            end,
            created,
            text: text.as_bytes().to_vec(),
        };
        self.comment_event(
            resource,
            CommentEventType::Post,
            comment,
            Some(&body),
            created,
        )?;
        Ok(comment)
    }

    /// Replaces the text of the guest's own comment.
    pub fn edit_comment(
        &mut self,
        resource: Id,
        comment: Id,
        text: &str,
        created: Timestamp,
    ) -> Result<(), Error> {
        use refmd_protocol::content::{CommentBody, CommentEventType};
        if text.trim().is_empty() {
            return Err(Error::Refused("empty comment"));
        }
        let thread = self.own_comment_thread(resource, comment)?;
        let body = CommentBody {
            thread,
            start: Vec::new(),
            end: Vec::new(),
            created,
            text: text.as_bytes().to_vec(),
        };
        self.comment_event(
            resource,
            CommentEventType::Edit,
            comment,
            Some(&body),
            created,
        )
    }

    /// Deletes the guest's own comment.
    pub fn delete_comment(
        &mut self,
        resource: Id,
        comment: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        use refmd_protocol::content::CommentEventType;
        self.own_comment_thread(resource, comment)?;
        self.comment_event(resource, CommentEventType::Delete, comment, None, created)
    }

    /// Resolves a thread, or reopens it.
    pub fn resolve_thread(
        &mut self,
        resource: Id,
        thread: Id,
        resolved: bool,
        created: Timestamp,
    ) -> Result<(), Error> {
        use refmd_protocol::content::CommentEventType;
        let kind = if resolved {
            CommentEventType::Resolve
        } else {
            CommentEventType::Reopen
        };
        self.comment_event(resource, kind, thread, None, created)
    }

    /// The thread of one of the guest's own comments, which only its author
    /// edits or deletes (key hierarchy, section 6.4).
    fn own_comment_thread(&self, resource: Id, comment: Id) -> Result<Id, Error> {
        self.comments(resource)?
            .into_iter()
            .find(|thread| {
                thread
                    .comments
                    .iter()
                    .any(|entry| entry.comment == comment && entry.mine && !entry.deleted)
            })
            .map(|thread| thread.thread)
            .ok_or(Error::Refused("forbidden"))
    }

    /// Signs, queues, and checks a comment event as the guest.
    fn comment_event(
        &mut self,
        resource: Id,
        kind: refmd_protocol::content::CommentEventType,
        comment: Id,
        body: Option<&refmd_protocol::content::CommentBody>,
        created: Timestamp,
    ) -> Result<(), Error> {
        if !self.can_comment() {
            return Err(Error::Refused("the link does not allow comments"));
        }
        if self.view.as_ref().is_some_and(|v| v.is_v2()) {
            let signer = self.signer_v2()?;
            let (rk_id, key) = self.current_key_v2(resource)?;
            return crate::comments::queue_comment_event_v2(
                &mut self.store,
                self.view.as_ref(),
                self.workspace,
                resource,
                rk_id,
                &key,
                signer,
                &self.signing,
                kind,
                comment,
                body,
                created,
            );
        }
        let signer = self.signer()?;
        let (version, key) = self.current_key(resource, signer.authorization.sequence)?;
        crate::comments::queue_comment_event(
            &mut self.store,
            self.view.as_ref().and_then(|v| v.legacy_v1_active()),
            self.workspace,
            resource,
            version,
            &key,
            signer,
            &self.signing,
            kind,
            comment,
            body,
            created,
        )
    }
}
