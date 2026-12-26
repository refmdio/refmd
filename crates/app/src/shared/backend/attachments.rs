//! Attached files that aren't images: the card the preview and rendered
//! editing draw for them, the actions on them (save a copy, open it in
//! another application), and the preview of text files. Images are drawn by
//! [`super::preview`].
//!
//! Saving or opening a file writes its contents without encryption, so both
//! ask first, on a protected surface (themes section 8). The contents come
//! from the client's [`AttachmentSource`], which downloads the chunks this
//! device lacks.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogClose, DialogFooter};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;
pub use refmd_markdown::media::media_type;
use refmd_markdown::media::{TEXT_FILES, extension};

use crate::i18n::{tr, tr_with};
use crate::shared::backend::{Reply, settle_in};
use crate::shared::model::ItemId;
use crate::shared::theme_parts::{
    PartName, SafeTone, Themed as _, content_chain, dialog_part, protected_alert, safe_text, within,
};
use crate::shared::workbench::{Hooks, Workbench};

/// The largest text file whose contents the preview shows.
pub const TEXT_PREVIEW_LIMIT: usize = 256 * 1024;
/// The lines of a text file shown before "Show more".
pub const PREVIEW_LINES: usize = 40;
/// The size of one chunk of an attachment's contents.
const CHUNK: u64 = 1024 * 1024;

/// What this device holds of an attachment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttachmentStatus {
    /// The chunks the signed manifest names.
    pub chunks: u32,
    /// The chunks this device holds.
    pub held: u32,
    /// The size of the contents, once every chunk is here.
    pub size: Option<u64>,
}

/// What a client's engine answers about attachments.
pub trait AttachmentSource: 'static {
    /// What this device holds of an attachment, without downloading it;
    /// `None` if its manifest isn't here.
    fn status(&self, workspace: ItemId, attachment: ItemId) -> Reply<Option<AttachmentStatus>>;
    /// The contents of an attachment, downloading the chunks this device
    /// lacks first; `None` if they can't be had now, as while offline.
    fn data(&self, workspace: ItemId, attachment: ItemId) -> Reply<Option<Vec<u8>>>;
}

/// The kind of an attached file, which decides its icon and how it is
/// described.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentKind {
    Image,
    Pdf,
    Document,
    Spreadsheet,
    Presentation,
    Archive,
    Audio,
    Video,
    Text,
    Other,
}

impl AttachmentKind {
    /// The kind of a file, from its name and, where it is cheap to check,
    /// its first bytes.
    pub fn of(name: &str, head: Option<&[u8]>) -> Self {
        let by_name = match extension(name).as_deref() {
            Some(
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "tif" | "tiff" | "heic"
                | "avif" | "ico",
            ) => Self::Image,
            Some("pdf") => Self::Pdf,
            Some("doc" | "docx" | "odt" | "rtf" | "pages") => Self::Document,
            Some("xls" | "xlsx" | "ods" | "numbers") => Self::Spreadsheet,
            Some("ppt" | "pptx" | "odp" | "key") => Self::Presentation,
            Some("zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "7z" | "rar" | "zst") => {
                Self::Archive
            }
            Some("mp3" | "wav" | "flac" | "aac" | "m4a" | "ogg" | "oga" | "opus") => Self::Audio,
            Some("mp4" | "mov" | "mkv" | "webm" | "avi" | "m4v") => Self::Video,
            Some(extension) if TEXT_FILES.iter().any(|(known, _)| *known == extension) => {
                Self::Text
            }
            _ => Self::Other,
        };
        match (by_name, head) {
            (Self::Other, Some(head)) => Self::of_contents(head),
            _ => by_name,
        }
    }

    /// The kind of contents from their first bytes alone.
    fn of_contents(head: &[u8]) -> Self {
        if head.starts_with(b"%PDF-") {
            Self::Pdf
        } else if head.starts_with(b"PK\x03\x04") || head.starts_with(&[0x1f, 0x8b]) {
            Self::Archive
        } else if crate::shared::preview::image_format(head).is_some() {
            Self::Image
        } else if head.starts_with(b"ID3") || head.starts_with(b"fLaC") || head.starts_with(b"OggS")
        {
            Self::Audio
        } else if head.len() >= 12 && &head[4..8] == b"ftyp" {
            Self::Video
        } else {
            Self::Other
        }
    }

    /// The icon of the kind.
    fn icon(self) -> gpui_kit::assets::IconName {
        use gpui_kit::assets::IconName;
        match self {
            Self::Image => IconName::FileImage,
            Self::Pdf | Self::Document => IconName::FileText,
            Self::Spreadsheet => IconName::FileSpreadsheet,
            Self::Presentation => IconName::Presentation,
            Self::Archive => IconName::FileArchive,
            Self::Audio => IconName::FileMusic,
            Self::Video => IconName::FileVideoCamera,
            Self::Text => IconName::FileCode,
            Self::Other => IconName::File,
        }
    }

    /// How the kind is described to the user.
    pub fn description(self) -> SharedString {
        tr(match self {
            Self::Image => "attachments.kind.image",
            Self::Pdf => "attachments.kind.pdf",
            Self::Document => "attachments.kind.document",
            Self::Spreadsheet => "attachments.kind.spreadsheet",
            Self::Presentation => "attachments.kind.presentation",
            Self::Archive => "attachments.kind.archive",
            Self::Audio => "attachments.kind.audio",
            Self::Video => "attachments.kind.video",
            Self::Text => "attachments.kind.text",
            Self::Other => "attachments.kind.other",
        })
    }
}

/// The language that a text file's preview is highlighted as, if any.
fn language(name: &str) -> &'static str {
    extension(name)
        .and_then(|extension| {
            TEXT_FILES
                .iter()
                .find(|(known, _)| *known == extension)
                .map(|(_, language)| *language)
        })
        .unwrap_or("")
}

/// A file's size as people read it.
pub fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        crate::i18n::count("attachments.bytes", bytes as usize)
    } else if bytes < CHUNK {
        tr_with(
            "attachments.kilobytes",
            &[("size", &format!("{}", bytes.div_ceil(1024)))],
        )
        .to_string()
    } else {
        let tenths = (bytes * 10).div_ceil(CHUNK);
        tr_with(
            "attachments.megabytes",
            &[("size", &format!("{}.{}", tenths / 10, tenths % 10))],
        )
        .to_string()
    }
}

/// The size of an attachment, exact once its contents are here, or at most
/// its chunks' size before.
pub fn describe_size(status: &AttachmentStatus) -> String {
    match status.size {
        Some(size) => format_size(size),
        None => tr_with(
            "attachments.up_to",
            &[(
                "size",
                &format_size(u64::from(status.chunks.max(1)) * CHUNK),
            )],
        )
        .to_string(),
    }
}

/// The preview of a text file's contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextPreview {
    Text(Arc<str>),
    /// Not text: not UTF-8, or with control characters text doesn't have.
    Binary,
    /// Larger than [`TEXT_PREVIEW_LIMIT`].
    TooLarge,
}

impl TextPreview {
    /// The preview of contents, which are untrusted: only valid UTF-8 text
    /// without NUL characters, of bounded size, is shown.
    pub fn of(bytes: &[u8]) -> Self {
        if bytes.len() > TEXT_PREVIEW_LIMIT {
            return Self::TooLarge;
        }
        match std::str::from_utf8(bytes) {
            Ok(text) if !text.contains('\0') => Self::Text(text.into()),
            _ => Self::Binary,
        }
    }
}

/// The Markdown of a code block that shows `text` exactly: fenced with more
/// backticks than any run in the text, so the text can't end the block.
pub fn code_block(text: &str, language: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for character in text.chars() {
        if character == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat((longest + 1).max(3));
    format!("{fence}{language}\n{text}\n{fence}")
}

/// The first `lines` lines of a text, and whether more follow.
pub fn first_lines(text: &str, lines: usize) -> (&str, bool) {
    match text.match_indices('\n').nth(lines.saturating_sub(1)) {
        Some((end, _)) if end + 1 < text.len() => (&text[..end], true),
        _ => (text, false),
    }
}

/// An attached file a document embeds, as a link alone in its paragraph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddedFile {
    pub attachment: ItemId,
    pub name: String,
}

/// A file as the preview draws it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileState {
    Loading,
    Ready {
        status: Option<AttachmentStatus>,
        /// The preview of a text file small enough to show.
        text: Option<TextPreview>,
    },
}

/// The attached files of a workspace's documents as the preview draws them.
/// The preview reads them on any thread; the interface's thread loads them
/// from the client's [`AttachmentSource`].
pub struct AttachedFiles {
    workspace: ItemId,
    cache: Mutex<HashMap<ItemId, FileState>>,
    /// Text previews the user expanded.
    expanded: Mutex<HashSet<ItemId>>,
    generation: AtomicU64,
    invalidation_epoch: AtomicU64,
    loading: AtomicUsize,
    jobs: mpsc::UnboundedSender<(ItemId, bool)>,
    /// The views that draw these files, drawn again when one loads.
    watchers: Mutex<Vec<EntityId>>,
}

impl AttachedFiles {
    /// The files of `workspace`, loaded from `source`.
    pub fn new(source: Rc<dyn AttachmentSource>, workspace: ItemId, cx: &mut App) -> Arc<Self> {
        let (jobs, mut queued) = mpsc::unbounded::<(ItemId, bool)>();
        let files = Arc::new(Self {
            workspace,
            cache: Mutex::default(),
            expanded: Mutex::default(),
            generation: AtomicU64::new(0),
            invalidation_epoch: AtomicU64::new(0),
            loading: AtomicUsize::new(0),
            jobs,
            watchers: Mutex::default(),
        });
        let loaded = Arc::downgrade(&files);
        cx.spawn(async move |cx| {
            while let Some((attachment, text)) = queued.next().await {
                let Some(start_epoch) = loaded
                    .upgrade()
                    .map(|f| f.invalidation_epoch.load(Ordering::Relaxed))
                else {
                    break;
                };
                let status = source.status(workspace, attachment).await.ok().flatten();
                // Only small text files are fetched for their preview; other
                // files wait until the user saves or opens them.
                let preview = match status {
                    Some(status) if text && status.chunks <= 1 => {
                        match source.data(workspace, attachment).await {
                            Ok(Some(bytes)) => Some(TextPreview::of(&bytes)),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                let status = if preview.is_some() {
                    source.status(workspace, attachment).await.ok().flatten()
                } else {
                    status
                };
                let Some(files) = loaded.upgrade() else {
                    break;
                };
                if status.is_none()
                    && files.invalidation_epoch.load(Ordering::Relaxed) != start_epoch
                {
                    let _ = files.jobs.unbounded_send((attachment, text));
                    continue;
                }
                files.finished(
                    attachment,
                    FileState::Ready {
                        status,
                        text: preview,
                    },
                );
                let watchers = files
                    .watchers
                    .lock()
                    .map(|watchers| watchers.clone())
                    .unwrap_or_default();
                cx.update(|cx| {
                    for watcher in watchers {
                        cx.notify(watcher);
                    }
                });
            }
        })
        .detach();
        files
    }

    /// The workspace whose files these are.
    pub fn workspace(&self) -> ItemId {
        self.workspace
    }

    /// Draws `view` again whenever a file loads.
    pub fn watch(&self, view: EntityId) {
        if let Ok(mut watchers) = self.watchers.lock()
            && !watchers.contains(&view)
        {
            watchers.push(view);
        }
    }

    fn finished(&self, attachment: ItemId, state: FileState) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(attachment, state);
        }
        self.loading.fetch_sub(1, Ordering::Relaxed);
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// The state of a file, starting to load it if needed.
    pub fn get(&self, file: &EmbeddedFile) -> FileState {
        let Ok(mut cache) = self.cache.lock() else {
            return FileState::Loading;
        };
        if let Some(state) = cache.get(&file.attachment) {
            return state.clone();
        }
        cache.insert(file.attachment, FileState::Loading);
        self.loading.fetch_add(1, Ordering::Relaxed);
        let text = AttachmentKind::of(&file.name, None) == AttachmentKind::Text;
        let _ = self.jobs.unbounded_send((file.attachment, text));
        FileState::Loading
    }

    /// Clears cached missing entries (`status: None`) so files whose
    /// attachment manifests just arrived from sync are queried again.
    pub fn invalidate_missing(&self, cx: &mut App) -> bool {
        self.invalidation_epoch.fetch_add(1, Ordering::Relaxed);
        let removed = if let Ok(mut cache) = self.cache.lock() {
            let before = cache.len();
            cache.retain(|_, state| !matches!(state, FileState::Ready { status: None, .. }));
            cache.len() != before
        } else {
            false
        };
        if removed {
            self.generation.fetch_add(1, Ordering::Relaxed);
            if let Ok(watchers) = self.watchers.lock() {
                for watcher in watchers.iter().copied() {
                    cx.notify(watcher);
                }
            }
        }
        removed
    }

    /// Increases whenever a file finishes loading or a preview expands.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// Whether any file is still loading.
    pub fn busy(&self) -> bool {
        self.loading.load(Ordering::Relaxed) > 0
    }

    fn expanded(&self, attachment: ItemId) -> bool {
        self.expanded
            .lock()
            .is_ok_and(|expanded| expanded.contains(&attachment))
    }

    fn toggle(&self, attachment: ItemId) {
        if let Ok(mut expanded) = self.expanded.lock()
            && !expanded.remove(&attachment)
        {
            expanded.insert(attachment);
        }
        self.generation.fetch_add(1, Ordering::Relaxed);
    }
}

/// What the user asks of an attachment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// Shows the file with its actions, as for a link in text.
    Choose,
    Save,
    Open,
}

/// Handles requests about attachments in one window.
type Handler = Rc<dyn Fn(Option<ItemId>, ItemId, Option<String>, Request, &mut Window, &mut App)>;

/// Handles requests about attachments addressed by relative key (`attachments/<name>`).
type KeyHandler = Rc<dyn Fn(Option<(ItemId, ItemId)>, String, Request, &mut Window, &mut App)>;

/// The request handlers of the windows' workbenches.
#[derive(Default)]
struct Handlers(HashMap<WindowId, Handler>);

impl Global for Handlers {}

/// The key-based request handlers of the windows' workbenches.
#[derive(Default)]
struct KeyHandlers(HashMap<WindowId, KeyHandler>);

impl Global for KeyHandlers {}

/// Lets requests about attachments in `window` reach `handle`.
pub fn on_attachment(
    window: &Window,
    cx: &mut App,
    handle: impl Fn(Option<ItemId>, ItemId, Option<String>, Request, &mut Window, &mut App) + 'static,
) {
    let id = window.window_handle().window_id();
    cx.default_global::<Handlers>()
        .0
        .insert(id, Rc::new(handle));
}

/// Lets requests about attachments addressed by relative key in `window` reach `handle`.
pub fn on_attachment_key(
    window: &Window,
    cx: &mut App,
    handle: impl Fn(Option<(ItemId, ItemId)>, String, Request, &mut Window, &mut App) + 'static,
) {
    let id = window.window_handle().window_id();
    cx.default_global::<KeyHandlers>()
        .0
        .insert(id, Rc::new(handle));
}

/// Removes the attachment request handlers registered for `window` (on sign-out
/// or account switch so no previous account's backend stays reachable).
pub fn clear_handlers(window: &Window, cx: &mut App) {
    let id = window.window_handle().window_id();
    cx.default_global::<Handlers>().0.remove(&id);
    cx.default_global::<KeyHandlers>().0.remove(&id);
}

/// Asks for an attachment: of `workspace` if known, else of the open
/// document's, named `name` if known, else as the open document names it.
pub fn activate(
    workspace: Option<ItemId>,
    attachment: ItemId,
    name: Option<String>,
    request: Request,
    window: &mut Window,
    cx: &mut App,
) {
    let id = window.window_handle().window_id();
    match cx
        .try_global::<Handlers>()
        .and_then(|handlers| handlers.0.get(&id).cloned())
    {
        Some(handle) => handle(workspace, attachment, name, request, window, cx),
        None => window.push_notification(tr("attachments.unavailable"), cx),
    }
}

/// Asks for an attachment of the open document by its normalized relative key
/// (`attachments/<name>`).
pub fn activate_by_key(key: String, request: Request, window: &mut Window, cx: &mut App) {
    activate_by_key_for(None, key, request, window, cx);
}

/// Asks for an attachment of a specific `(workspace, resource)` document by its
/// normalized relative key (`attachments/<name>`), without falling back to a
/// different active editor tab.
pub fn activate_by_key_in(
    workspace: ItemId,
    resource: ItemId,
    key: String,
    request: Request,
    window: &mut Window,
    cx: &mut App,
) {
    activate_by_key_for(Some((workspace, resource)), key, request, window, cx);
}

fn activate_by_key_for(
    target: Option<(ItemId, ItemId)>,
    key: String,
    request: Request,
    window: &mut Window,
    cx: &mut App,
) {
    let id = window.window_handle().window_id();
    match cx
        .try_global::<KeyHandlers>()
        .and_then(|handlers| handlers.0.get(&id).cloned())
    {
        Some(handle) => handle(target, key, request, window, cx),
        None => window.push_notification(tr("attachments.unavailable"), cx),
    }
}

/// Lets the workbench in `window` answer requests about attachments.
pub fn register<B: Hooks>(window: &Window, cx: &mut Context<Workbench<B>>) {
    let this = cx.entity().downgrade();
    on_attachment(
        window,
        cx,
        move |workspace, attachment, name, request, window, cx| {
            this.update(cx, |this, cx| {
                handle(this, workspace, None, attachment, name, request, window, cx)
            })
            .ok();
        },
    );
    let this = cx.entity().downgrade();
    on_attachment_key(window, cx, move |target, key, request, window, cx| {
        this.update(cx, |this, cx| {
            handle_key(this, target, key, request, window, cx)
        })
        .ok();
    });
}

/// The name a document's text gives an attachment, as its link's text.
pub fn name_in(text: &str, key: &str) -> Option<String> {
    let key = key.trim().strip_prefix("./").unwrap_or(key.trim());
    for target in [format!("](./{key})"), format!("]({key})")] {
        if let Some(end) = text.find(&target)
            && let Some(open) = text[..end].rfind('[')
        {
            let name = text[open + 1..end].trim();
            if !name.is_empty() && !name.contains('\n') {
                return Some(name.to_owned());
            }
        }
    }
    None
}

fn handle_key<B: Hooks>(
    this: &mut Workbench<B>,
    target: Option<(ItemId, ItemId)>,
    key: String,
    request: Request,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    let editor = this.editor().cloned();
    let Some((workspace, resource)) = target.or_else(|| {
        editor
            .as_ref()
            .map(|ed| (ed.read(cx).workspace(), ed.read(cx).resource()))
    }) else {
        return;
    };
    let key_name = key.strip_prefix("attachments/").map(str::to_owned);
    let link_name = editor
        .as_ref()
        .filter(|ed| ed.read(cx).workspace() == workspace && ed.read(cx).resource() == resource)
        .and_then(|ed| name_in(&ed.read(cx).body().read(cx).value(), &key));
    let name = match (link_name, key_name) {
        (Some(link), Some(key_file))
            if media_type(&link) == "application/octet-stream"
                && media_type(&key_file) != "application/octet-stream" =>
        {
            Some(key_file)
        }
        (Some(link), _) => Some(link),
        (None, key_file) => key_file,
    };
    let reply = this.backend().document_attachments(workspace, resource);
    settle_in(this, window, cx, reply, move |this, result, window, cx| {
        let Some(attachment) = result.ok().and_then(|map| map.get(&key).copied()) else {
            window.push_notification(tr("attachments.not_here"), cx);
            return;
        };
        handle(
            this,
            Some(workspace),
            Some(resource),
            attachment,
            name.clone(),
            request,
            window,
            cx,
        );
    });
}

#[allow(clippy::too_many_arguments)]
fn handle<B: Hooks>(
    this: &mut Workbench<B>,
    workspace: Option<ItemId>,
    document: Option<ItemId>,
    attachment: ItemId,
    name: Option<String>,
    request: Request,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    let Some(source) = B::attachment_source(this.backend()) else {
        window.push_notification(tr("attachments.unavailable"), cx);
        return;
    };
    let editor = this.editor().cloned();
    let Some(workspace) =
        workspace.or_else(|| editor.as_ref().map(|editor| editor.read(cx).workspace()))
    else {
        return;
    };
    let document = document.or_else(|| editor.as_ref().map(|editor| editor.read(cx).resource()));
    let name = name.unwrap_or_else(|| tr("attachments.unnamed").to_string());
    let file = File {
        source,
        workspace,
        document,
        attachment,
        name,
    };
    match request {
        Request::Choose => choose(this, file, window, cx),
        Request::Save => confirm(this, file, Request::Save, window, cx),
        Request::Open => open_or_confirm(this, file, window, cx),
    }
}

/// Opens the attachment in an enabled plugin viewer tab (such as the PDF
/// viewer) when one handles its media type, falling back to external open.
fn open_or_confirm<B: Hooks>(
    this: &mut Workbench<B>,
    file: File,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    if let Some(document) = file.document
        && this.open_attachment_viewer(
            file.workspace,
            document,
            file.attachment,
            &file.name,
            window,
            cx,
        )
    {
        return;
    }
    confirm(this, file, Request::Open, window, cx);
}

/// An attachment the user acts on.
#[derive(Clone)]
struct File {
    source: Rc<dyn AttachmentSource>,
    workspace: ItemId,
    document: Option<ItemId>,
    attachment: ItemId,
    name: String,
}

/// Shows a file with its actions.
fn choose<B: Hooks>(
    this: &mut Workbench<B>,
    file: File,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    let reply = file.source.status(file.workspace, file.attachment);
    settle_in(this, window, cx, reply, move |wb, status, window, cx| {
        let status = status.ok().flatten();
        let kind = AttachmentKind::of(&file.name, None);
        let detail = match status {
            Some(status) => format!("{} · {}", kind.description(), describe_size(&status)),
            None => format!("{} · {}", kind.description(), tr("attachments.not_here")),
        };
        let plugin_commands = wb.plugin_commands_in("attachment");
        let this = cx.entity().downgrade();
        window.open_dialog(
            cx,
            dialog_part(move |dialog, _, cx| {
                let (save, open) = (this.clone(), this.clone());
                let (save_file, open_file) = (file.clone(), file.clone());
                let mut body = v_flex().gap_3().child(
                    h_flex()
                        .gap_3()
                        .items_center()
                        .child(Icon::new(kind.icon()).large())
                        .child(
                            Label::new(detail.clone())
                                .text_sm()
                                .text_color(cx.theme().muted_foreground),
                        ),
                );
                if !plugin_commands.is_empty() {
                    body = body.child(
                        v_flex()
                            .gap_1()
                            .pt_2()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .child(
                                Label::new(tr("plugins.tools"))
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .children(plugin_commands.iter().enumerate().map(|(idx, command)| {
                                let wb = this.clone();
                                let plugin = command.plugin.clone();
                                let cmd_id = command.id.clone();
                                let target =
                                    crate::shared::plugins::ui::CommandTarget::Attachment {
                                        workspace: file.workspace,
                                        attachment: file.attachment,
                                        name: file.name.clone(),
                                    };
                                Button::new(("attachment-plugin-cmd", idx))
                                    .ghost()
                                    .small()
                                    .icon(command.icon.icon())
                                    .label(command.title.clone())
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        let target = target.clone();
                                        let _ = wb.update(cx, |wb, cx| {
                                            wb.run_plugin_command_on(
                                                &plugin, &cmd_id, target, window, cx,
                                            );
                                        });
                                    })
                            })),
                    );
                }
                dialog
                    .title(file.name.clone())
                    .w(px(420.))
                    .child(body)
                    .footer(
                        DialogFooter::new()
                            .child(
                                DialogClose::new()
                                    .trigger(|button| button.label(tr("common.cancel"))),
                            )
                            .child(
                                Button::new("attachment-open")
                                    .label(tr("attachments.open"))
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        let file = open_file.clone();
                                        open.update(cx, |this, cx| {
                                            open_or_confirm(this, file, window, cx)
                                        })
                                        .ok();
                                    }),
                            )
                            .child(
                                Button::new("attachment-save")
                                    .primary()
                                    .label(tr("attachments.save_as"))
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        let file = save_file.clone();
                                        save.update(cx, |this, cx| {
                                            confirm(this, file, Request::Save, window, cx)
                                        })
                                        .ok();
                                    }),
                            ),
                    )
            }),
        );
    });
}

/// Asks before writing a file's contents without encryption, then saves or
/// opens it.
fn confirm<B: Hooks>(
    _: &mut Workbench<B>,
    file: File,
    request: Request,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    let (title, hint, ok) = match request {
        Request::Open if B::opening_keeps_copy() => (
            tr_with("attachments.open_title", &[("name", &file.name)]),
            tr("attachments.open_hint_copy"),
            tr("attachments.open"),
        ),
        Request::Open => (
            tr_with("attachments.open_tab_title", &[("name", &file.name)]),
            tr("attachments.open_hint_tab"),
            tr("attachments.open"),
        ),
        _ => (
            tr_with("attachments.save_title", &[("name", &file.name)]),
            tr("attachments.save_hint"),
            tr("attachments.save"),
        ),
    };
    let this = cx.entity().downgrade();
    window.open_alert_dialog(
        cx,
        protected_alert(false, move |alert, _, cx| {
            let this = this.clone();
            let file = file.clone();
            alert
                .title(title.clone())
                .description(safe_text(hint.clone(), SafeTone::Muted, cx))
                .confirm()
                .ok_text(ok.clone())
                .cancel_text(tr("common.cancel"))
                .on_ok(move |_, window, cx| {
                    let file = file.clone();
                    this.update(cx, |this, cx| fetch(this, file, request, window, cx))
                        .ok();
                    true
                })
        }),
    );
}

/// Fetches a file's contents, showing the download's progress while chunks
/// arrive, then saves or opens it.
fn fetch<B: Hooks>(
    this: &mut Workbench<B>,
    file: File,
    request: Request,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    let progress = cx.new(|_| Progress {
        name: file.name.clone(),
        status: None,
    });
    let showing = Rc::new(std::cell::Cell::new(false));
    let finished = Rc::new(std::cell::Cell::new(false));
    // A file this device holds opens at once, without a progress dialog.
    let status = file.source.status(file.workspace, file.attachment);
    let (shown, watched, poll_file) = (showing.clone(), progress.clone(), file.clone());
    let ended = finished.clone();
    settle_in(this, window, cx, status, move |_, status, window, cx| {
        let held = status
            .ok()
            .flatten()
            .is_some_and(|status| status.held == status.chunks);
        if held || ended.get() {
            return;
        }
        shown.set(true);
        let view = watched.clone();
        window.open_dialog(
            cx,
            dialog_part(move |dialog, _, _| {
                dialog
                    .title(tr("attachments.downloading_title"))
                    .w(px(380.))
                    .child(view.clone())
            }),
        );
        // The dialog shows the chunks downloaded so far.
        let (watched, source) = (watched.clone(), poll_file.source.clone());
        let (workspace, attachment) = (poll_file.workspace, poll_file.attachment);
        cx.spawn_in(window, async move |_, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
                if ended.get() {
                    break;
                }
                let status = source.status(workspace, attachment).await.ok().flatten();
                let done = status.is_some_and(|status| status.held == status.chunks);
                watched.update(cx, |progress, cx| {
                    progress.status = status;
                    cx.notify();
                });
                if done {
                    break;
                }
            }
        })
        .detach();
    });
    let reply = file.source.data(file.workspace, file.attachment);
    settle_in(this, window, cx, reply, move |this, data, window, cx| {
        finished.set(true);
        if showing.get() {
            window.close_dialog(cx);
        }
        drop(progress);
        match data {
            Ok(Some(bytes)) => match request {
                Request::Open => {
                    if let Err(error) =
                        B::open_attachment(this, file.name.clone(), bytes, window, cx)
                    {
                        crate::shared::workbench::notify(
                            window,
                            tr_with("attachments.open_failed", &[("error", &error)]),
                            cx,
                        );
                    }
                }
                _ => B::save_attachment(this, file.name.clone(), bytes, window, cx),
            },
            Ok(None) => {
                let message = if this.backend().connected() {
                    tr_with("attachments.unavailable_now", &[("name", &file.name)])
                } else {
                    tr_with("attachments.offline", &[("name", &file.name)])
                };
                crate::shared::workbench::notify(window, message, cx);
            }
            Err(error) => crate::shared::workbench::notify(
                window,
                tr_with("attachments.fetch_failed", &[("error", &error)]),
                cx,
            ),
        }
    });
}

/// The progress of a download.
struct Progress {
    name: String,
    status: Option<AttachmentStatus>,
}

impl Render for Progress {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let detail = match self.status {
            Some(status) if status.chunks > 0 => tr_with(
                "attachments.downloaded_of",
                &[
                    ("done", &status.held.to_string()),
                    ("total", &status.chunks.to_string()),
                ],
            ),
            _ => tr("attachments.downloading"),
        };
        v_flex()
            .gap_1()
            .child(Label::new(self.name.clone()).font_weight(FontWeight::SEMIBOLD))
            .child(
                Label::new(detail)
                    .text_sm()
                    .text_color(cx.theme().muted_foreground),
            )
            .id("attachment-progress")
            .role(Role::Status)
    }
}

/// The card the preview draws for an attached file that isn't an image.
pub fn file_card(
    files: &Option<Arc<AttachedFiles>>,
    file: &EmbeddedFile,
    key: usize,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let (muted, border, radius) = (theme.muted_foreground, theme.border, theme.radius);
    let kind = AttachmentKind::of(&file.name, None);
    let workspace = files.as_ref().map(|files| files.workspace());
    let state = files.as_ref().map(|files| files.get(file));
    let detail = match &state {
        Some(FileState::Ready {
            status: Some(status),
            ..
        }) => format!("{} · {}", kind.description(), describe_size(status)),
        Some(FileState::Ready { status: None, .. }) => {
            format!("{} · {}", kind.description(), tr("attachments.not_here"))
        }
        _ => kind.description().to_string(),
    };
    let part = within(&content_chain("preview"), PartName::new("attachment"));
    let id = |name: &'static str| ElementId::NamedInteger(name.into(), key as u64);
    let action = |name: &'static str, label: SharedString, request: Request| {
        let attachment = file.attachment;
        let file_name = file.name.clone();
        Button::new(id(name))
            .small()
            .ghost()
            .label(label.clone())
            .accessibility_label(format!("{label} {file_name}"))
            .on_click(move |_, window, cx| {
                activate(
                    workspace,
                    attachment,
                    Some(file_name.clone()),
                    request,
                    window,
                    cx,
                )
            })
    };
    let mut card = v_flex()
        .id(id("attachment-card"))
        .test_support()
        .themed(&part, cx)
        .gap_2()
        .p_3()
        .rounded(radius)
        .border_1()
        .border_color(border)
        .max_w(px(crate::shared::preview::RENDER_WIDTH as f32))
        .role(Role::Group)
        .aria_label(format!("{}, {detail}", file.name))
        .child(
            h_flex()
                .gap_3()
                .items_center()
                .child(Icon::new(kind.icon()).large().text_color(muted))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            Label::new(file.name.clone())
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate(),
                        )
                        .child(Label::new(detail).text_sm().text_color(muted)),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .flex_wrap()
                        .child(action(
                            "attachment-card-open",
                            tr("attachments.open"),
                            Request::Open,
                        ))
                        .child(action(
                            "attachment-card-save",
                            tr("attachments.save_as"),
                            Request::Save,
                        )),
                ),
        );
    if let Some(FileState::Ready {
        text: Some(preview),
        ..
    }) = state
    {
        card = card.child(text_preview(files, file, &preview, key, cx));
    }
    card.into_any_element()
}

/// The preview of a text file inside its card.
fn text_preview(
    files: &Option<Arc<AttachedFiles>>,
    file: &EmbeddedFile,
    preview: &TextPreview,
    key: usize,
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let text = match preview {
        TextPreview::Text(text) => text,
        TextPreview::Binary => {
            return Label::new(tr("attachments.binary"))
                .text_sm()
                .text_color(muted)
                .into_any_element();
        }
        TextPreview::TooLarge => {
            return Label::new(tr("attachments.too_large_to_preview"))
                .text_sm()
                .text_color(muted)
                .into_any_element();
        }
    };
    let expanded = files
        .as_ref()
        .is_some_and(|files| files.expanded(file.attachment));
    let (shown, more) = if expanded {
        (text.as_ref(), false)
    } else {
        first_lines(text, PREVIEW_LINES)
    };
    let markdown = code_block(shown, language(&file.name));
    let mut preview = v_flex()
        .id(ElementId::NamedInteger(
            "attachment-text".into(),
            key as u64,
        ))
        .test_support()
        .gap_1()
        .child(
            crate::shared::links::guard(crate::shared::late_fonts::markdown(
                ElementId::NamedInteger("attachment-text-view".into(), key as u64),
                markdown,
                cx,
            ))
            .selectable(true),
        );
    if more || expanded {
        let files = files.clone();
        let attachment = file.attachment;
        preview = preview.child(
            Button::new(ElementId::NamedInteger(
                "attachment-more".into(),
                key as u64,
            ))
            .small()
            .ghost()
            .label(if expanded {
                tr("attachments.show_less")
            } else {
                tr("attachments.show_more")
            })
            .on_click(move |_, window, _| {
                if let Some(files) = &files {
                    files.toggle(attachment);
                }
                window.refresh();
            }),
        );
    }
    preview.into_any_element()
}

#[cfg(test)]
#[path = "attachments_tests.rs"]
mod tests;
