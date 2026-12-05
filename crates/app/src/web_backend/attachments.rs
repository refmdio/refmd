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
        browser::offer(
            name,
            bytes,
            "application/octet-stream",
            browser::Offer::Download,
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
            browser::Offer::Download
        } else {
            browser::Offer::Tab
        };
        browser::offer(name, bytes, media_type, offer)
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

#[cfg(target_arch = "wasm32")]
mod browser {
    use js_sys::{Array, Function, Object, Reflect, Uint8Array};
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast as _, JsValue};

    /// How long a Blob URL opened in a tab stays valid, so the tab can load
    /// it, before its contents are released.
    const TAB_URL_LIFETIME_MS: i32 = 60_000;

    pub enum Offer {
        Download,
        Tab,
    }

    fn error(value: JsValue) -> String {
        value
            .as_string()
            .or_else(|| {
                Reflect::get(&value, &JsValue::from_str("message"))
                    .ok()
                    .and_then(|message| message.as_string())
            })
            .unwrap_or_else(|| "the browser refused".to_owned())
    }

    fn get(target: &JsValue, name: &str) -> Result<JsValue, String> {
        Reflect::get(target, &JsValue::from_str(name)).map_err(error)
    }

    fn call(target: &JsValue, name: &str, arguments: &[JsValue]) -> Result<JsValue, String> {
        let function: Function = get(target, name)?.dyn_into().map_err(error)?;
        function
            .apply(target, &arguments.iter().collect::<Array>())
            .map_err(error)
    }

    /// Offers bytes to the user: as a download named `name`, or in a new tab.
    pub fn offer(name: &str, bytes: &[u8], media_type: &str, offer: Offer) -> Result<(), String> {
        let global = js_sys::global();
        let parts = Array::of1(&Uint8Array::from(bytes));
        let options = Object::new();
        Reflect::set(&options, &"type".into(), &JsValue::from_str(media_type)).map_err(error)?;
        let blob_class: Function = get(&global, "Blob")?.dyn_into().map_err(error)?;
        let blob = Reflect::construct(&blob_class, &Array::of2(&parts, &options)).map_err(error)?;
        let url_class = get(&global, "URL")?;
        let url = call(&url_class, "createObjectURL", &[blob])?;
        match offer {
            Offer::Download => {
                let document = get(&global, "document")?;
                let link = call(&document, "createElement", &[JsValue::from_str("a")])?;
                Reflect::set(&link, &"href".into(), &url).map_err(error)?;
                Reflect::set(&link, &"download".into(), &JsValue::from_str(name)).map_err(error)?;
                call(&link, "click", &[])?;
                call(&url_class, "revokeObjectURL", &[url])?;
            }
            Offer::Tab => {
                let tab = call(&global, "open", &[url.clone(), JsValue::from_str("_blank")])?;
                if tab.is_null() || tab.is_undefined() {
                    // A browser opens tabs only right after a click; a long
                    // download can outlast that. The contents are here now,
                    // so asking again opens it at once.
                    call(&url_class, "revokeObjectURL", &[url])?;
                    return Err(crate::i18n::tr("attachments.tab_blocked").to_string());
                }
                // The new tab doesn't get a handle to this page.
                Reflect::set(&tab, &"opener".into(), &JsValue::NULL).map_err(error)?;
                let revoke = Closure::once_into_js(move || {
                    let _ = call(&url_class, "revokeObjectURL", &[url]);
                });
                call(
                    &global,
                    "setTimeout",
                    &[revoke, JsValue::from(TAB_URL_LIFETIME_MS)],
                )?;
            }
        }
        Ok(())
    }
}
