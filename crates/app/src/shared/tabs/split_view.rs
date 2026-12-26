//! Linked split views, synchronized scrolling between source and preview
//! panes, and live text sharing across open panes of the same document.

use gpui_kit::*;

use super::TabKey;
use crate::shared::layout::{Mode, PaneId, Side, Tab};
use crate::shared::rendered::RenderedEditor;
use crate::shared::workbench::{Hooks, Workbench};

impl<B: Hooks> Workbench<B> {
    /// Gives the focused pane a view that follows it on its right, unless it
    /// has one, as a split view does.
    pub(super) fn ensure_view_pane(&mut self) {
        let leader = self.editing.layout.focused;
        if self.editing.layout.follower_of(leader).is_some() {
            return;
        }
        let view = self
            .editing
            .layout
            .split_with(leader, Side::Right, Tab::blank());
        self.editing.layout.set_follows(view, Some(leader));
        self.editing.layout.focus(leader);
    }

    /// Whether `pane` is currently part of a linked split view (either the
    /// leader or its following preview pane).
    pub(crate) fn is_split_view(&self, pane: PaneId) -> bool {
        self.editing.layout.follower_of(pane).is_some()
            || self.editing.layout.leader_of(pane).is_some()
    }

    /// Stops `pane` from following its split-view leader, turning it into an
    /// independent pane.
    pub fn unlink_pane(&mut self, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.layout.leader_of(pane).is_none() {
            return;
        }
        self.editing.layout.set_follows(pane, None);
        self.sync_editor(window, cx);
        self.layout_changed(cx);
        cx.notify();
    }

    /// Toggles split view for the focused pane: opens a linked preview pane if
    /// none is active, or closes the linked preview pane if one is already
    /// paired with the focused pane.
    pub fn split_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.editing.layout.focused;
        if let Some(leader) = self.editing.layout.leader_of(focused) {
            self.editing.layout.close_pane(focused);
            self.editing.layout.focus(leader);
            self.forget_closed_panes();
            self.sync_editor(window, cx);
            self.focus_active(window, cx);
            self.layout_changed(cx);
            return;
        }
        if let Some(follower) = self.editing.layout.follower_of(focused) {
            self.editing.layout.close_pane(follower);
            self.editing.layout.focus(focused);
            self.forget_closed_panes();
            self.sync_editor(window, cx);
            self.focus_active(window, cx);
            self.layout_changed(cx);
            return;
        }
        if self
            .editing
            .layout
            .active_tab()
            .and_then(Tab::document)
            .is_none()
        {
            return;
        }
        if self.mode() != Some(Mode::Source) {
            self.set_mode(Mode::Source, window, cx);
        }
        self.ensure_view_pane();
        self.sync_editor(window, cx);
        self.focus_active(window, cx);
        self.layout_changed(cx);
    }

    /// Shows in each view of a split view the document of the pane it
    /// follows, as the view; a view whose pane is gone stops following,
    /// and one beside a document of a plugin's type, which has no view of
    /// its own to show beside it, closes.
    pub(super) fn sync_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing.layout.unlink_missing();
        let mut changed = false;
        for (view, leader) in self.editing.layout.pairs() {
            let Some(page) = self
                .editing
                .layout
                .pane(leader)
                .and_then(|pane| pane.active_tab())
                .and_then(|tab| tab.page.clone())
            else {
                continue;
            };
            if self.is_typed((page.workspace, page.resource)) {
                self.editing.layout.close_pane(view);
                self.editing.layout.focus(leader);
                changed = true;
                continue;
            }
            let shown = self
                .editing
                .layout
                .pane(view)
                .and_then(|pane| pane.active_tab())
                .and_then(Tab::document);
            if shown == Some((page.workspace, page.resource)) {
                continue;
            }
            let mut tab = Tab::new(page.workspace, page.resource, page.title);
            tab.mode = Mode::Preview;
            self.editing.layout.navigate_in(view, tab);
            if let Some(tab) = self
                .editing
                .layout
                .pane(view)
                .and_then(|pane| pane.active_tab())
                .cloned()
            {
                self.ensure_tab(view, &tab, window, cx);
            }
            changed = true;
        }
        if changed {
            self.forget_hidden_tabs(cx);
        }
    }

    /// The view of a split view, and its rendered view, that follows the pane of
    /// `key` and shows the same document.
    fn view_of(&self, key: TabKey) -> Option<(PaneId, Entity<RenderedEditor<B>>)> {
        let view = self.editing.layout.follower_of(key.0)?;
        let shown = self.editing.layout.pane(view)?.active_tab()?;
        if shown.mode != Mode::Preview || shown.document() != Some((key.1, key.2)) {
            return None;
        }
        let rendered = self
            .editing
            .open
            .get(&(view, key.1, key.2))?
            .rendered
            .clone()?;
        Some((view, rendered))
    }

    /// Whether a split view's pane `pane` was just scrolled to `fraction` to
    /// follow the other, rather than by the user; and notes `fraction` as
    /// its position.
    fn follows_scroll(&mut self, pane: PaneId, fraction: f32) -> bool {
        let followed = self
            .editing
            .scrolled
            .get(&pane)
            .is_some_and(|last| (last - fraction).abs() < 0.002);
        self.editing.scrolled.insert(pane, fraction);
        followed
    }

    /// Scrolls a split view's view as far through its page as its plain
    /// Markdown is through the text, after the plain Markdown moved.
    pub(super) fn plain_scrolled(&mut self, key: TabKey, cx: &mut Context<Self>) {
        let Some((view, preview)) = self.view_of(key) else {
            return;
        };
        let fraction = self.editing.open.get(&key).and_then(|open| {
            open.rendered
                .as_ref()
                .and_then(|r| r.read(cx).scroll_fraction())
                .or_else(|| plain_fraction(open.editor.read(cx).body().read(cx)))
        });
        let Some(fraction) = fraction else {
            return;
        };
        if self.follows_scroll(key.0, fraction) {
            return;
        }
        self.editing.scrolled.insert(view, fraction);
        preview.update(cx, |preview, cx| preview.set_scroll_fraction(fraction, cx));
    }

    /// Scrolls a split view's plain Markdown as far through the text as its
    /// view is through the page, after the user scrolled the view.
    pub(super) fn view_scrolled(&mut self, key: TabKey, cx: &mut Context<Self>) {
        let Some(leader) = self.editing.layout.leader_of(key.0) else {
            return;
        };
        let leading = (leader, key.1, key.2);
        let Some((_, preview)) = self.view_of(leading).filter(|(view, _)| *view == key.0) else {
            return;
        };
        let Some(fraction) = preview.read(cx).scroll_fraction() else {
            return;
        };
        if self.follows_scroll(key.0, fraction) {
            return;
        }
        let Some(open) = self.editing.open.get(&leading) else {
            return;
        };
        let leader_rendered = open.rendered.clone();
        let body = open.editor.read(cx).body().clone();
        self.editing.scrolled.insert(leader, fraction);
        if let Some(rendered) = leader_rendered {
            rendered.update(cx, |rendered, cx| {
                rendered.set_scroll_fraction(fraction, cx)
            });
            return;
        }
        // At once, so that it reads as scrolled there when it says it moved.
        body.update(cx, |body, cx| {
            let range =
                body.content_height_f64() - f64::from(f32::from(body.input_bounds().size.height));
            if range > 1.0 {
                let target = -(range * f64::from(fraction));
                body.scroll_by_y_f64(target - body.scroll_y_f64(), cx);
            }
        });
    }

    /// Shows the text of a document's editor, as it is typed, in the views
    /// of the document in other panes.
    pub(super) fn share_text(&mut self, from: TabKey, cx: &mut Context<Self>) {
        let views: Vec<Entity<RenderedEditor<B>>> = self
            .editing
            .open
            .iter()
            .filter(|(key, _)| (key.1, key.2) == (from.1, from.2) && **key != from)
            .filter_map(|(_, open)| open.rendered.clone())
            .collect();
        if views.is_empty() {
            return;
        }
        let Some(text) = self
            .editing
            .open
            .get(&from)
            .map(|open| open.editor.read(cx).body().read(cx).value())
        else {
            return;
        };
        for view in views {
            let next = text.to_string();
            view.update(cx, |rendered, cx| rendered.preview_text(next, cx));
        }
    }
}

/// How far plain Markdown is scrolled through its text, from 0 to 1; `None`
/// before it is laid out or when it fits without scrolling.
fn plain_fraction(body: &gpui_kit::component::input::EditorState) -> Option<f32> {
    let view = body.input_bounds().size.height;
    let range = body.content_height_f64() - f64::from(f32::from(view));
    crate::shared::preview::scroll_fraction(px(-body.scroll_y_f64() as f32), px(range as f32))
}
