//! [`Comments`] and [`History`] implementations for [`WebBackend`].

use refmd_web_api::{Call, Reply as Answer};

use super::{Transport, WebBackend, item};
use crate::shared::{ItemId, Reply};

fn comment_thread(
    thread: refmd_web_api::MemberThread,
) -> Option<crate::shared::comments::CommentThread> {
    Some(crate::shared::comments::CommentThread {
        thread: item(&thread.id)?,
        resolved: thread.resolved,
        range: thread
            .range
            .map(|range| range.start as usize..range.end as usize),
        comments: thread
            .comments
            .into_iter()
            .filter_map(|comment| {
                Some(crate::shared::comments::Comment {
                    comment: item(&comment.id)?,
                    author: match comment.author.as_deref().and_then(item) {
                        Some(account) => crate::shared::comments::Author::Account {
                            account,
                            name: comment.author_email,
                        },
                        None => crate::shared::comments::Author::Guest { name: None },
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

fn guest_comment_thread(
    thread: refmd_web_api::GuestThread,
) -> Option<crate::shared::comments::CommentThread> {
    Some(crate::shared::comments::CommentThread {
        thread: ItemId::decode(&thread.id)?,
        resolved: thread.resolved,
        range: thread
            .range
            .map(|range| range.start as usize..range.end as usize),
        comments: thread
            .comments
            .into_iter()
            .filter_map(|comment| {
                Some(crate::shared::comments::Comment {
                    comment: ItemId::decode(&comment.id)?,
                    author: if comment.member {
                        crate::shared::comments::Author::Member
                    } else {
                        crate::shared::comments::Author::Guest {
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

impl<T: Transport> crate::shared::comments::Comments for WebBackend<T> {
    fn comments(
        &self,
        workspace: ItemId,
        resource: ItemId,
    ) -> Reply<Vec<crate::shared::comments::CommentThread>> {
        if self.is_guest() {
            return self.ask(
                Call::GuestComments {
                    resource: resource.encode(),
                },
                |answer| match answer {
                    Answer::Comments { threads } => Some(
                        threads
                            .into_iter()
                            .filter_map(guest_comment_thread)
                            .collect(),
                    ),
                    _ => None,
                },
            );
        }
        self.ask(
            Call::DocumentComments {
                workspace: workspace.encode(),
                resource: resource.encode(),
            },
            |answer| match answer {
                Answer::MemberComments { threads } => {
                    Some(threads.into_iter().filter_map(comment_thread).collect())
                }
                _ => None,
            },
        )
    }

    fn post_comment(
        &self,
        workspace: ItemId,
        resource: ItemId,
        thread: Option<ItemId>,
        range: Option<std::ops::Range<usize>>,
        text: String,
    ) -> Reply<()> {
        if self.is_guest() {
            let answer = self.transport.call(Call::GuestComment {
                resource: resource.encode(),
                thread: thread.map(|thread| thread.encode()),
                range: range.map(|range| range.start as u64..range.end as u64),
                text,
            });
            return Box::pin(async move { answer.await.map(|_| ()) });
        }
        self.done(Call::PostComment {
            workspace: workspace.encode(),
            resource: resource.encode(),
            thread: thread.map(|thread| thread.encode()),
            range: range.map(|range| range.start as u64..range.end as u64),
            text,
        })
    }

    fn edit_comment(
        &self,
        workspace: ItemId,
        resource: ItemId,
        comment: ItemId,
        text: String,
    ) -> Reply<()> {
        if self.is_guest() {
            return self.done(Call::GuestEditComment {
                resource: resource.encode(),
                comment: comment.encode(),
                text,
            });
        }
        self.done(Call::EditComment {
            workspace: workspace.encode(),
            resource: resource.encode(),
            comment: comment.encode(),
            text,
        })
    }

    fn delete_comment(&self, workspace: ItemId, resource: ItemId, comment: ItemId) -> Reply<()> {
        if self.is_guest() {
            return self.done(Call::GuestDeleteComment {
                resource: resource.encode(),
                comment: comment.encode(),
            });
        }
        self.done(Call::DeleteComment {
            workspace: workspace.encode(),
            resource: resource.encode(),
            comment: comment.encode(),
        })
    }

    fn resolve_thread(
        &self,
        workspace: ItemId,
        resource: ItemId,
        thread: ItemId,
        resolved: bool,
    ) -> Reply<()> {
        if self.is_guest() {
            return self.done(Call::GuestResolveThread {
                resource: resource.encode(),
                thread: thread.encode(),
                resolved,
            });
        }
        self.done(Call::ResolveThread {
            workspace: workspace.encode(),
            resource: resource.encode(),
            thread: thread.encode(),
            resolved,
        })
    }

    fn comment_abilities(&self) -> crate::shared::comments::Abilities {
        let comment = self
            .guest
            .borrow()
            .as_ref()
            .is_none_or(|guest| guest.can_comment);
        crate::shared::comments::Abilities {
            comment,
            edit_own: comment,
            delete_own: comment,
            resolve: comment,
        }
    }

    fn comment_mentions(&self) -> bool {
        !self.is_guest()
    }
}

fn web_version(version: crate::shared::history::DocumentVersion) -> refmd_web_api::Version {
    refmd_web_api::Version {
        peer: version.peer,
        counter: version.counter,
        at: version.at,
        author: version.author.map(|author| author.encode()),
        author_email: None,
        mine: version.mine,
        own_account: version.own_account,
    }
}

impl<T: Transport> crate::shared::history::History for WebBackend<T> {
    fn versions(
        &self,
        workspace: ItemId,
        resource: ItemId,
    ) -> Reply<crate::shared::history::Versions> {
        self.ask(
            Call::Versions {
                workspace: workspace.encode(),
                resource: resource.encode(),
            },
            |answer| match answer {
                Answer::Versions { versions, can_edit } => Some(crate::shared::history::Versions {
                    versions: versions
                        .into_iter()
                        .map(|version| {
                            (
                                crate::shared::history::DocumentVersion {
                                    peer: version.peer,
                                    counter: version.counter,
                                    at: version.at,
                                    author: version.author.as_deref().and_then(item),
                                    mine: version.mine,
                                    own_account: version.own_account,
                                },
                                version.author_email,
                            )
                        })
                        .collect(),
                    can_edit,
                }),
                _ => None,
            },
        )
    }

    fn version_text(
        &self,
        workspace: ItemId,
        resource: ItemId,
        version: crate::shared::history::DocumentVersion,
    ) -> Reply<Option<String>> {
        self.ask(
            Call::VersionText {
                workspace: workspace.encode(),
                resource: resource.encode(),
                version: web_version(version),
            },
            |answer| match answer {
                Answer::VersionText { text } => Some(text),
                _ => None,
            },
        )
    }

    fn restore_version(
        &self,
        workspace: ItemId,
        resource: ItemId,
        version: crate::shared::history::DocumentVersion,
    ) -> Reply<()> {
        self.done(Call::RestoreVersion {
            workspace: workspace.encode(),
            resource: resource.encode(),
            version: web_version(version),
        })
    }
}
