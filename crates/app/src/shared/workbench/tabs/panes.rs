//! Pane splitting, cycling, closing, and resizable split-tree rendering.

use gpui_kit::component::resizable::{ResizableState, h_resizable, resizable_panel, v_resizable};
use gpui_kit::*;

use crate::shared::layout::{Axis, Node, PaneId};
use crate::shared::workbench::{Hooks, Workbench};

impl<B: Hooks> Workbench<B> {
    /// Splits the focused pane.
    pub fn split(&mut self, axis: Axis, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.layout.active_tab().is_none() {
            return;
        }
        self.save_editor(cx);
        let pane = self.editing.layout.split(axis);
        if let Some(tab) = self.editing.layout.active_tab().cloned() {
            self.ensure_tab(pane, &tab, window, cx);
        }
        self.focus_active(window, cx);
        self.sync_editor(window, cx);
        self.layout_changed(cx);
    }

    /// Moves the focused tab to the next pane.
    pub fn move_tab_to_next_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.editing.layout.focused_pane();
        let Some(tab) = pane.active_tab().cloned() else {
            return;
        };
        let document = tab.document();
        let from = (pane.id, document);
        self.save_editor(cx);
        self.editing.layout.move_to_next_pane();
        let to = self.editing.layout.focused;
        // The tab keeps its editors in its new pane.
        if let (pane, Some((workspace, resource))) = from
            && to != pane
            && let Some(open) = self.editing.open.remove(&(pane, workspace, resource))
        {
            self.editing
                .open
                .entry((to, workspace, resource))
                .or_insert(open);
        }
        self.forget_closed_panes();
        if let Some(tab) = self.editing.layout.active_tab().cloned() {
            self.ensure_tab(to, &tab, window, cx);
        }
        self.focus_active(window, cx);
        self.sync_editor(window, cx);
        self.layout_changed(cx);
    }

    /// Closes the focused pane and its tabs.
    pub fn close_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.editing.layout.focused;
        while self.editing.layout.panes().len() > 1
            && self
                .editing
                .layout
                .pane(pane)
                .is_some_and(|p| !p.tabs.is_empty())
        {
            self.close_tab(pane, 0, window, cx);
        }
    }

    pub(super) fn cycle_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.save_editor(cx);
        self.editing.layout.cycle_tab(forward);
        let pane = self.editing.layout.focused_pane();
        let (id, index) = (pane.id, pane.active);
        self.activate_tab(id, index, window, cx);
    }

    pub(super) fn cycle_pane(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_editor(cx);
        self.editing.layout.cycle_pane(forward);
        self.focus_active(window, cx);
        self.sync_editor(window, cx);
        self.layout_changed(cx);
    }

    pub(super) fn close_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.editing.layout.focused_pane();
        if pane.active_tab().is_some() {
            let (id, index) = (pane.id, pane.active);
            self.request_close_tab(id, index, window, cx);
        }
    }

    /// The panes and their tabs.
    pub(crate) fn render_panes(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        self.render_node(&self.editing.layout.root, 0, window, cx)
    }

    fn render_node(
        &self,
        node: &Node,
        depth: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            Node::Pane(pane) => self.render_pane(pane.id, window, cx),
            Node::Split { axis, children } => {
                let first = children
                    .first()
                    .map(|child| match child {
                        Node::Pane(pane) => pane.id.0,
                        Node::Split { .. } => depth as u32,
                    })
                    .unwrap_or(0);
                let key = split_key(first, depth);
                let id = ElementId::NamedInteger("split".into(), key);
                let state = self
                    .editing
                    .splits
                    .borrow_mut()
                    .entry(key)
                    .or_insert_with(|| cx.new(|_| ResizableState::default()))
                    .clone();
                let group = match axis {
                    Axis::Row => h_resizable(id),
                    Axis::Column => v_resizable(id),
                };
                group
                    .with_state(&state)
                    .children(children.iter().map(|child| {
                        resizable_panel().child(self.render_node(child, depth + 1, window, cx))
                    }))
                    .into_any_element()
            }
        }
    }
}

/// The key of a split: its first pane, or its depth for a nested split, and
/// its depth.
fn split_key(first: u32, depth: usize) -> u64 {
    u64::from(first) << 8 | depth as u64
}

/// The innermost split that holds `pane`, as its key and the index of the
/// child that holds the pane.
pub(super) fn split_of(node: &Node, pane: PaneId, depth: usize) -> Option<(u64, usize)> {
    let Node::Split { children, .. } = node else {
        return None;
    };
    for (index, child) in children.iter().enumerate() {
        if let Some(inner) = split_of(child, pane, depth + 1) {
            return Some(inner);
        }
        let holds = match child {
            Node::Pane(child) => child.id == pane,
            Node::Split { .. } => contains(child, pane),
        };
        if holds {
            let first = children
                .first()
                .map(|child| match child {
                    Node::Pane(pane) => pane.id.0,
                    Node::Split { .. } => depth as u32,
                })
                .unwrap_or(0);
            return Some((split_key(first, depth), index));
        }
    }
    None
}

fn contains(node: &Node, pane: PaneId) -> bool {
    match node {
        Node::Pane(child) => child.id == pane,
        Node::Split { children, .. } => children.iter().any(|child| contains(child, pane)),
    }
}
