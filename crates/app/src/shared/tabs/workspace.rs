//! Workbench editing startup, stored layout restoration, and per-workspace
//! layout switching.

use std::time::Duration;

use gpui_kit::*;

use super::{OpenTab, TabKey, ZOOM_SETTING, apply_zoom};
use crate::shared::backend::settle_in;
use crate::shared::layout::{self, Layout, PaneId, Tab};
use crate::shared::model::ItemId;
use crate::shared::presence::HEARTBEAT_SECONDS;
use crate::shared::workbench::{Hooks, Workbench};

impl<B: Hooks> Workbench<B> {
    /// Reads the stored layout and keymap, matches shortcuts, and follows
    /// the carets of others.
    pub(crate) fn start_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let handle = window.window_handle();
        let interceptor = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != handle {
                return;
            }
            let handled = this
                .update(cx, |this, cx| this.intercept(&event.keystroke, window, cx))
                .unwrap_or(false);
            if handled {
                cx.stop_propagation();
            }
        });
        self.subscriptions.push(interceptor);

        let reply = self.backend.setting(ZOOM_SETTING);
        settle_in(self, window, cx, reply, |_, result, _, cx| {
            if let Ok(Some(text)) = result
                && let Ok(size) = text.parse::<f32>()
            {
                apply_zoom(size, cx);
                cx.refresh_windows();
            }
        });
        let scratch_reply = self.backend.setting(crate::shared::scratch::SETTING);
        settle_in(
            self,
            window,
            cx,
            scratch_reply,
            |this, result, window, cx| {
                let now_ms = crate::shared::text::now_millis();
                if let Ok(Some(text)) = result {
                    let loaded = crate::shared::scratch::ScratchStore::from_json(&text, now_ms);
                    this.editing.scratch.merge_loaded(loaded);
                }
                this.editing.scratch_loaded = true;
                let ws_layouts_reply = this.backend.setting(layout::WORKSPACE_LAYOUTS_SETTING);
                settle_in(
                    this,
                    window,
                    cx,
                    ws_layouts_reply,
                    |this, result, window, cx| {
                        if let Ok(Some(ref text)) = result {
                            this.editing.last_saved_workspace_layouts = Some(text.clone());
                        }
                        if let Ok(Some(text)) = result {
                            for (ws, mut stored) in layout::workspace_layouts_from_json(&text) {
                                stored.retain_workspace(ws);
                                if !stored.is_empty() {
                                    this.editing.workspace_layouts.entry(ws).or_insert(stored);
                                }
                            }
                        }
                        let reply = this.backend.setting(layout::SETTING);
                        settle_in(this, window, cx, reply, |this, result, window, cx| {
                            if let Ok(Some(ref text)) = result {
                                this.editing.last_saved_layout = Some(text.clone());
                            }
                            if let Ok(Some(text)) = result
                            && let Some(mut stored) = Layout::from_json(&text)
                            // Nothing was opened before it arrived.
                            && this.editing.layout.is_empty()
                            {
                                let target_ws = stored
                                    .active_tab()
                                    .and_then(Tab::document)
                                    .filter(|(ws, _)| {
                                        !crate::shared::scratch::is_scratch_workspace(*ws)
                                    })
                                    .map(|(ws, _)| ws)
                                    .or(this.workspace);
                                let allowed = !this.workspace_chosen || target_ws == this.workspace;
                                if allowed {
                                    let carried = stored.scratch_tabs();
                                    if let Some(ws) = target_ws {
                                        stored.retain_workspace(ws);
                                    }
                                    for tab in carried {
                                        if let Some((_, id)) = tab.document()
                                            && this.editing.scratch.contains(id)
                                        {
                                            stored.open(tab);
                                        }
                                    }
                                    this.editing.layout = stored;
                                    let tabs: Vec<(PaneId, Tab)> = this
                                        .editing
                                        .layout
                                        .tabs()
                                        .into_iter()
                                        .map(|(pane, _, tab)| (pane, tab.clone()))
                                        .collect();
                                    for (pane, tab) in tabs {
                                        this.ensure_tab(pane, &tab, window, cx);
                                    }
                                    this.sync_editor(window, cx);
                                    // Tabs opened before their workspace's documents were listed
                                    // learn their titles and types, such as a journal's, which
                                    // shows in its plugin's view.
                                    this.check_open_documents(window, cx);
                                }
                            }
                            this.editing.layout_loaded = true;
                            let current_json = this.editing.layout.to_json();
                            let layout_needs_persist = (this.editing.last_saved_layout.is_some()
                                || !this.editing.layout.is_empty())
                                && this.editing.last_saved_layout.as_deref()
                                    != Some(current_json.as_str());
                            let ws_needs_persist =
                                this.editing.last_saved_workspace_layouts.is_some()
                                    && this.editing.last_saved_workspace_layouts.as_deref()
                                        != Some(
                                            layout::workspace_layouts_to_json(
                                                &this.editing.workspace_layouts,
                                            )
                                            .as_str(),
                                        );
                            if layout_needs_persist || ws_needs_persist {
                                this.layout_changed(cx);
                            }
                            cx.notify();
                        });
                    },
                );
            },
        );

        if let Some(mut updates) = self.backend.take_presence() {
            let task = cx.spawn_in(window, async move |this, cx| {
                use futures::StreamExt as _;
                while let Some(update) = updates.next().await {
                    if this
                        .update(cx, |this, cx| this.presence_arrived(update, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            });
            self.editing.tasks.push(task);
        }
        let heartbeat = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(HEARTBEAT_SECONDS))
                    .await;
                if this.update(cx, |this, cx| this.heartbeat(cx)).is_err() {
                    break;
                }
            }
        });
        self.editing.tasks.push(heartbeat);
    }

    /// The layout of the open documents.
    #[cfg(test)]
    pub fn layout(&self) -> &Layout {
        &self.editing.layout
    }

    /// Saved layouts remembered for inactive workspaces.
    #[cfg(test)]
    pub fn saved_workspace_layout(&self, workspace: ItemId) -> Option<&Layout> {
        self.editing.workspace_layouts.get(&workspace)
    }

    /// Saves and closes all live editors/presence from `from`, stores `from`'s
    /// tab layout when `save_from` is true, and loads `to`'s remembered layout
    /// (or a clean empty layout if none was saved).
    pub(crate) fn switch_workspace_layout(
        &mut self,
        from: Option<ItemId>,
        to: Option<ItemId>,
        save_from: bool,
        cx: &mut Context<Self>,
    ) {
        let open_tabs: Vec<(TabKey, OpenTab<B>)> =
            std::mem::take(&mut self.editing.open).into_iter().collect();
        let mut closed_docs = std::collections::BTreeSet::new();
        for (key, open) in open_tabs {
            open.editor.update(cx, |editor, cx| editor.save_now(cx));
            if !crate::shared::scratch::is_scratch_workspace(key.1) {
                closed_docs.insert((key.1, key.2));
            }
        }
        for (ws, res) in closed_docs {
            self.backend.close_presence(ws, res);
            self.editing.peers.forget((ws, res));
        }

        let carried_scratch = self.editing.layout.scratch_tabs();
        let active_scratch = self
            .editing
            .layout
            .active_tab()
            .filter(|tab| tab.is_scratch())
            .and_then(Tab::document);

        let mut prev_layout = std::mem::take(&mut self.editing.layout);
        if let Some(prev) = from {
            if save_from {
                prev_layout.retain_workspace(prev);
                if !prev_layout.is_empty() {
                    self.editing.workspace_layouts.insert(prev, prev_layout);
                } else {
                    self.editing.workspace_layouts.remove(&prev);
                }
            } else {
                self.editing.workspace_layouts.remove(&prev);
            }
        }

        self.editor = None;
        self.editing.splits.borrow_mut().clear();
        self.editing.sent = None;
        self.editing.send = None;
        self.editing.marks.clear();
        self.editing.scrolled.clear();
        self.editing.new_tab = false;
        self.editing.no_auto_split = false;

        if let Some(next) = to
            && let Some(mut saved) = self.editing.workspace_layouts.get(&next).cloned()
        {
            saved.retain_workspace(next);
            self.editing.layout = saved;
        } else {
            self.editing.layout = Layout::default();
        }
        if !carried_scratch.is_empty() {
            let saved_active = self.editing.layout.focused_pane().active;
            let had_real_tab = self
                .editing
                .layout
                .active_tab()
                .is_some_and(|tab| !tab.is_blank());
            for tab in carried_scratch {
                self.editing.layout.open(tab);
            }
            if let Some(doc) = active_scratch {
                let focused = self.editing.layout.focused;
                if let Some(pos) = self.editing.layout.focused_pane().position(doc) {
                    self.editing.layout.activate(focused, pos);
                }
            } else if had_real_tab {
                let focused = self.editing.layout.focused;
                self.editing.layout.activate(focused, saved_active);
            }
        }
        self.editing.pending_layout_sync = true;
    }

    /// Creates editors and syncs window chrome for a layout swapped in during
    /// workspace switching.
    pub(crate) fn materialize_workspace_layout(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editing.pending_layout_sync {
            return;
        }
        self.editing.pending_layout_sync = false;
        let tabs: Vec<(PaneId, Tab)> = self
            .editing
            .layout
            .tabs()
            .into_iter()
            .map(|(pane, _, tab)| (pane, tab.clone()))
            .collect();
        for (pane, tab) in tabs {
            self.ensure_tab(pane, &tab, window, cx);
        }
        self.sync_editor(window, cx);
        if self.editor.is_none() {
            self.plugins_follow_document(false, window, cx);
        }
        self.check_open_documents_for_layout(window, cx);
    }
}
