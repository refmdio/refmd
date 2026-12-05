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

use gpui_kit::component::{
    ActiveTheme as _, Collapsible, Icon, IconName, Sizable as _, StyledExt as _, h_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::model::ItemId;
use super::theme_parts::{Chain, Themed as _};

/// Where the keyboard is in a tree, and which of its folders are closed.
pub struct TreeState {
    pub focus: FocusHandle,
    pub cursor: Option<ItemId>,
    pub closed: BTreeSet<ItemId>,
}

impl TreeState {
    pub fn new(cx: &mut App) -> Self {
        Self {
            focus: cx.focus_handle().tab_stop(true),
            cursor: None,
            closed: BTreeSet::new(),
        }
    }
}

/// A row of a tree, in the order rows are shown, with the folder it is in.
#[derive(Clone)]
pub struct TreeRow {
    pub id: ItemId,
    pub parent: Option<ItemId>,
    pub title: SharedString,
    pub icon: IconName,
    /// Whether it holds other rows, which it shows or hides.
    pub folder: bool,
    pub selected: bool,
    /// Its theme parts, from the window down.
    pub theme: Option<Chain>,
    /// Text shown after the title, such as that it is not synced yet.
    pub detail: Option<SharedString>,
}

type Open = Rc<dyn Fn(ItemId, &mut Window, &mut App)>;

/// A tree of the sidebar: a sidebar item for GPUI Kit's sidebar groups.
#[derive(Clone)]
pub struct KeyboardTree {
    id: ElementId,
    label: SharedString,
    rows: Vec<TreeRow>,
    state: Entity<TreeState>,
    open: Open,
    theme: Chain,
    collapsed: bool,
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
            theme,
            collapsed: false,
        }
    }
}

impl Collapsible for KeyboardTree {
    fn collapsed(mut self, collapsed: bool) -> Self {
        self.collapsed = collapsed;
        self
    }

    fn is_collapsed(&self) -> bool {
        self.collapsed
    }
}

/// The rows shown: those not inside a closed folder, with their depth.
pub fn shown(rows: &[TreeRow], closed: &BTreeSet<ItemId>) -> Vec<(usize, usize)> {
    let mut result = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let mut depth = 0;
        let mut hidden = false;
        let mut parent = row.parent;
        while let Some(id) = parent {
            depth += 1;
            if closed.contains(&id) {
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
    closed: &BTreeSet<ItemId>,
    cursor: Option<ItemId>,
) -> Option<Move> {
    let visible = shown(rows, closed);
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
        "right" if row.folder && closed.contains(&row.id) => Some(Move::Open(row.id)),
        "right" if row.folder => rows
            .iter()
            .find(|child| child.parent == Some(row.id))
            .map(|child| Move::To(child.id)),
        "left" if row.folder && !closed.contains(&row.id) && has_children(rows, row.id) => {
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

impl gpui_kit::component::sidebar::SidebarItem for KeyboardTree {
    fn render(
        self,
        _id: impl Into<ElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        let state = self.state.read(cx);
        let focused = state.focus.contains_focused(window, cx);
        let closed = state.closed.clone();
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
        let visible = shown(&self.rows, &closed);
        let count = visible.len();
        let rows = Rc::new(self.rows);
        let keys = {
            let (rows, closed, state, open) = (
                rows.clone(),
                closed.clone(),
                self.state.clone(),
                self.open.clone(),
            );
            move |event: &KeyDownEvent, window: &mut Window, cx: &mut App| {
                let keystroke = &event.keystroke;
                let modifiers = &keystroke.modifiers;
                if modifiers.control || modifiers.alt || modifiers.platform || modifiers.shift {
                    return;
                }
                let current = state.read(cx).cursor.or(cursor);
                let Some(step) = key_move(&keystroke.key, &rows, &closed, current) else {
                    return;
                };
                cx.stop_propagation();
                match step {
                    Move::To(id) => state.update(cx, |state, cx| {
                        state.cursor = Some(id);
                        cx.notify();
                    }),
                    Move::Open(id) => state.update(cx, |state, cx| {
                        state.closed.remove(&id);
                        cx.notify();
                    }),
                    Move::Close(id) => state.update(cx, |state, cx| {
                        state.closed.insert(id);
                        cx.notify();
                    }),
                    Move::Activate(id) => {
                        state.update(cx, |state, _| state.cursor = Some(id));
                        open(id, window, cx);
                    }
                }
            }
        };
        let theme = cx.theme().clone();
        div()
            .id(self.id.clone())
            .role(Role::Tree)
            .aria_label(self.label.clone())
            .test_support()
            .track_focus(&focus)
            .on_key_down(keys)
            .flex()
            .flex_col()
            .gap_0p5()
            .themed(&self.theme, cx)
            .children(
                visible
                    .into_iter()
                    .enumerate()
                    .map(|(position, (index, depth))| {
                        let row = rows[index].clone();
                        let id = row.id;
                        let on_cursor = cursor == Some(id);
                        let open_row = !closed.contains(&id);
                        let expandable = row.folder && has_children(&rows, id);
                        let (state, open, toggle_state) =
                            (self.state.clone(), self.open.clone(), self.state.clone());
                        div()
                            .id(ElementId::NamedInteger(
                                "tree-row".into(),
                                u64::from_be_bytes(id.0[..8].try_into().unwrap_or([0; 8])),
                            ))
                            .role(Role::TreeItem)
                            .aria_label(row.title.clone())
                            .aria_selected(row.selected)
                            .aria_level(depth + 1)
                            .aria_position_in_set(position + 1)
                            .aria_size_of_set(count)
                            .when(expandable, |this| this.aria_expanded(open_row))
                            .when(on_cursor, |this| this.aria_active_descendant())
                            .test_support()
                            .flex()
                            .items_center()
                            .gap_x_2()
                            .h_7()
                            .px_2()
                            .when(!self.collapsed, |this| this.pl(px(8. + 14. * depth as f32)))
                            .when(self.collapsed, |this| this.justify_center())
                            .rounded(theme.radius)
                            .text_sm()
                            .border_1()
                            .border_color(transparent_black())
                            .when(!row.selected, |this| {
                                this.hover(|this| {
                                    this.bg(theme.sidebar_accent.opacity(0.8))
                                        .text_color(theme.sidebar_accent_foreground)
                                })
                            })
                            .when(row.selected, |this| {
                                this.font_medium()
                                    .bg(theme.tokens.sidebar_accent)
                                    .text_color(theme.sidebar_accent_foreground)
                            })
                            // Where the keyboard is, while the tree has focus.
                            .when(focused && on_cursor, |this| this.border_color(theme.ring))
                            .when_some(row.theme.clone(), |this, chain| this.themed(&chain, cx))
                            .when(expandable && !self.collapsed, |this| {
                                this.child(
                                    div()
                                        .id("toggle")
                                        .flex_none()
                                        .child(
                                            Icon::new(if open_row {
                                                IconName::ChevronDown
                                            } else {
                                                IconName::ChevronRight
                                            })
                                            .xsmall(),
                                        )
                                        .on_click(move |_, _, cx| {
                                            cx.stop_propagation();
                                            toggle_state.update(cx, |state, cx| {
                                                if !state.closed.remove(&id) {
                                                    state.closed.insert(id);
                                                }
                                                cx.notify();
                                            });
                                        }),
                                )
                            })
                            .child(Icon::new(row.icon).small().flex_none())
                            .when(!self.collapsed, |this| {
                                this.child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_2()
                                        .justify_between()
                                        .overflow_x_hidden()
                                        .child(div().truncate().child(row.title.clone()))
                                        .when_some(row.detail.clone(), |this, detail| {
                                            this.child(
                                                div()
                                                    .flex_none()
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .child(detail),
                                            )
                                        }),
                                )
                            })
                            .on_click(move |_, window, cx| {
                                state.update(cx, |state, _| state.cursor = Some(id));
                                open(id, window, cx);
                            })
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use gpui_kit::component::IconName;

    use super::{ItemId, Move, TreeRow, key_move, shown};

    fn row(id: u8, parent: Option<u8>, folder: bool) -> TreeRow {
        TreeRow {
            id: ItemId([id; 16]),
            parent: parent.map(|parent| ItemId([parent; 16])),
            title: format!("row {id}").into(),
            icon: IconName::FileText,
            folder,
            selected: false,
            theme: None,
            detail: None,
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
        let mut closed = BTreeSet::new();
        let step =
            |key, closed: &BTreeSet<ItemId>, at: u8| key_move(key, &rows, closed, Some(id(at)));
        assert_eq!(step("down", &closed, 1), Some(Move::To(id(2))));
        assert_eq!(step("down", &closed, 4), Some(Move::To(id(4))));
        assert_eq!(step("up", &closed, 2), Some(Move::To(id(1))));
        assert_eq!(step("end", &closed, 1), Some(Move::To(id(4))));
        assert_eq!(step("home", &closed, 3), Some(Move::To(id(1))));
        assert_eq!(step("right", &closed, 1), Some(Move::To(id(2))));
        assert_eq!(step("left", &closed, 3), Some(Move::To(id(1))));
        assert_eq!(step("left", &closed, 1), Some(Move::Close(id(1))));
        assert_eq!(step("enter", &closed, 3), Some(Move::Activate(id(3))));
        assert_eq!(step("space", &closed, 4), Some(Move::Activate(id(4))));
        // A closed folder hides its rows; Right opens it.
        closed.insert(id(1));
        assert_eq!(step("down", &closed, 1), Some(Move::To(id(4))));
        assert_eq!(step("right", &closed, 1), Some(Move::Open(id(1))));
        assert_eq!(shown(&rows, &closed), vec![(0, 0), (3, 0)]);
        assert_eq!(key_move("x", &rows, &closed, None), None);
    }
}
