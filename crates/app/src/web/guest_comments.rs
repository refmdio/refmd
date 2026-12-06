//! The comments of a shared document as a share link guest reads and writes
//! them, for the comments view: at the comment and edit levels the guest
//! starts threads on selected text or the whole document, replies, edits
//! and deletes its own comments, and resolves threads.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use refmd_web_api::{Call, GuestThread, Reply as Answer};

use super::bridge::Bridge;
use crate::shared::backend::Reply;
use crate::shared::comments::{Abilities, Author, Comment, CommentSource, CommentThread};
use crate::shared::model::ItemId;

pub struct GuestComments {
    pub bridge: Rc<Bridge>,
    pub resource: String,
    /// Whether the link lets the guest comment, as last read.
    pub can_comment: Cell<bool>,
}

fn thread_of(thread: GuestThread) -> Option<CommentThread> {
    Some(CommentThread {
        thread: ItemId::decode(&thread.id)?,
        resolved: thread.resolved,
        range: thread
            .range
            .map(|range| range.start as usize..range.end as usize),
        comments: thread
            .comments
            .into_iter()
            .filter_map(|comment| {
                Some(Comment {
                    comment: ItemId::decode(&comment.id)?,
                    author: if comment.member {
                        Author::Member
                    } else {
                        Author::Guest {
                            name: comment.guest_name,
                        }
                    },
                    text: comment.text,
                    created: comment.created,
                    edited: comment.edited,
                    deleted: comment.deleted,
                    mine: comment.mine,
                    pending: comment.pending,
                })
            })
            .collect(),
    })
}

impl GuestComments {
    /// Makes a change through the guest's worker.
    fn done(&self, call: Call) -> Reply<()> {
        let request = self.bridge.call(call);
        Box::pin(async move { request.await.map(|_| ()) })
    }
}

impl CommentSource for GuestComments {
    fn threads(&self) -> Reply<Vec<CommentThread>> {
        let request = self.bridge.call(Call::GuestComments {
            resource: self.resource.clone(),
        });
        Box::pin(async move {
            match request.await? {
                Answer::Comments { threads } => {
                    Ok(threads.into_iter().filter_map(thread_of).collect())
                }
                _ => Err(crate::i18n::tr("manage.unavailable").to_string()),
            }
        })
    }

    fn post(&self, thread: Option<ItemId>, range: Option<Range<usize>>, text: String) -> Reply<()> {
        let request = self.bridge.call(Call::GuestComment {
            resource: self.resource.clone(),
            thread: thread.map(|thread| thread.encode()),
            range: range.map(|range| range.start as u64..range.end as u64),
            text,
        });
        Box::pin(async move { request.await.map(|_| ()) })
    }

    fn edit(&self, comment: ItemId, text: String) -> Reply<()> {
        self.done(Call::GuestEditComment {
            resource: self.resource.clone(),
            comment: comment.encode(),
            text,
        })
    }

    fn delete(&self, comment: ItemId) -> Reply<()> {
        self.done(Call::GuestDeleteComment {
            resource: self.resource.clone(),
            comment: comment.encode(),
        })
    }

    fn resolve(&self, thread: ItemId, resolved: bool) -> Reply<()> {
        self.done(Call::GuestResolveThread {
            resource: self.resource.clone(),
            thread: thread.encode(),
            resolved,
        })
    }

    // The comment level lets a guest do all of this (authorization,
    // section 2).
    fn abilities(&self) -> Abilities {
        let comment = self.can_comment.get();
        Abilities {
            comment,
            edit_own: comment,
            delete_own: comment,
            resolve: comment,
        }
    }
}
