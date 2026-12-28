//! Plugin document views, editor panes, decorations, lifecycle events, and editor toolbars.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::json;

use super::CommandTarget;
use crate::i18n::{tr, tr_with};
use crate::shared::model::ItemId;
use crate::shared::plugins::decorations;
use crate::shared::plugins::view::{PaneViewSpec, PluginView, PluginViewEvent};
use crate::shared::plugins::{
    DocumentType, EditorPane, document_id, document_types, enabled, inserts, parse_kind,
};
use crate::shared::workbench::{Hooks, Workbench};

impl<B: Hooks> Workbench<B> {
    /// Follows a plugin view's changes to documents and data.
    pub(crate) fn watch_view(&mut self, view: &Entity<PluginView>, cx: &mut Context<Self>) {
        if let Some(rt) = self.nvim.runtime.clone() {
            view.update(cx, |v, cx| v.set_nvim(Some(rt), cx));
        }
        if let Some(renderer) = B::block_renderer(&self.backend, cx) {
            view.update(cx, |v, cx| v.set_block_renderer(Some(renderer), cx));
        }
        let subscription = cx.subscribe(view, |this, view, event, cx| match event {
            // What the plugin opened (and any dynamic tab title) shows in the next frame.
            PluginViewEvent::Answered => {
                let dynamic = view
                    .read(cx)
                    .title()
                    .filter(|t| !t.is_empty())
                    .map(str::to_owned);
                let matched_key = this
                    .plugins
                    .tab_views
                    .iter()
                    .find(|(_, existing)| *existing == &view)
                    .map(|((pane, plugin, view_id), _)| (*pane, plugin.clone(), view_id.clone()));
                if let Some((pane_id, plugin, view_id)) = matched_key
                    && let Some(pane) = this.editing.layout.pane_mut(pane_id)
                {
                    for tab in &mut pane.tabs {
                        if let Some(pt) = tab.plugin_view.as_mut()
                            && pt.plugin == plugin
                            && pt.view == view_id
                        {
                            pt.dynamic_title = dynamic.clone();
                        }
                    }
                }
                cx.notify();
            }
            PluginViewEvent::AttachRequest { target } => {
                this.pending_plugin_attach = Some((view.clone(), target.clone()));
                cx.notify();
            }
            PluginViewEvent::WikilinkRequest {
                target,
                replace_trigger,
            } => {
                this.pending_plugin_wikilink =
                    Some((view.clone(), target.clone(), *replace_trigger));
                cx.notify();
            }
            PluginViewEvent::Wrote => {
                this.plugins_wrote(cx);
                // Other views of the same document, as in another pane,
                // show what this one changed.
                let document = view.read(cx).document().map(str::to_owned);
                let others: Vec<Entity<PluginView>> = this
                    .editing
                    .open
                    .values()
                    .filter_map(|open| open.view.clone())
                    .filter(|other| {
                        *other != view
                            && document.is_some()
                            && other.read(cx).document() == document.as_deref()
                    })
                    .collect();
                for other in others {
                    other.update(cx, |other, cx| other.reopen(cx));
                }
            }
        });
        self.plugins._subscriptions.push(subscription);
    }

    /// After a plugin's request: sends what plugins changed, shows it in the
    /// open documents, and puts the caret after text a plugin inserted.
    pub fn after_plugin_request(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.plugin_host() else {
            return;
        };
        // What the plugin opened or asked of the interface shows now.
        self.apply_client_calls(window, cx);
        self.apply_openings(window, cx);
        let insertions = host.take_insertions();
        if host.take_wrote() {
            self.plugins_wrote(cx);
            let open: Vec<(ItemId, ItemId)> = self.open_documents();
            self.documents_changed(&open, true, window, cx);
        }
        let plugins = enabled(host.as_ref());
        let Some(editor) = self.editor.clone() else {
            return;
        };
        let active = {
            let editor = editor.read(cx);
            document_id(editor.workspace(), editor.resource())
        };
        let inserted = insertions
            .iter()
            .rev()
            .find(|insertion| insertion.document == active && inserts(&plugins, &insertion.plugin));
        if let Some(insertion) = inserted {
            let end = insertion.end;
            editor.update(cx, |editor, cx| {
                editor.place_caret_after_refresh(end, window, cx)
            });
        }
    }

    /// Plugins changed documents or data, which must be sent.
    fn plugins_wrote(&mut self, cx: &mut Context<Self>) {
        self.backend.changed_locally();
        self.refresh_lists(cx);
    }

    /// Creates a document of a plugin's type and opens it.
    pub fn new_typed_document(
        &mut self,
        kind: DocumentType,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace else {
            crate::shared::workbench::notify(window, tr("workbench.create_workspace_first"), cx);
            return;
        };
        let reply =
            self.backend
                .create_document(workspace, kind.name.clone(), kind.kind(), self.folder);
        crate::shared::settle_in(self, window, cx, reply, move |this, result, window, cx| {
            match result {
                Ok(resource) => {
                    let reply = this.backend.documents(workspace);
                    crate::shared::settle_in(
                        this,
                        window,
                        cx,
                        reply,
                        move |this, result, window, cx| {
                            if this.workspace != Some(workspace) {
                                return;
                            }
                            if let Ok(documents) = result {
                                this.set_documents(documents);
                            }
                            this.open_document(resource, window, cx);
                        },
                    );
                }
                Err(error) => crate::shared::workbench::notify(window, error, cx),
            }
        });
    }

    /// The view of a document of a plugin-defined type, if the plugin is
    /// installed and turned on.
    pub(crate) fn type_view(
        &mut self,
        document: (ItemId, ItemId),
        kind: &str,
        cx: &mut Context<Self>,
    ) -> Option<Entity<PluginView>> {
        let (plugin, id) = parse_kind(kind)?;
        let host = self.plugin_host()?;
        let defined = document_types(&enabled(host.as_ref()))
            .iter()
            .any(|kind| kind.plugin == plugin && kind.id == id);
        if !defined {
            return None;
        }
        let (plugin, id) = (plugin.to_owned(), id.to_owned());
        let editable = self.can_edit_in(document.0);
        let view = cx.new(|cx| {
            PluginView::open_document(
                host,
                plugin,
                id,
                document_id(document.0, document.1),
                None,
                editable,
                "plugin-document-view",
                cx,
            )
        });
        let name_reply = self.backend.display_name();
        let target = view.clone();
        crate::shared::backend::settle(self, cx, name_reply, move |_, result, cx| {
            if let Ok(name) = result {
                target.update(cx, |view, _| view.set_author(name));
            }
        });
        self.refresh_plugin_view_attachments(document.0, document.1, &view, cx);
        self.watch_view(&view, cx);
        Some(view)
    }

    /// Loads decrypted image attachments for `document` into `view` so
    /// `<refmd-markdown>` can render `./attachments/...` images offline.
    pub(crate) fn refresh_plugin_view_attachments(
        &mut self,
        workspace: ItemId,
        resource: ItemId,
        view: &Entity<PluginView>,
        cx: &mut Context<Self>,
    ) {
        if !view.read(cx).can_render_document_attachments() {
            return;
        }
        let Some(source) = B::attachment_source(&self.backend) else {
            return;
        };
        let expected_doc = document_id(workspace, resource);
        let reply = self.backend.document_attachments(workspace, resource);
        let target = view.clone();
        crate::shared::backend::settle(self, cx, reply, move |this, result, cx| {
            let Ok(map) = result else {
                return;
            };
            for (key, attachment_id) in map {
                let lower = key.to_ascii_lowercase();
                let is_image = matches!(
                    lower.rsplit_once('.').map(|(_, ext)| ext),
                    Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "svg")
                );
                let is_audio = crate::shared::plugins::view::is_audio_attachment_path(&lower);
                if !is_image && !is_audio {
                    continue;
                }
                let data_reply = source.data(workspace, attachment_id);
                let target = target.clone();
                let expected_doc = expected_doc.clone();
                crate::shared::backend::settle(this, cx, data_reply, move |_, bytes, cx| {
                    let Ok(Some(bytes)) = bytes else {
                        return;
                    };
                    if is_audio {
                        if bytes.len() <= crate::shared::plugins::view::MAX_AUDIO_ATTACHMENT_BYTES {
                            let shared_bytes: std::sync::Arc<[u8]> = bytes.into();
                            target.update(cx, |view, cx| {
                                if view.document() == Some(expected_doc.as_str()) {
                                    view.insert_attachment_audio(key, shared_bytes, cx);
                                }
                            });
                        }
                        return;
                    }
                    if let crate::shared::preview::Rendered::Image(image, _, _) =
                        crate::shared::preview::attached_image(bytes)
                    {
                        target.update(cx, |view, cx| {
                            if view.document() == Some(expected_doc.as_str()) {
                                view.insert_attachment_image(key, image, cx);
                            }
                        });
                    }
                });
            }
        });
    }

    /// What shows in place of a document of a plugin-defined type whose
    /// plugin is not installed or is turned off (F-EXT-6), with a button
    /// that shows its text instead.
    pub(crate) fn render_missing_plugin(
        kind: &str,
        pane: crate::shared::layout::PaneId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (plugin, id) = parse_kind(kind).unwrap_or((kind, ""));
        v_flex()
            .id("plugin-missing")
            .test_support()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .p_6()
            .child(
                Label::new(tr_with(
                    "plugins.needs_plugin",
                    &[("plugin", plugin), ("type", id)],
                ))
                .text_color(cx.theme().muted_foreground),
            )
            .child(
                Button::new("plugin-missing-text")
                    .small()
                    .label(tr("tabs.open_as_markdown"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.editing.layout.focus(pane);
                        this.show_as_text(pane, true, window, cx)
                    })),
            )
            .into_any_element()
    }

    /// The name of a plugin's document type, or its identifier when its
    /// plugin is missing.
    pub(crate) fn type_name(&self, kind: &str) -> String {
        self.document_types()
            .into_iter()
            .find(|known| known.kind() == kind)
            .map(|known| known.name)
            .unwrap_or_else(|| kind.to_owned())
    }

    /// Shows the focused tab's document of a plugin's type as its text, or
    /// in its plugin's view again.
    pub(crate) fn show_as_text(
        &mut self,
        pane: crate::shared::layout::PaneId,
        as_text: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((workspace, resource)) = self
            .editing
            .layout
            .pane(pane)
            .and_then(|pane| pane.active_tab())
            .and_then(|tab| tab.document())
        else {
            return;
        };
        if let Some(open) = self.editing.open.get_mut(&(pane, workspace, resource)) {
            open.as_text = as_text;
        }
        self.sync_editor(window, cx);
        cx.notify();
    }

    /// Shows a plugin's pane beside the editor, or hides it.
    pub fn toggle_plugin_pane(&mut self, pane: EditorPane, cx: &mut Context<Self>) {
        if let Some(index) = self
            .plugins
            .panes
            .iter()
            .position(|(open, _)| open.plugin == pane.plugin && open.id == pane.id)
        {
            self.plugins.panes.remove(index);
            cx.notify();
            return;
        }
        let Some(host) = self.plugin_host() else {
            return;
        };
        let workspace_id = self.workspace.map(|ws| ws.encode());
        let editable = self.workspace.is_some_and(|ws| self.can_edit_in(ws));
        let document = self.active_document(cx).map(|(_, document)| document);
        let id: SharedString = format!("plugin-pane-{}-{}", pane.plugin, pane.id).into();
        let spec = PaneViewSpec {
            host,
            plugin: pane.plugin.clone(),
            view: pane.id.clone(),
            workspace: workspace_id,
            document,
            editable,
            id,
        };
        let view = cx.new(|cx| PluginView::open_pane(spec, cx));
        let name_reply = self.backend.display_name();
        let target = view.clone();
        crate::shared::backend::settle(self, cx, name_reply, move |_, result, cx| {
            if let Ok(name) = result {
                target.update(cx, |view, _| view.set_author(name));
            }
        });
        self.watch_view(&view, cx);
        let pane_view = view.clone();
        self.plugins.panes.push((pane, view));
        if let Some((workspace, resource)) = self.plugin_view_document(&pane_view) {
            self.refresh_plugin_view_attachments(workspace, resource, &pane_view, cx);
        }
        cx.notify();
    }

    /// The active document changed or was saved: the panes show it, and
    /// its decorations are asked for again.
    pub(crate) fn plugins_follow_document(
        &mut self,
        saved: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The plugins that ask are told the document opened or saved.
        let active = self.active_document(cx).map(|(document, _)| document);
        if saved {
            if let Some(document) = active {
                self.send_event("document.saved", Some(document), cx);
            }
        } else if active != self.plugins.opened {
            self.plugins.opened = active;
            if let Some(document) = active {
                self.send_event("document.opened", Some(document), cx);
            }
        }
        let workspace_id = self.workspace.map(|ws| ws.encode());
        let editable = self.workspace.is_some_and(|ws| self.can_edit_in(ws));
        let document = self.active_document(cx).map(|(_, document)| document);
        let panes = self.plugins.panes.clone();
        for (_, view) in &panes {
            let changed = view.update(cx, |view, cx| {
                if saved && view.document() == document.as_deref() {
                    view.reopen(cx);
                    true
                } else {
                    let prev = view.document().map(str::to_owned);
                    view.set_pane_context(workspace_id.clone(), document.clone(), editable, cx);
                    prev != document
                }
            });
            if changed && let Some((workspace, resource)) = active {
                self.refresh_plugin_view_attachments(workspace, resource, view, cx);
            }
        }
        if saved && let Some((workspace, resource)) = active {
            let previews: Vec<Entity<PluginView>> = self
                .editing
                .open
                .iter()
                .filter(|((_, ws, res), _)| *ws == workspace && *res == resource)
                .filter_map(|(_, open)| {
                    open.plugin_preview
                        .as_ref()
                        .map(|(_, _, view)| view.clone())
                })
                .collect();
            for preview in previews {
                self.refresh_plugin_view_attachments(workspace, resource, &preview, cx);
            }
        }
        self.redecorate(window, cx);
        self.refresh_inline_parts(window, cx);
    }

    /// Sends an event to the plugins turned on that declare it (section
    /// 6.17), with the workspace shown and the document it is about, which
    /// the request gives them; what they change is sent.
    pub(crate) fn send_event(
        &mut self,
        event: &str,
        document: Option<(ItemId, ItemId)>,
        cx: &mut Context<Self>,
    ) {
        self.send_event_with(event, document, None, cx);
    }

    pub(crate) fn send_event_with(
        &mut self,
        event: &str,
        document: Option<(ItemId, ItemId)>,
        changes: Option<Vec<serde_json::Value>>,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.plugin_host() else {
            return;
        };
        let Some(workspace) = document.map(|(workspace, _)| workspace).or(self.workspace) else {
            return;
        };
        for plugin in enabled(host.as_ref()).into_iter().filter(|plugin| {
            plugin
                .manifest
                .contributes
                .events
                .iter()
                .any(|own| own == event)
        }) {
            let mut params = json!({ "event": event, "workspace": workspace.encode() });
            let mut documents = vec![workspace.encode()];
            if let Some((workspace, resource)) = document {
                let id = document_id(workspace, resource);
                params["document"] = id.clone().into();
                // Passive lifecycle events (`document.opened`, `document.saved`,
                // `document.created`) allow plugin data (`DATA_ONLY`) without
                // granting implicit plaintext `document.get` to plugins that
                // lack `documents:read` (C10).
                if matches!(
                    event,
                    "document.opened" | "document.saved" | "document.created"
                ) {
                    documents.push(format!("{}{id}", crate::shared::plugins::DATA_ONLY));
                } else {
                    documents.push(id);
                }
            }
            if let Some(changes) = &changes {
                params["changes"] = serde_json::Value::Array(changes.clone());
            }
            let reply = host.request(&plugin.id, "event", params, documents, cx);
            let host = host.clone();
            cx.spawn(async move |this, cx| {
                let _ = reply.await;
                this.update(cx, |this, cx| {
                    if host.take_wrote() {
                        this.plugins_wrote(cx);
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    /// Tells the plugins that ask when a workspace opens or changes, and
    /// when its documents change: created, renamed, moved, deleted, or
    /// restored, here or elsewhere (section 6.17).
    pub(crate) fn notice_documents_changed(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace else {
            return;
        };
        if self.plugins.opened_workspace != Some(workspace) {
            self.plugins.opened_workspace = Some(workspace);
            self.send_event("workspace.opened", None, cx);
        }
        let hash = self.documents_hash();
        let listed = (workspace, hash);
        if self.plugins.listed == Some(listed) {
            return;
        }
        use std::collections::HashMap;
        let mut current: HashMap<ItemId, (String, Option<ItemId>, bool)> =
            HashMap::with_capacity(self.documents.len());
        for document in &self.documents {
            current.insert(
                document.resource,
                (
                    document.title.clone(),
                    document.parent,
                    document.trashed.is_some(),
                ),
            );
        }
        let previous = self.plugins.doc_snapshot.replace((workspace, current));
        match self.plugins.listed.replace(listed) {
            // The first list of a workspace is no change.
            Some((before, hash)) if before == workspace && hash != listed.1 => {
                let mut changes = Vec::new();
                if let Some((prev_ws, prev)) = previous
                    && prev_ws == workspace
                    && let Some((_, now)) = &self.plugins.doc_snapshot
                {
                    for (&res, (title, parent, trashed)) in now {
                        let id = document_id(workspace, res);
                        match prev.get(&res) {
                            None => changes.push(json!({ "document": id, "change": "created" })),
                            Some((old_title, old_parent, old_trashed)) => {
                                if !old_trashed && *trashed {
                                    changes.push(json!({ "document": id, "change": "deleted" }));
                                } else if *old_trashed && !*trashed {
                                    changes.push(json!({ "document": id, "change": "restored" }));
                                } else if old_title != title {
                                    changes.push(json!({ "document": id, "change": "renamed" }));
                                } else if old_parent != parent {
                                    changes.push(json!({ "document": id, "change": "moved" }));
                                }
                            }
                        }
                    }
                    for &res in prev.keys() {
                        if !now.contains_key(&res) {
                            changes.push(json!({
                                "document": document_id(workspace, res),
                                "change": "deleted",
                            }));
                        }
                    }
                }
                self.send_event_with("documents.changed", None, Some(changes), cx);
            }
            _ => {}
        }
    }

    /// Asks the plugins that decorate the editor for the decorations of the
    /// open document, and draws them over its text.
    pub fn redecorate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.plugin_host() else {
            return;
        };
        if crate::shared::plugins::decorators(&enabled(host.as_ref())).is_empty() {
            if self.plugins.decorations.take().is_some() {
                self.apply_decorations(cx);
            }
            return;
        }
        let Some(((workspace, resource), document)) = self.active_document(cx) else {
            return;
        };
        let text = self
            .editor
            .as_ref()
            .map(|editor| editor.read(cx).body().read(cx).value().to_string())
            .unwrap_or_default();
        self.plugins.decorating = Some(cx.spawn_in(window, async move |this, cx| {
            let found = decorations::decorate(host, document, text.clone(), cx).await;
            this.update(cx, |this, cx| {
                this.plugins.decorations = Some(((workspace, resource), text, found));
                this.apply_decorations(cx);
            })
            .ok();
        }));
    }

    /// Draws the decorations over the open document's text, in the source
    /// and in the block that rendered editing edits, if the text is still
    /// the one they were made for.
    fn apply_decorations(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        let (document, body) = {
            let editor = editor.read(cx);
            (
                (editor.workspace(), editor.resource()),
                editor.body().clone(),
            )
        };
        let found = match &self.plugins.decorations {
            Some((decorated, text, found))
                if *decorated == document && body.read(cx).value().as_str() == text =>
            {
                found.clone()
            }
            _ => Vec::new(),
        };
        let styled = decorations::text_decorations(&found, cx);
        editor.update(cx, |editor, cx| editor.set_plugin_marks(styled, cx));
        if let Some(rendered) = self.active_tab().and_then(|open| open.rendered.clone()) {
            let range = rendered.read(cx).active_range();
            let styled = match range {
                Some(range) => {
                    decorations::text_decorations(&decorations::within(&found, range), cx)
                }
                None => Vec::new(),
            };
            rendered.update(cx, |rendered, cx| rendered.set_plugin_marks(styled, cx));
        }
    }

    /// The panes plugins show beside the focused pane's document.
    pub(crate) fn render_plugin_panes(&self, cx: &App) -> Option<AnyElement> {
        if self.plugins.panes.is_empty() {
            return None;
        }
        Some(
            v_flex()
                .id("plugin-panes")
                .test_support()
                // The pane gives the panes their width.
                .size_full()
                .border_l_1()
                .border_color(cx.theme().border)
                .overflow_y_scroll()
                .children(
                    self.plugins
                        .panes
                        .iter()
                        .enumerate()
                        .map(|(index, (pane, view))| {
                            // A rule separates one pane from the next, not the last
                            // from the empty space below it.
                            let title = view
                                .read(cx)
                                .title()
                                .filter(|t| !t.is_empty())
                                .unwrap_or(&pane.title)
                                .to_owned();
                            let action_buttons = Self::render_plugin_action_buttons(
                                view,
                                "plugin-pane-action",
                                true,
                                cx,
                            );
                            v_flex()
                                .p_3()
                                .gap_2()
                                .when(index > 0, |this| {
                                    this.border_t_1().border_color(cx.theme().border)
                                })
                                .child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            div().flex_1().min_w_0().overflow_hidden().child(
                                                Label::new(title)
                                                    .text_sm()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .truncate(),
                                            ),
                                        )
                                        .when(!action_buttons.is_empty(), |this| {
                                            this.child(
                                                h_flex()
                                                    .flex_shrink_0()
                                                    .items_center()
                                                    .gap_1()
                                                    .children(action_buttons),
                                            )
                                        }),
                                )
                                .child(view.clone())
                        }),
                )
                .into_any_element(),
        )
    }

    /// Buttons in the pane header for plugin commands with `menus: ["pane"]`
    /// and a toggle for the plugin editor toolbar when any command declares
    /// `menus: ["toolbar"]` (section 6.1).
    pub(crate) fn render_plugin_pane_buttons(
        &self,
        pane: crate::shared::layout::PaneId,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut buttons = Vec::new();
        for (index, command) in self.plugin_commands_in("pane").into_iter().enumerate() {
            let title = super::PluginAction::Command(command.clone()).title();
            let (plugin, id) = (command.plugin.clone(), command.id.clone());
            buttons.push(
                Button::new(ElementId::NamedInteger(
                    format!("pane-plugin-cmd-{}-{index}", pane.0).into(),
                    index as u64,
                ))
                .ghost()
                .small()
                .icon(command.icon.icon())
                .tooltip(title.clone())
                .accessibility_label(title)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.editing.layout.focus(pane);
                    this.run_plugin_command_on(&plugin, &id, CommandTarget::Active, window, cx);
                }))
                .into_any_element(),
            );
        }
        if !self.plugin_commands_in("toolbar").is_empty() {
            let open = self.plugins.toolbar_open;
            buttons.push(
                Button::new(ElementId::NamedInteger(
                    "toggle-plugin-toolbar".into(),
                    u64::from(pane.0),
                ))
                .ghost()
                .small()
                .selected(open)
                .aria_expanded(open)
                .icon(gpui_kit::component::IconName::Settings2)
                .tooltip(tr("plugins.tools"))
                .accessibility_label(tr("plugins.tools"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.plugins.toolbar_open = !this.plugins.toolbar_open;
                    cx.notify();
                }))
                .into_any_element(),
            );
        }
        buttons
    }

    /// Plugin bars shown above a Markdown editor: the toggleable `toolbar`
    /// and, while text is selected, the `selection` bar (section 6.1).
    pub(crate) fn render_plugin_editor_bars(
        &self,
        editor: &Entity<crate::shared::editor::DocumentEditor<B>>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut bars = Vec::new();
        let toolbar = self.plugin_commands_in("toolbar");
        if self.plugins.toolbar_open && !toolbar.is_empty() {
            bars.push(
                h_flex()
                    .id("plugin-editor-toolbar")
                    .test_support()
                    .w_full()
                    .px_3()
                    .py_1()
                    .gap_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .children(toolbar.into_iter().enumerate().map(|(index, command)| {
                        let title = super::PluginAction::Command(command.clone()).title();
                        let (plugin, id) = (command.plugin.clone(), command.id.clone());
                        Button::new(("plugin-toolbar-cmd", index))
                            .ghost()
                            .small()
                            .icon(command.icon.icon())
                            .tooltip(title.clone())
                            .accessibility_label(title)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.run_plugin_command_on(
                                    &plugin,
                                    &id,
                                    CommandTarget::Active,
                                    window,
                                    cx,
                                );
                            }))
                    }))
                    .into_any_element(),
            );
        }
        let selection = self.plugin_commands_in("selection");
        let has_selection = !editor.read(cx).body().read(cx).selected_range().is_empty();
        if has_selection && !selection.is_empty() {
            bars.push(
                h_flex()
                    .id("plugin-selection-toolbar")
                    .test_support()
                    .w_full()
                    .px_3()
                    .py_1()
                    .gap_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().secondary)
                    .children(selection.into_iter().enumerate().map(|(index, command)| {
                        let title = super::PluginAction::Command(command.clone()).title();
                        let (plugin, id) = (command.plugin.clone(), command.id.clone());
                        Button::new(("plugin-selection-cmd", index))
                            .ghost()
                            .small()
                            .icon(command.icon.icon())
                            .tooltip(title.clone())
                            .accessibility_label(title)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.run_plugin_command_on(
                                    &plugin,
                                    &id,
                                    CommandTarget::Active,
                                    window,
                                    cx,
                                );
                            }))
                    }))
                    .into_any_element(),
            );
        }
        bars
    }
}
