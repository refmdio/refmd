//! The frame of the workbench, shared by both clients: a left sidebar with
//! the workspace's files and search, the workspace switcher, help, and
//! settings at its foot; the panes of open documents; a right sidebar with
//! views of the active document, such as its outline; and a status bar in
//! the window's bottom corner with the document's counts and the
//! connection's state. Either sidebar can be closed.

#[cfg(not(target_arch = "wasm32"))]
use gpui_kit::base::InteractiveElementExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::InputState;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::appearance::Appearance;
use crate::shared::commands::Command;
use crate::shared::model::{ItemId, Status};
use crate::shared::theme_parts::{Themed as _, area_layer, chain};
use crate::shared::workbench::{Hooks, Workbench};
use gpui_kit::assets::IconName as Lucide;

mod files;
mod right_sidebar;

/// The width of a sidebar, the height of the headers along the window's top
/// edge, and of the row of a view's actions, in rem.
pub const SIDEBAR: f32 = 18.75;
pub const HEADER: f32 = 2.5;

/// The views of the left sidebar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LeftView {
    #[default]
    Files,
    Search,
    Bookmarks,
    /// A view of a plugin's own (docs/plugins.md, section 6.10), named in
    /// `left_plugin`.
    Plugin,
}

/// The views of the right sidebar, of the active document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RightView {
    #[default]
    Outline,
    /// The documents that link to the active one, and its tags.
    Links,
    /// The comments of the focused document.
    Comments,
    /// A plugin's own view: the plugin and the view are the shell's
    /// `right_plugin`.
    Plugin,
}

/// How the files are sorted, folders always first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortOrder {
    #[default]
    NameAscending,
    NameDescending,
}

/// Which mobile sheet is currently open in narrow viewports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MobileSheet {
    #[default]
    None,
    /// Full-screen Tab Switcher opened by tapping the `[N]` tab count button.
    Tabs,
    /// Slide-up Ribbon action sheet opened by tapping `≡` in the bottom bar.
    Ribbon,
}

/// Locked drag axis for an active mobile swipe gesture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwipeAxis {
    Horizontal,
    Vertical,
}

/// Active touch/pointer swipe gesture tracked on narrow viewports.
#[derive(Clone, Copy, Debug)]
pub struct MobileSwipe {
    pub start: Point<Pixels>,
    pub current: Point<Pixels>,
    /// Whether pulling downward from the top region can open the Quick Action.
    pub pull_eligible: bool,
    /// Whether horizontal dragging can open or close a slide-over drawer.
    pub horizontal_eligible: bool,
    /// Dominant axis locked after initial drag threshold.
    pub axis: Option<SwipeAxis>,
}

/// Active swipe-to-dismiss gesture on an open mobile bottom sheet.
#[derive(Clone, Copy, Debug)]
pub struct MobileSheetSwipe {
    pub start_y: Pixels,
    pub current_y: Pixels,
}

/// Active horizontal swipe-to-close gesture on a mobile Tab Switcher card.
#[derive(Clone, Copy, Debug)]
pub struct MobileTabSwipe {
    pub index: usize,
    pub start_x: Pixels,
    pub current_x: Pixels,
}

/// Fast equality check for two [`SharedString`]s, short-circuiting when both
/// point to the same underlying `Arc<str>` / `&'static str`.
#[inline]
pub(crate) fn same_shared_str(a: &SharedString, b: &SharedString) -> bool {
    (a.as_ptr(), a.len()) == (b.as_ptr(), b.len()) || a == b
}

/// Isolated status-bar view for the active document's word & character counts.
///
/// Keeping `EditorState` reads inside this tiny child `Entity` ensures typing
/// into the active document does not mark `Workbench` (and its full sidebar
/// file tree) dirty on every keystroke, preserving `gpui-fast` view retention.
#[derive(Default)]
pub(crate) struct DocumentCountsView {
    target: Option<(
        (ItemId, ItemId),
        Entity<gpui_kit::component::input::EditorState>,
    )>,
    cache: Option<CountsCache>,
    _sub: Option<Subscription>,
}

impl DocumentCountsView {
    pub(crate) fn set_target(
        &mut self,
        target: Option<(
            (ItemId, ItemId),
            Entity<gpui_kit::component::input::EditorState>,
        )>,
        cx: &mut Context<Self>,
    ) {
        if target.is_none() {
            self.cache = None;
        }
        self._sub = target
            .as_ref()
            .map(|(_, body)| cx.observe(body, |_, _, cx| cx.notify()));
        self.target = target;
        cx.notify();
    }
}

impl Render for DocumentCountsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some((doc, body)) = self.target.as_ref() else {
            return div().into_any_element();
        };
        let text = body.read(cx).value();
        let (words, characters) = match self.cache.as_ref() {
            Some(cached) if cached.doc == *doc && same_shared_str(&cached.text, &text) => {
                cached.counts
            }
            _ => {
                let computed = counts(&text);
                self.cache = Some(CountsCache {
                    doc: *doc,
                    text,
                    counts: computed,
                });
                computed
            }
        };
        div()
            .id("document-counts")
            .test_support()
            .child(format!(
                "{} {}",
                crate::i18n::count("count.words", words),
                crate::i18n::count("count.characters", characters),
            ))
            .into_any_element()
    }
}

pub(crate) struct CountsCache {
    pub doc: (ItemId, ItemId),
    pub text: SharedString,
    pub counts: (usize, usize),
}

pub(crate) struct OutlineRow {
    pub level: usize,
    pub line: usize,
    pub text: SharedString,
}

pub(crate) struct OutlineCache {
    pub doc: (ItemId, ItemId),
    pub text: SharedString,
    pub lowest: usize,
    pub rows: std::rc::Rc<[OutlineRow]>,
}

pub(crate) struct SearchRow {
    pub hit: crate::shared::model::SearchItem,
    pub title: SharedString,
    pub match_positions: Vec<usize>,
    pub workspace: SharedString,
    pub snippet_label: Option<SharedString>,
    pub aria_label: SharedString,
}

pub(crate) struct SearchRowsCache {
    pub results_fingerprint: u64,
    pub query: SharedString,
    pub narrow: bool,
    pub language: crate::i18n::Language,
    pub rows: std::rc::Rc<[SearchRow]>,
}

pub(crate) struct LinksCache {
    pub doc: (ItemId, ItemId),
    pub docs_hash: u64,
    pub text: SharedString,
    pub outgoing: std::rc::Rc<[crate::shared::model::DocumentItem]>,
    pub unlinked: std::rc::Rc<[crate::shared::model::DocumentItem]>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct TreeRowsKey {
    pub workspace: Option<ItemId>,
    pub docs_hash: u64,
    pub sort: SortOrder,
    pub selected: Option<ItemId>,
    pub folder: Option<ItemId>,
    pub decorations_gen: u64,
    pub language: crate::i18n::Language,
}

pub(crate) struct TreeRowsCache {
    pub key: TreeRowsKey,
    pub rows: Vec<crate::shared::sidebar_tree::TreeRow>,
}

/// What the frame shows.
pub struct Shell {
    pub left_open: bool,
    pub right_open: bool,
    pub left: LeftView,
    /// The plugin's view the left sidebar shows, with [`LeftView::Plugin`].
    pub left_plugin: Option<(String, String)>,
    pub right: RightView,
    /// The plugin's view the right sidebar shows, with
    /// [`RightView::Plugin`].
    pub right_plugin: Option<(String, String)>,
    pub sort: SortOrder,
    /// The links and tags of the active document, by its workspace and
    /// resource, when the client has them.
    pub details: Option<((ItemId, ItemId), AnyView)>,
    pub(crate) details_body: Option<EntityId>,
    /// The sharing panel of a document or folder, and whether its popover
    /// is open.
    pub sharing: Option<((ItemId, ItemId), AnyView)>,
    pub share_open: bool,
    /// Whether the share popover stepped aside for a dialog, such as the
    /// confirmation to revoke a link, and comes back when it closes.
    pub share_aside: bool,
    /// The document or folder being renamed in the tree, with the field of
    /// its new name.
    pub renaming: Option<(ItemId, Entity<InputState>, Subscription)>,
    /// Whether the window is narrow (mobile layout: single top bar, floating
    /// pill navigation bar, slide-over drawers, and tab switcher / ribbon sheets).
    pub narrow: bool,
    /// Which mobile overlay sheet is active in narrow viewports.
    pub mobile_sheet: MobileSheet,
    /// Active swipe gesture on narrow viewports (horizontal drawers or vertical pull-down).
    pub mobile_swipe: Option<MobileSwipe>,
    /// Live vertical drag state on an open mobile bottom sheet.
    pub mobile_sheet_swipe: Option<MobileSheetSwipe>,
    /// Live horizontal drag state on a card in the mobile Tab Switcher.
    pub mobile_tab_swipe: Option<MobileTabSwipe>,
    /// Where a tab or document being dragged would drop now.
    pub drop: Option<crate::shared::dragging::DropTarget>,
    /// The comments view, once shown, and what it asks of the workbench.
    pub comments: Option<(
        Entity<crate::shared::comments_view::CommentsView>,
        Subscription,
    )>,
    /// Memoized active-document word/character counts, outline headings,
    /// outgoing/unlinked mentions, and sorted file-tree rows.
    pub(crate) counts_cache: std::cell::RefCell<Option<CountsCache>>,
    pub(crate) counts_view: Option<Entity<DocumentCountsView>>,
    pub(crate) counts_target: Option<((ItemId, ItemId), EntityId)>,
    pub(crate) outline_cache: std::cell::RefCell<Option<OutlineCache>>,
    pub(crate) links_cache: std::cell::RefCell<Option<LinksCache>>,
    pub(crate) tree_rows_cache: std::cell::RefCell<Option<TreeRowsCache>>,
    pub(crate) search_rows_cache: std::cell::RefCell<Option<SearchRowsCache>>,
    pub(crate) search_list: ListState,
    pub(crate) outline_scroll: UniformListScrollHandle,
}

impl Default for Shell {
    fn default() -> Self {
        Self {
            left_open: true,
            right_open: false,
            left: LeftView::Files,
            left_plugin: None,
            right: RightView::Outline,
            right_plugin: None,
            sort: SortOrder::NameAscending,
            details: None,
            details_body: None,
            sharing: None,
            share_open: false,
            share_aside: false,
            renaming: None,
            narrow: false,
            mobile_sheet: MobileSheet::None,
            mobile_swipe: None,
            mobile_sheet_swipe: None,
            mobile_tab_swipe: None,
            drop: None,
            comments: None,
            counts_cache: std::cell::RefCell::new(None),
            counts_view: None,
            counts_target: None,
            outline_cache: std::cell::RefCell::new(None),
            links_cache: std::cell::RefCell::new(None),
            tree_rows_cache: std::cell::RefCell::new(None),
            search_rows_cache: std::cell::RefCell::new(None),
            search_list: ListState::new(0, ListAlignment::Top, px(120.)),
            outline_scroll: UniformListScrollHandle::new(),
        }
    }
}

/// The width of the ribbon, in rem.
pub const RIBBON: f32 = 2.75;

/// A command of the ribbon: an icon, named by its label.
pub fn ribbon_button(
    id: &'static str,
    icon: Lucide,
    label: SharedString,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    Button::new(id)
        .ghost()
        .small()
        .icon(Icon::new(icon))
        .tooltip(label.clone())
        .accessibility_label(label)
        .on_click(on_click)
        .into_any_element()
}

/// Whether the ribbon is shown.
pub fn ribbon_shown(cx: &App) -> bool {
    crate::shared::appearance::Appearance::show_ribbon(cx)
}

/// The pane at the top left of the panes, whose header holds the left
/// sidebar's toggle while the sidebar is closed.
pub fn top_left_pane(node: &crate::shared::layout::Node) -> crate::shared::layout::PaneId {
    match node {
        crate::shared::layout::Node::Pane(pane) => pane.id,
        crate::shared::layout::Node::Split { children, .. } => children
            .first()
            .map(top_left_pane)
            .unwrap_or(crate::shared::layout::PaneId(0)),
    }
}

/// The pane at the top right of the panes, whose header holds the right
/// sidebar's toggle.
pub fn top_right_pane(node: &crate::shared::layout::Node) -> crate::shared::layout::PaneId {
    match node {
        crate::shared::layout::Node::Pane(pane) => pane.id,
        crate::shared::layout::Node::Split { axis, children } => {
            let child = match axis {
                crate::shared::layout::Axis::Row => children.last(),
                crate::shared::layout::Axis::Column => children.first(),
            };
            child
                .map(top_right_pane)
                .unwrap_or(crate::shared::layout::PaneId(0))
        }
    }
}

/// Whether `target` sits along the top edge of the pane layout (so its tab bar
/// merges with the native title bar on desktop).
pub fn is_top_pane(
    node: &crate::shared::layout::Node,
    target: crate::shared::layout::PaneId,
) -> bool {
    match node {
        crate::shared::layout::Node::Pane(pane) => pane.id == target,
        crate::shared::layout::Node::Split { axis, children } => match axis {
            crate::shared::layout::Axis::Row => {
                children.iter().any(|child| is_top_pane(child, target))
            }
            crate::shared::layout::Axis::Column => children
                .first()
                .is_some_and(|child| is_top_pane(child, target)),
        },
    }
}

/// Extra left padding needed on macOS so traffic lights at `(9, 9)` never
/// overlap tabs or sidebar buttons.
pub fn macos_header_left_inset(ribbon_visible: bool) -> Pixels {
    if cfg!(target_os = "macos") {
        if ribbon_visible { px(36.) } else { px(80.) }
    } else {
        px(0.)
    }
}

/// Empty draggable title-bar spacer for merged tab/sidebar headers on desktop.
pub fn window_drag_area(id: impl Into<ElementId>) -> Stateful<Div> {
    let base = div().id(id).flex_1().min_w(px(16.)).h_full();
    #[cfg(target_arch = "wasm32")]
    {
        base
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        base.window_control_area(WindowControlArea::Drag)
            .on_mouse_down(MouseButton::Left, |_, window, _| {
                if !window.default_prevented() {
                    window.start_window_move();
                }
            })
            .when(cfg!(target_os = "macos"), |this| {
                this.on_double_click(|_, window, _| window.titlebar_double_click())
            })
            .when(cfg!(target_os = "linux"), |this| {
                this.on_double_click(|_, window, _| window.zoom_window())
            })
    }
}

/// Native-style minimize / maximize / close buttons merged into the right end
/// of the top bar on Windows and client-side-decorated Linux. Returns `None` on
/// macOS, Web, and server-side-decorated Linux.
pub fn window_controls(window: &Window, cx: &App) -> Option<AnyElement> {
    #[cfg(any(target_arch = "wasm32", target_os = "macos"))]
    {
        let _ = (window, cx);
        None
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "macos")))]
    {
        #[cfg(target_os = "linux")]
        if !matches!(window.window_decorations(), Decorations::Client { .. }) {
            return None;
        }
        let theme = cx.theme();
        let is_linux = cfg!(target_os = "linux");
        let maximized = window.is_maximized();
        let controls = window.window_controls();
        let fg = theme.foreground;
        let hover_bg = theme.sidebar_accent;
        let danger_bg = theme.danger;
        let danger_fg = theme.danger_foreground;

        let make_btn =
            |id: &'static str, icon: IconName, area: WindowControlArea, is_close: bool| {
                let btn = h_flex()
                    .id(id)
                    .w(px(36.))
                    .h_full()
                    .items_center()
                    .justify_center()
                    .text_color(fg)
                    .hover(move |style| {
                        if is_close {
                            style.bg(danger_bg).text_color(danger_fg)
                        } else {
                            style.bg(hover_bg)
                        }
                    })
                    .window_control_area(area)
                    .child(Icon::new(icon).small());
                if is_linux {
                    btn.on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        match area {
                            WindowControlArea::Min => window.minimize_window(),
                            WindowControlArea::Max => window.zoom_window(),
                            WindowControlArea::Close => window.remove_window(),
                            _ => {}
                        }
                    })
                } else {
                    btn
                }
            };

        let mut row = h_flex()
            .id("merged-window-controls")
            .h_full()
            .flex_none()
            .items_center();
        if controls.minimize || !is_linux {
            row = row.child(make_btn(
                "win-minimize",
                IconName::WindowMinimize,
                WindowControlArea::Min,
                false,
            ));
        }
        if controls.maximize || !is_linux {
            row = row.child(make_btn(
                "win-maximize",
                if maximized {
                    IconName::WindowRestore
                } else {
                    IconName::WindowMaximize
                },
                WindowControlArea::Max,
                false,
            ));
        }
        row = row.child(make_btn(
            "win-close",
            IconName::WindowClose,
            WindowControlArea::Close,
            true,
        ));
        Some(row.into_any_element())
    }
}

/// The words and characters of a text. Text without spaces between its
/// words, such as Japanese, counts each of its letters as a word.
pub fn counts(text: &str) -> (usize, usize) {
    let mut words = 0;
    let mut characters = 0;
    let mut in_word = false;
    for character in text.chars() {
        if character != '\n' && character != '\r' {
            characters += 1;
        }
        if is_cjk(character) {
            words += 1;
            in_word = false;
        } else if character.is_alphanumeric() || character == '\'' || character == '’' {
            if !in_word {
                words += 1;
                in_word = true;
            }
        } else {
            in_word = false;
        }
    }
    (words, characters)
}

fn is_cjk(character: char) -> bool {
    matches!(character as u32,
        0x3040..=0x30ff // hiragana, katakana
        | 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff // ideographs
        | 0xac00..=0xd7af // hangul
        | 0xff66..=0xff9f) // half-width katakana
}

/// A heading of a document's outline: its level, text, and line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heading {
    pub level: usize,
    pub text: String,
    pub line: usize,
}

/// The headings of a Markdown text, outside code blocks.
pub fn outline(text: &str) -> Vec<Heading> {
    refmd_markdown::outline::headings(text)
        .into_iter()
        .filter(|h| !h.text.is_empty())
        .map(|h| Heading {
            level: usize::from(h.level),
            text: h.text,
            line: h.line,
        })
        .collect()
}

impl<B: Hooks> Workbench<B> {
    /// The window's frame in a wide window: the sidebars beside the panes,
    /// and the status bar in the bottom corner.
    pub(crate) fn render_frame(
        &self,
        main: AnyElement,
        safe_bottom: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .when(ribbon_shown(cx), |this| {
                this.child(self.render_ribbon(safe_bottom, cx))
            })
            .when(self.shell.left_open, |this| {
                this.child(self.render_left_sidebar(safe_bottom, window, cx))
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .when_some(
                        self.render_missing_shared_plugins_banner(cx)
                            .or_else(|| self.render_pending_plugin_grants_banner(cx)),
                        |this, banner| this.child(banner),
                    )
                    .child(div().flex_1().min_h_0().w_full().child(main)),
            )
            .when(self.shell.right_open, |this| {
                this.child(self.render_right_sidebar(window, cx))
            })
            .when_some(self.render_uploading_indicator(cx), |this, badge| {
                this.child(badge)
            })
            .child(self.render_status(safe_bottom, cx))
            .into_any_element()
    }

    /// Floating progress pill shown while encrypting/uploading attachments or
    /// while a plugin reports live progress via `progress.set`.
    fn render_uploading_indicator(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let label: SharedString = if let Some(uploading) = self.uploading_attachment.as_ref() {
            if uploading.total > 1 {
                tr_with(
                    "attach.uploading",
                    &[
                        ("name", uploading.name.as_str()),
                        ("current", &uploading.current.to_string()),
                        ("total", &uploading.total.to_string()),
                    ],
                )
            } else {
                tr_with(
                    "attach.uploading_single",
                    &[("name", uploading.name.as_str())],
                )
            }
        } else if let Some((_, progress)) = self.plugin_progress.as_ref() {
            progress.display_label().into()
        } else {
            return None;
        };
        let theme = cx.theme();
        Some(
            h_flex()
                .absolute()
                .bottom_10()
                .right_4()
                .gap_2()
                .px_3()
                .py_1p5()
                .rounded_md()
                .bg(theme.popover)
                .border_1()
                .border_color(theme.primary.opacity(0.45))
                .shadow_md()
                .items_center()
                .child(
                    Icon::new(IconName::LoaderCircle)
                        .small()
                        .text_color(theme.primary),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.popover_foreground)
                        .child(label),
                )
                .into_any_element(),
        )
    }

    /// A subtle banner at the top of the main area when the active workspace
    /// has enabled third-party shared plugins that are not yet installed on
    /// this device.
    fn render_missing_shared_plugins_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let workspace = self.workspace?;
        let missing = self.missing_shared_plugins();
        if missing.is_empty() {
            return None;
        }
        let names = missing
            .iter()
            .map(|(id, src)| {
                if src.name.is_empty() {
                    id.as_str()
                } else {
                    src.name.as_str()
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let single_install = if missing.len() == 1 && !missing[0].1.url.is_empty() {
            Some((missing[0].1.url.clone(), missing[0].1.hash.clone()))
        } else {
            None
        };
        let theme = cx.theme().clone();
        Some(
            h_flex()
                .id("missing-shared-plugins-banner")
                .w_full()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(theme.muted)
                .border_b_1()
                .border_color(theme.border)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(
                            Icon::new(Lucide::Puzzle)
                                .size_4()
                                .text_color(theme.muted_foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(theme.foreground)
                                .child(tr_with(
                                    "plugins.shared_missing_banner",
                                    &[("names", &names)],
                                )),
                        ),
                )
                .child(
                    h_flex()
                        .flex_none()
                        .gap_1()
                        .items_center()
                        .when_some(single_install, |this, (url, hash)| {
                            this.child(
                                Button::new("banner-install-shared-plugin")
                                    .primary()
                                    .small()
                                    .label(tr("plugins.install_ellipsis"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.install_shared_plugin(
                                            url.clone(),
                                            hash.clone(),
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                        })
                        .child(
                            Button::new("banner-open-shared-plugins")
                                .ghost()
                                .small()
                                .label(tr("plugins.shared_title"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_workspace_dialog(Some("shared-plugins"), window, cx);
                                })),
                        )
                        .child(
                            Button::new("banner-dismiss-shared-plugins")
                                .ghost()
                                .small()
                                .icon(IconName::Close)
                                .tooltip(tr("common.close"))
                                .accessibility_label(tr("common.close"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.dismiss_missing_shared_plugins(workspace, cx);
                                })),
                        ),
                )
                .into_any_element(),
        )
    }

    /// A subtle banner at the top of the main area when enabled shared plugins
    /// in the active workspace still need capability grants on this device.
    fn render_pending_plugin_grants_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let workspace = self.workspace?;
        let pending = self.pending_workspace_plugin_grants();
        if pending.is_empty() {
            return None;
        }
        let names = pending
            .iter()
            .map(crate::shared::plugins::PluginInfo::name)
            .collect::<Vec<_>>()
            .join(", ");
        let theme = cx.theme().clone();
        let review_plugins = pending.clone();
        let any_workspace_scoped = pending.iter().any(|info| info.workspace_scoped);
        Some(
            h_flex()
                .id("pending-plugin-grants-banner")
                .w_full()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(theme.muted)
                .border_b_1()
                .border_color(theme.border)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(
                            Icon::new(Lucide::Shield)
                                .size_4()
                                .text_color(theme.muted_foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(theme.foreground)
                                .child(tr_with(
                                    "plugins.pending_grants_banner",
                                    &[("names", &names)],
                                )),
                        ),
                )
                .child(
                    h_flex()
                        .flex_none()
                        .gap_1()
                        .items_center()
                        .child(
                            Button::new("banner-review-plugin-grants")
                                .primary()
                                .small()
                                .label(tr("plugins.review_permissions_ellipsis"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_plugin_grants_dialog(
                                        review_plugins.clone(),
                                        None,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new("banner-open-shared-plugins-grants")
                                .ghost()
                                .small()
                                .label(if any_workspace_scoped {
                                    tr("plugins.shared_title")
                                } else {
                                    tr("plugins.personal_title")
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if any_workspace_scoped {
                                        this.open_workspace_dialog(
                                            Some("shared-plugins"),
                                            window,
                                            cx,
                                        );
                                    } else {
                                        this.open_settings(Some("plugins"), window, cx);
                                    }
                                })),
                        )
                        .child(
                            Button::new("banner-dismiss-plugin-grants")
                                .ghost()
                                .small()
                                .icon(IconName::Close)
                                .tooltip(tr("common.close"))
                                .accessibility_label(tr("common.close"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.dismiss_pending_plugin_grants(workspace, cx);
                                })),
                        ),
                )
                .into_any_element(),
        )
    }

    /// The ribbon: a narrow bar at the window's left edge with the left
    /// sidebar's toggle at its top and commands under it, which the
    /// appearance settings, or its own menu, hide.
    fn render_ribbon(&self, safe_bottom: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let action = |id: &'static str, icon: Lucide, command: Command, cx: &mut Context<Self>| {
            ribbon_button(
                id,
                icon,
                command.title().into(),
                cx.listener(move |this, _, window, cx| this.run_command(command, window, cx)),
            )
        };
        let mut actions = vec![
            action(
                "ribbon-go-to",
                Lucide::FileSearch,
                Command::GoToDocument,
                cx,
            ),
            action(
                "ribbon-commands",
                Lucide::SquareTerminal,
                Command::ShowCommands,
                cx,
            ),
        ];
        if self.features.daily_notes {
            actions.push(action(
                "ribbon-daily-note",
                Lucide::Calendar,
                Command::OpenDailyNote,
                cx,
            ));
        }
        if self.features.temporary_notes && !self.is_guest() {
            actions.push(action(
                "ribbon-temporary-note",
                Lucide::StickyNote,
                Command::NewTemporaryNote,
                cx,
            ));
        }
        if self.features.templates {
            actions.push(action(
                "ribbon-insert-template",
                Lucide::FileCode,
                Command::InsertTemplate,
                cx,
            ));
        }
        if self.features.workspaces {
            actions.push(action(
                "ribbon-workspace-layouts",
                Lucide::Columns2,
                Command::LoadWorkspaceLayout,
                cx,
            ));
        }
        if self.features.git_sync && !self.is_guest() {
            actions.push(action(
                "ribbon-git-sync",
                Lucide::GitBranch,
                Command::GitConfigure,
                cx,
            ));
        }
        // Plugins' commands that ask for a button here.
        for command in self
            .plugin_commands()
            .into_iter()
            .filter(|command| command.ribbon)
        {
            let label = SharedString::from(command.title.clone());
            actions.push(
                Button::new(SharedString::from(format!(
                    "ribbon-plugin-{}-{}",
                    command.plugin, command.id
                )))
                .ghost()
                .small()
                .icon(command.icon.icon())
                .tooltip(label.clone())
                .accessibility_label(label)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.run_plugin_command(&command.plugin, &command.id, window, cx)
                }))
                .into_any_element(),
            );
        }
        let mut footer_actions = B::ribbon_actions(self, cx);
        footer_actions.push(action(
            "ribbon-shortcuts",
            Lucide::Keyboard,
            Command::KeyboardShortcuts,
            cx,
        ));
        footer_actions.push(ribbon_button(
            "open-settings",
            Lucide::Settings,
            tr("shell.settings"),
            cx.listener(|this, _, window, cx| {
                this.open_settings(None, window, cx);
            }),
        ));
        v_flex()
            .id("ribbon")
            .role(Role::Toolbar)
            .aria_label(tr("shell.ribbon"))
            .test_support()
            .w(rems(RIBBON))
            .flex_none()
            .h_full()
            .bg(theme.sidebar)
            .themed(&chain(&["window", "ribbon"]), cx)
            .context_menu(|menu, _, _| {
                menu.item(
                    PopupMenuItem::new(tr("shell.hide_ribbon"))
                        .on_click(|_, _, cx| Appearance::set_show_ribbon(false, cx)),
                )
            })
            // The header row runs on above the ribbon. On macOS the traffic
            // lights occupy the top-left corner, so keep this cell clear and
            // move the left-sidebar toggle below it.
            .child(
                h_flex()
                    .h(rems(HEADER))
                    .flex_none()
                    .justify_center()
                    .items_center()
                    .border_b_1()
                    .border_color(theme.sidebar_border)
                    .when(!cfg!(target_os = "macos"), |this| {
                        this.child(self.left_toggle(cx))
                    })
                    .when(cfg!(target_os = "macos"), |this| {
                        this.child(window_drag_area("ribbon-drag"))
                    }),
            )
            .child(
                // The line beside the ribbon is drawn over it, so that its
                // buttons are centered in the same width as the sidebar's
                // button above them.
                v_flex()
                    .relative()
                    .flex_1()
                    .justify_between()
                    .items_center()
                    .pt_2()
                    .pb(px(8.) + safe_bottom)
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .w(px(1.))
                            .bg(theme.sidebar_border),
                    )
                    .child(v_flex().items_center().gap(px(6.)).children(actions))
                    .child(v_flex().items_center().gap(px(6.)).children(footer_actions)),
            )
            .into_any_element()
    }

    /// Opens or closes the left sidebar (in narrow mode, toggles the mobile
    /// left drawer and dismisses any competing right drawer or mobile sheet).
    pub fn toggle_left_sidebar(&mut self, cx: &mut Context<Self>) {
        if self.shell.narrow {
            let opening = !self.sidebar_open;
            self.sidebar_open = opening;
            if opening {
                self.shell.right_open = false;
                self.shell.mobile_sheet = MobileSheet::None;
            }
        } else {
            self.shell.left_open = !self.shell.left_open;
        }
        cx.notify();
    }

    /// Opens or closes the right sidebar (in narrow mode, toggles the mobile
    /// right drawer and dismisses any competing left drawer or mobile sheet).
    pub fn toggle_right_sidebar(&mut self, cx: &mut Context<Self>) {
        let opening = !self.shell.right_open;
        self.shell.right_open = opening;
        if self.shell.narrow && opening {
            self.sidebar_open = false;
            self.shell.mobile_sheet = MobileSheet::None;
        }
        cx.notify();
    }

    /// Shows a view of the left sidebar, opening it.
    pub fn show_left_view(&mut self, view: LeftView, cx: &mut Context<Self>) {
        self.shell.left = view;
        self.shell.left_open = true;
        cx.notify();
    }

    /// Shows a view of the right sidebar, opening it.
    pub fn show_right_view(&mut self, view: RightView, cx: &mut Context<Self>) {
        self.shell.right = view;
        self.shell.right_open = true;
        cx.notify();
    }

    /// The button that opens or closes the left sidebar, which sits at the
    /// top of the ribbon, or, with the ribbon hidden, at the end of the
    /// sidebar's header, or at the start of the panes' headers while the
    /// sidebar is closed.
    pub(crate) fn left_toggle(&self, cx: &mut Context<Self>) -> AnyElement {
        let label = if self.shell.left_open {
            tr("shell.close_left")
        } else {
            tr("shell.open_left")
        };
        Button::new("toggle-left-sidebar")
            .ghost()
            .small()
            .icon(Icon::new(Lucide::PanelLeft))
            .tooltip(label.clone())
            .accessibility_label(label)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_left_sidebar(cx)))
            .into_any_element()
    }

    /// The button that opens or closes the right sidebar, at the end of the
    /// panes' headers.
    pub(crate) fn right_toggle(&self, cx: &mut Context<Self>) -> AnyElement {
        let label = if self.shell.right_open {
            tr("shell.close_right")
        } else {
            tr("shell.open_right")
        };
        let icon = Icon::new(Lucide::PanelRight);
        if self.shell.narrow {
            Button::new(if self.shell.right_open {
                "toggle-right-sidebar-underlay"
            } else {
                "toggle-right-sidebar"
            })
            .ghost()
            .rounded_full()
            .w(px(44.))
            .h(px(44.))
            .p_0()
            .child(icon.with_size(px(22.)))
            .tooltip(label.clone())
            .accessibility_label(label)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_right_sidebar(cx)))
            .into_any_element()
        } else {
            Button::new("toggle-right-sidebar")
                .ghost()
                .small()
                .icon(icon)
                .tooltip(label.clone())
                .accessibility_label(label)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_right_sidebar(cx)))
                .into_any_element()
        }
    }

    /// A sidebar's header: a button for each of its views, and the given
    /// buttons after them.
    #[allow(clippy::too_many_arguments)]
    fn sidebar_header(
        &self,
        id: &'static str,
        views: Vec<(AnyElement, bool)>,
        end: Option<AnyElement>,
        left_inset: Pixels,
        controls: Option<AnyElement>,
        draggable: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let has_controls = controls.is_some();
        h_flex()
            .h(rems(HEADER))
            .flex_none()
            .pl(px(8.) + left_inset)
            .when(!has_controls, |this| this.pr_2())
            .gap_1()
            .items_center()
            // The line under the header runs on under the tabs.
            .border_b_1()
            .border_color(cx.theme().sidebar_border)
            .themed(&chain(&["window", "sidebar", "sidebar-header"]), cx)
            .child(
                h_flex()
                    .id(id)
                    .role(Role::TabList)
                    .test_support()
                    .gap_1()
                    .children(views.into_iter().map(|(view, _)| view)),
            )
            .when(draggable, |this| {
                this.child(window_drag_area(SharedString::from(format!("{id}-drag"))))
            })
            .when(!draggable, |this| this.child(div().flex_1()))
            .children(end)
            .children(controls)
    }

    /// A button of a sidebar's header that shows one of its views.
    fn view_button(
        id: impl Into<ElementId>,
        icon: impl Into<Icon>,
        label: SharedString,
        selected: bool,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        Button::new(id)
            .ghost()
            .small()
            .icon(icon)
            .selected(selected)
            .aria_selected(selected)
            .tooltip(label.clone())
            .accessibility_label(label)
            .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
            .into_any_element()
    }

    /// The left sidebar drawer in a narrow (mobile) window:
    /// top workspace header + counts + settings, middle body, bottom full-width view switcher.
    pub(crate) fn render_narrow_sidebar(
        &self,
        inset_top: Pixels,
        inset_bottom: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.left_sidebar(true, inset_top, inset_bottom, window, cx)
    }

    fn render_left_sidebar(
        &self,
        safe_bottom: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.left_sidebar(false, px(0.), safe_bottom, window, cx)
    }

    fn left_sidebar(
        &self,
        full: bool,
        inset_top: Pixels,
        inset_bottom: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let left = self.shell.left;
        let mut views = vec![
            (
                Self::view_button(
                    "view-files",
                    Icon::new(Lucide::Files),
                    tr("shell.files"),
                    left == LeftView::Files,
                    |this, _, cx| this.show_left_view(LeftView::Files, cx),
                    cx,
                ),
                left == LeftView::Files,
            ),
            (
                Self::view_button(
                    "view-search",
                    Icon::new(IconName::Search),
                    tr("shell.search"),
                    left == LeftView::Search,
                    |this, window, cx| {
                        this.show_left_view(LeftView::Search, cx);
                        this.search
                            .update(cx, |search, cx| search.focus(window, cx));
                    },
                    cx,
                ),
                left == LeftView::Search,
            ),
        ];
        if self.features.bookmarks {
            views.push((
                Self::view_button(
                    "view-bookmarks",
                    Icon::new(Lucide::Bookmark),
                    tr("features.bookmarks"),
                    left == LeftView::Bookmarks,
                    |this, _, cx| this.show_left_view(LeftView::Bookmarks, cx),
                    cx,
                ),
                left == LeftView::Bookmarks,
            ));
        }
        // The plugins' views that show in the left sidebar (section 6.10).
        for own in self.own_views().into_iter().filter(|own| own.left) {
            let selected = left == LeftView::Plugin
                && self.shell.left_plugin.as_ref() == Some(&(own.plugin.clone(), own.id.clone()));
            let id = SharedString::from(format!("view-left-plugin-{}-{}", own.plugin, own.id));
            let (label, icon) = (SharedString::from(own.title.clone()), own.icon.icon());
            views.push((
                Self::view_button(
                    id,
                    icon,
                    label,
                    selected,
                    move |this, window, cx| this.open_own_view(&own, window, cx),
                    cx,
                ),
                selected,
            ));
        }
        let header: Option<AnyElement> = if full {
            Some(self.render_mobile_workspace_header(inset_top, cx))
        } else {
            Some(
                self.sidebar_header(
                    "left-views",
                    views,
                    (!ribbon_shown(cx) || cfg!(target_os = "macos")).then(|| self.left_toggle(cx)),
                    macos_header_left_inset(ribbon_shown(cx)),
                    None,
                    true,
                    cx,
                )
                .into_any_element(),
            )
        };
        let mobile_pill = full.then(|| self.render_mobile_left_view_pill(inset_bottom, cx));
        let body = match left {
            LeftView::Files => self.render_files(cx),
            LeftView::Search => self.render_search(cx),
            LeftView::Bookmarks if self.features.bookmarks => self.render_bookmarks(cx),
            LeftView::Bookmarks => self.render_files(cx),
            LeftView::Plugin => self
                .render_left_view(cx)
                .unwrap_or_else(|| self.render_files(cx)),
        };
        let sidebar = v_flex()
            .id("left-sidebar")
            .test_support()
            .role(Role::Navigation)
            .aria_label(tr("shell.left_sidebar"))
            .when(full, |this| this.w_full())
            .when(!full, |this| this.w(rems(SIDEBAR)).flex_none())
            .h_full()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .themed(&chain(&["window", "sidebar"]), cx)
            .children(header)
            .child(div().flex_1().min_h_0().child(body))
            .when_some(self.render_sidebar_invitations(cx), |this, strip| {
                this.child(strip)
            })
            .children(mobile_pill)
            .when(!full, |this| {
                this.child(self.render_workspace_profile(inset_bottom, cx))
            });
        // A theme's image is drawn behind the sidebar (themes section 7).
        match area_layer(&chain(&["window", "sidebar"]), window, cx) {
            Some(layer) => div()
                .relative()
                .h_full()
                .flex_none()
                .child(layer)
                .child(sidebar)
                .into_any_element(),
            None => sidebar.into_any_element(),
        }
    }

    /// Returns memoized `(words, characters)` for the active editor, avoiding
    /// re-scanning unchanged document text across frames.
    pub(super) fn active_document_counts(&self, cx: &App) -> Option<(usize, usize)> {
        let editor = self.editor.as_ref()?.read(cx);
        let doc = (editor.workspace(), editor.resource());
        let text = editor.body().read(cx).value();
        if let Some(cached) = self.shell.counts_cache.borrow().as_ref()
            && cached.doc == doc
            && same_shared_str(&cached.text, &text)
        {
            return Some(cached.counts);
        }
        let computed = counts(&text);
        *self.shell.counts_cache.borrow_mut() = Some(CountsCache {
            doc,
            text,
            counts: computed,
        });
        Some(computed)
    }

    /// Keeps the isolated status-bar [`DocumentCountsView`] pointed at the
    /// active editor's `EditorState` without reading `EditorState` inside
    /// `Workbench::render()`.
    pub(crate) fn sync_counts_view(&mut self, cx: &mut Context<Self>) {
        let target = self.editor.as_ref().map(|editor| {
            let ed = editor.read(cx);
            ((ed.workspace(), ed.resource()), ed.body().clone())
        });
        let next_key = target.as_ref().map(|(doc, body)| (*doc, body.entity_id()));
        if self.shell.counts_view.is_some() && self.shell.counts_target == next_key {
            return;
        }
        self.shell.counts_target = next_key;
        let view = self
            .shell
            .counts_view
            .get_or_insert_with(|| cx.new(|_| DocumentCountsView::default()))
            .clone();
        view.update(cx, |v, cx| v.set_target(target, cx));
    }

    /// The status bar in the window's bottom corner: the active document's
    /// words and characters, and the connection's state.
    pub(crate) fn render_status(&self, safe_bottom: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let (spinner, icon, text) = match &self.status {
            Status::Connecting => (
                true,
                IconName::LoaderCircle,
                tr("status.connecting").to_string(),
            ),
            Status::Online if self.is_syncing() => (
                true,
                IconName::LoaderCircle,
                tr("status.syncing").to_string(),
            ),
            Status::Online => (
                false,
                IconName::CircleCheck,
                tr("status.synced").to_string(),
            ),
            Status::Offline(_) => (
                false,
                IconName::TriangleAlert,
                tr("status.offline").to_string(),
            ),
            Status::SignedOut | Status::Revoked => (
                false,
                IconName::CircleAlert,
                tr("status.signed_out").to_string(),
            ),
        };
        let nvim_item = self.editor.as_ref().and_then(|editor| {
            let editor = editor.read(cx);
            let (ready, mode, line, col, showcmd) = editor.nvim_status(cx)?;
            if !ready {
                return Some(
                    h_flex()
                        .id("nvim-mode-status")
                        .gap_1()
                        .items_center()
                        .child(
                            gpui_kit::component::spinner::Spinner::new()
                                .xsmall()
                                .color(cx.theme().muted_foreground),
                        )
                        .child("Neovim")
                        .into_any_element(),
                );
            }
            let color = match mode {
                crate::shared::nvim::NvimMode::Insert => cx.theme().success,
                crate::shared::nvim::NvimMode::Visual
                | crate::shared::nvim::NvimMode::VisualLine
                | crate::shared::nvim::NvimMode::VisualBlock => cx.theme().warning,
                crate::shared::nvim::NvimMode::Replace => cx.theme().danger,
                crate::shared::nvim::NvimMode::Command => cx.theme().info,
                crate::shared::nvim::NvimMode::Normal
                | crate::shared::nvim::NvimMode::OperatorPending => cx.theme().primary,
            };
            Some(
                h_flex()
                    .id("nvim-mode-status")
                    .gap_2()
                    .items_center()
                    .test_support()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color)
                            .child(mode.label()),
                    )
                    .when(!showcmd.is_empty(), |this| {
                        this.child(
                            div()
                                .font_family("monospace")
                                .text_color(cx.theme().foreground)
                                .child(showcmd.to_owned()),
                        )
                    })
                    .child(format!("Ln {}, Col {}", line + 1, col + 1))
                    .into_any_element(),
            )
        });
        h_flex()
            .id("status-bar")
            .absolute()
            .bottom_0()
            .right_0()
            .gap_2()
            .pl_2()
            .pr_2()
            .pt_1()
            .pb(px(4.) + safe_bottom)
            .items_center()
            .rounded_tl(rems(0.5))
            .border_t_1()
            .border_l_1()
            .border_color(cx.theme().sidebar_border)
            .bg(cx.theme().sidebar)
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .themed(&chain(&["window", "status-bar"]), cx)
            .children(nvim_item)
            .children(self.render_status_items())
            .when(self.editor.is_some(), |this| {
                this.children(self.shell.counts_view.clone())
            })
            .child(if spinner {
                gpui_kit::component::spinner::Spinner::new()
                    .xsmall()
                    .color(cx.theme().muted_foreground)
                    .into_any_element()
            } else {
                Icon::new(icon).xsmall().into_any_element()
            })
            // The status is drawn by its live region, which announces its
            // changes (WCAG 4.1.3) and is its one node, so that a reader
            // moving through the window meets it once. The element around
            // it has no role; it names the status for tests.
            .child(
                div()
                    .id("sync-status")
                    .aria_label(text.clone())
                    .test_support()
                    .child(gpui_kit::component::live_region::LiveRegion::new(
                        "sync-announcement",
                        text,
                    )),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Heading, counts, outline};

    #[test]
    fn words_and_characters_are_counted_in_every_script() {
        assert_eq!(counts("Hello, world"), (2, 12));
        assert_eq!(counts("It's done.\n"), (2, 10));
        // Each Japanese letter counts as a word, and Latin words in it as
        // one each.
        assert_eq!(counts("日本語のRefMD"), (5, 9));
        assert_eq!(counts(""), (0, 0));
    }

    #[test]
    fn the_outline_lists_headings_outside_code() {
        let text = "# Title\n\nText\n\n## Part one ##\n```\n# not a heading\n```\n#tag\n### Deep\n";
        assert_eq!(
            outline(text),
            vec![
                Heading {
                    level: 1,
                    text: "Title".into(),
                    line: 0
                },
                Heading {
                    level: 2,
                    text: "Part one".into(),
                    line: 4
                },
                Heading {
                    level: 3,
                    text: "Deep".into(),
                    line: 9
                },
            ]
        );
    }
}
