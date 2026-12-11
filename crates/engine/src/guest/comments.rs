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
        use refmd_protocol::acceptance::Principal;
        use refmd_protocol::content::{CommentEventType, open_comment_event};
        if !self.anchored {
            return Ok(Vec::new());
        }
        let view = self.view.as_ref().ok_or(Error::NoWorkspace)?;
        let context = Context::new(view.log(), view.directory());
        let connection = self.store.connection();
        let text = document::load(connection, self.workspace, resource, &self.certificate_hash)?;
        let mut events = Vec::new();
        for (_, object) in self.objects_with_status(Status::Accepted, Some(28))? {
            if let Ok(AnyObject::CommentEvent(event)) = object.parse()
                && event.tbs.header.resource == resource
            {
                events.push((event, false));
            }
        }
        for queued in outbox::pending(connection, Scope::Workspace(self.workspace))? {
            for object in &queued.submission.objects {
                if let Ok(AnyObject::CommentEvent(event)) = object.parse()
                    && event.tbs.header.resource == resource
                    && !events.iter().any(|(stored, _)| stored == &event)
                {
                    events.push((event, true));
                }
            }
        }
        let names = self.guest_names()?;
        let own_key = SignaturePublicKey(self.signing.verifying_key());
        let mut threads: Vec<GuestThread> = Vec::new();
        let mut index: BTreeMap<Id, (usize, usize)> = BTreeMap::new();
        for (event, pending) in events {
            let header = &event.tbs.header;
            let Some(key) =
                document::resource_key(connection, self.workspace, resource, header.key_version)?
            else {
                continue;
            };
            let mine = header.signer.certificate == self.certificate_hash;
            let (signing_key, member, guest_name) = if mine {
                (own_key.clone(), false, self.display_name()?)
            } else {
                match context.signer(&header.signer) {
                    Ok(signer) => match signer.principal {
                        Principal::Account(_) => (signer.signing_key.clone(), true, None),
                        Principal::Guest { certificate, .. } => (
                            signer.signing_key.clone(),
                            false,
                            names.get(&certificate).cloned(),
                        ),
                    },
                    Err(_) => continue,
                }
            };
            let Ok(body) = open_comment_event(&event, &signing_key, &key) else {
                continue;
            };
            let comment = event.tbs.comment;
            match (event.tbs.kind, body) {
                (CommentEventType::Post, Some(body)) => {
                    let entry = GuestComment {
                        comment,
                        guest_name,
                        member,
                        text: String::from_utf8_lossy(&body.text).into_owned(),
                        created: body.created,
                        edited: None,
                        deleted: false,
                        mine,
                        pending,
                    };
                    if let Some((thread, _)) = index.get(&body.thread).copied() {
                        index.insert(comment, (thread, threads[thread].comments.len()));
                        threads[thread].comments.push(entry);
                    } else {
                        index.insert(comment, (threads.len(), 0));
                        let range = (!body.start.is_empty())
                            .then(|| text.cursor_range(&body.start, &body.end))
                            .map(|range| range.unwrap_or(0..0));
                        threads.push(GuestThread {
                            thread: comment,
                            comments: vec![entry],
                            resolved: false,
                            range,
                        });
                    }
                }
                (CommentEventType::Edit, Some(body)) => {
                    if let Some((thread, position)) = index.get(&comment).copied() {
                        let entry = &mut threads[thread].comments[position];
                        entry.text = String::from_utf8_lossy(&body.text).into_owned();
                        entry.edited = Some(body.created);
                    }
                }
                (CommentEventType::Delete, None) => {
                    if let Some((thread, position)) = index.get(&comment).copied() {
                        let entry = &mut threads[thread].comments[position];
                        entry.deleted = true;
                        entry.text.clear();
                    }
                }
                (kind @ (CommentEventType::Resolve | CommentEventType::Reopen), None) => {
                    if let Some((thread, _)) = index.get(&comment).copied() {
                        threads[thread].resolved = kind == CommentEventType::Resolve;
                    }
                }
                _ => {}
            }
        }
        Ok(threads)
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
        use refmd_protocol::content::{ContentHeader, seal_comment_event};
        if !self.can_comment() {
            return Err(Error::Refused("the link does not allow comments"));
        }
        let signer = self.signer()?;
        let (version, key) = self.current_key(resource, signer.authorization.sequence)?;
        let workspace = self.workspace;
        let signing = &self.signing;
        let submission = self
            .store
            .transaction(|transaction| -> Result<Submission, Error> {
                let sequence =
                    counters::next_header_sequence(transaction, &workspace.0, &resource.0)?;
                let mut base = b"comment".to_vec();
                base.extend_from_slice(&workspace.0);
                base.extend_from_slice(&resource.0);
                base.extend_from_slice(&version.to_be_bytes());
                let generation =
                    counters::reserve(transaction, &base, aead::COMMENT_EVENT.as_str(), 1)?;
                let header = ContentHeader {
                    workspace,
                    resource,
                    key_version: version,
                    signer,
                    sequence,
                };
                let event =
                    seal_comment_event(header, kind, comment, body, &key, generation, signing)?;
                let submission = Submission {
                    objects: vec![AnyObject::CommentEvent(event).to_object()],
                };
                outbox::queue(
                    transaction,
                    Scope::Workspace(workspace),
                    &submission,
                    created,
                )?;
                Ok(submission)
            })?;
        // The view checks the guest's permission as other clients will.
        if let Some(view) = &self.view
            && let Err((_, rejection)) = view.clone().apply(&submission)
            && rejection.reason() != "pending"
        {
            let connection = self.store.connection();
            let queued = outbox::pending(connection, Scope::Workspace(workspace))?;
            if let Some(item) = queued
                .iter()
                .rev()
                .find(|item| item.submission == submission)
            {
                outbox::remove(connection, item.id)?;
            }
            return Err(Error::Refused(rejection.reason()));
        }
        Ok(())
    }
}
