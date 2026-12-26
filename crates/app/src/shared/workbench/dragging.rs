//! Dragging tabs and documents. A tab moves among its pane's tabs, to
//! another pane, or into a new pane on a side of one. A document dragged
//! from the file tree opens where it is dropped: among a pane's tabs, in a
//! pane, or in a new pane on a side; dropped in the text of a document
//! being edited, a link to it goes there; dropped on the tree, it moves into
//! a folder. Each has a way without dragging too (WCAG 2.5.7): the tab's menu,
//! the tree's menu, and the commands.

use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex};
use gpui_kit::*;

use crate::shared::layout::{PaneId, Side, Tab};
use crate::shared::model::ItemId;
use crate::shared::workbench::{Hooks, Workbench};

/// A tab being dragged.
#[derive(Clone)]
pub struct DraggedTab {
    pub pane: PaneId,
    pub index: usize,
    pub title: SharedString,
}

/// A document or folder being dragged from the file tree.
#[derive(Clone)]
pub struct DraggedItem {
    pub resource: ItemId,
    pub title: SharedString,
    pub folder: bool,
}

/// What a dragged tab or document shows under the pointer: its title.
pub struct DragChip {
    title: SharedString,
    folder: bool,
}

impl DragChip {
    pub fn new(title: SharedString, folder: bool, cx: &mut App) -> Entity<Self> {
        cx.new(|_| Self { title, folder })
    }
}

impl Render for DragChip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        h_flex()
            .gap_1p5()
            .px_2()
            .py_1()
            .max_w(rems(16.))
            .rounded(rems(0.375))
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .shadow_md()
            .text_size(rems(0.8125))
            .text_color(theme.popover_foreground)
            .child(
                Icon::new(if self.folder {
                    IconName::Folder
                } else {
                    IconName::File
                })
                .xsmall()
                .text_color(theme.muted_foreground),
            )
            .child(div().truncate().child(self.title.clone()))
    }
}

/// Where a dragged tab or document goes if dropped now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropTarget {
    /// Among a pane's tabs, before the tab at `position`.
    Tabs { pane: PaneId, position: usize },
    /// Over a pane's document: into the pane, or into a new pane on a side.
    Pane { pane: PaneId, side: Option<Side> },
    /// Into the text of the document a pane edits, as a link to the dragged
    /// document.
    Text { pane: PaneId },
}

impl DropTarget {
    fn pane(self) -> PaneId {
        match self {
            DropTarget::Tabs { pane, .. }
            | DropTarget::Pane { pane, .. }
            | DropTarget::Text { pane } => pane,
        }
    }

    /// Whether it is over a pane's tabs rather than its document.
    fn over_tabs(self) -> bool {
        matches!(self, DropTarget::Tabs { .. })
    }
}

/// The side of `bounds` that `point` is near, the nearest if several; none
/// in the middle. Near is within a quarter of the width or height, or within
/// `reach` if that is less, as over text, which takes the rest.
pub fn side_at(bounds: Bounds<Pixels>, point: Point<Pixels>, reach: Pixels) -> Option<Side> {
    let band_x = (bounds.size.width * 0.25).min(reach);
    let band_y = (bounds.size.height * 0.25).min(reach);
    let x = point.x - bounds.left();
    let y = point.y - bounds.top();
    [
        (x / band_x.max(px(1.)), Side::Left),
        ((bounds.size.width - x) / band_x.max(px(1.)), Side::Right),
        (y / band_y.max(px(1.)), Side::Top),
        ((bounds.size.height - y) / band_y.max(px(1.)), Side::Bottom),
    ]
    .into_iter()
    .filter(|(distance, _)| *distance < 1.)
    .min_by(|a, b| a.0.total_cmp(&b.0))
    .map(|(_, side)| side)
}

/// How near an edge of text being edited a dragged document opens a new
/// pane rather than being linked in the text.
pub const TEXT_EDGE: Pixels = px(32.);

impl<B: Hooks> Workbench<B> {
    /// Where a drag would drop now, if anywhere.
    pub(crate) fn drop_target(&self) -> Option<DropTarget> {
        self.shell.drop
    }

    /// Notes that a drag over an element of `pane` would drop at `target`,
    /// while `inside` it; once the pointer leaves the element, forgets a
    /// target of that pane of the same kind.
    pub(crate) fn drag_over(&mut self, target: DropTarget, inside: bool, cx: &mut Context<Self>) {
        let next = if inside {
            Some(target)
        } else {
            match self.shell.drop {
                Some(current)
                    if current.pane() == target.pane()
                        && current.over_tabs() == target.over_tabs() =>
                {
                    None
                }
                other => other,
            }
        };
        if next != self.shell.drop {
            self.shell.drop = next;
            let text_drop = matches!(next, Some(DropTarget::Text { .. }));
            self.set_file_drop_active(text_drop, cx);
            cx.notify();
        }
    }

    /// Forgets where a drag would drop, once no drag is under way.
    pub(crate) fn end_drag(&mut self, cx: &App) {
        if self.shell.drop.is_some() && !cx.has_active_drag() {
            self.shell.drop = None;
        }
    }

    /// Puts a dragged tab where it was dropped.
    pub(crate) fn drop_tab(
        &mut self,
        dragged: &DraggedTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.shell.drop.take() else {
            return;
        };
        match target {
            DropTarget::Tabs { pane, position } => {
                self.place_tab(dragged.pane, dragged.index, pane, position, window, cx)
            }
            DropTarget::Pane { pane, side: None } => {
                let position = self
                    .editing
                    .layout
                    .pane(pane)
                    .map(|found| found.tabs.len())
                    .unwrap_or(0);
                self.place_tab(dragged.pane, dragged.index, pane, position, window, cx)
            }
            DropTarget::Pane {
                pane,
                side: Some(side),
            } => self.split_tab(dragged.pane, dragged.index, pane, side, window, cx),
            // Tabs are not linked; only documents from the tree target text.
            DropTarget::Text { .. } => {}
        }
    }

    /// Whether a pane edits a Markdown document now, in its text or a
    /// rendered block, where a dragged document is linked.
    pub(crate) fn edits_text(&self, pane: PaneId, cx: &App) -> bool {
        let Some(tab) = self
            .editing
            .layout
            .pane(pane)
            .and_then(|pane| pane.active_tab())
        else {
            return false;
        };
        let Some(index) = self.editing.layout.pane(pane).map(|found| found.active) else {
            return false;
        };
        tab.mode != crate::shared::layout::Mode::Preview
            && self
                .open_tab_at(pane, index)
                .is_some_and(|open| open.kind.is_none() && open.editor.read(cx).editable())
    }

    /// Whether a pane can attach files dropped from the system: either it edits
    /// a Markdown document, or it shows an editable plugin view (such as the
    /// journal).
    pub(crate) fn accepts_file_drop(&self, pane: PaneId, cx: &App) -> bool {
        let Some(tab) = self
            .editing
            .layout
            .pane(pane)
            .and_then(|pane| pane.active_tab())
        else {
            return false;
        };
        let Some(index) = self.editing.layout.pane(pane).map(|found| found.active) else {
            return false;
        };
        let Some(open) = self.open_tab_at(pane, index) else {
            return false;
        };
        if open.view.is_some() {
            return open.editor.read(cx).editable();
        }
        tab.mode != crate::shared::layout::Mode::Preview && open.editor.read(cx).editable()
    }

    /// Opens a document dragged from the file tree where it was dropped:
    /// among a pane's tabs, in place of a pane's document, or in a new pane
    /// on a side. Folders do not open in panes.
    pub(crate) fn drop_item(
        &mut self,
        dragged: &DraggedItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.shell.drop.take() else {
            return;
        };
        if dragged.folder {
            cx.notify();
            return;
        }
        if let DropTarget::Text { pane } = target {
            self.link_dropped(dragged.resource, pane, window, cx);
            return;
        }
        self.save_editor(cx);
        match target {
            DropTarget::Tabs { pane, position } => {
                // Dropping a document into a pane detaches it from any split-view
                // leader so only the target pane changes.
                self.editing.layout.set_follows(pane, None);
                self.editing.no_auto_split = true;
                self.editing.layout.focus(pane);
                let count = |this: &Self| {
                    this.editing
                        .layout
                        .pane(pane)
                        .map_or(0, |found| found.tabs.len())
                };
                let before = count(self);
                self.open_in_new_tab(dragged.resource, window, cx);
                let index = self.editing.layout.focused_pane().active;
                // A tab opened after the shown one moves the later tabs on
                // by one.
                let position = if count(self) > before && position >= index {
                    position + 1
                } else {
                    position
                };
                self.place_tab(pane, index, pane, position, window, cx);
            }
            DropTarget::Pane { pane, side: None } => {
                // Dropping onto a linked pane unlinks it and opens the document
                // there, leaving the leader pane untouched.
                self.editing.layout.set_follows(pane, None);
                self.editing.no_auto_split = true;
                self.editing.layout.focus(pane);
                self.open_document(dragged.resource, window, cx);
            }
            DropTarget::Pane {
                pane,
                side: Some(side),
            } => {
                self.editing.layout.split_with(pane, side, Tab::blank());
                self.editing.no_auto_split = true;
                self.open_document(dragged.resource, window, cx);
            }
            DropTarget::Text { .. } => {}
        }
    }

    /// Puts a link to a dropped document where it was dropped in the text a
    /// pane edits, or at its caret.
    fn link_dropped(
        &mut self,
        resource: ItemId,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shown = self.editing.layout.pane(pane).and_then(|found| {
            found
                .active_tab()
                .and_then(Tab::document)
                .map(|(_, shown)| shown)
        });
        if shown == Some(resource) {
            return;
        }
        self.caret_at_drop(pane, window, cx);
        self.insert_document_link(resource, 0, window, cx);
    }

    /// Attaches files dropped from the system where they were dropped in the
    /// text a pane edits.
    pub(crate) fn drop_files(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(DropTarget::Text { pane }) = self.shell.drop.take() else {
            return;
        };
        self.set_file_drop_active(false, cx);
        self.caret_at_drop(pane, window, cx);
        if self.mode() == Some(crate::shared::layout::Mode::Source)
            && self.dispatch_plugin_editor_drop(paths.paths().to_vec(), window, cx)
        {
            return;
        }
        B::attach_dropped(self, paths.paths().to_vec(), window, cx);
    }

    /// Gives a pane focus and puts the caret of the text it edits where the
    /// pointer is, in the source or a rendered block.
    fn caret_at_drop(&mut self, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.layout.focused != pane {
            self.focus_pane(pane, window, cx);
        }
        let point = window.mouse_position();
        let Some(open) = self.active_tab() else {
            return;
        };
        if open.view.is_some() {
            return;
        }
        let (editor, rendered) = (open.editor.clone(), open.rendered.clone());
        match (self.mode(), rendered) {
            (
                Some(crate::shared::layout::Mode::Rendered | crate::shared::layout::Mode::Source),
                Some(rendered),
            ) => {
                rendered.update(cx, |rendered, cx| {
                    rendered.place_caret_for_drop(point, window, cx)
                });
            }
            _ => editor.update(cx, |editor, cx| editor.place_caret_at(point, cx)),
        }
    }

    /// Moves a tab of `from` to `position` among the tabs of `to`, counted
    /// before the move, with its editors.
    pub fn place_tab(
        &mut self,
        from: PaneId,
        index: usize,
        to: PaneId,
        position: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_editor(cx);
        let document = self.tab_document(from, index);
        // Views of split views whose tabs are moved by hand stop following.
        if from != to {
            self.editing.layout.set_follows(from, None);
            self.editing.layout.set_follows(to, None);
        }
        self.editing.layout.place_tab(from, index, to, position);
        self.carry_editors(from, to, document);
        self.settle_panes(window, cx);
    }

    /// Moves a tab of `from` into a new pane on `side` of `target`, with its
    /// editors.
    pub fn split_tab(
        &mut self,
        from: PaneId,
        index: usize,
        target: PaneId,
        side: Side,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_editor(cx);
        let document = self.tab_document(from, index);
        self.editing.layout.set_follows(from, None);
        let before = self.editing.layout.panes().len();
        self.editing.layout.split_tab(from, index, target, side);
        if self.editing.layout.panes().len() > before || self.editing.layout.pane(from).is_none() {
            let to = self.editing.layout.focused;
            self.carry_editors(from, to, document);
        }
        self.settle_panes(window, cx);
    }

    fn tab_document(&self, pane: PaneId, index: usize) -> Option<(ItemId, ItemId)> {
        self.editing.layout.pane(pane)?.tabs.get(index)?.document()
    }

    /// Gives a document's editors to the pane its tab moved to, unless the
    /// pane it left still shows it.
    fn carry_editors(&mut self, from: PaneId, to: PaneId, document: Option<(ItemId, ItemId)>) {
        let Some((workspace, resource)) = document else {
            return;
        };
        let still_shown = self
            .editing
            .layout
            .pane(from)
            .is_some_and(|pane| pane.tabs.iter().any(|tab| tab.document() == document));
        if from == to || still_shown {
            return;
        }
        if let Some(open) = self.editing.open.remove(&(from, workspace, resource)) {
            self.editing
                .open
                .entry((to, workspace, resource))
                .or_insert(open);
        }
    }

    /// After tabs moved: drops the editors of closed panes and tabs, opens
    /// those of each pane's shown tab, and gives focus to the focused pane's.
    fn settle_panes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.forget_closed_panes();
        let shown: Vec<(PaneId, Tab)> = self
            .editing
            .layout
            .panes()
            .iter()
            .filter_map(|pane| Some((pane.id, pane.active_tab()?.clone())))
            .collect();
        for (pane, tab) in shown {
            self.ensure_tab(pane, &tab, window, cx);
        }
        self.place = crate::shared::workbench::Place::Nothing;
        self.focus_active(window, cx);
        self.sync_editor(window, cx);
        self.layout_changed(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{Side, TEXT_EDGE, side_at};
    use gpui_kit::{Bounds, Pixels, point, px, size};

    /// A drop near an edge of a pane opens a new pane on that side; in the
    /// middle, it goes into the pane.
    #[test]
    fn sides_are_the_outer_quarters() {
        let bounds = Bounds::new(point(px(100.), px(100.)), size(px(400.), px(200.)));
        let at = |x: f32, y: f32| side_at(bounds, point(px(x), px(y)), Pixels::MAX);
        assert_eq!(at(300., 200.), None);
        assert_eq!(at(110., 200.), Some(Side::Left));
        assert_eq!(at(490., 200.), Some(Side::Right));
        assert_eq!(at(300., 110.), Some(Side::Top));
        assert_eq!(at(300., 290.), Some(Side::Bottom));
        // In a corner, the nearer edge.
        assert_eq!(at(105., 140.), Some(Side::Left));
        assert_eq!(at(180., 105.), Some(Side::Top));
        // Over text, only a narrow band at each edge.
        let text = |x: f32, y: f32| side_at(bounds, point(px(x), px(y)), TEXT_EDGE);
        assert_eq!(text(150., 140.), None);
        assert_eq!(text(120., 200.), Some(Side::Left));
        assert_eq!(text(300., 285.), Some(Side::Bottom));
    }
}
