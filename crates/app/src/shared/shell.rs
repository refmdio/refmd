//! The frame of the workbench, shared by both clients: a left sidebar with
//! the workspace's files and search, the workspace switcher, help, and
//! settings at its foot; the panes of open documents; a right sidebar with
//! views of the active document, such as its outline; and a status bar in
//! the window's bottom corner with the document's counts and the
//! connection's state. Either sidebar can be closed.

#[cfg(not(target_arch = "wasm32"))]
use gpui_kit::base::InteractiveElementExt as _;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::appearance::Appearance;
use super::commands::Command;
use super::model::{ItemId, Status};
use super::sidebar_tree::KeyboardTree;
use super::text::display_title;
use super::theme_parts::{PartName, Themed as _, area_layer, chain, within};
use super::workbench::{Hooks, Workbench, list_row, workspace_name};
use crate::i18n::{tr, tr_with};
use gpui_kit::assets::IconName as Lucide;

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
    /// Starting point of an in-progress horizontal swipe gesture on narrow viewports.
    pub mobile_swipe: Option<Point<Pixels>>,
    /// Where a tab or document being dragged would drop now.
    pub drop: Option<super::dragging::DropTarget>,
    /// The comments view, once shown, and what it asks of the workbench.
    pub comments: Option<(Entity<super::comments_view::CommentsView>, Subscription)>,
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
            sharing: None,
            share_open: false,
            share_aside: false,
            renaming: None,
            narrow: false,
            mobile_sheet: MobileSheet::None,
            mobile_swipe: None,
            drop: None,
            comments: None,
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
    super::appearance::Appearance::show_ribbon(cx)
}

/// The pane at the top left of the panes, whose header holds the left
/// sidebar's toggle while the sidebar is closed.
pub fn top_left_pane(node: &super::layout::Node) -> super::layout::PaneId {
    match node {
        super::layout::Node::Pane(pane) => pane.id,
        super::layout::Node::Split { children, .. } => children
            .first()
            .map(top_left_pane)
            .unwrap_or(super::layout::PaneId(0)),
    }
}

/// The pane at the top right of the panes, whose header holds the right
/// sidebar's toggle.
pub fn top_right_pane(node: &super::layout::Node) -> super::layout::PaneId {
    match node {
        super::layout::Node::Pane(pane) => pane.id,
        super::layout::Node::Split { axis, children } => {
            let child = match axis {
                super::layout::Axis::Row => children.last(),
                super::layout::Axis::Column => children.first(),
            };
            child
                .map(top_right_pane)
                .unwrap_or(super::layout::PaneId(0))
        }
    }
}

/// Whether `target` sits along the top edge of the pane layout (so its tab bar
/// merges with the native title bar on desktop).
pub fn is_top_pane(node: &super::layout::Node, target: super::layout::PaneId) -> bool {
    match node {
        super::layout::Node::Pane(pane) => pane.id == target,
        super::layout::Node::Split { axis, children } => match axis {
            super::layout::Axis::Row => children.iter().any(|child| is_top_pane(child, target)),
            super::layout::Axis::Column => children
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
    let mut in_word = false;
    for character in text.chars() {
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
    let characters = text.chars().filter(|c| *c != '\n' && *c != '\r').count();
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
    let mut headings = Vec::new();
    let mut fence: Option<&str> = None;
    for (line, content) in text.lines().enumerate() {
        let trimmed = content.trim_start();
        for marker in ["```", "~~~"] {
            if trimmed.starts_with(marker) {
                fence = match fence {
                    Some(open) if open == marker => None,
                    None => Some(marker),
                    other => other,
                };
            }
        }
        if fence.is_some() || content.starts_with("    ") {
            continue;
        }
        let level = trimmed.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&level) {
            let rest = &trimmed[level..];
            if rest.is_empty() || rest.starts_with(' ') {
                let text = rest.trim().trim_end_matches('#').trim().to_owned();
                if !text.is_empty() {
                    headings.push(Heading { level, text, line });
                }
            }
        }
    }
    headings
}

impl<B: Hooks> Workbench<B> {
    /// The window's frame in a wide window: the sidebars beside the panes,
    /// and the status bar in the bottom corner.
    pub(crate) fn render_frame(
        &self,
        main: AnyElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .when(ribbon_shown(cx), |this| this.child(self.render_ribbon(cx)))
            .when(self.shell.left_open, |this| {
                this.child(self.render_left_sidebar(window, cx))
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .when_some(
                        self.render_missing_shared_plugins_banner(cx),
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
            .child(self.render_status(cx))
            .into_any_element()
    }

    /// Floating progress pill shown while encrypting and uploading attachments.
    fn render_uploading_indicator(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let uploading = self.uploading_attachment.as_ref()?;
        let label = if uploading.total > 1 {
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

    /// The ribbon: a narrow bar at the window's left edge with the left
    /// sidebar's toggle at its top and commands under it, which the
    /// appearance settings, or its own menu, hide.
    fn render_ribbon(&self, cx: &mut Context<Self>) -> AnyElement {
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
        if self.core_plugins.daily_notes {
            actions.push(action(
                "ribbon-daily-note",
                Lucide::Calendar,
                Command::OpenDailyNote,
                cx,
            ));
        }
        if self.core_plugins.templates {
            actions.push(action(
                "ribbon-insert-template",
                Lucide::FileCode,
                Command::InsertTemplate,
                cx,
            ));
        }
        if self.core_plugins.workspaces {
            actions.push(action(
                "ribbon-workspace-layouts",
                Lucide::Columns2,
                Command::LoadWorkspaceLayout,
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
                    .py_2()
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
        Button::new("toggle-right-sidebar")
            .ghost()
            .small()
            .icon(Icon::new(Lucide::PanelRight))
            .tooltip(label.clone())
            .accessibility_label(label)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_right_sidebar(cx)))
            .into_any_element()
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
            .tooltip(label.clone())
            .accessibility_label(label)
            .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
            .into_any_element()
    }

    /// The left sidebar in place of the document, in a narrow window.
    pub(crate) fn render_narrow_sidebar(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.left_sidebar(true, window, cx)
    }

    fn render_left_sidebar(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.left_sidebar(false, window, cx)
    }

    fn left_sidebar(&self, full: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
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
        if self.core_plugins.bookmarks {
            views.push((
                Self::view_button(
                    "view-bookmarks",
                    Icon::new(Lucide::Bookmark),
                    tr("core_plugins.bookmarks"),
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
        let header = (!full).then(|| {
            self.sidebar_header(
                "left-views",
                views,
                (!ribbon_shown(cx) || cfg!(target_os = "macos")).then(|| self.left_toggle(cx)),
                macos_header_left_inset(ribbon_shown(cx)),
                None,
                true,
                cx,
            )
        });
        let mobile_pill = full.then(|| self.render_mobile_left_view_pill(cx));
        let body = match left {
            LeftView::Files => self.render_files(cx),
            LeftView::Search => self.render_search(cx),
            LeftView::Bookmarks if self.core_plugins.bookmarks => self.render_bookmarks(cx),
            LeftView::Bookmarks => self.render_files(cx),
            LeftView::Plugin => self
                .render_left_view()
                .unwrap_or_else(|| self.render_files(cx)),
        };
        let mobile_counts = full.then(|| {
            let files = self.documents.iter().filter(|doc| !doc.is_folder()).count();
            let folders = self.documents.iter().filter(|doc| doc.is_folder()).count();
            div()
                .id("mobile-drawer-counts")
                .test_support()
                .px_3()
                .pb_2()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(format!(
                    "{}, {}",
                    crate::i18n::count("count.files", files),
                    crate::i18n::count("count.folders", folders),
                ))
        });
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
            .children(mobile_pill)
            .child(self.render_workspace_profile(cx))
            .children(mobile_counts);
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

    /// The files of the selected workspace, with the commands for them.
    fn render_files(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let editable = !self.is_guest()
            && self
                .workspace
                .is_some_and(|workspace| self.can_edit_in(workspace));
        let action = |id: &'static str, icon: Icon, label: SharedString| {
            Button::new(id)
                .ghost()
                .small()
                .icon(icon)
                .tooltip(label.clone())
                .accessibility_label(label)
        };
        let sort = {
            let this = this.clone();
            action(
                "sort-files",
                Icon::new(Lucide::ArrowUpDown),
                tr("shell.sort"),
            )
            .dropdown_menu(move |popup, _, cx| {
                let current = this
                    .upgrade()
                    .map(|workbench| workbench.read(cx).shell.sort)
                    .unwrap_or_default();
                let choice = |order: SortOrder, label: SharedString| {
                    let this = this.clone();
                    PopupMenuItem::new(label)
                        .checked(current == order)
                        .on_click(move |_, _, cx| {
                            this.update(cx, |this, cx| {
                                this.shell.sort = order;
                                cx.notify();
                            })
                            .ok();
                        })
                };
                popup
                    .item(choice(SortOrder::NameAscending, tr("shell.sort_ascending")))
                    .item(choice(
                        SortOrder::NameDescending,
                        tr("shell.sort_descending"),
                    ))
            })
        };
        let any_open = !self.document_tree.read(cx).open.is_empty();
        let folders: Vec<ItemId> = self
            .documents
            .iter()
            .filter(|document| document.is_folder())
            .map(|document| document.resource)
            .collect();
        let tree_state = self.document_tree.clone();
        let fold = action(
            "fold-files",
            Icon::new(if any_open {
                Lucide::ChevronsDownUp
            } else {
                Lucide::ChevronsUpDown
            }),
            if any_open {
                tr("shell.collapse_all")
            } else {
                tr("shell.expand_all")
            },
        )
        .on_click(move |_, _, cx| {
            tree_state.update(cx, |state, cx| {
                if state.open.is_empty() {
                    state.open.extend(folders.iter().copied());
                } else {
                    state.open.clear();
                }
                cx.notify();
            });
        });
        let actions = h_flex()
            .id("file-actions")
            .h(rems(HEADER))
            .flex_none()
            .p_2()
            .gap_1()
            .justify_center()
            .items_center()
            .when(editable, |this| {
                this.child(
                    action(
                        "new-document",
                        Icon::new(Lucide::FilePlus),
                        tr("workbench.new_document"),
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.new_document(window, cx))),
                )
                .child(
                    action(
                        "new-folder",
                        Icon::new(Lucide::FolderPlus),
                        tr("workbench.new_folder"),
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.new_folder(window, cx))),
                )
            })
            .child(sort)
            .child(fold);
        let selected = self
            .editor
            .as_ref()
            .map(|editor| editor.read(cx).resource());
        let mut rows = Vec::new();
        self.tree(None, selected, 0, &mut rows);
        let body = if self.workspace.is_none() {
            div()
                .p_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr("shell.no_workspace"))
                .into_any_element()
        } else {
            let open = this.clone();
            let menu = this.clone();
            let editable_tree = !self.is_guest()
                && self
                    .workspace
                    .is_some_and(|workspace| self.can_edit_in(workspace));
            KeyboardTree::new(
                "documents-tree",
                tr("workbench.documents"),
                &self.document_tree,
                rows,
                chain(&["window", "sidebar", "tree"]),
                move |resource, window, cx| {
                    open.update(cx, |this, cx| {
                        this.open_item_from_tree(resource, window, cx)
                    })
                    .ok();
                },
            )
            .when(editable_tree, |tree| {
                let (moving, importing) = (cx.entity().downgrade(), cx.entity().downgrade());
                tree.on_move(move |resource, into, window, cx| {
                    moving
                        .update(cx, |this, cx| this.move_by_drag(resource, into, window, cx))
                        .ok();
                })
                .on_import(move |paths, into, window, cx| {
                    importing
                        .update(cx, |this, cx| {
                            B::import_dropped(this, into, paths, window, cx)
                        })
                        .ok();
                })
            })
            .renaming(
                self.shell
                    .renaming
                    .as_ref()
                    .map(|(resource, input, _)| (*resource, input.clone())),
                {
                    let this = cx.entity().downgrade();
                    move |_, window, cx| {
                        this.update(cx, |this, cx| this.finish_rename(false, window, cx))
                            .ok();
                    }
                },
            )
            .row_menu(move |resource, popup, window, cx| {
                Workbench::<B>::tree_menu(&menu, resource, popup, window, cx)
            })
            .into_any_element()
        };
        // Below the rows, a secondary click creates at the workspace's top:
        // a document, a folder, or a document of a plugin's type.
        let types = if editable {
            self.document_types()
        } else {
            Vec::new()
        };
        let this = cx.entity().downgrade();
        let area = div()
            .id("files-empty-area")
            .test_support()
            .flex_1()
            .min_h(rems(4.));
        let empty_area: AnyElement = if !editable {
            area.into_any_element()
        } else {
            area.context_menu(move |popup, _, _| {
                let (document, folder) = (this.clone(), this.clone());
                let mut popup = popup
                    .item(
                        PopupMenuItem::new(tr("workbench.new_document"))
                            .icon(Icon::new(Lucide::FilePlus))
                            .on_click(move |_, window, cx| {
                                document
                                    .update(cx, |this, cx| {
                                        this.folder = None;
                                        this.new_document(window, cx)
                                    })
                                    .ok();
                            }),
                    )
                    .item(
                        PopupMenuItem::new(tr("workbench.new_folder"))
                            .icon(Icon::new(Lucide::FolderPlus))
                            .on_click(move |_, window, cx| {
                                folder
                                    .update(cx, |this, cx| {
                                        this.folder = None;
                                        this.new_folder(window, cx)
                                    })
                                    .ok();
                            }),
                    );
                for kind in &types {
                    let (this, kind) = (this.clone(), kind.clone());
                    let label = tr_with("plugins.new_typed", &[("type", &kind.name)]);
                    popup = popup.item(PopupMenuItem::new(label).icon(kind.icon.icon()).on_click(
                        move |_, window, cx| {
                            let kind = kind.clone();
                            this.update(cx, |this, cx| {
                                this.folder = None;
                                this.new_typed_document(kind, window, cx)
                            })
                            .ok();
                        },
                    ));
                }
                popup
            })
            .into_any_element()
        };
        v_flex()
            .size_full()
            .child(actions)
            .child(
                div()
                    .id("files")
                    .flex_1()
                    .min_h_0()
                    // The rows' fills on the spine of the header's and the
                    // footer's buttons.
                    .px_2()
                    .pb_2()
                    .overflow_y_scroll()
                    .child(v_flex().min_h_full().child(body).child(empty_area)),
            )
            .into_any_element()
    }

    /// Opens a row of the tree: a document in the active tab, or a folder
    /// open or closed, made the place for new documents.
    fn open_item_from_tree(
        &mut self,
        resource: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let folder = self
            .documents
            .iter()
            .any(|document| document.resource == resource && document.is_folder());
        if folder {
            self.document_tree.update(cx, |state, cx| {
                if !state.open.remove(&resource) {
                    state.open.insert(resource);
                }
                cx.notify();
            });
        }
        self.open_document(resource, window, cx);
    }

    /// The menu of a row of the tree.
    fn tree_menu(
        this: &WeakEntity<Self>,
        resource: ItemId,
        popup: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let Some(workbench) = this.upgrade() else {
            return popup;
        };
        let (folder, editable, types, commands) = {
            let workbench = workbench.read(cx);
            let types = workbench.document_types();
            let commands = workbench.plugin_commands();
            let folder = workbench
                .documents
                .iter()
                .any(|document| document.resource == resource && document.is_folder());
            let editable = !workbench.is_guest()
                && workbench
                    .workspace
                    .is_some_and(|workspace| workbench.can_edit_in(workspace));
            (folder, editable, types, commands)
        };
        let run =
            |label: SharedString,
             icon: Option<Icon>,
             action: fn(&mut Self, ItemId, &mut Window, &mut Context<Self>)| {
                let this = this.clone();
                let item = PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    this.update(cx, |this, cx| action(this, resource, window, cx))
                        .ok();
                });
                match icon {
                    Some(icon) => item.icon(icon),
                    None => item,
                }
            };
        // Opening or creating, then moving, then renaming and deleting, as
        // a file explorer's menu has them.
        let mut popup = popup;
        if folder {
            if editable {
                popup = popup
                    .item(run(
                        tr("workbench.new_document"),
                        Some(Icon::new(Lucide::FilePlus)),
                        |this, folder, window, cx| {
                            this.folder = Some(folder);
                            this.new_document(window, cx)
                        },
                    ))
                    .item(run(
                        tr("workbench.new_folder"),
                        Some(Icon::new(Lucide::FolderPlus)),
                        |this, folder, window, cx| {
                            this.folder = Some(folder);
                            this.new_folder(window, cx)
                        },
                    ));
                // And a document of each plugin's type, as a journal.
                for kind in types {
                    let this = this.clone();
                    let label = tr_with("plugins.new_typed", &[("type", &kind.name)]);
                    let icon = kind.icon.icon();
                    popup = popup.item(PopupMenuItem::new(label).icon(icon).on_click(
                        move |_, window, cx| {
                            let kind = kind.clone();
                            this.update(cx, |this, cx| {
                                this.folder = Some(resource);
                                this.new_typed_document(kind, window, cx)
                            })
                            .ok();
                        },
                    ));
                }
                popup = popup.separator();
            }
            popup = popup.item(run(
                tr("shell.folder_details"),
                Some(Icon::new(Lucide::Info)),
                |this, folder, window, cx| this.open_document(folder, window, cx),
            ));
        } else {
            popup = popup
                .item(run(
                    tr("shell.open_in_new_tab"),
                    Some(Icon::new(Lucide::FilePlus)),
                    |this, resource, window, cx| this.open_in_new_tab(resource, window, cx),
                ))
                .item(run(
                    tr("shell.open_to_the_right"),
                    Some(Icon::new(Lucide::Columns2)),
                    |this, resource, window, cx| this.open_to_the_right(resource, window, cx),
                ));
        }
        // Plugins' commands for the row's document or folder.
        let menu = if folder { "folder" } else { "file" };
        let offered: Vec<_> = commands
            .into_iter()
            .filter(|command| command.in_menu(menu))
            .collect();
        if !offered.is_empty() {
            popup = popup.separator();
            for command in offered {
                let this = this.clone();
                let target = if folder {
                    crate::shared::plugins::ui::CommandTarget::Folder(resource)
                } else {
                    crate::shared::plugins::ui::CommandTarget::Document(resource)
                };
                popup = popup.item(
                    PopupMenuItem::new(command.title.clone())
                        .icon(command.icon.icon())
                        .on_click(move |_, window, cx| {
                            this.update(cx, |this, cx| {
                                this.run_plugin_command_on(
                                    &command.plugin,
                                    &command.id,
                                    target.clone(),
                                    window,
                                    cx,
                                )
                            })
                            .ok();
                        }),
                );
            }
        }
        if editable {
            popup = popup
                .separator()
                .item(run(
                    tr("tree.move_menu"),
                    Some(Icon::new(Lucide::FolderInput)),
                    |this, resource, window, cx| {
                        super::moving::choose_move(this, resource, window, cx)
                    },
                ))
                .separator()
                .item(run(
                    tr("tree.rename_menu"),
                    Some(Icon::new(Lucide::Pencil)),
                    |this, resource, window, cx| this.start_rename(resource, window, cx),
                ))
                .item(
                    run(
                        tr("tree.move_to_trash"),
                        Some(Icon::new(Lucide::Trash)),
                        |this, resource, window, cx| {
                            super::moving::trash(this, resource, window, cx)
                        },
                    )
                    .danger(),
                );
        }
        let _ = window;
        popup
    }

    /// Moves a document or folder dropped in the tree into a folder, or to
    /// the top level with `into` none; not into itself or what is beneath
    /// it, nor where it is already.
    pub fn move_by_drag(
        &mut self,
        resource: ItemId,
        into: Option<ItemId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self
            .documents
            .iter()
            .find(|document| document.resource == resource)
            .map(|document| document.parent);
        let allowed = super::moving::choices(self, resource)
            .iter()
            .any(|(parent, _)| *parent == into);
        if current.is_some_and(|parent| parent != into) && allowed {
            super::moving::move_target(self, resource, into, window, cx);
        }
    }

    /// Starts renaming a document or folder in place, in the tree, with its
    /// title selected. Enter or leaving the field keeps the new name, and
    /// Escape the old one.
    pub fn start_rename(&mut self, resource: ItemId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(title) = self
            .documents
            .iter()
            .find(|document| document.resource == resource)
            .map(|document| document.title.clone())
        else {
            return;
        };
        let input = cx.new(|cx| InputState::new(window, cx).default_value(title));
        let subscription = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.finish_rename(true, window, cx);
            }
        });
        input.update(cx, |input, cx| {
            input.select_all(window, cx);
            input.focus(window, cx);
        });
        self.shell.renaming = Some((resource, input, subscription));
        cx.notify();
    }

    /// Ends renaming in the tree: keeps the new name with `keep`, unless it
    /// is empty or unchanged, and gives the tree focus again.
    pub fn finish_rename(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((resource, input, _)) = self.shell.renaming.take() else {
            return;
        };
        let title = input.read(cx).value().trim().to_owned();
        let current = self
            .documents
            .iter()
            .find(|document| document.resource == resource)
            .map(|document| document.title.clone());
        let focus = self.document_tree.read(cx).focus.clone();
        window.focus(&focus, cx);
        cx.notify();
        let (Some(workspace), true) = (
            self.workspace,
            keep && !title.is_empty() && current.as_deref() != Some(title.as_str()),
        ) else {
            return;
        };
        let reply = self.backend.rename(workspace, resource, title);
        super::backend::settle_in(self, window, cx, reply, move |this, result, window, cx| {
            match result {
                Ok(()) => {
                    // The tabs and the open editors show the new title.
                    let editors: Vec<_> = this
                        .editing
                        .open
                        .iter()
                        .filter(|(key, _)| (key.1, key.2) == (workspace, resource))
                        .map(|(_, open)| open.editor.clone())
                        .collect();
                    for editor in editors {
                        editor.update(cx, |editor, cx| editor.refresh(window, cx));
                    }
                    this.refresh_lists(cx);
                }
                Err(error) => super::workbench::notify(window, error, cx),
            }
        });
    }

    /// Opens a document in a new tab of the focused pane.
    pub fn open_in_new_tab(
        &mut self,
        resource: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editing.new_tab = true;
        self.open_document(resource, window, cx);
        self.editing.new_tab = false;
    }

    /// Opens a document in a new pane to the right of the focused one.
    pub fn open_to_the_right(
        &mut self,
        resource: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editing.layout.active_tab().is_some() {
            self.split(super::layout::Axis::Row, window, cx);
        }
        self.open_document(resource, window, cx);
    }

    /// Search across the workspace's documents, with its results.
    fn render_search(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let query = self.search.read(cx).value();
        let count = self.results.len();
        v_flex()
            .size_full()
            .child(
                div().p_2().child(
                    Input::new(&self.search)
                        .id("search")
                        .small()
                        .cleanable(true)
                        .prefix(Icon::new(IconName::Search).small())
                        .aria_label(tr("workbench.search")),
                ),
            )
            .child(
                v_flex()
                    .id("search-results")
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .gap_0p5()
                    .overflow_y_scroll()
                    .when(!query.trim().is_empty(), |results| {
                        results.child(
                            div()
                                .px_2()
                                .py_1()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(match count {
                                    0 => tr("workbench.no_matches").to_string(),
                                    n => crate::i18n::count("count.documents", n),
                                }),
                        )
                    })
                    .when(self.unindexed > 0, |results| {
                        let text = crate::i18n::count("search.indexing", self.unindexed as usize);
                        results.child(
                            div()
                                .id("search-indexing")
                                .role(Role::Status)
                                .aria_label(SharedString::from(text.clone()))
                                .test_support()
                                .px_2()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(text),
                        )
                    })
                    .children(
                        self.results
                            .iter()
                            .enumerate()
                            .map(|(index, (hit, workspace))| {
                                let hit = hit.clone();
                                let this = this.clone();
                                let title = display_title(&hit.title);
                                list_row(
                                    ("search-result", index),
                                    None,
                                    title,
                                    Some(workspace.clone()),
                                    cx,
                                )
                                .on_click(move |_, window, cx| {
                                    this.update(cx, |this, cx| this.open_hit(&hit, window, cx))
                                        .ok();
                                })
                            }),
                    ),
            )
            .into_any_element()
    }

    /// The foot of the left sidebar: the workspace switcher, with the
    /// workspace's commands in its menu, and the settings.
    fn render_workspace_profile(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let name = self
            .workspace
            .and_then(|workspace| {
                self.workspaces
                    .iter()
                    .find(|item| item.workspace == workspace)
                    .map(workspace_name)
            })
            .unwrap_or_else(|| tr("shell.choose_workspace"));
        // Its icon and name line up with the tree's chevrons and names above.
        let switcher = Button::new("workspace-menu")
            .ghost()
            .small()
            .w_full()
            .pl(rems(0.3125))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .child(
                        Icon::new(Lucide::ChevronsUpDown)
                            .xsmall()
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(div().truncate().child(name.clone())),
            )
            .tooltip(tr("workbench.workspace_menu"))
            .accessibility_label(tr_with("shell.workspace_named", &[("name", &name)]))
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |popup, _, cx| {
                let Some(workbench) = this.upgrade() else {
                    return popup;
                };
                let (workspaces, selected) = {
                    let workbench = workbench.read(cx);
                    (workbench.workspaces.clone(), workbench.workspace)
                };
                let mut popup = popup;
                for workspace in workspaces {
                    let id = workspace.workspace;
                    let this = this.clone();
                    // A workspace the server has not stored yet says so.
                    let label = match workspace.pending {
                        true => format!(
                            "{} ({})",
                            workspace_name(&workspace),
                            tr("workbench.not_synced")
                        ),
                        false => workspace_name(&workspace).to_string(),
                    };
                    popup = popup.item(
                        PopupMenuItem::new(label)
                            .checked(selected == Some(id))
                            .on_click(move |_, _, cx| {
                                this.update(cx, |this, cx| this.select_workspace(id, cx))
                                    .ok();
                            }),
                    );
                }
                // The workspaces, then creating one and the selected one's
                // dialog, as settings are kept in theirs.
                let (new_workspace, manage) = (this.clone(), this.clone());
                popup = popup.separator().item(
                    PopupMenuItem::new(tr("workbench.new_workspace")).on_click(
                        move |_, window, cx| {
                            new_workspace
                                .update(cx, |this, cx| this.new_workspace(window, cx))
                                .ok();
                        },
                    ),
                );
                if selected.is_some() {
                    popup = popup.item(PopupMenuItem::new(tr("workspace.settings")).on_click(
                        move |_, window, cx| {
                            manage
                                .update(cx, |this, cx| {
                                    this.open_workspace_dialog(None, window, cx);
                                })
                                .ok();
                        },
                    ));
                }
                popup
            });
        let left_control: AnyElement = if self.is_guest() {
            h_flex()
                .w_full()
                .min_w_0()
                .pl(rems(0.3125))
                .gap_2()
                .items_center()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(Icon::new(Lucide::Link2).xsmall())
                .child(div().truncate().child(name))
                .into_any_element()
        } else {
            switcher.into_any_element()
        };
        let show_footer_settings = !ribbon_shown(cx);
        let settings = show_footer_settings.then(|| {
            Button::new("open-settings")
                .ghost()
                .small()
                .icon(Icon::new(Lucide::Settings))
                .tooltip(tr("shell.settings"))
                .accessibility_label(tr("shell.settings"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_settings(None, window, cx);
                }))
        });
        h_flex()
            .id("workspace-profile")
            .flex_none()
            .min_h(rems(2.625))
            .p_2()
            .gap_1()
            .items_center()
            .border_t_1()
            .border_color(cx.theme().sidebar_border)
            .themed(&chain(&["window", "sidebar", "workspace-switcher"]), cx)
            .child(div().flex_1().min_w_0().child(left_control))
            .children(B::status_actions(self, cx))
            .children(settings)
            .into_any_element()
    }

    /// The right sidebar in place of the document, in a narrow window.
    pub(crate) fn render_narrow_right_sidebar(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.right_sidebar(true, window, cx)
    }

    fn render_right_sidebar(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.right_sidebar(false, window, cx)
    }

    fn right_sidebar(&self, full: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let right = self.shell.right;
        // The comments of the focused document, once their view is made.
        let comments = self
            .editing
            .layout
            .active_tab()
            .and_then(|tab| tab.document())
            .and(self.comments_view().cloned());
        let mut views = Vec::new();
        if self.core_plugins.outline {
            views.push((
                Self::view_button(
                    "view-outline",
                    Icon::new(Lucide::ListTree),
                    tr("shell.outline"),
                    right == RightView::Outline,
                    |this, _, cx| this.show_right_view(RightView::Outline, cx),
                    cx,
                ),
                right == RightView::Outline,
            ));
        }
        let details = (self.core_plugins.backlinks || self.core_plugins.outgoing_links)
            .then(|| {
                self.shell
                    .details
                    .as_ref()
                    .filter(|(document, _)| {
                        self.editor.as_ref().is_some_and(|editor| {
                            let editor = editor.read(cx);
                            *document == (editor.workspace(), editor.resource())
                        })
                    })
                    .map(|(_, view)| view.clone())
            })
            .flatten();
        if details.is_some() {
            views.push((
                Self::view_button(
                    "view-links",
                    Icon::new(Lucide::Link),
                    tr("shell.links"),
                    right == RightView::Links,
                    |this, _, cx| this.show_right_view(RightView::Links, cx),
                    cx,
                ),
                right == RightView::Links,
            ));
        }
        if self
            .editing
            .layout
            .active_tab()
            .and_then(|tab| tab.document())
            .is_some()
        {
            views.push((
                Self::view_button(
                    "view-comments",
                    Icon::new(Lucide::MessageSquare),
                    tr("comments.title"),
                    right == RightView::Comments,
                    |this, window, cx| this.show_comments(window, cx),
                    cx,
                ),
                right == RightView::Comments,
            ));
        }
        // The plugins' views that show in the sidebar.
        for own in self.own_views().into_iter().filter(|own| own.sidebar) {
            let selected = right == RightView::Plugin
                && self.shell.right_plugin.as_ref() == Some(&(own.plugin.clone(), own.id.clone()));
            let id = SharedString::from(format!("view-plugin-{}-{}", own.plugin, own.id));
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
        let side = (right == RightView::Plugin)
            .then(|| self.render_side_view())
            .flatten();
        let header = (!full).then(|| {
            self.sidebar_header(
                "right-views",
                views,
                None,
                px(0.),
                window_controls(window, cx),
                true,
                cx,
            )
        });
        let has_details = details.is_some();
        let has_doc = self
            .editing
            .layout
            .active_tab()
            .and_then(|tab| tab.document())
            .is_some();
        let mobile_pill = full.then(|| self.render_mobile_right_view_pill(has_details, has_doc, cx));
        let mobile_footer = full.then(|| self.render_mobile_right_footer(cx)).flatten();
        if let Some(side) = side {
            return self.right_sidebar_frame(full, header, side, mobile_pill, mobile_footer, cx);
        }
        let body = match (right, comments, details) {
            (RightView::Comments, Some(comments), _) => comments.into_any_element(),
            (RightView::Links, _, details)
                if self.core_plugins.backlinks || self.core_plugins.outgoing_links =>
            {
                let mut col = v_flex().w_full().gap_4();
                if self.core_plugins.backlinks
                    && let Some(details) = details
                {
                    col = col.child(details);
                }
                if self.core_plugins.outgoing_links {
                    col = col.child(self.render_outgoing_links(cx));
                }
                div()
                    .id("links-view")
                    .size_full()
                    .overflow_y_scroll()
                    .p_3()
                    .child(col)
                    .into_any_element()
            }
            _ => self.render_outline(cx),
        };
        let _ = window;
        self.right_sidebar_frame(full, header, body, mobile_pill, mobile_footer, cx)
    }

    fn render_mobile_left_view_pill(&self, cx: &mut Context<Self>) -> AnyElement {
        let left = self.shell.left;
        let current_label: SharedString = match left {
            LeftView::Files => tr("shell.files"),
            LeftView::Search => tr("shell.search"),
            LeftView::Bookmarks => tr("core_plugins.bookmarks"),
            LeftView::Plugin => self
                .own_views()
                .into_iter()
                .find(|own| {
                    own.left
                        && self.shell.left_plugin.as_ref()
                            == Some(&(own.plugin.clone(), own.id.clone()))
                })
                .map(|own| SharedString::from(own.title))
                .unwrap_or_else(|| tr("shell.files")),
        };
        let this = cx.entity().downgrade();
        let bookmarks_on = self.core_plugins.bookmarks;
        let own_views: Vec<_> = self
            .own_views()
            .into_iter()
            .filter(|own| own.left)
            .collect();
        let active_plugin = self.shell.left_plugin.clone();
        h_flex()
            .w_full()
            .flex_none()
            .justify_center()
            .py_2()
            .child(
                Button::new("mobile-left-view-pill")
                    .outline()
                    .rounded_full()
                    .h(px(36.))
                    .px_4()
                    .accessibility_label(tr("mobile.switch_view"))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(current_label)
                            .child(Icon::new(Lucide::ChevronUp).xsmall()),
                    )
                    .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                        let wb = this.clone();
                        menu = menu.item(
                            PopupMenuItem::new(tr("shell.files"))
                                .checked(left == LeftView::Files)
                                .on_click(move |_, _, cx| {
                                    wb.update(cx, |this, cx| {
                                        this.show_left_view(LeftView::Files, cx)
                                    })
                                    .ok();
                                }),
                        );
                        let wb = this.clone();
                        menu = menu.item(
                            PopupMenuItem::new(tr("shell.search"))
                                .checked(left == LeftView::Search)
                                .on_click(move |_, window, cx| {
                                    wb.update(cx, |this, cx| {
                                        this.show_left_view(LeftView::Search, cx);
                                        this.search
                                            .update(cx, |search, cx| search.focus(window, cx));
                                    })
                                    .ok();
                                }),
                        );
                        if bookmarks_on {
                            let wb = this.clone();
                            menu = menu.item(
                                PopupMenuItem::new(tr("core_plugins.bookmarks"))
                                    .checked(left == LeftView::Bookmarks)
                                    .on_click(move |_, _, cx| {
                                        wb.update(cx, |this, cx| {
                                            this.show_left_view(LeftView::Bookmarks, cx)
                                        })
                                        .ok();
                                    }),
                            );
                        }
                        for own in own_views.clone() {
                            let selected = left == LeftView::Plugin
                                && active_plugin.as_ref()
                                    == Some(&(own.plugin.clone(), own.id.clone()));
                            let wb = this.clone();
                            let title = SharedString::from(own.title.clone());
                            menu = menu.item(PopupMenuItem::new(title).checked(selected).on_click(
                                move |_, window, cx| {
                                    let own = own.clone();
                                    wb.update(cx, |this, cx| {
                                        this.open_own_view(&own, window, cx)
                                    })
                                    .ok();
                                },
                            ));
                        }
                        menu
                    }),
            )
            .into_any_element()
    }

    fn render_mobile_right_view_pill(
        &self,
        has_details: bool,
        has_doc: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let right = self.shell.right;
        let current_label: SharedString = match right {
            RightView::Outline => tr("shell.outline"),
            RightView::Links => tr("shell.links"),
            RightView::Comments => tr("comments.title"),
            RightView::Plugin => self
                .own_views()
                .into_iter()
                .find(|own| {
                    own.sidebar
                        && self.shell.right_plugin.as_ref()
                            == Some(&(own.plugin.clone(), own.id.clone()))
                })
                .map(|own| SharedString::from(own.title))
                .unwrap_or_else(|| tr("shell.outline")),
        };
        let this = cx.entity().downgrade();
        let outline_on = self.core_plugins.outline;
        let own_views: Vec<_> = self
            .own_views()
            .into_iter()
            .filter(|own| own.sidebar)
            .collect();
        let active_plugin = self.shell.right_plugin.clone();
        h_flex()
            .w_full()
            .flex_none()
            .justify_center()
            .py_2()
            .child(
                Button::new("mobile-right-view-pill")
                    .outline()
                    .rounded_full()
                    .h(px(36.))
                    .px_4()
                    .accessibility_label(tr("mobile.switch_view"))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(current_label)
                            .child(Icon::new(Lucide::ChevronUp).xsmall()),
                    )
                    .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                        if outline_on {
                            let wb = this.clone();
                            menu = menu.item(
                                PopupMenuItem::new(tr("shell.outline"))
                                    .checked(right == RightView::Outline)
                                    .on_click(move |_, _, cx| {
                                        wb.update(cx, |this, cx| {
                                            this.show_right_view(RightView::Outline, cx)
                                        })
                                        .ok();
                                    }),
                            );
                        }
                        if has_details {
                            let wb = this.clone();
                            menu = menu.item(
                                PopupMenuItem::new(tr("shell.links"))
                                    .checked(right == RightView::Links)
                                    .on_click(move |_, _, cx| {
                                        wb.update(cx, |this, cx| {
                                            this.show_right_view(RightView::Links, cx)
                                        })
                                        .ok();
                                    }),
                            );
                        }
                        if has_doc {
                            let wb = this.clone();
                            menu = menu.item(
                                PopupMenuItem::new(tr("comments.title"))
                                    .checked(right == RightView::Comments)
                                    .on_click(move |_, window, cx| {
                                        wb.update(cx, |this, cx| this.show_comments(window, cx))
                                            .ok();
                                    }),
                            );
                        }
                        for own in own_views.clone() {
                            let selected = right == RightView::Plugin
                                && active_plugin.as_ref()
                                    == Some(&(own.plugin.clone(), own.id.clone()));
                            let wb = this.clone();
                            let title = SharedString::from(own.title.clone());
                            menu = menu.item(PopupMenuItem::new(title).checked(selected).on_click(
                                move |_, window, cx| {
                                    let own = own.clone();
                                    wb.update(cx, |this, cx| {
                                        this.open_own_view(&own, window, cx)
                                    })
                                    .ok();
                                },
                            ));
                        }
                        menu
                    }),
            )
            .into_any_element()
    }

    fn render_mobile_right_footer(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let tab = self.editing.layout.active_tab().filter(|t| t.page.is_some())?;
        let title = self.tab_title(tab);
        let count_line = self.editor.as_ref().map(|editor| {
            let text = editor.read(cx).body().read(cx).value();
            let (words, chars) = counts(&text);
            format!(
                "{}, {}",
                crate::i18n::count("count.words", words),
                crate::i18n::count("count.characters", chars),
            )
        });
        Some(
            v_flex()
                .id("mobile-right-footer")
                .test_support()
                .w_full()
                .flex_none()
                .items_center()
                .px_3()
                .py_2()
                .gap(px(2.))
                .border_t_1()
                .border_color(cx.theme().sidebar_border)
                .child(
                    div()
                        .max_w_full()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().foreground)
                        .truncate()
                        .child(title),
                )
                .children(count_line.map(|line| {
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(line)
                }))
                .into_any_element(),
        )
    }

    fn right_sidebar_frame(
        &self,
        full: bool,
        header: Option<Div>,
        body: AnyElement,
        mobile_pill: Option<AnyElement>,
        mobile_footer: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .id("right-sidebar")
            .test_support()
            .role(Role::Complementary)
            .aria_label(tr("shell.right_sidebar"))
            .when(full, |this| this.w_full())
            .when(!full, |this| this.w(rems(SIDEBAR)).flex_none())
            .h_full()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .border_l_1()
            .border_color(cx.theme().sidebar_border)
            .themed(
                &within(
                    &chain(&["window"]),
                    PartName::new("sidebar").attribute("side", "right"),
                ),
                cx,
            )
            .children(header)
            .child(div().flex_1().min_h_0().child(body))
            .children(mobile_pill)
            .children(mobile_footer)
            .into_any_element()
    }

    /// The headings of the active document, each moving its caret there.
    fn render_outline(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(editor) = self.editor.clone() else {
            return div()
                .p_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr("shell.no_headings"))
                .into_any_element();
        };
        let text = editor.read(cx).body().read(cx).value();
        let headings = outline(&text);
        if headings.is_empty() {
            return div()
                .p_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr("shell.no_headings"))
                .into_any_element();
        }
        let lowest = headings
            .iter()
            .map(|heading| heading.level)
            .min()
            .unwrap_or(1);
        v_flex()
            .id("outline")
            .role(Role::List)
            .aria_label(tr("shell.outline"))
            .size_full()
            .px_2()
            .py_2()
            .overflow_y_scroll()
            .children(headings.into_iter().enumerate().map(|(index, heading)| {
                let editor = editor.clone();
                let line = heading.line;
                div()
                    .id(("outline-heading", index))
                    .role(Role::ListItem)
                    .aria_label(SharedString::from(heading.text.clone()))
                    .test_support()
                    .h(rems(1.5625))
                    .flex()
                    .items_center()
                    .pl(rems(0.5 + 1.0625 * (heading.level - lowest) as f32))
                    .pr_2()
                    .rounded(rems(0.5))
                    .text_size(rems(0.8125))
                    .hover(|this| this.bg(cx.theme().sidebar_accent))
                    .child(div().truncate().child(heading.text))
                    .on_click(move |_, window, cx| {
                        editor.update(cx, |editor, cx| editor.go_to_line(line, window, cx));
                    })
            }))
            .into_any_element()
    }

    /// Left-sidebar bookmarks view (`CorePluginId::Bookmarks`).
    fn render_bookmarks(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let active_doc = self.editor.as_ref().map(|ed| {
            let ed = ed.read(cx);
            (ed.workspace(), ed.resource())
        });
        let is_pinned = active_doc.is_some_and(|(w, r)| self.is_bookmarked(w, r));
        let mut col = v_flex()
            .id("bookmarks-list")
            .size_full()
            .px_2()
            .py_2()
            .gap_1()
            .overflow_y_scroll();
        if active_doc.is_some() {
            col = col.child(
                Button::new("bookmark-toggle-current")
                    .ghost()
                    .small()
                    .w_full()
                    .icon(Icon::new(Lucide::Bookmark))
                    .label(if is_pinned {
                        tr("bookmarks.unpin_current")
                    } else {
                        tr("bookmarks.pin_current")
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_bookmark_current(window, cx);
                    })),
            );
        }
        if self.bookmarks.is_empty() {
            col = col.child(
                div()
                    .px_2()
                    .py_2()
                    .text_xs()
                    .text_color(muted)
                    .child(tr("bookmarks.empty")),
            );
        } else {
            for (index, bookmark) in self.bookmarks.iter().enumerate() {
                let ws = bookmark.workspace;
                let res = bookmark.resource;
                let title = if bookmark.title.trim().is_empty() {
                    tr("workbench.untitled").to_string()
                } else {
                    bookmark.title.clone()
                };
                col = col.child(
                    h_flex()
                        .id(("bookmark-item", index))
                        .w_full()
                        .items_center()
                        .gap_1()
                        .px_2()
                        .h(rems(1.75))
                        .rounded(rems(0.4))
                        .hover(|s| s.bg(cx.theme().sidebar_accent))
                        .child(
                            div()
                                .id(("bookmark-open", index))
                                .flex_1()
                                .min_w_0()
                                .text_size(rems(0.8125))
                                .truncate()
                                .child(title)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if this.workspace != Some(ws) {
                                        this.select_workspace(ws, cx);
                                    }
                                    this.open_document(res, window, cx);
                                })),
                        )
                        .child(
                            Button::new(("bookmark-remove", index))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.remove_bookmark(ws, res, cx);
                                })),
                        ),
                );
            }
        }
        col.into_any_element()
    }

    /// Outgoing links and unlinked mentions for the active document
    /// (`CorePluginId::OutgoingLinks`).
    fn render_outgoing_links(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let Some((workspace, resource, text)) = self.editor.as_ref().map(|ed| {
            let ed = ed.read(cx);
            (
                ed.workspace(),
                ed.resource(),
                ed.body().read(cx).value().to_string(),
            )
        }) else {
            return div().into_any_element();
        };
        let outgoing =
            super::core_plugins::outgoing_links(&text, workspace, resource, &self.documents);
        let unlinked =
            super::core_plugins::unlinked_mentions(&text, workspace, resource, &self.documents);
        let mut out_section = v_flex().gap_1p5().child(super::workbench::section_heading(
            "heading-outgoing",
            tr("outgoing.title"),
        ));
        if outgoing.is_empty() {
            out_section =
                out_section.child(div().text_xs().text_color(muted).child(tr("outgoing.none")));
        } else {
            for (index, doc) in outgoing.into_iter().enumerate() {
                let target = doc.resource;
                let title = if doc.title.trim().is_empty() {
                    tr("workbench.untitled").to_string()
                } else {
                    doc.title
                };
                out_section = out_section.child(
                    div()
                        .id(("outgoing-link", index))
                        .w_full()
                        .px_2()
                        .py_1()
                        .rounded(rems(0.4))
                        .text_size(rems(0.8125))
                        .hover(|s| s.bg(cx.theme().sidebar_accent))
                        .child(div().truncate().child(title))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_document(target, window, cx);
                        })),
                );
            }
        }
        let mut unlinked_section = v_flex().gap_1p5().child(super::workbench::section_heading(
            "heading-unlinked",
            tr("outgoing.unlinked_title"),
        ));
        if unlinked.is_empty() {
            unlinked_section = unlinked_section.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr("outgoing.unlinked_none")),
            );
        } else {
            for (index, doc) in unlinked.into_iter().enumerate() {
                let target = doc.resource;
                let title = doc.title.clone();
                let title_for_link = doc.title;
                unlinked_section = unlinked_section.child(
                    h_flex()
                        .id(("unlinked-mention", index))
                        .w_full()
                        .items_center()
                        .gap_1()
                        .px_2()
                        .py_1()
                        .rounded(rems(0.4))
                        .hover(|s| s.bg(cx.theme().sidebar_accent))
                        .child(
                            div()
                                .id(("unlinked-open", index))
                                .flex_1()
                                .min_w_0()
                                .text_size(rems(0.8125))
                                .truncate()
                                .child(title)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_document(target, window, cx);
                                })),
                        )
                        .child(
                            Button::new(("unlinked-link-btn", index))
                                .ghost()
                                .xsmall()
                                .label(tr("outgoing.link_action"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.link_unlinked_mention(
                                        workspace,
                                        target,
                                        &title_for_link,
                                        window,
                                        cx,
                                    );
                                })),
                        ),
                );
            }
        }
        v_flex()
            .w_full()
            .gap_4()
            .child(out_section)
            .child(unlinked_section)
            .into_any_element()
    }

    /// The status bar in the window's bottom corner: the active document's
    /// words and characters, and the connection's state.
    pub(crate) fn render_status(&self, cx: &mut Context<Self>) -> AnyElement {
        let (icon, text) = match &self.status {
            Status::Connecting => (IconName::LoaderCircle, tr("status.connecting").to_string()),
            Status::Online => (IconName::CircleCheck, tr("status.synced").to_string()),
            Status::Offline(_) => (IconName::TriangleAlert, tr("status.offline").to_string()),
            Status::SignedOut | Status::Revoked => {
                (IconName::CircleAlert, tr("status.signed_out").to_string())
            }
        };
        let counts = self.editor.as_ref().map(|editor| {
            let text = editor.read(cx).body().read(cx).value();
            counts(&text)
        });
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
                super::nvim::NvimMode::Insert => cx.theme().success,
                super::nvim::NvimMode::Visual
                | super::nvim::NvimMode::VisualLine
                | super::nvim::NvimMode::VisualBlock => cx.theme().warning,
                super::nvim::NvimMode::Replace => cx.theme().danger,
                super::nvim::NvimMode::Command => cx.theme().info,
                super::nvim::NvimMode::Normal | super::nvim::NvimMode::OperatorPending => {
                    cx.theme().primary
                }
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
            .py_1()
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
            .when_some(counts, |this, (words, characters)| {
                this.child(div().id("document-counts").test_support().child(format!(
                    "{} {}",
                    crate::i18n::count("count.words", words),
                    crate::i18n::count("count.characters", characters)
                )))
            })
            .child(Icon::new(icon).xsmall())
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
