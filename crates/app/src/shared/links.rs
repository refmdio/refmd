//! Links and images in content that other people or plugins wrote (threat
//! model, section 3, C11). Every view that draws such content goes through
//! [`guard`]:
//!
//! - A link to a RefMD document, `refmd://items/{workspace}/{item}`, opens the
//!   document in the application.
//! - An `http`, `https`, or `mailto` link opens only after the user confirms
//!   it in a dialog that shows the whole address. Addresses with user
//!   information, control characters, or invisible formatting characters are
//!   refused, since they can make an address look like another.
//! - A link to an attachment, `./attachments/{name}` (or `attachments/{name}`),
//!   shows the file with its actions, which ask before writing it without
//!   encryption.
//! - Every other link, such as `javascript:`, `file:`, or `data:`, is refused.
//! - Resting the pointer on a link to a document shows a preview of it
//!   ([`on_document_hover`]); on an address, the address itself.
//! - Images are drawn only from `data:` URLs: SVG images after sanitizing,
//!   raster images only when their header shows a bounded size. Images on
//!   other servers are not fetched, since fetching them would tell those
//!   servers who reads the document and when.

use crate::shared::theme_parts::alert_part;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::text::TextView;
use gpui_kit::*;
use refmd_plugins::sanitize::{decode_data_url, raster_size, sanitize_svg};
use sha2::{Digest as _, Sha256};

use super::model::ItemId;
use crate::i18n::{tr, tr_with};

/// The prefix of links to RefMD documents and folders.
pub const DOCUMENT_LINK_PREFIX: &str = "refmd://items/";

/// The longest address a link may have.
const MAX_URL: usize = 8 * 1024;

/// What clicking a link does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    /// Opens a document of the user's workspaces in the application.
    Document { workspace: ItemId, item: ItemId },
    /// Opens the address in the system's browser or mail client, after the
    /// user confirms it.
    External(String),
    /// Shows an attachment of the document (normalized key `attachments/<name>`)
    /// with its actions.
    Attachment(String),
    /// Nothing happens but a notice.
    Refused,
}

/// The link to a document.
pub fn document_link(workspace: ItemId, item: ItemId) -> String {
    format!(
        "{DOCUMENT_LINK_PREFIX}{}/{}",
        workspace.encode(),
        item.encode()
    )
}

/// Decides what a link in content does.
pub fn classify(url: &str) -> LinkTarget {
    let url = url.trim();
    if url.is_empty() || url.len() > MAX_URL || url.chars().any(deceptive) {
        return LinkTarget::Refused;
    }
    if let Some(rest) = strip_prefix_ignoring_case(url, DOCUMENT_LINK_PREFIX) {
        return match rest.split_once('/') {
            Some((workspace, item)) => match (ItemId::decode(workspace), ItemId::decode(item)) {
                (Some(workspace), Some(item)) => LinkTarget::Document { workspace, item },
                _ => LinkTarget::Refused,
            },
            None => LinkTarget::Refused,
        };
    }
    if let Some(key) = super::preview::attachment_key(url) {
        return LinkTarget::Attachment(key.to_owned());
    }
    let Some((scheme, rest)) = url.split_once(':') else {
        return LinkTarget::Refused;
    };
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" => {
            let Some(authority) = rest.strip_prefix("//") else {
                return LinkTarget::Refused;
            };
            let host = authority.split(['/', '?', '#']).next().unwrap_or_default();
            if host.is_empty() || host.contains('@') || host.contains('\\') {
                return LinkTarget::Refused;
            }
            LinkTarget::External(url.to_owned())
        }
        "mailto" if !rest.is_empty() => LinkTarget::External(url.to_owned()),
        _ => LinkTarget::Refused,
    }
}

/// Characters that hide or reorder what an address shows.
fn deceptive(character: char) -> bool {
    character.is_control()
        || character.is_whitespace()
        || matches!(
            character,
            '\u{00ad}'
                | '\u{061c}'
                | '\u{115f}'
                | '\u{1160}'
                | '\u{180e}'
                | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206f}'
                | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{fff9}'..='\u{fffb}'
        )
}

fn strip_prefix_ignoring_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

/// Opens the document a link names, in one window.
type OpenDocument = Rc<dyn Fn(ItemId, ItemId, &mut Window, &mut App)>;

/// Opens documents that links name, for the workbench of each window.
#[derive(Default)]
struct DocumentLinks(HashMap<WindowId, OpenDocument>);

impl Global for DocumentLinks {}

/// Lets document links clicked in `window` open documents through `open`.
pub fn on_document_link(
    window: &Window,
    cx: &mut App,
    open: impl Fn(ItemId, ItemId, &mut Window, &mut App) + 'static,
) {
    let id = window.window_handle().window_id();
    cx.default_global::<DocumentLinks>()
        .0
        .insert(id, Rc::new(open));
}

/// Opens a document named by a `[[Title]]` / `[[Title#Heading]]` wikilink.
type OpenWikiLink = Rc<dyn Fn(&str, &mut Window, &mut App)>;

#[derive(Default)]
struct WikiLinks(HashMap<WindowId, OpenWikiLink>);

impl Global for WikiLinks {}

/// Lets wikilinks clicked in `window` open documents through `open`.
pub fn on_wikilink(
    window: &Window,
    cx: &mut App,
    open: impl Fn(&str, &mut Window, &mut App) + 'static,
) {
    let id = window.window_handle().window_id();
    cx.default_global::<WikiLinks>().0.insert(id, Rc::new(open));
}

/// Opens a `[[Title]]` wikilink using the window's registered workbench handler.
pub fn activate_wikilink(target: &str, window: &mut Window, cx: &mut App) {
    let id = window.window_handle().window_id();
    match cx
        .try_global::<WikiLinks>()
        .and_then(|links| links.0.get(&id).cloned())
    {
        Some(open) => open(target, window, cx),
        None => window.push_notification(tr("links.unavailable"), cx),
    }
}

/// What resting the pointer on a link to a document does in a window: told
/// the document and where the pointer is, in each frame while it is there.
type HoverDocument = Rc<dyn Fn(ItemId, ItemId, Point<Pixels>, &mut Window, &mut App)>;

#[derive(Default)]
struct DocumentHovers(HashMap<WindowId, HoverDocument>);

impl Global for DocumentHovers {}

/// Lets resting the pointer on document links in `window` preview the
/// documents through `hover`.
pub fn on_document_hover(
    window: &Window,
    cx: &mut App,
    hover: impl Fn(ItemId, ItemId, Point<Pixels>, &mut Window, &mut App) + 'static,
) {
    let id = window.window_handle().window_id();
    cx.default_global::<DocumentHovers>()
        .0
        .insert(id, Rc::new(hover));
}

/// Opens a tag search when the user clicks an inline `#tag` or tag chip.
type OpenTag = Rc<dyn Fn(&str, &mut Window, &mut App)>;

#[derive(Default)]
struct TagClicks(HashMap<WindowId, OpenTag>);

impl Global for TagClicks {}

/// Lets `#tag` clicks in `window` open a tag search through `open`.
pub fn on_tag_click(
    window: &Window,
    cx: &mut App,
    open: impl Fn(&str, &mut Window, &mut App) + 'static,
) {
    let id = window.window_handle().window_id();
    cx.default_global::<TagClicks>().0.insert(id, Rc::new(open));
}

/// Runs the window's registered `#tag` click handler.
pub fn activate_tag(tag: &str, window: &mut Window, cx: &mut App) {
    let id = window.window_handle().window_id();
    if let Some(open) = cx
        .try_global::<TagClicks>()
        .and_then(|clicks| clicks.0.get(&id).cloned())
    {
        open(tag, window, cx);
    }
}

/// Removes the document link and hover handlers registered for `window`.
pub fn clear_handlers(window: &Window, cx: &mut App) {
    let id = window.window_handle().window_id();
    cx.default_global::<DocumentLinks>().0.remove(&id);
    cx.default_global::<WikiLinks>().0.remove(&id);
    cx.default_global::<TagClicks>().0.remove(&id);
    cx.default_global::<DocumentHovers>().0.remove(&id);
}

/// What a text view shows while the pointer rests on a link: for a link to
/// a document, nothing of its own, but it tells the window, whose preview
/// card stays while the pointer is on the link or the card, unlike a
/// tooltip (WCAG 1.4.13); for an address, the address, so that the user
/// sees where it leads.
/// Reports a pointer hovering over a document link directly (without waiting
/// for GPUI's tooltip delay), so page preview cards follow the configured
/// hover delay once.
pub(crate) fn notify_document_hover(
    url: &str,
    pointer: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    if let LinkTarget::Document { workspace, item } = classify(url) {
        let id = window.window_handle().window_id();
        if let Some(hover) = cx
            .try_global::<DocumentHovers>()
            .and_then(|hovers| hovers.0.get(&id).cloned())
        {
            hover(workspace, item, pointer, window, cx);
        }
    }
}

pub(crate) fn hover_tooltip(url: &SharedString, window: &mut Window, cx: &mut App) -> AnyView {
    match classify(url) {
        LinkTarget::Document { workspace, item } => {
            cx.new(|_| HoverReporter(Some((workspace, item)))).into()
        }
        LinkTarget::External(url) => {
            gpui_kit::component::tooltip::Tooltip::new(url).build(window, cx)
        }
        LinkTarget::Attachment(_) | LinkTarget::Refused => cx.new(|_| HoverReporter(None)).into(),
    }
}

/// Tells the window the document whose link the pointer rests on, each time
/// the text view draws its tooltip.
struct HoverReporter(Option<(ItemId, ItemId)>);

impl Render for HoverReporter {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((workspace, item)) = self.0 {
            let id = window.window_handle().window_id();
            if let Some(hover) = cx
                .try_global::<DocumentHovers>()
                .and_then(|hovers| hovers.0.get(&id).cloned())
            {
                hover(workspace, item, window.mouse_position(), window, cx);
            }
        }
        div()
    }
}

/// Does what clicking `url` in content does.
pub fn activate(url: &str, window: &mut Window, cx: &mut App) {
    if let Some(tag) = url.strip_prefix("#tag:") {
        return activate_tag(tag, window, cx);
    }
    if let LinkTarget::Attachment(key) = classify(url) {
        return super::attachments::activate_by_key(
            key,
            super::attachments::Request::Choose,
            window,
            cx,
        );
    }
    activate_with(url, |_| true, window, cx);
}

/// Does what clicking `url` does, opening external addresses only when
/// `external_allowed` accepts them, as for plugin views, which may open only
/// the origins they were granted. Attachment links are refused here: plugin
/// views don't offer the user's files.
pub fn activate_with(
    url: &str,
    external_allowed: impl Fn(&str) -> bool,
    window: &mut Window,
    cx: &mut App,
) {
    match classify(url) {
        LinkTarget::Document { workspace, item } => {
            let id = window.window_handle().window_id();
            match cx
                .try_global::<DocumentLinks>()
                .and_then(|links| links.0.get(&id).cloned())
            {
                Some(open) => open(workspace, item, window, cx),
                None => window.push_notification(tr("links.unavailable"), cx),
            }
        }
        LinkTarget::External(url) if external_allowed(&url) => confirm(url, window, cx),
        LinkTarget::External(_) | LinkTarget::Attachment(_) | LinkTarget::Refused => {
            window.push_notification(tr("links.refused"), cx)
        }
    }
}

/// Asks before opening an address outside the application.
fn confirm(url: String, window: &mut Window, cx: &mut App) {
    window.open_alert_dialog(
        cx,
        alert_part(move |alert, _, _| {
            let url = url.clone();
            alert
                .title(tr("links.open_title"))
                .description(tr_with("links.open_description", &[("url", &url)]))
                .confirm()
                .ok_text(tr("links.open"))
                .cancel_text(tr("common.cancel"))
                .on_ok(move |_, _, cx| {
                    cx.open_url(&url);
                    true
                })
        }),
    );
}

/// Applies the link and image policy to a view of content.
pub fn guard(view: TextView) -> TextView {
    view.on_link_click(|url, _, window, cx| activate(url, window, cx))
        .image_source(image_source)
        .link_tooltip(hover_tooltip)
}

/// Applies the policy to a plugin's view, which may open only addresses that
/// `external_allowed` accepts.
#[cfg(test)]
pub fn guard_with(
    view: TextView,
    external_allowed: impl Fn(&str) -> bool + Send + Sync + 'static,
) -> TextView {
    let external_allowed = Arc::new(external_allowed);
    view.on_link_click(move |url, _, window, cx| {
        let allowed = external_allowed.clone();
        activate_with(url, move |url| allowed(url), window, cx)
    })
    .image_source(image_source)
    .link_tooltip(hover_tooltip)
}

/// The image drawn for an image in content: only images carried in `data:`
/// URLs, checked before they are decoded.
pub fn image_source(uri: &SharedUri) -> ImageSource {
    ImageSource::Image(content_image(uri.as_ref()).unwrap_or_else(placeholder))
}

#[derive(Default)]
struct ContentImageLru {
    entries: HashMap<[u8; 32], (Option<Arc<Image>>, usize)>,
    order: Vec<[u8; 32]>,
    total_bytes: usize,
}

impl ContentImageLru {
    const MAX_ENTRIES: usize = 64;
    const MAX_BYTES: usize = 32 * 1024 * 1024;

    fn get(&mut self, key: &[u8; 32]) -> Option<Option<Arc<Image>>> {
        let image = self.entries.get(key)?.0.clone();
        if let Some(pos) = self.order.iter().position(|existing| existing == key) {
            self.order.remove(pos);
            self.order.push(*key);
        }
        Some(image)
    }

    fn insert(&mut self, key: [u8; 32], image: Option<Arc<Image>>) {
        let bytes = image.as_ref().map_or(0, |img| img.bytes().len());
        if bytes > Self::MAX_BYTES {
            return;
        }
        if let Some((_, old_bytes)) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old_bytes);
            if let Some(pos) = self.order.iter().position(|existing| existing == &key) {
                self.order.remove(pos);
            }
        }
        while (self.entries.len() >= Self::MAX_ENTRIES
            || self.total_bytes.saturating_add(bytes) > Self::MAX_BYTES)
            && !self.order.is_empty()
        {
            let oldest = self.order.remove(0);
            if let Some((_, evicted_bytes)) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted_bytes);
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.insert(key, (image, bytes));
        self.order.push(key);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.total_bytes = 0;
    }
}

static CONTENT_IMAGE_CACHE: OnceLock<Mutex<ContentImageLru>> = OnceLock::new();

/// Clears cached decoded `data:` URL images (called on sign-out or account
/// switch so no previous account's images remain in memory).
pub fn clear_image_cache() {
    if let Some(cache) = CONTENT_IMAGE_CACHE.get()
        && let Ok(mut guard) = cache.lock()
    {
        guard.clear();
    }
}

/// The image a `data:` URL carries, sanitized, or `None` if it is not drawn.
pub fn content_image(url: &str) -> Option<Arc<Image>> {
    let key: [u8; 32] = Sha256::digest(url.as_bytes()).into();
    let cache = CONTENT_IMAGE_CACHE.get_or_init(Default::default);
    if let Some(image) = cache.lock().ok()?.get(&key) {
        return image;
    }
    let image = decode_content_image(url);
    if let Ok(mut cache) = cache.lock() {
        cache.insert(key, image.clone());
    }
    image
}

fn decode_content_image(url: &str) -> Option<Arc<Image>> {
    let (media_type, bytes) = decode_data_url(url)?;
    if media_type == "image/svg+xml" {
        let svg = sanitize_svg(std::str::from_utf8(&bytes).ok()?).ok()?;
        return Some(Arc::new(Image::from_bytes(
            ImageFormat::Svg,
            svg.into_bytes(),
        )));
    }
    raster_image(bytes)
}

/// A PNG, JPEG, GIF, or WebP image whose header shows a size small enough to
/// decode, recognized from its bytes.
pub fn raster_image(bytes: Vec<u8>) -> Option<Arc<Image>> {
    let format = if bytes.starts_with(b"\x89PNG") {
        ImageFormat::Png
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        ImageFormat::Jpeg
    } else if bytes.starts_with(b"GIF8") {
        ImageFormat::Gif
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        ImageFormat::Webp
    } else {
        return None;
    };
    raster_size(&bytes)
        .filter(|size| size.fits())
        .map(|_| Arc::new(Image::from_bytes(format, bytes)))
}

/// What stands in for an image that is not drawn.
fn placeholder() -> Arc<Image> {
    static PLACEHOLDER: OnceLock<Arc<Image>> = OnceLock::new();
    PLACEHOLDER
        .get_or_init(|| {
            Arc::new(Image::from_bytes(
                ImageFormat::Svg,
                br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="28" viewBox="0 0 40 28"><rect x="0.5" y="0.5" width="39" height="27" rx="3" fill="none" stroke="#9ca3af"/><path d="M8 21l8-9 6 6 4-4 6 7" fill="none" stroke="#9ca3af"/><path d="M4 25L36 3" stroke="#9ca3af"/></svg>"##
                    .to_vec(),
            ))
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::{LinkTarget, classify, content_image, document_link, raster_image};
    use crate::shared::model::ItemId;

    #[test]
    fn links_are_classified() {
        let workspace = ItemId([1; 16]);
        let item = ItemId([2; 16]);
        assert_eq!(
            classify(&document_link(workspace, item)),
            LinkTarget::Document { workspace, item }
        );
        assert_eq!(
            classify("https://example.com/a?b#c"),
            LinkTarget::External("https://example.com/a?b#c".into())
        );
        assert_eq!(
            classify("mailto:someone@example.com"),
            LinkTarget::External("mailto:someone@example.com".into())
        );
        assert_eq!(
            classify("./attachments/report.pdf"),
            LinkTarget::Attachment("attachments/report.pdf".into())
        );
        assert_eq!(
            classify("attachments/report.pdf"),
            LinkTarget::Attachment("attachments/report.pdf".into())
        );
        for refused in [
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,<script>",
            "smb://server/share",
            "vscode://file/x",
            "ms-settings:",
            "./attachments/../secret.txt",
            "attachments/",
            "other.md",
            "#heading",
            "https://bank.example@evil.example/",
            "https:///no-host",
            "https://exa\u{202e}mple.com",
            "https://example.com/\u{200b}x",
            "https://example.com/a b",
            "refmd://items/not-an-id/x",
        ] {
            assert_eq!(classify(refused), LinkTarget::Refused, "{refused}");
        }
    }

    #[test]
    fn only_data_images_are_drawn() {
        let png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
        assert!(content_image(png).is_some());
        assert!(content_image("https://tracker.example/pixel.png").is_none());
        assert!(content_image("file:///home/user/photo.png").is_none());

        // An SVG image is sanitized.
        let svg = "data:image/svg+xml;utf8,%3Csvg xmlns='http://www.w3.org/2000/svg' width='9' height='9'%3E%3Cscript%3Ealert(1)%3C/script%3E%3Cimage href='file:///etc/x.png'/%3E%3C/svg%3E";
        let image = content_image(svg).expect("drawn");
        let text = String::from_utf8_lossy(image.bytes());
        assert!(
            !text.contains("script") && !text.contains("file:"),
            "{text}"
        );

        // A raster image whose header claims too many pixels is not decoded.
        let mut huge = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        huge.extend_from_slice(&100_000u32.to_be_bytes());
        huge.extend_from_slice(&100_000u32.to_be_bytes());
        huge.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        assert!(raster_image(huge).is_none());
    }

    /// A view of content whose first line is a link.
    struct Probe {
        text: gpui_kit::SharedString,
        plugin: bool,
    }

    impl gpui_kit::Render for Probe {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            _: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            use gpui_kit::base::TestSupportExt as _;
            use gpui_kit::{InteractiveElement as _, ParentElement as _, Styled as _};
            let view =
                gpui_kit::component::text::TextView::markdown("probe-text", self.text.clone());
            let view = if self.plugin {
                super::guard_with(view, |url| url.starts_with("https://granted.example/"))
            } else {
                super::guard(view)
            };
            gpui_kit::div()
                .id("probe")
                .test_support()
                .size_full()
                .child(view)
        }
    }

    /// Opens `text` in a window and clicks its first characters.
    fn click_first_link(
        cx: &mut gpui_kit::TestAppContext,
        text: &str,
        plugin: bool,
    ) -> gpui_kit::AnyWindowHandle {
        use gpui_kit::AppContext as _;
        use gpui_kit::test::TestWindowExt as _;
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        let text = gpui_kit::SharedString::from(text.to_owned());
        let (handle, _) = crate::shared::open_test_window(Default::default(), cx, |_, cx| {
            cx.new(|_| Probe { text, plugin })
        })
        .expect("open test window");
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click_at(
                "probe",
                gpui_kit::point(gpui_kit::px(6.), gpui_kit::px(8.)),
                cx,
            );
        })
        .unwrap();
        cx.run_until_parked();
        handle
    }

    fn confirm(cx: &mut gpui_kit::TestAppContext, handle: gpui_kit::AnyWindowHandle) {
        use gpui_kit::AppContext as _;
        use gpui_kit::test::TestWindowExt as _;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("ok", cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn script_and_file_links_never_open(cx: &mut gpui_kit::TestAppContext) {
        for text in [
            "[run](javascript:alert(1))",
            "[file](file:///etc/passwd)",
            "[share](smb://server/share)",
        ] {
            click_first_link(cx, text, false);
            assert_eq!(cx.opened_url(), None, "{text}");
        }
    }

    #[gpui_kit::test]
    fn web_links_open_after_confirmation(cx: &mut gpui_kit::TestAppContext) {
        let handle = click_first_link(cx, "[site](https://example.com/page)", false);
        assert_eq!(cx.opened_url(), None, "opened without asking");
        confirm(cx, handle);
        assert_eq!(cx.opened_url().as_deref(), Some("https://example.com/page"));
    }

    #[gpui_kit::test]
    fn plugin_views_open_only_granted_origins(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        use gpui_kit::test::TestWindowExt as _;
        let handle = click_first_link(cx, "[elsewhere](https://other.example/x)", true);
        let asked = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.try_find("ok").is_some()
            })
            .unwrap();
        assert!(
            !asked,
            "an origin the plugin was not granted is not offered"
        );
        assert_eq!(cx.opened_url(), None);

        let handle = click_first_link(cx, "[repository](https://granted.example/team/x)", true);
        confirm(cx, handle);
        assert_eq!(
            cx.opened_url().as_deref(),
            Some("https://granted.example/team/x")
        );
    }
}
