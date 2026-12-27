//! Layout persistence, open-document refresh sync, and live collaborator presence.

use gpui_kit::*;

use super::{Document, PRESENCE_INTERVAL, SAVE_LAYOUT_DELAY, TabKey};
use crate::shared::backend::settle_in;
use crate::shared::editor::DocumentEditor;
use crate::shared::layout::{self, Mode, PaneId};
use crate::shared::model::{ItemId, PresenceUpdate};
use crate::shared::presence::{self};
use crate::shared::rendered::RenderedEditor;
use crate::shared::workbench::{Hooks, Workbench};

impl<B: Hooks> Workbench<B> {
    /// Writes `ui.layout` and `ui.workspace_layouts` only when their serialized
    /// JSON differs from the last persisted snapshot, rolling back the cached
    /// baseline if `set_setting` fails so subsequent saves retry.
    pub(crate) fn persist_layout(&mut self, cx: &mut Context<Self>) {
        self.editing.save_layout = None;
        let layout_json = self.editing.layout.to_json();
        if self.editing.last_saved_layout.as_deref() != Some(layout_json.as_str()) {
            self.editing.last_saved_layout = Some(layout_json.clone());
            let attempted = layout_json.clone();
            let reply = self.backend.set_setting(layout::SETTING, layout_json);
            crate::shared::backend::settle(self, cx, reply, move |this, result, _| {
                if result.is_err()
                    && this.editing.last_saved_layout.as_deref() == Some(attempted.as_str())
                {
                    this.editing.last_saved_layout = None;
                }
            });
        }
        let ws_json = layout::workspace_layouts_to_json(&self.editing.workspace_layouts);
        if self.editing.last_saved_workspace_layouts.as_deref() != Some(ws_json.as_str()) {
            self.editing.last_saved_workspace_layouts = Some(ws_json.clone());
            let attempted_ws = ws_json.clone();
            let ws_reply = self
                .backend
                .set_setting(layout::WORKSPACE_LAYOUTS_SETTING, ws_json);
            crate::shared::backend::settle(self, cx, ws_reply, move |this, result, _| {
                if result.is_err()
                    && this.editing.last_saved_workspace_layouts.as_deref()
                        == Some(attempted_ws.as_str())
                {
                    this.editing.last_saved_workspace_layouts = None;
                }
            });
        }
    }

    /// Saves the layout and per-workspace layouts after a short pause when
    /// either serialized JSON actually changed.
    pub(crate) fn layout_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(ws) = self.workspace {
            let mut current = self.editing.layout.clone();
            current.retain_workspace(ws);
            if current.is_empty() {
                self.editing.workspace_layouts.remove(&ws);
            } else {
                self.editing.workspace_layouts.insert(ws, current);
            }
        }
        if !self.editing.layout_loaded {
            return;
        }
        let layout_json = self.editing.layout.to_json();
        let ws_json = layout::workspace_layouts_to_json(&self.editing.workspace_layouts);
        if self.editing.last_saved_layout.as_deref() == Some(layout_json.as_str())
            && self.editing.last_saved_workspace_layouts.as_deref() == Some(ws_json.as_str())
        {
            self.editing.save_layout = None;
            return;
        }
        self.editing.save_layout = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_LAYOUT_DELAY).await;
            this.update(cx, |this, cx| {
                this.persist_layout(cx);
            })
            .ok();
        }));
    }

    /// Takes in changes of documents: the open editors merge them and tabs
    /// of documents that are gone close.
    pub(crate) fn documents_changed(
        &mut self,
        documents: &[Document],
        include_metadata: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editors: Vec<(TabKey, Entity<DocumentEditor<B>>)> = self
            .editing
            .open
            .iter()
            .filter(|(key, _)| documents.contains(&(key.1, key.2)))
            .map(|(key, open)| (*key, open.editor.clone()))
            .collect();
        if include_metadata {
            self.check_open_documents(window, cx);
        }
        // The views of documents of plugin-defined types show their data
        // as it is now.
        let views: Vec<(TabKey, Entity<crate::shared::plugins::view::PluginView>)> = self
            .editing
            .open
            .iter()
            .filter(|(key, _)| documents.contains(&(key.1, key.2)))
            .filter_map(|(key, open)| open.view.clone().map(|view| (*key, view)))
            .collect();
        for (key, view) in views {
            view.update(cx, |view, cx| view.reopen(cx));
            self.refresh_plugin_view_attachments(key.1, key.2, &view, cx);
        }
        // Any open rendered editor in a workspace whose documents changed
        // refreshes its cached transcluded note embeds, and editors whose own
        // document changed also reload their attachment map and retry any
        // images/files that missed before their manifests synced.
        let rendered_views: Vec<(TabKey, Entity<RenderedEditor<B>>)> = self
            .editing
            .open
            .iter()
            .filter(|(key, _)| documents.iter().any(|(ws, _)| *ws == key.1))
            .filter_map(|(key, open)| open.rendered.clone().map(|r| (*key, r)))
            .collect();
        for (key, rendered) in rendered_views {
            let same_doc = documents.contains(&(key.1, key.2));
            rendered.update(cx, |rendered, cx| {
                rendered.invalidate_embeds(cx);
                if same_doc {
                    rendered.refresh_attachments_and_retry(window, cx);
                }
            });
        }
        for (key, editor) in editors {
            editor.update(cx, |editor, cx| {
                if include_metadata {
                    editor.refresh(window, cx);
                } else {
                    editor.refresh_body(window, cx);
                }
            });
            if self
                .editing
                .layout
                .pane(key.0)
                .and_then(|pane| pane.active_tab())
                .is_some_and(|tab| {
                    tab.document() == Some((key.1, key.2)) && tab.mode == Mode::Preview
                })
            {
                self.prepare_mode(key, Mode::Preview, window, cx);
            }
        }
    }

    /// Runs a deferred `documents_listed` check once an in-flight workspace
    /// document load settles.
    pub(crate) fn flush_pending_open_docs_check(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.pending_open_docs_check {
            return;
        }
        self.pending_open_docs_check = false;
        if let Some(workspace) = self.workspace
            && self.documents_loaded
            && !self.documents.is_empty()
        {
            let docs = self.documents.clone();
            self.documents_listed(workspace, &docs, window, cx);
        }
    }

    /// Checks open tabs during workspace layout materialization without firing
    /// a duplicate `backend.documents(workspace)` RPC when the active
    /// workspace's document list is already in flight or freshly loaded.
    pub(crate) fn check_open_documents_for_layout(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspaces: std::collections::BTreeSet<ItemId> = self
            .editing
            .layout
            .tabs()
            .iter()
            .filter_map(|(_, _, tab)| {
                let (workspace, _) = tab.document()?;
                (!crate::shared::scratch::is_scratch_workspace(workspace)).then_some(workspace)
            })
            .collect();
        for workspace in workspaces {
            if self.workspace == Some(workspace) {
                if self
                    .documents_load_in_flight
                    .is_some_and(|(in_flight_ws, _)| in_flight_ws == workspace)
                {
                    self.pending_open_docs_check = true;
                    continue;
                }
                if self.documents_loaded && !self.documents.is_empty() {
                    let docs = self.documents.clone();
                    self.documents_listed(workspace, &docs, window, cx);
                    continue;
                }
            }
            let reply = self.backend.documents(workspace);
            settle_in(self, window, cx, reply, move |this, result, window, cx| {
                if let Ok(documents) = result
                    && !documents.is_empty()
                {
                    this.documents_listed(workspace, &documents, window, cx);
                }
            });
        }
    }

    /// Reads the documents of the workspaces with open tabs again.
    pub(crate) fn check_open_documents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let workspaces: std::collections::BTreeSet<ItemId> = self
            .editing
            .layout
            .tabs()
            .iter()
            .filter_map(|(_, _, tab)| {
                let (workspace, _) = tab.document()?;
                (!crate::shared::scratch::is_scratch_workspace(workspace)).then_some(workspace)
            })
            .collect();
        for workspace in workspaces {
            let reply = self.backend.documents(workspace);
            settle_in(self, window, cx, reply, move |this, result, window, cx| {
                // An empty list may only mean that nothing is stored yet.
                if let Ok(documents) = result
                    && !documents.is_empty()
                {
                    this.documents_listed(workspace, &documents, window, cx);
                }
            });
        }
    }

    /// Closes the tabs of workspaces that changed and that the account no
    /// longer has: it left them or was removed, and the device deleted their
    /// data (storage, section 7).
    pub(crate) fn close_tabs_of_lost_workspaces(
        &mut self,
        changed: &[ItemId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed: Vec<ItemId> = changed
            .iter()
            .copied()
            .filter(|workspace| {
                self.editing.workspace_layouts.contains_key(workspace)
                    || self.editing.layout.tabs().iter().any(|(_, _, tab)| {
                        tab.document()
                            .is_some_and(|(tab_workspace, _)| tab_workspace == *workspace)
                    })
            })
            .collect();
        if changed.is_empty() {
            return;
        }
        let reply = self.backend.workspaces();
        settle_in(self, window, cx, reply, move |this, result, window, cx| {
            let Ok(workspaces) = result else {
                return;
            };
            let mut removed_saved = false;
            for workspace in &changed {
                if !workspaces.iter().any(|ws| ws.workspace == *workspace)
                    && this.editing.workspace_layouts.remove(workspace).is_some()
                {
                    removed_saved = true;
                }
            }
            let lost: Vec<(PaneId, usize)> = this
                .editing
                .layout
                .tabs()
                .into_iter()
                .filter(|(_, _, tab)| {
                    tab.document().is_some_and(|(tab_workspace, _)| {
                        changed.contains(&tab_workspace)
                            && !workspaces
                                .iter()
                                .any(|workspace| workspace.workspace == tab_workspace)
                    })
                })
                .map(|(pane, index, _)| (pane, index))
                .collect();
            for (pane, index) in lost.into_iter().rev() {
                this.close_tab(pane, index, window, cx);
            }
            if removed_saved {
                this.layout_changed(cx);
            }
        });
    }

    /// Updates tab titles from a workspace's documents and closes the tabs of
    /// documents that are gone or in the trash.
    pub(super) fn documents_listed(
        &mut self,
        workspace: ItemId,
        documents: &[crate::shared::model::DocumentItem],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for document in documents {
            self.editing
                .layout
                .set_title((workspace, document.resource), &document.title);
        }
        // The window names the open document by its current title (WCAG
        // 2.4.2), also after it was renamed.
        if let Some(tab) = self.editing.layout.active_tab().cloned()
            && tab
                .document()
                .is_some_and(|(tab_workspace, _)| tab_workspace == workspace)
        {
            window.set_window_title(&format!("{} — RefMD", self.tab_title(&tab)));
        }
        let gone: Vec<(PaneId, usize)> = self
            .editing
            .layout
            .tabs()
            .into_iter()
            .filter(|(_, _, tab)| {
                tab.document().is_some_and(|(tab_workspace, resource)| {
                    tab_workspace == workspace
                        && !documents
                            .iter()
                            .any(|d| d.resource == resource && d.trashed.is_none())
                })
            })
            .map(|(pane, index, _)| (pane, index))
            .collect();
        for (pane, index) in gone.into_iter().rev() {
            self.close_tab(pane, index, window, cx);
        }
        // Tabs opened before the documents were listed learn their types,
        // and those whose plugin was not ready get its view.
        let untyped: Vec<TabKey> = self
            .editing
            .open
            .iter()
            .filter(|(key, open)| key.1 == workspace && open.view.is_none())
            .filter(|(key, _)| {
                documents.iter().any(|d| {
                    d.resource == key.2 && crate::shared::plugins::parse_kind(&d.kind).is_some()
                })
            })
            .map(|(key, _)| *key)
            .collect();
        for key in untyped {
            let kind = documents
                .iter()
                .find(|d| d.resource == key.2)
                .map(|d| d.kind.clone());
            let view = kind
                .as_deref()
                .and_then(|kind| self.type_view((key.1, key.2), kind, cx));
            if let Some(open) = self.editing.open.get_mut(&key) {
                open.kind = kind;
                open.view = view;
            }
        }
    }

    /// The type of a document in a tab, if the selected workspace's
    /// documents are listed.
    pub(super) fn kind_of_tab(&self, document: Document) -> Option<String> {
        (Some(document.0) == self.workspace)
            .then(|| {
                self.documents
                    .iter()
                    .find(|item| item.resource == document.1)
                    .map(|item| item.kind.clone())
            })
            .flatten()
    }

    /// Saves a tab and merges its document into the other tabs that show it.
    pub(super) fn refresh_others(
        &mut self,
        saved: &Entity<DocumentEditor<B>>,
        text: &str,
        title_changed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let document = {
            let saved = saved.read(cx);
            (saved.workspace(), saved.resource())
        };
        let others: Vec<Entity<DocumentEditor<B>>> = self
            .editing
            .open
            .iter()
            .filter(|(key, open)| (key.1, key.2) == document && open.editor != *saved)
            .map(|(_, open)| open.editor.clone())
            .collect();
        let title = saved.read(cx).title_input().read(cx).value().to_string();
        let scratch = crate::shared::scratch::is_scratch_workspace(document.0);
        for editor in others {
            if scratch {
                let text = text.to_owned();
                let title = title.clone();
                editor.update(cx, |editor, cx| {
                    editor.sync_saved_text(text, window, cx);
                    if title_changed {
                        editor.sync_scratch_title(title, window, cx);
                    }
                });
            } else if title_changed {
                editor.update(cx, |editor, cx| editor.refresh(window, cx));
            } else {
                let text = text.to_owned();
                editor.update(cx, |editor, cx| editor.sync_saved_text(text, window, cx));
            }
        }
    }

    pub(super) fn presence_arrived(&mut self, update: PresenceUpdate, cx: &mut Context<Self>) {
        if let Some(vp) = update.view_presence {
            let doc_id = crate::shared::plugins::document_id(update.workspace, update.resource);
            let matching: Vec<_> = self
                .all_plugin_views()
                .into_iter()
                .filter(|view| {
                    let read = view.read(cx);
                    read.document() == Some(doc_id.as_str())
                        && read.plugin() == vp.plugin
                        && read.view_id() == vp.view
                })
                .collect();
            for view in matching {
                view.update(cx, |view, cx| {
                    view.receive_peer_presence(
                        update.device.clone(),
                        vp.peer_name.clone(),
                        vp.state.clone(),
                        cx,
                    );
                });
            }
            return;
        }
        let document = (update.workspace, update.resource);
        let device = update.device.clone();
        let joined = self.editing.peers.update(update);
        self.show_carets(document, cx);
        cx.notify();
        if let Some(label_id) = joined {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(presence::BADGE_DURATION)
                    .await;
                this.update(cx, |this, cx| {
                    if this.editing.peers.hide_label(document, &device, label_id) {
                        this.show_carets(document, cx);
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
    }

    pub(super) fn heartbeat(&mut self, cx: &mut Context<Self>) {
        if self.editing.peers.tick() {
            let documents: Vec<Document> =
                self.editing.open.keys().map(|key| (key.1, key.2)).collect();
            for document in documents {
                self.show_carets(document, cx);
            }
            cx.notify();
        }
        // Check for expired temporary notes and refresh remaining-time labels.
        let has_scratch = self
            .editing
            .layout
            .tabs()
            .iter()
            .any(|(_, _, t)| t.is_scratch());
        if has_scratch {
            self.editing.pending_scratch_prune = true;
            cx.notify();
        }
        // Others drop carets that are not repeated.
        self.editing.sent = None;
        self.send_presence(cx);
    }

    /// Draws the carets of others in the editors of a document.
    pub(super) fn show_carets(&mut self, document: Document, cx: &mut Context<Self>) {
        let carets = self.editing.peers.of(document);
        for (key, open) in &self.editing.open {
            if (key.1, key.2) != document {
                continue;
            }
            let editor = open.editor.clone();
            editor.update(cx, |editor, cx| {
                editor.set_presence_carets(carets.clone(), cx)
            });
            if let Some(rendered) = &open.rendered {
                rendered.update(cx, |rendered, cx| rendered.set_carets(carets.clone(), cx));
            }
        }
    }

    /// The carets of others in a document.
    #[cfg(test)]
    pub fn carets(&self, document: Document) -> Vec<presence::Caret> {
        self.editing.peers.of(document)
    }

    pub(super) fn selection_moved(&mut self, cx: &mut Context<Self>) {
        if self.editing.send.is_none() {
            // Leading edge: send immediately (0ms) so remote cursors move in
            // lockstep with live text edits, then coalesce bursts at 50ms.
            self.send_presence(cx);
            self.editing.send = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(PRESENCE_INTERVAL).await;
                this.update(cx, |this, cx| {
                    this.editing.send = None;
                    this.send_presence(cx);
                })
                .ok();
            }));
        }
    }

    /// Sends this device's selection in the focused tab if it changed.
    pub(super) fn send_presence(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.editing.layout.active_tab().cloned() else {
            return;
        };
        let Some(open) = self.active_tab() else {
            return;
        };
        let selection = match (tab.mode, &open.rendered) {
            (Mode::Rendered | Mode::Source, Some(rendered)) => rendered
                .read(cx)
                .selection(cx)
                .or_else(|| (tab.mode == Mode::Source).then(|| open.editor.read(cx).selection(cx))),
            (Mode::Preview, _) => None,
            _ => Some(open.editor.read(cx).selection(cx)),
        };
        let Some(selection) = selection else {
            return;
        };
        let Some((workspace, resource)) = tab.document() else {
            return;
        };
        if crate::shared::scratch::is_scratch_workspace(workspace) {
            return;
        }
        // The thread whose text holds the caret is the one the reader is on.
        self.comments_caret(selection.1, cx);
        let current = ((workspace, resource), selection);
        if self.editing.sent == Some(current) {
            return;
        }
        self.editing.sent = Some(current);
        self.backend
            .send_presence(workspace, resource, selection.0, selection.1);
    }
}
