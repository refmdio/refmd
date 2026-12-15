//! Comments on documents (key hierarchy, section 6.4; wire format, section
//! 8.4): signed comment events whose bodies are encrypted under the comment
//! key of the document's key version. A thread starts with a comment on a
//! range of the document's text, kept by stable positions, or on the whole
//! document; later comments reply to it. Comments can be edited or deleted by their authors, deleted by
//! members holding manage_comments, and threads resolved and reopened.

use std::collections::BTreeMap;

use refmd_protocol::acceptance::{Context, Principal};
use refmd_protocol::content::{
    CommentBody, CommentEvent, CommentEventType, ContentHeader, open_comment_event,
    seal_comment_event,
};
use refmd_protocol::federation::{
    CommentEventV2, ContentHeaderV2, FederatedWorkspaceView, SignerV2, open_comment_event_v2,
    seal_comment_event_v2,
};
use refmd_protocol::sync::{AnyObject, Object, Submission};
use refmd_protocol::wire::label::aead;
use refmd_protocol::wire::{Hash, Id, SignaturePublicKey, Timestamp, decode};
use rusqlite::params;

use crate::federation::load_resource_key_v2_in;
use crate::{Engine, Error, Scope, counters, document, outbox};

type KeyMaterialV2 = zeroize::Zeroizing<[u8; 32]>;

/// Either a legacy v1 or a v2 comment event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AnyCommentEvent {
    V1(CommentEvent),
    V2(CommentEventV2),
}

impl AnyCommentEvent {
    pub(crate) fn comment(&self) -> Id {
        match self {
            Self::V1(e) => e.tbs.comment,
            Self::V2(e) => e.tbs.comment,
        }
    }

    pub(crate) fn kind(&self) -> CommentEventType {
        match self {
            Self::V1(e) => e.tbs.kind,
            Self::V2(e) => e.tbs.kind,
        }
    }
}

/// A comment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comment {
    pub comment: Id,
    /// The account that wrote it, or `None` for a guest.
    pub author: Option<Id>,
    pub text: String,
    /// When it was written, by its author's clock, and last edited.
    pub created: Timestamp,
    pub edited: Option<Timestamp>,
    pub deleted: bool,
    /// Whether this account wrote it.
    pub mine: bool,
    /// Not yet stored by the server.
    pub pending: bool,
}

/// A thread of comments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentThread {
    pub thread: Id,
    pub comments: Vec<Comment>,
    pub resolved: bool,
    /// The characters of the document the thread comments on now: empty
    /// where all of them were deleted, and `None` for a thread on the whole
    /// document.
    pub range: Option<std::ops::Range<usize>>,
}

impl Engine {
    /// The comment threads of a document, in the order they were started.
    pub fn comments(&self, workspace: Id, resource: Id) -> Result<Vec<CommentThread>, Error> {
        let own = self.account()?;
        let (_, own_certificate, _, _) = self.identity()?;
        let own_key = SignaturePublicKey(self.identity()?.0.signing.verifying_key());
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let legacy = view.frozen_legacy_v1();
        let context = legacy.map(|l| Context::new(l.log(), l.directory()));
        let document = document::load(
            self.store().connection(),
            workspace,
            resource,
            &own_certificate,
        )?;

        let mut events: Vec<(AnyCommentEvent, bool)> = Vec::new();
        {
            let mut statement = self.store().connection().prepare(
                "SELECT object FROM objects WHERE scope_kind = 1 AND scope_id = ?1
                 AND resource = ?2 AND object_type IN (?3, ?4) AND status = ?5 ORDER BY position",
            )?;
            let rows = statement.query_map(
                params![
                    workspace.0.to_vec(),
                    resource.0.to_vec(),
                    refmd_protocol::sync::ObjectType::CommentEvent.value() as i64,
                    refmd_protocol::sync::ObjectType::CommentEventV2.value() as i64,
                    crate::engine::Status::Accepted as i64,
                ],
                |row| row.get::<_, Vec<u8>>(0),
            )?;
            for row in rows {
                match decode::<Object>(&row?).and_then(|object| object.parse()) {
                    Ok(AnyObject::CommentEvent(event)) => {
                        events.push((AnyCommentEvent::V1(event), false));
                    }
                    Ok(AnyObject::CommentEventV2(event)) => {
                        events.push((AnyCommentEvent::V2(event), false));
                    }
                    _ => {}
                }
            }
        }
        // Events of this device that the server has not stored yet.
        append_pending_comment_events(self.store().connection(), workspace, resource, &mut events)?;

        let folded = fold_comment_events(&document, events, |event| match event {
            AnyCommentEvent::V1(event) => {
                let header = &event.tbs.header;
                let Some(key) = document::resource_key(
                    self.store().connection(),
                    workspace,
                    resource,
                    header.key_version,
                )?
                else {
                    return Ok(None);
                };
                let (signing_key, author) = if header.signer.certificate == own_certificate {
                    (own_key.clone(), own)
                } else {
                    match context
                        .as_ref()
                        .and_then(|ctx| ctx.signer(&header.signer).ok())
                    {
                        Some(signer) => (
                            signer.signing_key.clone(),
                            match signer.principal {
                                Principal::Account(account) => Some(account),
                                Principal::Guest { .. } => None,
                            },
                        ),
                        None => return Ok(None),
                    }
                };
                Ok(open_comment_event(event, &signing_key, &key)
                    .ok()
                    .map(|body| (body, author)))
            }
            AnyCommentEvent::V2(event) => {
                let header = &event.tbs.header;
                let Some(key) = load_resource_key_v2_in(
                    self.store().connection(),
                    workspace,
                    resource,
                    header.resource_key_id,
                )?
                else {
                    return Ok(None);
                };
                let (signing_key, author) = if header.signer.certificate == own_certificate {
                    (own_key.clone(), own)
                } else {
                    match view.signer_principal_v2(&header.signer) {
                        Some((key, author)) => (key, author),
                        None => return Ok(None),
                    }
                };
                Ok(open_comment_event_v2(event, &signing_key, &key)
                    .ok()
                    .map(|body| (body, author)))
            }
        })?;
        Ok(folded
            .into_iter()
            .map(|thread| CommentThread {
                thread: thread.thread,
                resolved: thread.resolved,
                range: thread.range,
                comments: thread
                    .comments
                    .into_iter()
                    .map(|entry| Comment {
                        comment: entry.comment,
                        author: entry.author,
                        text: entry.text,
                        created: entry.created,
                        edited: entry.edited,
                        deleted: entry.deleted,
                        mine: entry.author.is_some() && entry.author == own,
                        pending: entry.pending,
                    })
                    .collect(),
            })
            .collect())
    }

    /// Posts a comment: a new thread on a range of the document's
    /// characters, or on the whole document with none, or a reply to
    /// `thread`. Returns the comment.
    pub fn post_comment(
        &mut self,
        workspace: Id,
        resource: Id,
        thread: Option<Id>,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        created: Timestamp,
    ) -> Result<Id, Error> {
        if text.trim().is_empty() {
            return Err(Error::Refused("empty comment"));
        }
        let comment = Id::random()?;
        let (start, end) = match (thread, range) {
            (None, Some(range)) => {
                let (_, certificate, _, _) = self.identity()?;
                document::load(self.store().connection(), workspace, resource, &certificate)?
                    .range_cursors(range)
                    .ok_or(Error::Refused("no text to comment on"))?
            }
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
            workspace,
            resource,
            CommentEventType::Post,
            comment,
            Some(&body),
            created,
        )?;
        // Mentioned members, and others in the thread, are told; a failure
        // to notify does not undo the comment.
        let _ = self.notify_comment(
            workspace,
            resource,
            thread.unwrap_or(comment),
            comment,
            text,
            created,
        );
        Ok(comment)
    }

    /// Replaces the text of one's own comment.
    pub fn edit_comment(
        &mut self,
        workspace: Id,
        resource: Id,
        comment: Id,
        text: &str,
        created: Timestamp,
    ) -> Result<(), Error> {
        if text.trim().is_empty() {
            return Err(Error::Refused("empty comment"));
        }
        let thread = self
            .comments(workspace, resource)?
            .into_iter()
            .find(|thread| thread.comments.iter().any(|entry| entry.comment == comment))
            .ok_or(Error::Refused("no such comment"))?;
        // Only the author edits a comment (key hierarchy, section 6.4).
        let mine = thread
            .comments
            .iter()
            .any(|entry| entry.comment == comment && entry.mine && !entry.deleted);
        if !mine {
            return Err(Error::Refused("forbidden"));
        }
        let body = CommentBody {
            thread: thread.thread,
            start: Vec::new(),
            end: Vec::new(),
            created,
            text: text.as_bytes().to_vec(),
        };
        self.comment_event(
            workspace,
            resource,
            CommentEventType::Edit,
            comment,
            Some(&body),
            created,
        )
    }

    /// Deletes a comment: one's own, or anyone's with manage_comments.
    pub fn delete_comment(
        &mut self,
        workspace: Id,
        resource: Id,
        comment: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        let mine = self.comments(workspace, resource)?.iter().any(|thread| {
            thread
                .comments
                .iter()
                .any(|entry| entry.comment == comment && entry.mine)
        });
        let manages = self.permissions(workspace).is_some_and(|permissions| {
            permissions.contains(refmd_protocol::authorization::Permission::ManageComments)
        });
        if !mine && !manages {
            return Err(Error::Refused("forbidden"));
        }
        self.comment_event(
            workspace,
            resource,
            CommentEventType::Delete,
            comment,
            None,
            created,
        )
    }

    /// Resolves a thread, or reopens it.
    pub fn resolve_thread(
        &mut self,
        workspace: Id,
        resource: Id,
        thread: Id,
        resolved: bool,
        created: Timestamp,
    ) -> Result<(), Error> {
        let kind = if resolved {
            CommentEventType::Resolve
        } else {
            CommentEventType::Reopen
        };
        self.comment_event(workspace, resource, kind, thread, None, created)
    }

    fn comment_event(
        &mut self,
        workspace: Id,
        resource: Id,
        kind: CommentEventType,
        comment: Id,
        body: Option<&CommentBody>,
        created: Timestamp,
    ) -> Result<(), Error> {
        let is_v2 = self.workspace(&workspace).is_some_and(|view| view.is_v2());
        let v2_wk = if is_v2 {
            self.active_workspace_key_v2(workspace)?
        } else {
            self.ensure_workspace_v2(workspace, created)?
        };
        if is_v2 || v2_wk.is_some() {
            // Prefer an existing active v2 resource key so comment-only members
            // (who lack `Edit` permission to mint `ResourceKeysV2`) can comment;
            // fall back to `ensure_resource_key_v2` when rotation or lazy
            // first-v2-key creation is needed.
            let (rk_id, rk) = match self.active_v2_resource_key_for_comment(workspace, resource)? {
                Some(pair) => pair,
                None => {
                    let (wk_id, wk) = v2_wk.ok_or(Error::NoWorkspace)?;
                    self.ensure_resource_key_v2(workspace, resource, wk_id, &wk, created)?
                }
            };
            let (keys, signer) = self.content_signer_v2(workspace)?;
            let view = self.workspace(&workspace).cloned();
            return queue_comment_event_v2(
                self.store_mut(),
                view.as_ref(),
                workspace,
                resource,
                rk_id,
                &rk,
                signer,
                &keys.signing,
                kind,
                comment,
                body,
                created,
            );
        }
        let (keys, signer) = self.content_signer_pub(workspace)?;
        let version = match self
            .workspace(&workspace)
            .and_then(|view| view.legacy_v1_active())
            .and_then(|legacy| legacy.resource_keys(&resource))
            .and_then(|versions| versions.current_at(signer.authorization.sequence))
        {
            Some(current) => current.version,
            None => self
                .latest_local_key_version(workspace, resource)?
                .ok_or(Error::NoWorkspace)?,
        };
        let key = document::resource_key(self.store().connection(), workspace, resource, version)?
            .ok_or(Error::NoWorkspace)?;
        let legacy = self
            .workspace(&workspace)
            .and_then(|view| view.legacy_v1_active())
            .cloned();
        queue_comment_event(
            self.store_mut(),
            legacy.as_ref(),
            workspace,
            resource,
            version,
            &key,
            signer,
            &keys.signing,
            kind,
            comment,
            body,
            created,
        )
    }

    fn active_v2_resource_key_for_comment(
        &self,
        workspace: Id,
        resource: Id,
    ) -> Result<Option<(Hash, KeyMaterialV2)>, Error> {
        // Check locally queued ResourceKeysV2 in outbox first.
        for queued in outbox::pending(self.store().connection(), Scope::Workspace(workspace))? {
            for object in &queued.submission.objects {
                if let Ok(AnyObject::ResourceKeysV2(batch)) = object.parse() {
                    for item in &batch.items {
                        if item.resource == resource
                            && let Some(key) =
                                self.load_resource_key_v2(workspace, resource, item.key_id)?
                        {
                            return Ok(Some((item.key_id, key)));
                        }
                    }
                }
            }
        }
        let Some(view) = self.workspace(&workspace) else {
            return Ok(None);
        };
        let needs_rotation = view
            .resource_keys_v2(&resource)
            .is_some_and(|dag| dag.needs_new_version(view.dag(), view.current_state(), resource));
        let can_rotate = self.permissions(workspace).is_some_and(|p| {
            p.contains(refmd_protocol::authorization::Permission::Edit)
                || p.contains(refmd_protocol::authorization::Permission::ManageWorkspace)
        });
        if needs_rotation && can_rotate {
            return Ok(None);
        }
        for rk_id in view.active_resource_key_ids(&resource) {
            if view
                .resource_keys_v2(&resource)
                .and_then(|dag| dag.node(&rk_id))
                .is_some_and(|node| node.is_legacy_v1)
            {
                continue;
            }
            if let Some(key) = self.load_resource_key_v2(workspace, resource, rk_id)? {
                return Ok(Some((rk_id, key)));
            }
        }
        Ok(None)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn queue_comment_event_v2(
    store: &mut crate::store::Store,
    view: Option<&FederatedWorkspaceView>,
    workspace: Id,
    resource: Id,
    resource_key_id: Hash,
    key: &[u8; 32],
    signer: SignerV2,
    signing: &refmd_protocol::suite::signature::SigningKey,
    kind: CommentEventType,
    comment: Id,
    body: Option<&CommentBody>,
    created: Timestamp,
) -> Result<(), Error> {
    let submission = store.transaction(|transaction| -> Result<Submission, Error> {
        let sequence = counters::next_header_sequence(transaction, &workspace.0, &resource.0)?;
        let mut base = b"comment-v2:".to_vec();
        base.extend_from_slice(&workspace.0);
        base.extend_from_slice(&resource.0);
        base.extend_from_slice(&resource_key_id.0);
        let generation = counters::reserve(transaction, &base, aead::COMMENT_EVENT_V2.as_str(), 1)?;
        let header = ContentHeaderV2 {
            workspace,
            resource,
            resource_key_id,
            signer,
            sequence,
        };
        let event = seal_comment_event_v2(header, kind, comment, body, key, generation, signing)?;
        let submission = Submission {
            objects: vec![AnyObject::CommentEventV2(event).to_object()],
        };
        outbox::queue(
            transaction,
            Scope::Workspace(workspace),
            &submission,
            created,
        )?;
        Ok(submission)
    })?;
    if let Some(view) = view
        && let Err((_, rejection)) = view.clone().apply(&submission)
        && rejection.reason() != "pending"
    {
        let queued = outbox::pending(store.connection(), Scope::Workspace(workspace))?;
        if let Some(item) = queued
            .iter()
            .rev()
            .find(|item| item.submission == submission)
        {
            outbox::remove(store.connection(), item.id)?;
        }
        return Err(Error::Refused(rejection.reason()));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn queue_comment_event(
    store: &mut crate::store::Store,
    view: Option<&refmd_protocol::sync::WorkspaceView>,
    workspace: Id,
    resource: Id,
    version: u64,
    key: &[u8; 32],
    signer: refmd_protocol::wire::Signer,
    signing: &refmd_protocol::suite::signature::SigningKey,
    kind: CommentEventType,
    comment: Id,
    body: Option<&CommentBody>,
    created: Timestamp,
) -> Result<(), Error> {
    let submission = store.transaction(|transaction| -> Result<Submission, Error> {
        let sequence = counters::next_header_sequence(transaction, &workspace.0, &resource.0)?;
        let mut base = b"comment".to_vec();
        base.extend_from_slice(&workspace.0);
        base.extend_from_slice(&resource.0);
        base.extend_from_slice(&version.to_be_bytes());
        let generation = counters::reserve(transaction, &base, aead::COMMENT_EVENT.as_str(), 1)?;
        let header = ContentHeader {
            workspace,
            resource,
            key_version: version,
            signer,
            sequence,
        };
        let event = seal_comment_event(header, kind, comment, body, key, generation, signing)?;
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
    // The view checks authorship and permissions as other clients will.
    if let Some(view) = view
        && let Err((_, rejection)) = view.clone().apply(&submission)
        && rejection.reason() != "pending"
    {
        let queued = outbox::pending(store.connection(), Scope::Workspace(workspace))?;
        if let Some(item) = queued
            .iter()
            .rev()
            .find(|item| item.submission == submission)
        {
            outbox::remove(store.connection(), item.id)?;
        }
        return Err(Error::Refused(rejection.reason()));
    }
    Ok(())
}

pub(crate) struct FoldedComment<A> {
    pub comment: Id,
    pub author: A,
    pub text: String,
    pub created: Timestamp,
    pub edited: Option<Timestamp>,
    pub deleted: bool,
    pub pending: bool,
}

pub(crate) struct FoldedThread<A> {
    pub thread: Id,
    pub comments: Vec<FoldedComment<A>>,
    pub resolved: bool,
    pub range: Option<std::ops::Range<usize>>,
}

/// Appends queued-but-unaccepted outbox comment events for `resource` onto
/// `events`, deduplicating against already-stored events.
pub(crate) fn append_pending_comment_events(
    connection: &rusqlite::Connection,
    workspace: Id,
    resource: Id,
    events: &mut Vec<(AnyCommentEvent, bool)>,
) -> Result<(), Error> {
    for queued in outbox::pending(connection, Scope::Workspace(workspace))? {
        for object in &queued.submission.objects {
            match object.parse() {
                Ok(AnyObject::CommentEvent(event)) if event.tbs.header.resource == resource => {
                    let wrapped = AnyCommentEvent::V1(event);
                    if !events.iter().any(|(stored, _)| stored == &wrapped) {
                        events.push((wrapped, true));
                    }
                }
                Ok(AnyObject::CommentEventV2(event)) if event.tbs.header.resource == resource => {
                    let wrapped = AnyCommentEvent::V2(event);
                    if !events.iter().any(|(stored, _)| stored == &wrapped) {
                        events.push((wrapped, true));
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Folds chronological comment events (Post, Edit, Delete, Resolve, Reopen)
/// into threads anchored against `document`, shared by member and guest views.
pub(crate) fn fold_comment_events<A>(
    document: &document::Document,
    events: Vec<(AnyCommentEvent, bool)>,
    mut open: impl FnMut(&AnyCommentEvent) -> Result<Option<(Option<CommentBody>, A)>, Error>,
) -> Result<Vec<FoldedThread<A>>, Error> {
    let mut threads: Vec<FoldedThread<A>> = Vec::new();
    let mut index: BTreeMap<Id, (usize, usize)> = BTreeMap::new();
    for (event, pending) in events {
        let Some((body, author)) = open(&event)? else {
            continue;
        };
        let comment = event.comment();
        match (event.kind(), body) {
            (CommentEventType::Post, Some(body)) => {
                let entry = FoldedComment {
                    comment,
                    author,
                    text: String::from_utf8_lossy(&body.text).into_owned(),
                    created: body.created,
                    edited: None,
                    deleted: false,
                    pending,
                };
                if let Some((thread, _)) = index.get(&body.thread).copied() {
                    index.insert(comment, (thread, threads[thread].comments.len()));
                    threads[thread].comments.push(entry);
                } else {
                    index.insert(comment, (threads.len(), 0));
                    let range = (!body.start.is_empty())
                        .then(|| document.cursor_range(&body.start, &body.end))
                        // A range that cannot be read is taken as deleted.
                        .map(|range| range.unwrap_or(0..0));
                    threads.push(FoldedThread {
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

#[cfg(test)]
#[path = "comments_tests.rs"]
mod tests;
