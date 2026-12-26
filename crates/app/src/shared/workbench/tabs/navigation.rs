//! Tab activation, closing, history navigation, display modes, focus, and titles.

use gpui_kit::*;

use super::TabKey;
use crate::i18n::tr;
use crate::shared::layout::{self, Mode, OpenMode, PaneId, Tab};
use crate::shared::text::display_title;
use crate::shared::workbench::{Hooks, Place, Workbench};

impl<B: Hooks> Workbench<B> {
    /// Makes the focused pane's tab the open document of the workbench.
    pub(crate) fn sync_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_views(window, cx);
        // The comments are read as a document opens, so that the text they
        // are on is marked also while the sidebar shows something else.
        if self.focused_document_shown() {
            self.ensure_comments_view(window, cx);
        }
        self.sync_comments(cx);
        let active = self.active_tab().map(|open| open.editor.clone());
        let changed =
            active.as_ref().map(Entity::entity_id) != self.editor.as_ref().map(Entity::entity_id);
        self.editor = active;
        if let Some(tab) = self.editing.layout.active_tab().cloned() {
            if let Some((workspace, _)) = tab.document()
                && !crate::shared::scratch::is_scratch_workspace(workspace)
            {
                self.workspace_chosen = true;
                if self.workspace != Some(workspace) {
                    self.workspace = Some(workspace);
                    self.apply_active_workspace_plugins(cx);
                    self.refresh_lists(cx);
                }
            }
            if changed {
                self.plugins_follow_document(false, window, cx);
            }
            // The window, or the browser tab, names the open document
            // (WCAG 2.4.2).
            window.set_window_title(&format!("{} — RefMD", self.tab_title(&tab)));
            self.send_presence(cx);
        }
        self.sync_share_target(cx);
        cx.notify();
    }

    /// Shows a tab and gives its pane focus.
    pub fn activate_tab(
        &mut self,
        pane: PaneId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_editor(cx);
        // A view of a split view that shows another of its tabs stops
        // following its pane.
        if let Some(leader) = self.editing.layout.leader_of(pane) {
            let shown = |pane: Option<&crate::shared::layout::Pane>, index: usize| {
                pane.and_then(|pane| pane.tabs.get(index))
                    .and_then(Tab::document)
            };
            let leading = self
                .editing
                .layout
                .pane(leader)
                .and_then(|pane| pane.active_tab())
                .and_then(Tab::document);
            if shown(self.editing.layout.pane(pane), index) != leading {
                self.editing.layout.set_follows(pane, None);
            }
        }
        self.editing.layout.activate(pane, index);
        self.place = Place::Nothing;
        if let Some(tab) = self.editing.layout.active_tab().cloned() {
            self.ensure_tab(pane, &tab, window, cx);
        }
        self.focus_active(window, cx);
        self.sync_editor(window, cx);
        self.layout_changed(cx);
    }

    /// Gives a pane focus without changing its tab.
    pub fn focus_pane(&mut self, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.layout.focused != pane {
            self.editing.layout.focus(pane);
            self.sync_editor(window, cx);
            self.layout_changed(cx);
        }
    }

    /// Closes a tab, saving its document first.
    pub fn close_tab(
        &mut self,
        pane: PaneId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.editing.layout.close(pane, index) else {
            return;
        };
        if let Some((workspace, resource)) = tab.document() {
            let scratch = crate::shared::scratch::is_scratch_workspace(workspace);
            if let Some(open) = self.editing.open.remove(&(pane, workspace, resource)) {
                open.editor.update(cx, |editor, cx| editor.save_now(cx));
            }
            if !self.is_open_elsewhere((workspace, resource), None) {
                if scratch {
                    if self.editing.scratch.remove(resource).is_some() {
                        self.persist_scratch_now(cx);
                    }
                } else {
                    self.backend.close_presence(workspace, resource);
                    self.editing.peers.forget((workspace, resource));
                }
            }
        }
        self.forget_closed_panes();
        if let Some(tab) = self.editing.layout.active_tab().cloned() {
            let focused = self.editing.layout.focused;
            self.ensure_tab(focused, &tab, window, cx);
        }
        self.sync_editor(window, cx);
        // Focus goes to what the pane shows now: the next document, or a new
        // tab's first command.
        self.focus_active(window, cx);
        self.layout_changed(cx);
    }

    /// Drops the editors of documents no tab shows any more, as after a tab
    /// went on to another document, saving them first.
    pub(super) fn forget_hidden_tabs(&mut self, cx: &mut Context<Self>) {
        let tabs: Vec<TabKey> = self
            .editing
            .layout
            .tabs()
            .iter()
            .filter_map(|(pane, _, tab)| {
                let (workspace, resource) = tab.document()?;
                Some((*pane, workspace, resource))
            })
            .collect();
        let hidden: Vec<TabKey> = self
            .editing
            .open
            .keys()
            .filter(|key| !tabs.contains(key))
            .copied()
            .collect();
        for key in hidden {
            if let Some(open) = self.editing.open.remove(&key) {
                open.editor.update(cx, |editor, cx| editor.save_now(cx));
            }
            let document = (key.1, key.2);
            if !crate::shared::scratch::is_scratch_workspace(document.0)
                && !self.is_open_elsewhere(document, None)
            {
                self.backend.close_presence(document.0, document.1);
                self.editing.peers.forget(document);
            }
        }
    }

    /// Shows the document the focused tab showed before.
    pub fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_editor(cx);
        if self.editing.layout.go_back() {
            self.after_step(window, cx);
        }
    }

    /// Shows the document the focused tab went back from.
    pub fn go_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_editor(cx);
        if self.editing.layout.go_forward() {
            self.after_step(window, cx);
        }
    }

    fn after_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.forget_hidden_tabs(cx);
        self.nvim.config_editor = None;
        self.place = Place::Nothing;
        let pane = self.editing.layout.focused;
        if let Some(tab) = self.editing.layout.active_tab().cloned() {
            self.ensure_tab(pane, &tab, window, cx);
        }
        self.focus_active(window, cx);
        self.sync_editor(window, cx);
        self.layout_changed(cx);
    }

    /// Drops the editors of panes that no longer exist.
    pub(crate) fn forget_closed_panes(&mut self) {
        let panes: Vec<PaneId> = self.editing.layout.panes().iter().map(|p| p.id).collect();
        let tabs: Vec<TabKey> = self
            .editing
            .layout
            .tabs()
            .iter()
            .filter_map(|(pane, _, tab)| {
                let (workspace, resource) = tab.document()?;
                Some((*pane, workspace, resource))
            })
            .collect();
        self.editing
            .open
            .retain(|key, _| panes.contains(&key.0) && tabs.contains(key));
    }

    /// Changes how the focused pane's tab shows its document.
    pub fn set_mode(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.editing.layout.focused_pane();
        let (id, index) = (pane.id, pane.active);
        let Some(tab) = pane.active_tab().cloned() else {
            return;
        };
        let Some((workspace, resource)) = tab.document() else {
            return;
        };
        if tab.mode == Mode::Source {
            self.save_editor(cx);
        }
        // A view of a split view shown otherwise stops following its pane.
        if mode != Mode::Preview {
            self.editing.layout.set_follows(id, None);
        }
        self.editing.layout.set_mode(id, index, mode);
        self.prepare_mode((id, workspace, resource), mode, window, cx);
        self.focus_active(window, cx);
        self.send_presence(cx);
        self.layout_changed(cx);
        cx.notify();
    }

    /// The mode of the focused pane's tab.
    pub fn mode(&self) -> Option<Mode> {
        self.editing.layout.active_tab().map(|tab| tab.mode)
    }

    /// Switches the focused pane between the view and editing, as plain
    /// Markdown or, when documents open so, rendered editing.
    pub fn toggle_preview_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editing = match self.editing.open_mode {
            OpenMode::Rendered => Mode::Rendered,
            _ => Mode::Source,
        };
        match self.mode() {
            Some(Mode::Preview) => self.set_mode(editing, window, cx),
            Some(_) => self.set_mode(Mode::Preview, window, cx),
            None => {}
        }
    }

    /// Sets how documents open on this device, and keeps it.
    pub fn set_open_mode(&mut self, mode: OpenMode, cx: &mut Context<Self>) {
        self.editing.open_mode = mode;
        let reply = self
            .backend
            .set_setting(layout::OPEN_MODE_SETTING, mode.tag().to_owned());
        crate::shared::backend::settle(self, cx, reply, |_, _, _| {});
        cx.notify();
    }

    /// Moves keyboard focus into the focused tab's editor.
    pub(crate) fn focus_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.editing.layout.active_tab() else {
            self.land_focus(window, cx);
            return;
        };
        let mode = tab.mode;
        let Some(open) = self.active_tab() else {
            // A new tab: its first command.
            window.focus(&self.empty_focus, cx);
            return;
        };
        match (mode, &open.rendered) {
            (Mode::Rendered | Mode::Source, Some(rendered)) => {
                let rendered = rendered.clone();
                let editable = open.editor.read(cx).editable();
                let nvim_non_insert = self.nvim.enabled && !open.editor.read(cx).nvim_is_insert();
                if nvim_non_insert {
                    window.focus(&rendered.focus_handle(cx), cx);
                } else {
                    match rendered.read(cx).active_range() {
                        Some(_) => {
                            let input = rendered.read(cx).input().clone();
                            input.update(cx, |input, cx| input.focus(window, cx));
                        }
                        None if mode == Mode::Source && editable => {
                            rendered.update(cx, |rendered, cx| rendered.resume(window, cx));
                        }
                        None => window.focus(&rendered.focus_handle(cx), cx),
                    }
                }
            }
            (Mode::Preview, _) => window.focus(&self.focus, cx),
            _ => {
                let body = open.editor.read(cx).body().clone();
                body.update(cx, |body, cx| body.focus(window, cx));
            }
        }
    }

    /// The title of a tab: its document's current title, the one it was
    /// opened with until that is known, or New tab.
    pub(crate) fn tab_title(&self, tab: &Tab) -> String {
        if let Some(view) = &tab.plugin_view {
            return self.own_view_title(view);
        }
        let Some(page) = &tab.page else {
            return tr("tabs.new_tab").to_string();
        };
        if crate::shared::scratch::is_scratch_workspace(page.workspace) {
            let live = self
                .editing
                .scratch
                .get(page.resource)
                .map(|note| note.title.as_str())
                .unwrap_or(&page.title)
                .trim();
            return if live.is_empty() {
                tr("scratch.title").to_string()
            } else {
                live.to_owned()
            };
        }
        if Some(page.workspace) == self.workspace
            && let Some(document) = self.documents.iter().find(|d| d.resource == page.resource)
        {
            return display_title(&document.title);
        }
        display_title(&page.title)
    }
}
