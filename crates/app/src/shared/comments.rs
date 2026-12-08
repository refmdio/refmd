//! Comments on documents (key hierarchy, section 6.4): threads on a range of
//! a document's text or on the whole document, replies, editing and
//! deleting one's own comments, and resolving threads. Members read and
//! write them through [`Comments`], which each client answers from its
//! engine; the comments view (`comments_view`) reads any [`CommentSource`],
//! a member's or a share link guest's.

use std::ops::Range;
use std::rc::Rc;

use crate::i18n::tr;
use crate::shared::backend::{Backend, Reply};
use crate::shared::model::ItemId;

/// Who wrote a comment, as the reader may name them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Author {
    /// An account, with the name this device knows it by, if any.
    Account {
        account: ItemId,
        name: Option<String>,
    },
    /// A guest of a share link, with the name they gave, if the reader sees
    /// it.
    Guest { name: Option<String> },
    /// A member, whom the reader, a guest, does not see named.
    Member,
}

/// A comment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comment {
    pub comment: ItemId,
    pub author: Author,
    pub text: String,
    /// When it was written, in milliseconds by its author's clock, and last
    /// edited.
    pub created: u64,
    pub edited: Option<u64>,
    pub deleted: bool,
    /// Whether the reader wrote it.
    pub mine: bool,
    /// Not yet stored by the server.
    pub pending: bool,
}

/// A thread of comments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentThread {
    pub thread: ItemId,
    pub comments: Vec<Comment>,
    pub resolved: bool,
    /// The characters of the document the thread comments on: empty where
    /// all of them were deleted, and `None` for the whole document.
    pub range: Option<Range<usize>>,
}

impl CommentThread {
    /// Whether the text the thread commented on was deleted.
    pub fn text_deleted(&self) -> bool {
        self.range.as_ref().is_some_and(Range::is_empty)
    }
}

fn unsupported<T: 'static>() -> Reply<T> {
    Box::pin(futures::future::ready(Err(
        tr("manage.unavailable").to_string()
    )))
}

/// The comments of documents for members, which every method answers as
/// unavailable until a client implements it.
pub trait Comments: Backend {
    /// A document's threads, in the order they were started.
    fn comments(&self, _workspace: ItemId, _resource: ItemId) -> Reply<Vec<CommentThread>> {
        unsupported()
    }
    /// Posts a comment: a new thread on a range of characters, or on the
    /// whole document with none, or a reply to `thread`.
    fn post_comment(
        &self,
        _workspace: ItemId,
        _resource: ItemId,
        _thread: Option<ItemId>,
        _range: Option<Range<usize>>,
        _text: String,
    ) -> Reply<()> {
        unsupported()
    }
    /// Replaces the text of one's own comment.
    fn edit_comment(
        &self,
        _workspace: ItemId,
        _resource: ItemId,
        _comment: ItemId,
        _text: String,
    ) -> Reply<()> {
        unsupported()
    }
    fn delete_comment(&self, _workspace: ItemId, _resource: ItemId, _comment: ItemId) -> Reply<()> {
        unsupported()
    }
    /// Resolves a thread, or reopens it.
    fn resolve_thread(
        &self,
        _workspace: ItemId,
        _resource: ItemId,
        _thread: ItemId,
        _resolved: bool,
    ) -> Reply<()> {
        unsupported()
    }
    /// What this client may do on comments; every member role may comment,
    /// while a guest of a view-only share link may only read them.
    fn comment_abilities(&self) -> Abilities {
        Abilities {
            comment: true,
            edit_own: true,
            delete_own: true,
            resolve: true,
        }
    }
    /// Whether `@` mentions list workspace members.
    fn comment_mentions(&self) -> bool {
        true
    }
}

/// Where the comments view reads and writes the comments of one document.
pub trait CommentSource {
    fn threads(&self) -> Reply<Vec<CommentThread>>;
    /// Posts a comment: a new thread on a range of characters, or on the
    /// whole document with none, or a reply to `thread`.
    fn post(&self, thread: Option<ItemId>, range: Option<Range<usize>>, text: String) -> Reply<()>;
    fn edit(&self, comment: ItemId, text: String) -> Reply<()>;
    fn delete(&self, comment: ItemId) -> Reply<()>;
    fn resolve(&self, thread: ItemId, resolved: bool) -> Reply<()>;
    /// What the reader may do.
    fn abilities(&self) -> Abilities;
    /// The people a comment may mention, who are told of it: the members of
    /// the workspace whose addresses the reader knows. None for a guest,
    /// who does not see members' names.
    fn people(&self) -> Reply<Vec<Person>> {
        Box::pin(futures::future::ready(Ok(Vec::new())))
    }
}

/// Someone a comment may mention.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub name: Option<String>,
    pub email: String,
}

impl Person {
    /// The suggestion of this person after `@`, which puts in the mention
    /// that tells them: their address after `@`.
    pub fn suggestion(&self) -> super::suggestions::Suggestion {
        super::suggestions::Suggestion {
            label: self.name.clone().unwrap_or_else(|| self.email.clone()),
            detail: self.name.is_some().then(|| self.email.clone()),
            insert: format!("@{} ", self.email),
        }
    }
}

/// What the reader of comments may do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Abilities {
    /// Start threads and reply.
    pub comment: bool,
    /// Edit and delete their own comments.
    pub edit_own: bool,
    pub delete_own: bool,
    /// Resolve and reopen threads.
    pub resolve: bool,
}

/// A member's comments on a document.
pub struct MemberComments<B: Comments + super::manage::Manage> {
    pub backend: Rc<B>,
    pub workspace: ItemId,
    pub resource: ItemId,
}

impl<B: Comments + super::manage::Manage> CommentSource for MemberComments<B> {
    fn threads(&self) -> Reply<Vec<CommentThread>> {
        self.backend.comments(self.workspace, self.resource)
    }

    fn post(&self, thread: Option<ItemId>, range: Option<Range<usize>>, text: String) -> Reply<()> {
        self.backend
            .post_comment(self.workspace, self.resource, thread, range, text)
    }

    fn edit(&self, comment: ItemId, text: String) -> Reply<()> {
        self.backend
            .edit_comment(self.workspace, self.resource, comment, text)
    }

    fn delete(&self, comment: ItemId) -> Reply<()> {
        self.backend
            .delete_comment(self.workspace, self.resource, comment)
    }

    fn resolve(&self, thread: ItemId, resolved: bool) -> Reply<()> {
        self.backend
            .resolve_thread(self.workspace, self.resource, thread, resolved)
    }

    fn abilities(&self) -> Abilities {
        self.backend.comment_abilities()
    }

    // The other members, whose addresses this device knows.
    fn people(&self) -> Reply<Vec<Person>> {
        if !self.backend.comment_mentions() {
            return Box::pin(futures::future::ready(Ok(Vec::new())));
        }
        let members = self.backend.members(self.workspace);
        Box::pin(async move {
            Ok(members
                .await?
                .members
                .into_iter()
                .filter(|member| !member.you)
                .filter_map(|member| {
                    Some(Person {
                        email: member.email?,
                        name: member.name,
                    })
                })
                .collect())
        })
    }
}

/// A range of a document's text that a thread comments on, as the document
/// marks it: `active` for the thread the reader is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    pub thread: ItemId,
    pub range: Range<usize>,
    pub active: bool,
}

/// The byte offsets in `text` of a range of characters.
pub fn byte_range(text: &str, range: &Range<usize>) -> Range<usize> {
    let byte = |chars: usize| {
        text.char_indices()
            .nth(chars)
            .map_or(text.len(), |(index, _)| index)
    };
    byte(range.start)..byte(range.end)
}

/// The characters of `text` in a range of byte offsets.
pub fn char_range(text: &str, range: &Range<usize>) -> Range<usize> {
    let chars = |byte: usize| {
        let mut byte = byte.min(text.len());
        while !text.is_char_boundary(byte) {
            byte -= 1;
        }
        text[..byte].chars().count()
    };
    chars(range.start)..chars(range.end)
}

#[cfg(test)]
mod tests {
    use super::{byte_range, char_range};

    #[test]
    fn ranges_of_characters_and_bytes() {
        let text = "日本 go";
        assert_eq!(byte_range(text, &(1..4)), 3..8);
        assert_eq!(char_range(text, &(3..8)), 1..4);
        assert_eq!(byte_range(text, &(4..9)), 8..9);
        // Inside a character, its start.
        assert_eq!(char_range(text, &(4..5)), 1..1);
    }
}
