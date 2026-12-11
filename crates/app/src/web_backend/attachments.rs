//! Attachments in the web client: their contents from the engine worker,
//! which downloads the chunks this browser lacks; saving a copy as a
//! download; and opening one in a new tab from a Blob URL, which the browser
//! shows if it can, such as a PDF in its viewer, and downloads otherwise.

use std::rc::{Rc, Weak};

use refmd_web_api::{Call, Reply as Answer};

use super::{Transport, WebBackend};
use crate::shared::ItemId;
use crate::shared::attachments::{AttachmentSource, AttachmentStatus};
use crate::shared::backend::Reply;

/// The attachments of the web client's engine worker.
pub struct WebAttachments<T: Transport> {
    backend: Weak<WebBackend<T>>,
}

impl<T: Transport> WebAttachments<T> {
    pub fn new(backend: &Rc<WebBackend<T>>) -> Self {
        Self {
            backend: Rc::downgrade(backend),
        }
    }

    fn backend(&self) -> Result<Rc<WebBackend<T>>, String> {
        self.backend
            .upgrade()
            .ok_or_else(|| crate::i18n::tr("web.unexpected").to_string())
    }
}

impl<T: Transport> AttachmentSource for WebAttachments<T> {
    fn status(&self, workspace: ItemId, attachment: ItemId) -> Reply<Option<AttachmentStatus>> {
        let backend = match self.backend() {
            Ok(backend) => backend,
            Err(error) => return Box::pin(futures::future::ready(Err(error))),
        };
        backend.ask(
            Call::AttachmentStatus {
                workspace: workspace.encode(),
                attachment: attachment.encode(),
            },
            |answer| match answer {
                Answer::AttachmentStatus { status } => {
                    Some(status.map(|status| AttachmentStatus {
                        chunks: status.chunks,
                        held: status.held,
                        size: status.size,
                    }))
                }
                _ => None,
            },
        )
    }

    fn data(&self, workspace: ItemId, attachment: ItemId) -> Reply<Option<Vec<u8>>> {
        let backend = match self.backend() {
            Ok(backend) => backend,
            Err(error) => return Box::pin(futures::future::ready(Err(error))),
        };
        let answer = backend.ask(
            Call::Attachment {
                workspace: workspace.encode(),
                attachment: attachment.encode(),
            },
            |answer| match answer {
                Answer::Attachment { data } => Some(data),
                _ => None,
            },
        );
        Box::pin(async move {
            match answer.await? {
                Some(data) => refmd_web_api::decode_bytes(&data)
                    .map(Some)
                    .ok_or_else(|| crate::i18n::tr("preview.attachment_unreadable").to_string()),
                None => Ok(None),
            }
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    /// What the browser was asked to do with files, in tests.
    pub static OFFERED: std::cell::RefCell<Vec<(&'static str, String, usize)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Offers an attachment's contents as a download named `name`.
pub fn save(name: &str, bytes: &[u8]) -> Result<(), String> {
    #[cfg(target_arch = "wasm32")]
    {
        super::browser_io::offer(
            name,
            bytes,
            "application/octet-stream",
            super::browser_io::Offer::Download,
        )
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        OFFERED.with(|offered| {
            offered
                .borrow_mut()
                .push(("save", name.to_owned(), bytes.len()))
        });
        Ok(())
    }
}

/// Opens an attachment's contents in a new tab.
pub fn open(name: &str, bytes: &[u8]) -> Result<(), String> {
    #[cfg(target_arch = "wasm32")]
    {
        let media_type = crate::shared::attachments::media_type(name);
        let offer = if media_type == "application/octet-stream" {
            // A browser can't show it, so it is downloaded.
            super::browser_io::Offer::Download
        } else {
            super::browser_io::Offer::Tab
        };
        super::browser_io::offer(name, bytes, media_type, offer)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        OFFERED.with(|offered| {
            offered
                .borrow_mut()
                .push(("open", name.to_owned(), bytes.len()))
        });
        Ok(())
    }
}
