//! Publishing documents as plaintext web pages (sync, section 8.4): the
//! Markdown text, with attached images included as `data:` URLs, and a
//! request signed by this device that binds the text's hash.

use base64ct::{Base64, Encoding};
use refmd_protocol::sync::{ServerOperation, ServerRequest, publication_hash};
use refmd_protocol::wire::{Id, Timestamp};

use crate::{Engine, Error};

/// A publication ready to send.
pub struct Publication {
    pub title: String,
    pub markdown: String,
    pub request: ServerRequest,
}

impl Engine {
    /// Prepares the publication of a document: its title, its Markdown with
    /// attached images inlined, and the signed `publish` request.
    pub fn prepare_publication(
        &self,
        workspace: Id,
        resource: Id,
        created: Timestamp,
    ) -> Result<Publication, Error> {
        let permitted = self.permissions(workspace).is_some_and(|permissions| {
            permissions.contains(refmd_protocol::authorization::Permission::Publish)
        });
        if !permitted {
            return Err(Error::Refused("forbidden"));
        }
        let title = self
            .all_documents(workspace)?
            .into_iter()
            .find(|document| document.resource == resource)
            .map(|document| document.title)
            .ok_or(Error::NoWorkspace)?;
        let text = self.document_text(workspace, resource)?;
        let markdown = inline_attachments(&text, |attachment| {
            self.attachment_data(workspace, attachment)
                .ok()
                .flatten()
                .map(|data| data.to_vec())
        });
        let request = self.sign_server_request(
            workspace,
            resource,
            ServerOperation::Publish,
            Some(publication_hash(markdown.as_bytes())),
            created,
        )?;
        Ok(Publication {
            title,
            markdown,
            request,
        })
    }

    /// The signed request that withdraws a document's publication.
    pub fn withdraw_request(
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

/// Replaces `attachment:` image URLs with `data:` URLs of the attachments
/// this device holds; others are left as they are, and the server shows
/// nothing for them.
pub fn inline_attachments(text: &str, data: impl Fn(Id) -> Option<Vec<u8>>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find("](attachment:") {
        let (before, after) = rest.split_at(index + 2);
        out.push_str(before);
        let url_end = after.find(')').unwrap_or(after.len());
        let url = &after[..url_end];
        let id = url.strip_prefix("attachment:").and_then(|encoded| {
            base64ct::Base64UrlUnpadded::decode_vec(encoded)
                .ok()
                .and_then(|bytes| bytes.try_into().ok())
                .map(Id)
        });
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
        let encoded = base64ct::Base64UrlUnpadded::encode_string(&id.0);
        let text = format!("A ![logo](attachment:{encoded}) and ![x](attachment:missing).");
        let out = inline_attachments(&text, |attachment| {
            (attachment == id).then(|| b"\x89PNG data".to_vec())
        });
        assert!(out.starts_with("A ![logo](data:image/png;base64,"));
        assert!(out.ends_with("![x](attachment:missing)."));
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
    }
}
