use gpui_kit::*;

use super::{DocumentEditor, EditorEvent, position};
use crate::shared::backend::Backend;

impl<B: Backend> DocumentEditor<B> {
    /// Inserts the link of an attachment at the caret as a paragraph of its
    /// own, which previews and rendered editing draw as a block: an image as
    /// the image, another file as its card.
    pub fn insert_attachment_link(
        &mut self,
        link: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cursor = self.body.read(cx).cursor();
        self.insert_attachment_link_at(cursor, link, window, cx);
    }

    /// Inserts an attachment link at byte offset `at` of the document text.
    pub fn insert_attachment_link_at(
        &mut self,
        at: usize,
        link: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editable {
            return;
        }
        let current = self.body.read(cx).value().to_string();
        let mut cursor = at.min(current.len());
        while !current.is_char_boundary(cursor) {
            cursor -= 1;
        }
        let (updated, after) = as_paragraph(&current, cursor, link);
        let caret = position(&updated, after);
        self.body.update(cx, |body, cx| {
            body.set_value(updated.clone(), window, cx);
            body.set_cursor_position(caret, window, cx);
        });
        self.save_now(cx);
    }

    /// Reads images or files from the clipboard and attaches them at
    /// `at_offset` (or the source caret when `None`). Returns `true` when the
    /// clipboard synchronously provided attachments and the caller should stop
    /// `Paste` propagation; on Web, starts an asynchronous clipboard read for
    /// images without blocking standard text paste.
    pub fn paste_clipboard_attachments(
        &mut self,
        at_offset: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.editable || self.scratch || self.backend.features().guest {
            return false;
        }
        if let Some(item) = cx.read_from_clipboard() {
            if at_offset.is_none()
                && let Some(handler) = self.paste_handler.clone()
                && handler(&item, window, cx)
            {
                return true;
            }
            let attachments = clipboard_attachments_from(&item);
            if attachments.is_empty() {
                return false;
            }
            self.attach_pasted_items(attachments, at_offset, window, cx);
            return true;
        }
        // Web: synchronous clipboard read is always None; start the async read
        // inside the same user activation so the browser grants access.
        let read = cx.read_from_clipboard_async();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Some(item)) = read.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                if at_offset.is_none()
                    && let Some(handler) = this.paste_handler.clone()
                    && handler(&item, window, cx)
                {
                    return;
                }
                let attachments = clipboard_attachments_from(&item);
                if attachments.is_empty() {
                    return;
                }
                this.attach_pasted_items(attachments, at_offset, window, cx);
            })
            .ok();
        })
        .detach();
        false
    }

    pub(crate) fn attach_pasted_items(
        &mut self,
        items: Vec<(String, Vec<u8>)>,
        at_offset: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace;
        let resource = self.resource;
        let backend = self.backend.clone();
        cx.spawn_in(window, async move |this, cx| {
            let mut next_offset = at_offset;
            for (name, bytes) in items {
                let result = backend
                    .attach_bytes(workspace, resource, name.clone(), bytes)
                    .await;
                let ok = this.update_in(cx, |this, window, cx| match result {
                    Ok((_, relative_path)) => {
                        let link = crate::shared::preview::attachment_link(&name, &relative_path);
                        let before_len = this.body.read(cx).value().len();
                        let pos = next_offset.unwrap_or_else(|| this.body.read(cx).cursor());
                        this.insert_attachment_link_at(pos, &link, window, cx);
                        if let Some(offset) = next_offset {
                            let added = this.body.read(cx).value().len().saturating_sub(before_len);
                            next_offset = Some(offset + added);
                        }
                    }
                    Err(error) => cx.emit(EditorEvent::Failed(error.into())),
                });
                if ok.is_err() {
                    break;
                }
            }
        })
        .detach();
    }
}

/// Extracts attachable images (and on native targets, copied files) from a
/// clipboard item.
pub(crate) fn clipboard_attachments_from(item: &ClipboardItem) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in item.entries() {
        match entry {
            ClipboardEntry::Image(image) if !image.bytes.is_empty() => {
                out.push((
                    pasted_image_name(image.format).to_owned(),
                    image.bytes.clone(),
                ));
            }
            #[cfg(not(target_arch = "wasm32"))]
            ClipboardEntry::ExternalPaths(paths) => {
                for path in paths.paths() {
                    if path.is_file()
                        && let Ok(bytes) = std::fs::read(path)
                        && !bytes.is_empty()
                    {
                        let name = path
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "attachment".to_owned());
                        out.push((name, bytes));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn pasted_image_name(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "pasted-image.png",
        ImageFormat::Jpeg => "pasted-image.jpg",
        ImageFormat::Webp => "pasted-image.webp",
        ImageFormat::Gif => "pasted-image.gif",
        ImageFormat::Svg => "pasted-image.svg",
        ImageFormat::Bmp => "pasted-image.bmp",
        ImageFormat::Tiff => "pasted-image.tiff",
        ImageFormat::Ico => "pasted-image.ico",
        _ => "pasted-image.png",
    }
}

/// `text` with `block` inserted at byte offset `at` as a paragraph of its
/// own, separated from the text around it by blank lines, and the offset
/// after it, where the next paragraph starts.
fn as_paragraph(text: &str, at: usize, block: &str) -> (String, usize) {
    let (before, after) = text.split_at(at);
    let lead = if before.is_empty() || before.ends_with("\n\n") {
        ""
    } else if before.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    let trail = if after.starts_with("\n\n") {
        ""
    } else if after.starts_with('\n') || after.is_empty() {
        "\n"
    } else {
        "\n\n"
    };
    let end = before.len() + lead.len() + block.len();
    let next = end + if after.is_empty() { 1 } else { 2 };
    (format!("{before}{lead}{block}{trail}{after}"), next)
}

#[cfg(test)]
mod paragraph_tests {
    use super::as_paragraph;

    #[test]
    fn images_are_inserted_as_paragraphs_of_their_own() {
        let image = "![a.png](./attachments/a.png)";
        // Into an empty document.
        assert_eq!(
            as_paragraph("", 0, image),
            (format!("{image}\n"), image.len() + 1)
        );
        // Right after a line of text, as after typing it.
        let (text, next) = as_paragraph("Look:", 5, image);
        assert_eq!(text, format!("Look:\n\n{image}\n"));
        assert_eq!(&text[next..], "");
        // In the middle of a line, which it splits.
        let (text, next) = as_paragraph("before after", 7, image);
        assert_eq!(text, format!("before \n\n{image}\n\nafter"));
        assert_eq!(&text[next..], "after");
        // Between paragraphs, adding no more blank lines than needed.
        let (text, next) = as_paragraph("one\n\ntwo", 5, image);
        assert_eq!(text, format!("one\n\n{image}\n\ntwo"));
        assert_eq!(&text[next..], "two");
        let (text, next) = as_paragraph("one\ntwo", 4, image);
        assert_eq!(text, format!("one\n\n{image}\n\ntwo"));
        assert_eq!(&text[next..], "two");
    }

    /// Files attached one after another are paragraphs of their own, each
    /// drawn as its card, not links run together in one line.
    #[test]
    fn files_attached_in_a_row_are_separate_paragraphs() {
        let (first, second) = (
            "[a.txt](./attachments/a.txt)",
            "[b.pdf](./attachments/b.pdf)",
        );
        let (text, next) = as_paragraph("Notes", 5, first);
        let (text, _) = as_paragraph(&text, next, second);
        assert_eq!(text, format!("Notes\n\n{first}\n\n{second}\n"));
    }
}
