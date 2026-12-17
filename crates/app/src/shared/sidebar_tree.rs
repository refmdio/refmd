//! The sidebar's trees of workspaces and documents, operable from the
//! keyboard (WCAG 2.1.1) and named for assistive technology (4.1.2).
//!
//! The tree holds keyboard focus on itself; the row the keyboard is on is
//! reported as the focused node, so that a screen reader reads each row as
//! the keyboard reaches it. Up and Down move between the rows shown, Home and
//! End to the first and last, Right opens a folder or moves into it, Left
//! closes it or moves to its parent, and Enter or Space opens the row, as a
//! click does. Rows keep their theme parts (`tree-item[kind]:selected`).

use std::collections::BTreeSet;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::dragging::{DragChip, DraggedItem};
use super::model::ItemId;
use super::theme_parts::{Chain, Themed as _};

/// Where the keyboard is in a tree, and which of its folders are open.
/// Folders start closed.
pub struct TreeState {
    pub focus: FocusHandle,
    pub cursor: Option<ItemId>,
    pub open: BTreeSet<ItemId>,
}

impl TreeState {
    pub fn new(cx: &mut App) -> Self {
        Self {
            focus: cx.focus_handle().tab_stop(true),
            cursor: None,
            open: BTreeSet::new(),
        }
    }
}

/// A row of a tree, in the order rows are shown, with the folder it is in.
#[derive(Clone)]
pub struct TreeRow {
    pub id: ItemId,
    pub parent: Option<ItemId>,
    pub title: SharedString,
    /// Whether it holds other rows, which it shows or hides.
    pub folder: bool,
    pub selected: bool,
    /// Its theme parts, from the window down.
    pub theme: Option<Chain>,
    /// Text shown after the title, such as that it is not synced yet.
    pub detail: Option<SharedString>,
    /// Optional icon and text color from a file-tree decorating plugin (6.15).
    pub icon: Option<super::plugins::icon::PluginIcon>,
    pub color: Option<super::plugins::chrome::TreeColor>,
}

type Open = Rc<dyn Fn(ItemId, &mut Window, &mut App)>;
type MoveInto = Rc<dyn Fn(ItemId, Option<ItemId>, &mut Window, &mut App)>;
type Import = Rc<dyn Fn(Vec<std::path::PathBuf>, Option<ItemId>, &mut Window, &mut App)>;
type Menu = Rc<dyn Fn(ItemId, PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

/// A tree of documents and folders, as in a file explorer.
#[derive(Clone, IntoElement)]
pub struct KeyboardTree {
    id: ElementId,
    label: SharedString,
    rows: Vec<TreeRow>,
    state: Entity<TreeState>,
    open: Open,
    menu: Option<Menu>,
    theme: Chain,
    /// The row being renamed in place, with the field of its new name, and
    /// what Escape in the field does.
    renaming: Option<(ItemId, Entity<InputState>)>,
    cancel: Option<Open>,
    /// Moves a dragged row into a folder, or to the top level, where it is
    /// dropped.
    on_move: Option<MoveInto>,
    /// Imports files or folders dropped from the system into a folder, or
    /// the top level, where they are dropped.
    on_import: Option<Import>,
    /// Uses touch-sized row height, font size, and chevron hit area on narrow
    /// viewports.
    touch: bool,
}

impl KeyboardTree {
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        state: &Entity<TreeState>,
        rows: Vec<TreeRow>,
        theme: Chain,
        open: impl Fn(ItemId, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            rows,
            state: state.clone(),
            open: Rc::new(open),
            menu: None,
            theme,
            renaming: None,
            cancel: None,
            on_move: None,
            on_import: None,
            touch: false,
        }
    }

    /// Enables touch-friendly row height, typography, and disclosure targets.
    pub fn touch(mut self, touch: bool) -> Self {
        self.touch = touch;
        self
    }

    /// Imports files or folders dropped from the system on a folder into
    /// it, on a row into that row's folder, and on the tree's free space at
    /// the top level.
    pub fn on_import(
        mut self,
        on_import: impl Fn(Vec<std::path::PathBuf>, Option<ItemId>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_import = Some(Rc::new(on_import));
        self
    }

    /// Moves a row dropped on a folder into it, on a row into that row's
    /// folder, and on the tree's free space to the top level.
    pub fn on_move(
        mut self,
        on_move: impl Fn(ItemId, Option<ItemId>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_move = Some(Rc::new(on_move));
        self
    }

    /// Shows the field of a row's new name in place of its title; the tree
    /// leaves its keys to the field meanwhile.
    pub fn renaming(
        mut self,
        renaming: Option<(ItemId, Entity<InputState>)>,
        cancel: impl Fn(ItemId, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.renaming = renaming;
        self.cancel = Some(Rc::new(cancel));
        self
    }

    /// The menu of a row, opened by a secondary click or Shift+F10.
    pub fn row_menu(
        mut self,
        menu: impl Fn(ItemId, PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> Self {
        self.menu = Some(Rc::new(menu));
        self
    }
}

/// The rows shown: those whose folders are all open, with their depth.
pub fn shown(rows: &[TreeRow], open: &BTreeSet<ItemId>) -> Vec<(usize, usize)> {
    let mut result = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let mut depth = 0;
        let mut hidden = false;
        let mut parent = row.parent;
        while let Some(id) = parent {
            depth += 1;
            if !open.contains(&id) {
                hidden = true;
            }
            parent = rows
                .iter()
                .find(|row| row.id == id)
                .and_then(|row| row.parent);
            if depth > 64 {
                break;
            }
        }
        if !hidden {
            result.push((index, depth));
        }
    }
    result
}

/// What a key does in a tree, given the rows shown and the cursor.
#[derive(Debug, PartialEq, Eq)]
pub enum Move {
    To(ItemId),
    Open(ItemId),
    Close(ItemId),
    Activate(ItemId),
}

/// The move a key makes, if the tree handles it.
pub fn key_move(
    key: &str,
    rows: &[TreeRow],
    open: &BTreeSet<ItemId>,
    cursor: Option<ItemId>,
) -> Option<Move> {
    let visible = shown(rows, open);
    if visible.is_empty() {
        return None;
    }
    let at = cursor
        .and_then(|cursor| {
            visible
                .iter()
                .position(|(index, _)| rows[*index].id == cursor)
        })
        .or_else(|| visible.iter().position(|(index, _)| rows[*index].selected))
        .unwrap_or(0);
    let row = &rows[visible[at].0];
    let id_at = |position: usize| rows[visible[position].0].id;
    match key {
        "down" => Some(Move::To(id_at((at + 1).min(visible.len() - 1)))),
        "up" => Some(Move::To(id_at(at.saturating_sub(1)))),
        "home" => Some(Move::To(id_at(0))),
        "end" => Some(Move::To(id_at(visible.len() - 1))),
        "right" if row.folder && !open.contains(&row.id) && has_children(rows, row.id) => {
            Some(Move::Open(row.id))
        }
        "right" if row.folder => rows
            .iter()
            .find(|child| child.parent == Some(row.id))
            .map(|child| Move::To(child.id)),
        "left" if row.folder && open.contains(&row.id) && has_children(rows, row.id) => {
            Some(Move::Close(row.id))
        }
        "left" => row.parent.map(Move::To),
        "enter" | "space" => Some(Move::Activate(row.id)),
        _ => None,
    }
}

fn has_children(rows: &[TreeRow], id: ItemId) -> bool {
    rows.iter().any(|row| row.parent == Some(id))
}

/// A row's height, the gap under it, the inset of a row's text from its
/// start, and how far each level of folders moves its rows in.
const ROW: f32 = 1.5625;
const GAP: f32 = 0.125;
const TEXT_INSET: f32 = 1.5;
const LEVEL: f32 = 1.0625;
const ROW_TOUCH: f32 = 2.625;
const TEXT_INSET_TOUCH: f32 = 2.25;
const LEVEL_TOUCH: f32 = 1.25;

impl RenderOnce for KeyboardTree {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = self.state.read(cx);
        // The row the keyboard is on is outlined while the keyboard moves
        // through the tree, not after a click.
        let focused = state.focus.contains_focused(window, cx) && window.last_input_was_keyboard();
        let open = state.open.clone();
        let cursor = state
            .cursor
            .filter(|cursor| self.rows.iter().any(|row| row.id == *cursor))
            .or_else(|| {
                self.rows
                    .iter()
                    .find(|row| row.selected)
                    .or(self.rows.first())
                    .map(|row| row.id)
            });
        let focus = state.focus.clone();
        let visible = shown(&self.rows, &open);
        let count = visible.len();
        let rows = Rc::new(self.rows);
        let renaming = self.renaming.clone();
        let typing = renaming.is_some();
        let keys = {
            let (rows, open, state, activate) = (
                rows.clone(),
                open.clone(),
                self.state.clone(),
                self.open.clone(),
            );
            move |event: &KeyDownEvent, window: &mut Window, cx: &mut App| {
                let keystroke = &event.keystroke;
                let modifiers = &keystroke.modifiers;
                if typing {
                    return;
                }
                if modifiers.control || modifiers.alt || modifiers.platform || modifiers.shift {
                    return;
                }
                let current = state.read(cx).cursor.or(cursor);
                let Some(step) = key_move(&keystroke.key, &rows, &open, current) else {
                    return;
                };
                cx.stop_propagation();
                match step {
                    Move::To(id) => state.update(cx, |state, cx| {
                        state.cursor = Some(id);
                        cx.notify();
                    }),
                    Move::Open(id) => state.update(cx, |state, cx| {
                        state.open.insert(id);
                        cx.notify();
                    }),
                    Move::Close(id) => state.update(cx, |state, cx| {
                        state.open.remove(&id);
                        cx.notify();
                    }),
                    Move::Activate(id) => {
                        state.update(cx, |state, _| state.cursor = Some(id));
                        activate(id, window, cx);
                    }
                }
            }
        };
        let theme = cx.theme().clone();
        let touch = self.touch;
        let row_height = if touch { ROW_TOUCH } else { ROW };
        let text_inset = if touch { TEXT_INSET_TOUCH } else { TEXT_INSET };
        let level_step = if touch { LEVEL_TOUCH } else { LEVEL };
        let guide_offset = if touch { 1.0 } else { 0.75 };
        let font_size = if touch { rems(0.9375) } else { rems(0.8125) };
        let row_radius = if touch { rems(0.625) } else { rems(0.5) };
        // The menu of the row the keyboard's cursor is on, which a secondary
        // click on a row moves to it first; Shift+F10 opens it while the
        // tree has focus.
        let tree_menu =
            self.menu.clone().map(|menu| {
                let state = self.state.clone();
                move |popup: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>| {
                    match state.read(cx).cursor.or(cursor) {
                        Some(id) => menu(id, popup, window, cx),
                        None => popup,
                    }
                }
            });
        let tree = div()
            .id(self.id.clone())
            .role(Role::Tree)
            .aria_label(self.label.clone())
            .test_support()
            .track_focus(&focus)
            .on_key_down(keys)
            .flex()
            .flex_col()
            .themed(&self.theme, cx)
            .children(
                visible
                    .into_iter()
                    .enumerate()
                    .map(|(position, (index, depth))| {
                        let row = rows[index].clone();
                        let id = row.id;
                        let field = renaming
                            .as_ref()
                            .filter(|(renamed, _)| *renamed == id)
                            .map(|(_, input)| input.clone());
                        let editing = field.is_some();
                        let on_cursor = cursor == Some(id);
                        let open_row = open.contains(&id);
                        // Every folder has its chevron, an empty one too.
                        let expandable = row.folder;
                        let (state, activate, toggle_state, pointed) = (
                            self.state.clone(),
                            self.open.clone(),
                            self.state.clone(),
                            self.state.clone(),
                        );
                        let key = u64::from_be_bytes(id.0[..8].try_into().unwrap_or([0; 8]));
                        // The folders a row is in each draw a guide down the
                        // side of their rows.
                        let guides = (0..depth).map(|level| {
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left(rems(guide_offset + level_step * level as f32))
                                .w_px()
                                .bg(theme.border)
                        });
                        let row_element = div()
                            .id(ElementId::NamedInteger("tree-row".into(), key))
                            .role(Role::TreeItem)
                            .aria_label(row.title.clone())
                            .aria_selected(row.selected)
                            .aria_level(depth + 1)
                            .aria_position_in_set(position + 1)
                            .aria_size_of_set(count)
                            .when(expandable, |this| this.aria_expanded(open_row))
                            .when(on_cursor, |this| this.aria_active_descendant())
                            .test_support()
                            .relative()
                            .flex()
                            .items_center()
                            .h(rems(row_height))
                            .ml(rems(level_step * depth as f32))
                            .pl(rems(text_inset))
                            .when(touch, |this| this.pr_3())
                            .when(!touch, |this| this.pr_2())
                            .rounded(row_radius)
                            .text_size(font_size)
                            .border_1()
                            .border_color(transparent_black())
                            .when(!row.selected, |this| {
                                this.text_color(theme.sidebar_foreground.opacity(0.85))
                                    .hover(|this| {
                                        this.bg(theme.sidebar_accent.opacity(0.7))
                                            .text_color(theme.sidebar_accent_foreground)
                                    })
                            })
                            .when(row.selected, |this| {
                                this.bg(theme.tokens.sidebar_accent)
                                    .text_color(theme.sidebar_accent_foreground)
                            })
                            // Where the keyboard is, while the tree has focus.
                            .when(focused && on_cursor, |this| this.border_color(theme.ring))
                            .when_some(row.theme.clone(), |this, chain| this.themed(&chain, cx))
                            .when(expandable, |this| {
                                this.child(
                                    div()
                                        .id("toggle")
                                        .absolute()
                                        .when(touch, |this| {
                                            this.left(px(4.)).w(px(32.)).justify_center()
                                        })
                                        .when(!touch, |this| this.left(rems(0.25)))
                                        .top_0()
                                        .bottom_0()
                                        .flex()
                                        .items_center()
                                        .text_color(theme.muted_foreground)
                                        .child(if touch {
                                            Icon::new(if open_row {
                                                IconName::ChevronDown
                                            } else {
                                                IconName::ChevronRight
                                            })
                                            .with_size(px(18.))
                                        } else {
                                            Icon::new(if open_row {
                                                IconName::ChevronDown
                                            } else {
                                                IconName::ChevronRight
                                            })
                                            .xsmall()
                                        })
                                        .on_click(move |_, _, cx| {
                                            cx.stop_propagation();
                                            toggle_state.update(cx, |state, cx| {
                                                if !state.open.remove(&id) {
                                                    state.open.insert(id);
                                                }
                                                cx.notify();
                                            });
                                        }),
                                )
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap_1p5()
                                    .justify_between()
                                    .overflow_x_hidden()
                                    .when_some(row.icon.clone(), |this, icon| {
                                        this.child(
                                            div()
                                                .flex_none()
                                                .when_some(row.color.clone(), |this, color| {
                                                    this.text_color(color.resolve(cx))
                                                })
                                                .child(icon.icon().xsmall()),
                                        )
                                    })
                                    .map(|this| match field {
                                        Some(input) => {
                                            let cancel = self.cancel.clone();
                                            this.child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    // Escape keeps the old name.
                                                    .capture_key_down(move |event, window, cx| {
                                                        if event.keystroke.key == "escape"
                                                            && let Some(cancel) = &cancel
                                                        {
                                                            cx.stop_propagation();
                                                            cancel(id, window, cx);
                                                        }
                                                    })
                                                    .child(Input::new(&input).xsmall()),
                                            )
                                        }
                                        None => this.child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .when_some(row.color.clone(), |this, color| {
                                                    this.text_color(color.resolve(cx))
                                                })
                                                .child(row.title.clone()),
                                        ),
                                    })
                                    .when_some(row.detail.clone(), |this, detail| {
                                        this.child(
                                            div()
                                                .flex_none()
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child(detail),
                                        )
                                    })
                                    .when_some(
                                        (touch && !editing).then(|| self.menu.clone()).flatten(),
                                        |this, row_menu| {
                                            this.child(
                                                div()
                                                    .flex_none()
                                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                        cx.stop_propagation()
                                                    })
                                                    .child(
                                                        Button::new(ElementId::NamedInteger(
                                                            "tree-row-menu".into(),
                                                            index as u64,
                                                        ))
                                                        .ghost()
                                                        .rounded_full()
                                                        .w(px(32.))
                                                        .h(px(32.))
                                                        .p_0()
                                                        .icon(IconName::EllipsisVertical)
                                                        .accessibility_label(crate::i18n::tr(
                                                            "tabs.document_menu",
                                                        ))
                                                        .dropdown_menu(move |menu, window, cx| {
                                                            row_menu(id, menu, window, cx)
                                                        }),
                                                    ),
                                            )
                                        },
                                    ),
                            )
                            // Dragged into a pane it opens there; onto a
                            // folder it moves into it.
                            .when(!editing, |this| {
                                this.on_drag(
                                    DraggedItem {
                                        resource: id,
                                        title: row.title.clone(),
                                        folder: row.folder,
                                    },
                                    |dragged, _, _, cx| {
                                        DragChip::new(dragged.title.clone(), dragged.folder, cx)
                                    },
                                )
                            })
                            .when_some(self.on_move.clone(), |this, on_move| {
                                let into = if row.folder { Some(id) } else { row.parent };
                                let accent = theme.sidebar_accent;
                                this.drag_over::<DraggedItem>(move |style, dragged, _, _| {
                                    if dragged.resource == id || !row.folder {
                                        style
                                    } else {
                                        style.bg(accent)
                                    }
                                })
                                .on_drop(
                                    move |dragged: &DraggedItem, window, cx| {
                                        cx.stop_propagation();
                                        if dragged.resource != id {
                                            on_move(dragged.resource, into, window, cx);
                                        }
                                    },
                                )
                            })
                            .when_some(self.on_import.clone(), |this, on_import| {
                                let into = if row.folder { Some(id) } else { row.parent };
                                let accent = theme.sidebar_accent;
                                let folder = row.folder;
                                this.drag_over::<ExternalPaths>(move |style, _, _, _| {
                                    if folder { style.bg(accent) } else { style }
                                })
                                .on_drop(
                                    move |paths: &ExternalPaths, window, cx| {
                                        cx.stop_propagation();
                                        on_import(paths.paths().to_vec(), into, window, cx);
                                    },
                                )
                            })
                            .on_mouse_down(MouseButton::Right, move |_, _, cx| {
                                pointed.update(cx, |state, cx| {
                                    state.cursor = Some(id);
                                    cx.notify();
                                });
                            })
                            .on_click(move |_, window, cx| {
                                if editing {
                                    return;
                                }
                                state.update(cx, |state, _| state.cursor = Some(id));
                                activate(id, window, cx);
                            });
                        div()
                            .relative()
                            .w_full()
                            .pb(rems(GAP))
                            .children(guides)
                            .child(row_element)
                    }),
            );
        // Dropped on the tree's free space, a row moves to the top level,
        // and files from the system are imported there.
        let tree = match self.on_move.clone() {
            Some(on_move) => tree.on_drop(move |dragged: &DraggedItem, window, cx| {
                on_move(dragged.resource, None, window, cx);
            }),
            None => tree,
        };
        let tree = match self.on_import.clone() {
            Some(on_import) => tree.on_drop(move |paths: &ExternalPaths, window, cx| {
                on_import(paths.paths().to_vec(), None, window, cx);
            }),
            None => tree,
        };
        match tree_menu {
            Some(menu) => tree.context_menu(menu).into_any_element(),
            None => tree.into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{ItemId, Move, TreeRow, key_move, shown};

    fn row(id: u8, parent: Option<u8>, folder: bool) -> TreeRow {
        TreeRow {
            id: ItemId([id; 16]),
            parent: parent.map(|parent| ItemId([parent; 16])),
            title: format!("row {id}").into(),
            folder,
            selected: false,
            theme: None,
            detail: None,
            icon: None,
            color: None,
        }
    }

    #[test]
    fn keys_move_open_close_and_activate() {
        // 1 (folder: 2, 3), 4
        let rows = vec![
            row(1, None, true),
            row(2, Some(1), false),
            row(3, Some(1), false),
            row(4, None, false),
        ];
        let id = |n: u8| ItemId([n; 16]);
        // Folders start closed: Right opens one.
        let mut open = BTreeSet::new();
        let step = |key, open: &BTreeSet<ItemId>, at: u8| key_move(key, &rows, open, Some(id(at)));
        assert_eq!(shown(&rows, &open), vec![(0, 0), (3, 0)]);
        assert_eq!(step("down", &open, 1), Some(Move::To(id(4))));
        assert_eq!(step("right", &open, 1), Some(Move::Open(id(1))));
        open.insert(id(1));
        assert_eq!(step("down", &open, 1), Some(Move::To(id(2))));
        assert_eq!(step("down", &open, 4), Some(Move::To(id(4))));
        assert_eq!(step("up", &open, 2), Some(Move::To(id(1))));
        assert_eq!(step("end", &open, 1), Some(Move::To(id(4))));
        assert_eq!(step("home", &open, 3), Some(Move::To(id(1))));
        assert_eq!(step("right", &open, 1), Some(Move::To(id(2))));
        assert_eq!(step("left", &open, 3), Some(Move::To(id(1))));
        assert_eq!(step("left", &open, 1), Some(Move::Close(id(1))));
        assert_eq!(step("enter", &open, 3), Some(Move::Activate(id(3))));
        assert_eq!(step("space", &open, 4), Some(Move::Activate(id(4))));
        assert_eq!(key_move("x", &rows, &open, None), None);
    }
}
