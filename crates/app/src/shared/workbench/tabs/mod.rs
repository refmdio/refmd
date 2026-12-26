//! The documents open in the workbench: tabs in panes that split the window,
//! each tab showing its document as Markdown source, rendered editing, or a
//! preview; the commands that act on them, the command palette, the
//! keyboard shortcuts, and the carets of others.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::resizable::ResizableState;
use gpui_kit::*;

use crate::shared::commands::{Command, Keymap};
use crate::shared::editor::DocumentEditor;
use crate::shared::layout::{Layout, OpenMode, PaneId};
use crate::shared::model::ItemId;
use crate::shared::presence::Peers;
use crate::shared::rendered::RenderedEditor;
use crate::shared::shortcuts::ShortcutsView;
use crate::shared::workbench::{Hooks, Workbench};

mod commands;
mod navigation;
mod open;
mod panes;
mod scratch;
mod split_view;
mod sync;
mod workspace;

use panes::split_of;

/// How long the layout waits for more changes before it is saved.
const SAVE_LAYOUT_DELAY: Duration = Duration::from_millis(300);
/// The shortest time between two presence messages.
const PRESENCE_INTERVAL: Duration = Duration::from_millis(50);

pub(crate) type Document = (ItemId, ItemId);
pub(crate) type TabKey = (PaneId, ItemId, ItemId);

/// The editors of an open tab.
pub struct OpenTab<B: Hooks> {
    pub editor: Entity<DocumentEditor<B>>,
    /// For a document of a plugin-defined type, its type, and the plugin's
    /// view of it when the plugin is turned on (docs/plugins.md, 5.3).
    pub kind: Option<String>,
    pub view: Option<Entity<crate::shared::plugins::view::PluginView>>,
    /// Whether such a document shows its text as Markdown instead, as when
    /// its plugin is missing or its text needs mending.
    pub as_text: bool,
    pub rendered: Option<Entity<RenderedEditor<B>>>,
    /// A plugin's preview for a matching Markdown document (section 6.12).
    pub plugin_preview: Option<(
        String,
        String,
        Entity<crate::shared::plugins::view::PluginView>,
    )>,
    /// Whether the user switched back to the client's own preview.
    pub use_builtin_preview: bool,
    _subscriptions: Vec<Subscription>,
}

/// The state of tabs, panes, commands, and presence in a workbench.
pub struct Editing<B: Hooks> {
    pub layout: Layout,
    /// Saved tab layouts remembered per workspace so switching workspaces
    /// cleanly closes the previous workspace's open state and restores the
    /// target workspace's tabs when returning.
    pub(crate) workspace_layouts: BTreeMap<ItemId, Layout>,
    /// Device-local temporary notes with auto-expiration timers.
    pub(crate) scratch: crate::shared::scratch::ScratchStore,
    scratch_loaded: bool,
    save_scratch: Option<Task<()>>,
    /// Whether expired temporary notes should be pruned on the next render.
    pub(crate) pending_scratch_prune: bool,
    /// Whether `layout` was swapped without a window handle and needs its
    /// editors/title synced on the next frame (or immediately when a window is
    /// available).
    pub(crate) pending_layout_sync: bool,
    /// The sizes of the panes of each split, by the split's key, so that
    /// commands can resize them as dragging their dividers does.
    splits: std::cell::RefCell<BTreeMap<u64, Entity<ResizableState>>>,
    pub(crate) open: BTreeMap<TabKey, OpenTab<B>>,
    pub keymap: Keymap,
    pub peers: Peers,
    pub(crate) shortcuts: Option<WeakEntity<ShortcutsView<B>>>,
    /// Whether the stored layout and keymap have been read; nothing is
    /// saved before, so that they are not overwritten.
    layout_loaded: bool,
    pub(crate) last_saved_layout: Option<String>,
    pub(crate) last_saved_workspace_layouts: Option<String>,
    pub(crate) save_layout: Option<Task<()>>,
    /// The selection last sent, and the timer of the next message.
    sent: Option<(Document, (usize, usize))>,
    send: Option<Task<()>>,
    tasks: Vec<Task<()>>,
    /// The width of each pane's body in the last frame, by pane, which
    /// decides whether its side panels fit beside the document.
    pub(crate) pane_widths: Rc<std::cell::RefCell<BTreeMap<u32, Pixels>>>,
    /// Whether the next document opened goes to a new tab rather than in
    /// place of the focused tab's.
    pub(crate) new_tab: bool,
    /// Whether the next document opened should skip automatically spawning a
    /// linked preview pane (used when dropping a document into a specific pane).
    pub(crate) no_auto_split: bool,
    /// How documents open, as this device's setting says.
    pub open_mode: OpenMode,
    /// The ranges the threads of each document comment on, as the comments
    /// view marks them.
    pub(crate) marks: BTreeMap<Document, Vec<crate::shared::comments::Mark>>,
    /// How far each pane of a split view was last scrolled to keep it in
    /// step with the other, so that following it is not taken for the user
    /// scrolling it.
    pub(crate) scrolled: BTreeMap<PaneId, f32>,
}

/// The width of a plugin's panes beside a document, and the narrowest a
/// document is shown beside them, in rem, so that they grow with the text:
/// narrower than that, as in a window 320 pixels wide or with text at 200%,
/// the panes take the document's place (WCAG 1.4.10, 1.4.4).
pub(crate) const PLUGIN_PANES_WIDTH: f32 = 17.5;
pub(crate) const NARROWEST_DOCUMENT: f32 = 20.;

impl<B: Hooks> Default for Editing<B> {
    fn default() -> Self {
        Self {
            layout: Layout::default(),
            workspace_layouts: BTreeMap::new(),
            scratch: Default::default(),
            scratch_loaded: false,
            save_scratch: None,
            pending_scratch_prune: false,
            pending_layout_sync: false,
            splits: Default::default(),
            open: BTreeMap::new(),
            keymap: Keymap::default(),
            peers: Peers::default(),
            shortcuts: None,
            layout_loaded: false,
            last_saved_layout: None,
            last_saved_workspace_layouts: None,
            save_layout: None,
            sent: None,
            send: None,
            tasks: Vec::new(),
            pane_widths: Default::default(),
            new_tab: false,
            no_auto_split: false,
            open_mode: OpenMode::default(),
            scrolled: BTreeMap::new(),
            marks: BTreeMap::new(),
        }
    }
}

fn is_modifier(key: &str) -> bool {
    matches!(
        key,
        "shift"
            | "control"
            | "ctrl"
            | "alt"
            | "option"
            | "cmd"
            | "platform"
            | "super"
            | "fn"
            | "capslock"
    )
}

/// The open editors of a workbench, for tests.
#[cfg(test)]
impl<B: Hooks> Editing<B> {
    pub fn open_count(&self) -> usize {
        self.open.len()
    }
}

/// An entry of the command palette.
enum Entry<B: Hooks> {
    Command(Command),
    Plugin(crate::shared::plugins::ui::PluginAction),
    Client(ClientRun<B>),
}

/// What a client's command does.
type ClientRun<B> = Rc<dyn Fn(&mut Workbench<B>, &mut Window, &mut Context<Workbench<B>>)>;

/// A command palette entry with its active-language title, translations in
/// other interface languages for cross-language search, and its action.
struct PaletteEntry<B: Hooks> {
    title: SharedString,
    aliases: Vec<SharedString>,
    entry: Entry<B>,
}

/// A matched palette entry: score, matched title byte positions, optional
/// matched other-language alias + byte positions, original order, and entry.
type Scored<'a, B> = (
    i32,
    Vec<usize>,
    Option<(SharedString, Vec<usize>)>,
    usize,
    &'a PaletteEntry<B>,
);

impl<B: Hooks> Clone for Entry<B> {
    fn clone(&self) -> Self {
        match self {
            Self::Command(command) => Self::Command(*command),
            Self::Plugin(action) => Self::Plugin(action.clone()),
            Self::Client(run) => Self::Client(run.clone()),
        }
    }
}

/// What a picker does with the item chosen.
pub(crate) type Chooser<T> = Rc<dyn Fn(&mut T, ItemId, &mut Window, &mut Context<T>)>;

/// The base text size, which rem-based sizes of text and controls follow,
/// and how far the zoom commands change it.
const ZOOM_DEFAULT: f32 = 16.;
const ZOOM_MIN: f32 = 12.;
const ZOOM_MAX: f32 = 32.;
const ZOOM_STEP: f32 = 2.;
/// The device setting that keeps the zoom.
pub const ZOOM_SETTING: &str = "zoom";

pub(crate) fn reset_zoom(cx: &mut App) {
    apply_zoom(ZOOM_DEFAULT, cx);
}

/// Sets the base text size of every window.
pub fn apply_zoom(size: f32, cx: &mut App) {
    let size = size.clamp(ZOOM_MIN, ZOOM_MAX);
    if f32::from(cx.theme().font_size) != size {
        gpui_kit::component::Theme::global_mut(cx).font_size = px(size);
    }
}

/// How much a pane grows or shrinks by a command.
const PANE_STEP: f32 = 80.;
