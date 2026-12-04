//! Attaching files to the open document, and drawing attached images in the
//! preview. A document refers to an attachment as `attachment:{id}`.

use std::path::Path;

use refmd_engine::Id;
use refmd_engine::session::auth::{decode_id, encode_id};

/// The link that embeds an attachment in Markdown: an image for image files,
/// a link otherwise.
pub fn markdown_link(file: &Path, attachment: Id) -> String {
    let name = file
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "attachment".to_owned())
        .replace(['[', ']'], "");
    let image = matches!(
        file.extension()
            .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
            .as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "svg")
    );
    let prefix = if image { "!" } else { "" };
    format!("{prefix}[{name}](attachment:{})", encode_id(&attachment))
}

/// The attachment an `attachment:` URL names.
pub fn attachment_of(url: &str) -> Option<Id> {
    decode_id(url.strip_prefix("attachment:")?)
}

/// The image format of a file's contents, from its first bytes.
pub fn image_format(bytes: &[u8]) -> Option<gpui_kit::ImageFormat> {
    use gpui_kit::ImageFormat;
    if bytes.starts_with(b"\x89PNG") {
        Some(ImageFormat::Png)
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        Some(ImageFormat::Jpeg)
    } else if bytes.starts_with(b"GIF8") {
        Some(ImageFormat::Gif)
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(ImageFormat::Webp)
    } else {
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]).to_ascii_lowercase();
        (head.contains("<svg")).then_some(ImageFormat::Svg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_formats() {
        let id = Id([3; 16]);
        let link = markdown_link(Path::new("/tmp/Plan [v2].png"), id);
        assert!(link.starts_with("![Plan v2.png](attachment:"));
        assert_eq!(
            attachment_of(link.split('(').nth(1).unwrap().trim_end_matches(')')),
            Some(id)
        );
        assert!(markdown_link(Path::new("notes.pdf"), id).starts_with("[notes.pdf]"));
        assert_eq!(
            image_format(b"\x89PNG\r\n"),
            Some(gpui_kit::ImageFormat::Png)
        );
        assert_eq!(
            image_format(b"<svg xmlns=''/>"),
            Some(gpui_kit::ImageFormat::Svg)
        );
        assert_eq!(image_format(b"%PDF"), None);
    }
}
