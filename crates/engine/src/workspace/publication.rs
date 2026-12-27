//! Publishing documents as plaintext web pages (sync, section 8.4): the
//! Markdown text, with attached images included as `data:` URLs, and a
//! request signed by this device that binds the text's hash.
//!
//! A client first takes a [`PublicationDraft`], may replace parts of its text
//! (such as diagrams drawn as images), and then signs the final text with
//! [`Engine::sign_publication`], so that the request binds exactly what is
//! published.

use std::collections::BTreeMap;

use base64ct::{Base64, Encoding};
use refmd_protocol::sync::{ServerOperation, ServerRequest, publication_hash};
use refmd_protocol::wire::{Id, Timestamp};

use crate::{Engine, Error};

/// The text of a document to publish, before the client finishes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicationDraft {
    pub title: String,
    /// The Markdown text with attached images inlined as `data:` URLs.
    pub markdown: String,
}

/// A publication ready to send.
#[cfg(test)]
pub struct Publication {
    pub title: String,
    pub markdown: String,
    pub request: ServerRequest,
}

impl Engine {
    fn may_publish(&self, workspace: Id) -> Result<(), Error> {
        let permitted = self.permissions(workspace).is_some_and(|permissions| {
            permissions.contains(refmd_protocol::authorization::Permission::Publish)
        });
        if permitted {
            Ok(())
        } else {
            Err(Error::Refused("forbidden"))
        }
    }

    /// The draft of a document's publication: its title and its Markdown with
    /// attached images inlined.
    pub fn publication_draft(
        &self,
        workspace: Id,
        resource: Id,
    ) -> Result<PublicationDraft, Error> {
        self.may_publish(workspace)?;
        let title = self
            .all_documents(workspace)?
            .into_iter()
            .find(|document| document.resource == resource)
            .map(|document| document.title)
            .ok_or(Error::NoWorkspace)?;
        let text = self.document_text(workspace, resource)?;
        let attachments = self.document_attachments(workspace, resource)?;
        let markdown = inline_attachments(&text, &attachments, |attachment| {
            self.attachment_data(workspace, attachment)
                .ok()
                .flatten()
                .map(|data| data.to_vec())
        });
        Ok(PublicationDraft { title, markdown })
    }

    /// The signed `publish` request for the final Markdown of a document's
    /// publication, binding its hash.
    pub(crate) fn sign_publication(
        &self,
        workspace: Id,
        resource: Id,
        markdown: &str,
        created: Timestamp,
    ) -> Result<ServerRequest, Error> {
        self.may_publish(workspace)?;
        self.sign_server_request(
            workspace,
            resource,
            ServerOperation::Publish,
            Some(publication_hash(markdown.as_bytes())),
            created,
        )
    }

    /// Prepares the publication of a document as it is: its draft, signed.
    #[cfg(test)]
    pub(crate) fn prepare_publication(
        &self,
        workspace: Id,
        resource: Id,
        created: Timestamp,
    ) -> Result<Publication, Error> {
        let draft = self.publication_draft(workspace, resource)?;
        let request = self.sign_publication(workspace, resource, &draft.markdown, created)?;
        Ok(Publication {
            title: draft.title,
            markdown: draft.markdown,
            request,
        })
    }

    /// The signed request that withdraws a document's publication.
    pub(crate) fn withdraw_request(
        &self,
        workspace: Id,
        resource: Id,
        created: Timestamp,
    ) -> Result<ServerRequest, Error> {
        self.sign_server_request(
            workspace,
            resource,
            ServerOperation::Withdraw,
            None,
            created,
        )
    }
}

/// Replaces relative attachment image URLs (`./attachments/<name>` or
/// `attachments/<name>`) with `data:` URLs of the attachments this device
/// holds; others are left as they are, and the server shows nothing for them.
pub(crate) fn inline_attachments(
    text: &str,
    attachments: &BTreeMap<String, Id>,
    data: impl Fn(Id) -> Option<Vec<u8>>,
) -> String {
    refmd_markdown::syntax::map_outside_code(text, |chunk| {
        let mut out = String::with_capacity(chunk.len());
        let mut rest = chunk;
        while let Some(index) = rest.find("](") {
            let (before, after) = rest.split_at(index + 2);
            out.push_str(before);
            let url_end = after.find(')').unwrap_or(after.len());
            let url = &after[..url_end];
            let key = url.trim().strip_prefix("./").unwrap_or(url.trim());
            let id = key
                .strip_prefix("attachments/")
                .filter(|name| !name.is_empty() && !name.contains("..") && !name.contains('\\'))
                .and_then(|_| attachments.get(key).copied());
            match id.and_then(&data) {
                Some(bytes) => {
                    out.push_str("data:");
                    out.push_str(media_type(&bytes));
                    out.push_str(";base64,");
                    out.push_str(&Base64::encode_string(&bytes));
                }
                None => out.push_str(url),
            }
            rest = &after[url_end..];
        }
        out.push_str(rest);
        out
    })
}

fn media_type(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG") {
        "image/png"
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF8") {
        "image/gif"
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if String::from_utf8_lossy(&bytes[..bytes.len().min(512)]).contains("<svg") {
        "image/svg+xml"
    } else {
        "application/octet-stream"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::KIND_MARKDOWN;
    use crate::store::{DatabaseKey, Store};
    use crate::testing::LocalServer;

    #[test]
    fn inlines_attached_images() {
        let id = Id([1; 16]);
        let attachments = BTreeMap::from([("attachments/logo.png".to_owned(), id)]);
        let text = "A ![logo](./attachments/logo.png) and ![x](./attachments/missing.png).";
        let out = inline_attachments(text, &attachments, |attachment| {
            (attachment == id).then(|| b"\x89PNG data".to_vec())
        });
        assert!(out.starts_with("A ![logo](data:image/png;base64,"));
        assert!(out.ends_with("![x](./attachments/missing.png)."));
    }

    #[test]
    fn publication_requests_bind_the_published_text() {
        let mut server = LocalServer::default();
        let mut alice =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        alice.create_account(1).unwrap();
        server.sync(&mut alice).unwrap();
        let workspace = alice.create_workspace("Notes", 2).unwrap();
        server.sync(&mut alice).unwrap();
        let plan = alice
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        alice
            .set_document_text(workspace, plan, "# Plan", 3)
            .unwrap();
        server.sync(&mut alice).unwrap();
        let publication = alice.prepare_publication(workspace, plan, 4).unwrap();
        assert_eq!(publication.title, "Plan");
        assert_eq!(publication.markdown, "# Plan");
        assert_eq!(publication.request.tbs.operation, ServerOperation::Publish);
        assert_eq!(publication.request.tbs.content, publication_hash(b"# Plan"));
        let withdraw = alice.withdraw_request(workspace, plan, 5).unwrap();
        assert_eq!(withdraw.tbs.operation, ServerOperation::Withdraw);

        // A client that finishes the draft, such as by drawing diagrams as
        // images, signs the text it sends, not the draft.
        let draft = alice.publication_draft(workspace, plan).unwrap();
        assert_eq!(draft.markdown, "# Plan");
        let finished = "# Plan\n\n![graph TD](data:image/png;base64,AAAA)";
        let request = alice
            .sign_publication(workspace, plan, finished, 6)
            .unwrap();
        assert_eq!(request.tbs.content, publication_hash(finished.as_bytes()));
        assert_ne!(
            request.tbs.content,
            publication_hash(draft.markdown.as_bytes())
        );
    }
}
