//! Opening documents in tabs, creating per-tab editors and rendered views,
//! and syncing plugin previews.

use std::rc::Rc;

use gpui_kit::*;

use super::{Document, OpenTab, TabKey};
use crate::i18n::tr;
use crate::shared::editor::{DocumentEditor, EditorEvent};
use crate::shared::layout::{Mode, OpenMode, PaneId, Tab};
use crate::shared::model::ItemId;
use crate::shared::rendered::{DisplayMode, RenderedEditor};
use crate::shared::text::display_title;
use crate::shared::workbench::{Hooks, Place, Workbench};

impl<B: Hooks> Workbench<B> {
    /// The editors of the tab shown in the focused pane.
    pub fn active_tab(&self) -> Option<&OpenTab<B>> {
        let pane = self.editing.layout.focused_pane();
        let (workspace, resource) = pane.active_tab()?.document()?;
        self.editing.open.get(&(pane.id, workspace, resource))
    }

    /// The editors of a tab.
    pub fn open_tab_at(&self, pane: PaneId, index: usize) -> Option<&OpenTab<B>> {
        let (workspace, resource) = self
            .editing
            .layout
            .pane(pane)?
            .tabs
            .get(index)?
            .document()?;
        self.editing.open.get(&(pane, workspace, resource))
    }

    /// Opens a document in the focused pane: in place of its tab's
    /// document, which the tab can go back to, or in a new tab after
    /// [`Workbench::open_in_new_tab`].
    pub fn open_tab(
        &mut self,
        workspace: ItemId,
        resource: ItemId,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_editor(cx);
        // A document chosen in a view of a split view opens in its pane of
        // plain Markdown, which the view follows.
        let focused = self.editing.layout.focused;
        if let Some(leader) = self.editing.layout.leader_of(focused) {
            self.editing.layout.focus(leader);
        }
        // A narrow window has no room for a split view, and a document of a
        // plugin's type, which shows in its plugin's view, no need for one.
        let no_auto_split = std::mem::take(&mut self.editing.no_auto_split);
        let typed = self.is_typed((workspace, resource));
        let open_mode = match self.editing.open_mode {
            OpenMode::Split if self.shell.narrow || typed || no_auto_split => OpenMode::Plain,
            mode => mode,
        };
        // How documents open applies to a document the pane has no tab of
        // yet; one it has shows as it was left.
        let open_already = self
            .editing
            .layout
            .focused_pane()
            .position((workspace, resource))
            .is_some();
        let mut tab = Tab::new(workspace, resource, title);
        let initial_mode = if self.can_edit_in(workspace) {
            open_mode.mode()
        } else {
            Mode::Preview
        };
        tab.mode = initial_mode;
        if std::mem::take(&mut self.editing.new_tab) {
            self.editing.layout.open(tab);
        } else {
            self.editing.layout.navigate(tab);
        }
        if !open_already {
            let pane = self.editing.layout.focused_pane();
            let (id, index) = (pane.id, pane.active);
            self.editing.layout.set_mode(id, index, initial_mode);
            if open_mode == OpenMode::Split && self.can_edit_in(workspace) {
                self.ensure_view_pane();
            }
        }
        self.forget_hidden_tabs(cx);
        self.nvim.config_editor = None;
        self.place = Place::Nothing;
        let pane = self.editing.layout.focused;
        if let Some(tab) = self.editing.layout.active_tab().cloned() {
            self.ensure_tab(pane, &tab, window, cx);
        }
        self.sync_editor(window, cx);
        self.layout_changed(cx);
    }

    /// Makes open documents read only, or editable again, as this device's
    /// permissions in their workspaces now say.
    pub(crate) fn sync_editability(&mut self, cx: &mut Context<Self>) {
        let keys: Vec<TabKey> = self.editing.open.keys().copied().collect();
        for key in keys {
            let editable =
                crate::shared::scratch::is_scratch_workspace(key.1) || self.can_edit_in(key.1);
            let Some(open) = self.editing.open.get(&key) else {
                continue;
            };
            let (editor, rendered) = (open.editor.clone(), open.rendered.clone());
            editor.update(cx, |editor, cx| editor.set_editable(editable, cx));
            if let Some(rendered) = rendered {
                rendered.update(cx, |rendered, cx| {
                    if !editable {
                        rendered.clear_editing(cx);
                    } else {
                        cx.notify();
                    }
                });
            }
        }
    }

    /// Creates the editors of a tab that has none yet; a new tab has none.
    pub(crate) fn ensure_tab(
        &mut self,
        pane: PaneId,
        tab: &Tab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = &tab.page else {
            return;
        };
        let (workspace, resource) = (page.workspace, page.resource);
        let scratch = crate::shared::scratch::is_scratch_workspace(workspace);
        let document = (workspace, resource);
        let key = (pane, workspace, resource);
        if !self.editing.open.contains_key(&key) {
            if !scratch && !self.is_open_elsewhere(document, None) {
                self.backend.open_presence(workspace, resource);
            }
            let backend = self.backend.clone();
            let title = page.title.clone();
            let editable = scratch || self.can_edit_in(workspace);
            // Plugins' commands for its menu, as they are when it opens.
            let workbench = cx.entity().downgrade();
            let commands: crate::shared::editor::MenuCommands = Rc::new(move |cx: &App| {
                if scratch {
                    return Vec::new();
                }
                workbench
                    .upgrade()
                    .map(|workbench| {
                        let mut out = Vec::new();
                        for command in workbench.read(cx).plugin_commands() {
                            for place in ["editor", "link", "tag"] {
                                if command.in_menu(place) {
                                    out.push((
                                        command.plugin.clone(),
                                        command.id.clone(),
                                        command.title.clone().into(),
                                        place,
                                    ));
                                }
                            }
                        }
                        out
                    })
                    .unwrap_or_default()
            });
            let paste_workbench = cx.entity().downgrade();
            let paste_handler: crate::shared::editor::PasteHandler =
                Rc::new(move |item, window, cx| {
                    if scratch {
                        return false;
                    }
                    paste_workbench
                        .update(cx, |workbench, cx| {
                            workbench.dispatch_plugin_clipboard_paste(item, window, cx)
                        })
                        .unwrap_or(false)
                });
            let nvim_runtime = self.nvim.runtime.clone();
            let nvim_rel = self.nvim.relative_line_numbers;
            let scratch_snapshot = scratch.then(|| {
                if let Some(note) = self.editing.scratch.get(resource) {
                    (note.title.clone(), note.body.clone())
                } else {
                    let mut note = crate::shared::scratch::ScratchNote::new(
                        resource,
                        crate::shared::text::now_millis(),
                    );
                    note.title = title.clone();
                    self.editing.scratch.insert(note);
                    (title.clone(), String::new())
                }
            });
            let authoritative_title = (!scratch && self.workspace == Some(workspace))
                .then(|| {
                    self.documents
                        .iter()
                        .find(|d| d.resource == resource)
                        .map(|d| d.title.clone())
                })
                .flatten();
            let (doc_title, title_known) = match authoritative_title {
                Some(found_title) => (found_title, true),
                None => (title, false),
            };
            let editor = cx.new(|cx| {
                let mut editor = match scratch_snapshot {
                    Some((scratch_title, scratch_body)) => DocumentEditor::new_scratch(
                        backend,
                        resource,
                        &scratch_title,
                        &scratch_body,
                        window,
                        cx,
                    ),
                    None => DocumentEditor::new_with_title_state(
                        backend,
                        workspace,
                        resource,
                        &doc_title,
                        title_known,
                        window,
                        cx,
                    ),
                };
                editor.set_editable(editable, cx);
                editor.set_menu_commands(commands);
                editor.set_paste_handler(paste_handler);
                editor.set_relative_line_numbers(nvim_rel, cx);
                if let Some(rt) = nvim_runtime {
                    editor.set_nvim(Some(rt), window, cx);
                }
                editor
            });
            let body = editor.read(cx).body().clone();
            let kind = (!scratch)
                .then(|| {
                    self.kind_of_tab(document)
                        .filter(|kind| crate::shared::plugins::parse_kind(kind).is_some())
                })
                .flatten();
            let view = kind
                .clone()
                .and_then(|kind| self.type_view(document, &kind, cx));
            let subscriptions = vec![
                cx.subscribe_in(&editor, window, move |this, editor, event, window, cx| {
                    match event {
                        EditorEvent::Saved { title_changed } => {
                            if scratch {
                                let text = editor.read(cx).body().read(cx).value();
                                let title = editor.read(cx).title_input().read(cx).value();
                                let title_str = title.trim().to_owned();
                                let now = crate::shared::text::now_millis();
                                if let Some(note) = this.editing.scratch.get_mut(resource) {
                                    note.title = title_str.clone();
                                    note.body = text.to_string();
                                    note.updated_at_ms = now;
                                } else {
                                    let mut note =
                                        crate::shared::scratch::ScratchNote::new(resource, now);
                                    note.title = title_str.clone();
                                    note.body = text.to_string();
                                    this.editing.scratch.insert(note);
                                }
                                if *title_changed {
                                    this.editing.layout.set_title(document, &title_str);
                                    this.layout_changed(cx);
                                }
                                this.persist_scratch(cx);
                                this.refresh_others(editor, &text, *title_changed, window, cx);
                                if this.editor.as_ref() == Some(editor) && *title_changed {
                                    let label = if title_str.is_empty() {
                                        tr("scratch.title").to_string()
                                    } else {
                                        title_str
                                    };
                                    window.set_window_title(&format!("{label} — RefMD"));
                                }
                                cx.notify();
                                return;
                            }
                            if *title_changed {
                                this.refresh_lists(cx);
                            }
                            let has_other_pane = this.editing.open.iter().any(|(other, open)| {
                                (other.1, other.2) == document && open.editor != *editor
                            });
                            let has_comments = this.comments_of(document, cx);
                            if has_other_pane || has_comments {
                                let text = editor.read(cx).body().read(cx).value();
                                if has_other_pane {
                                    this.refresh_others(editor, &text, *title_changed, window, cx);
                                }
                                if has_comments {
                                    this.comments_saved(document, text, cx);
                                }
                            }
                            if this.editor.as_ref() == Some(editor) {
                                this.plugins_follow_document(true, window, cx);
                                if *title_changed {
                                    // The window names the document by the
                                    // title just saved (WCAG 2.4.2).
                                    let title = editor.read(cx).title_input().read(cx).value();
                                    window.set_window_title(&format!(
                                        "{} — RefMD",
                                        display_title(&title)
                                    ));
                                }
                            }
                        }
                        EditorEvent::Failed(message) => {
                            crate::shared::workbench::notify(window, message.clone(), cx)
                        }
                        EditorEvent::NvimAction(action) => {
                            this.handle_nvim_action(action, window, cx);
                        }
                        EditorEvent::NvimEditorAction(_) => {}
                        EditorEvent::NvimStateChanged => {
                            cx.notify();
                        }
                        EditorEvent::BodyClicked => {
                            this.activate_decoration_at_caret(window, cx);
                        }
                    }
                }),
                // The caret moves without an event; the text shows in the
                // document's views in other panes as it is typed.
                cx.observe(&body, move |this, _, cx| {
                    this.selection_moved(cx);
                    this.share_text(key, cx);
                    this.follow_preview(key, cx);
                    this.plain_scrolled(key, cx);
                }),
                // The text arrives after the tab opens, and changes from
                // others are merged in later; a preview shown meanwhile
                // follows them.
                cx.observe(&editor, move |this, _, cx| this.follow_preview(key, cx)),
            ];
            // Typed `[[`, the documents to link to are suggested, alongside
            // enabled plugins' completion providers (docs/plugins.md, 6.6).
            let this = cx.entity().downgrade();
            let this_slash = cx.entity().downgrade();
            crate::shared::suggestions::Suggestions::install_with_plugins(
                vec![
                    crate::shared::doclinks::link_trigger(move |query, cx| {
                        this.upgrade()
                            .map(|this| this.read(cx).link_suggestions(workspace, resource, query))
                            .unwrap_or_default()
                    }),
                    crate::shared::features::slash_trigger(move |cx| {
                        this_slash
                            .upgrade()
                            .is_some_and(|this| this.read(cx).features.slash_commands)
                    }),
                ],
                self.plugin_host(),
                Some(crate::shared::plugins::document_id(workspace, resource)),
                &body,
                cx,
            );
            self.editing.open.insert(
                key,
                OpenTab {
                    editor,
                    kind,
                    view,
                    as_text: false,
                    rendered: None,
                    plugin_preview: None,
                    use_builtin_preview: false,
                    _subscriptions: subscriptions,
                },
            );
            self.show_carets(document, cx);
        }
        self.prepare_mode(key, tab.mode, window, cx);
    }

    /// Creates what a tab's mode shows.
    pub(super) fn prepare_mode(
        &mut self,
        key: TabKey,
        mode: Mode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.make_mode(key, mode, window, cx);
        // A view or rendered editor made now marks the document's comments.
        if self.editing.marks.contains_key(&(key.1, key.2)) {
            self.apply_marks((key.1, key.2), cx);
        }
    }

    fn make_mode(&mut self, key: TabKey, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.editing.open.get(&key) else {
            return;
        };
        let editor = open.editor.clone();
        let display_mode = match mode {
            Mode::Source => DisplayMode::Source,
            Mode::Rendered => DisplayMode::LivePreview,
            Mode::Preview => DisplayMode::Preview,
        };
        if let Some(rendered) = open.rendered.clone() {
            rendered.update(cx, |r, cx| r.set_display_mode(display_mode, cx));
        } else {
            let backend = self.backend.clone();
            let known_docs = (self.workspace == Some(key.1) && self.documents_loaded)
                .then(|| self.documents.clone());
            let rendered = cx.new(|cx| {
                let mut view = RenderedEditor::new_with_docs(
                    backend,
                    editor.clone(),
                    known_docs.as_deref(),
                    window,
                    cx,
                );
                view.set_display_mode(display_mode, cx);
                view
            });
            let input = rendered.read(cx).input().clone();
            let subscription = cx.observe(&input, |this, _, cx| this.selection_moved(cx));
            let links = crate::shared::doclinks::watch(&input, window, cx);
            let scrolled = cx.subscribe(
                &rendered,
                move |this, _, _: &crate::shared::rendered::Scrolled, cx| {
                    if this.editing.layout.leader_of(key.0).is_some() {
                        this.view_scrolled(key, cx);
                    } else if this.editing.layout.follower_of(key.0).is_some() {
                        this.plain_scrolled(key, cx);
                    }
                },
            );
            if let Some(open) = self.editing.open.get_mut(&key) {
                open.rendered = Some(rendered);
                open._subscriptions.push(subscription);
                open._subscriptions.push(links);
                open._subscriptions.push(scrolled);
            }
            self.show_carets((key.1, key.2), cx);
            self.apply_inline_renders(cx);
        }
    }

    /// Shows the tab's current text in its plugin preview, if it has one.
    fn follow_preview(&mut self, key: TabKey, cx: &mut Context<Self>) {
        let Some(open) = self.editing.open.get(&key) else {
            return;
        };
        let plugin_preview = (!open.use_builtin_preview)
            .then(|| {
                open.plugin_preview
                    .as_ref()
                    .map(|(_, _, view)| view.clone())
            })
            .flatten();
        // Keep read-only preview panes of the same document (e.g. split view)
        // in sync as the user types in the source pane.
        let peers: Vec<_> = self
            .editing
            .open
            .iter()
            .filter(|(other, _)| *other != &key && other.1 == key.1 && other.2 == key.2)
            .filter_map(|(_, open)| open.rendered.clone())
            .collect();
        if plugin_preview.is_none() && peers.is_empty() {
            return;
        }
        let (text, selection) = {
            let body = open.editor.read(cx).body().read(cx);
            let range = body.selected_range();
            (body.value(), (range.start, range.end))
        };
        if let Some(plugin_preview) = plugin_preview {
            plugin_preview.update(cx, |view, cx| view.send_text(&text, selection, cx));
        }
        for rendered in peers {
            let text_str = text.to_string();
            rendered.update(cx, |view, cx| view.preview_text(text_str, cx));
        }
    }

    /// Keeps plugin previews in sync with open Markdown documents whose
    /// front matter or tags match `contributes.previews` (section 6.12).
    pub(crate) fn sync_plugin_previews(&mut self, cx: &mut Context<Self>) {
        let Some(host) = self.plugin_host() else {
            for open in self.editing.open.values_mut() {
                open.plugin_preview = None;
            }
            return;
        };
        let offered =
            crate::shared::plugins::previews(&crate::shared::plugins::enabled(host.as_ref()));
        if offered.is_empty() {
            for open in self.editing.open.values_mut() {
                open.plugin_preview = None;
            }
            return;
        }
        let keys: Vec<TabKey> = self.editing.open.keys().copied().collect();
        let mut created = Vec::new();
        for key in keys {
            if crate::shared::scratch::is_scratch_workspace(key.1) {
                continue;
            }
            let Some(open) = self.editing.open.get(&key) else {
                continue;
            };
            if open.view.is_some() {
                continue;
            }
            let (text, selection) = {
                let body = open.editor.read(cx).body().read(cx);
                let range = body.selected_range();
                (body.value().to_string(), (range.start, range.end))
            };
            let matched = offered
                .iter()
                .find(|preview| preview.when.matches(&text, &[]))
                .cloned();
            match matched {
                Some(preview) if !open.use_builtin_preview => {
                    let same = open
                        .plugin_preview
                        .as_ref()
                        .is_some_and(|(p, id, _)| p == &preview.plugin && id == &preview.id);
                    if same {
                        if let Some((_, _, view)) = open.plugin_preview.clone() {
                            view.update(cx, |view, cx| view.send_text(&text, selection, cx));
                        }
                    } else {
                        let doc_id = crate::shared::plugins::document_id(key.1, key.2);
                        let elem = format!("plugin-preview-{}-{}", preview.plugin, preview.id);
                        let view = cx.new(|cx| {
                            crate::shared::plugins::view::PluginView::open(
                                host.clone(),
                                preview.plugin.clone(),
                                preview.id.clone(),
                                "preview",
                                Some(doc_id),
                                elem,
                                cx,
                            )
                        });
                        view.update(cx, |view, cx| view.send_text(&text, selection, cx));
                        created.push((key, preview.plugin, preview.id, view, preview.opens));
                    }
                }
                _ => {
                    if let Some(open) = self.editing.open.get_mut(&key) {
                        open.plugin_preview = None;
                    }
                }
            }
        }
        for (key, plugin, id, view, opens) in created {
            self.watch_view(&view, cx);
            self.refresh_plugin_view_attachments(key.1, key.2, &view, cx);
            if let Some(open) = self.editing.open.get_mut(&key) {
                open.plugin_preview = Some((plugin, id, view));
            }
            if opens
                && let Some(pane) = self.editing.layout.pane_mut(key.0)
                && let Some(tab) = pane
                    .tabs
                    .iter_mut()
                    .find(|tab| tab.document() == Some((key.1, key.2)))
                && matches!(tab.mode, Mode::Rendered | Mode::Source)
            {
                tab.mode = Mode::Preview;
            }
        }
    }

    pub(super) fn is_open_elsewhere(&self, document: Document, except: Option<TabKey>) -> bool {
        self.editing
            .open
            .keys()
            .any(|key| (key.1, key.2) == document && Some(*key) != except)
    }

    /// Whether a document is of a plugin's type, which shows in its
    /// plugin's view, so far as the documents listed say.
    pub(crate) fn is_typed(&self, document: Document) -> bool {
        self.kind_of_tab(document)
            .is_some_and(|kind| crate::shared::plugins::parse_kind(&kind).is_some())
    }
}
