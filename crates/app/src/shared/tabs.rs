//! The documents open in the workbench: tabs in panes that split the window,
//! each tab showing its document as Markdown source, rendered editing, or a
//! preview; the commands that act on them, the command palette, the
//! keyboard shortcuts, and the carets of others.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::resizable::{ResizableState, h_resizable, resizable_panel, v_resizable};
use gpui_kit::*;

use super::backend::settle_in;
use super::commands::{Command, Keymap};
use super::editor::{DocumentEditor, EditorEvent};
use super::layout::{self, Axis, Layout, Mode, Node, OpenMode, PaneId, Tab};
use super::model::ItemId;
use super::presence::{HEARTBEAT_SECONDS, Peers};
use super::rendered::{DisplayMode, RenderedEditor};
use super::shortcuts::ShortcutsView;
use super::text::display_title;
use super::workbench::{Hooks, Place, Workbench};
use crate::i18n::tr;

mod commands;
mod scratch;
mod sync;

/// How long the layout waits for more changes before it is saved.
const SAVE_LAYOUT_DELAY: Duration = Duration::from_millis(300);
/// The shortest time between two presence messages.
const PRESENCE_INTERVAL: Duration = Duration::from_millis(50);

pub(crate) type Document = (ItemId, ItemId);
pub(crate) type TabKey = (PaneId, ItemId, ItemId);

/// The editors of an open tab.
pub struct OpenTab<B: Hooks> {
    pub editor: Entity<DocumentEditor<B>>,
    /// For a document of a plugin-defined type, its type, and the plugin's
    /// view of it when the plugin is turned on (docs/plugins.md, 5.3).
    pub kind: Option<String>,
    pub view: Option<Entity<super::plugins::view::PluginView>>,
    /// Whether such a document shows its text as Markdown instead, as when
    /// its plugin is missing or its text needs mending.
    pub as_text: bool,
    pub rendered: Option<Entity<RenderedEditor<B>>>,
    /// A plugin's preview for a matching Markdown document (section 6.12).
    pub plugin_preview: Option<(String, String, Entity<super::plugins::view::PluginView>)>,
    /// Whether the user switched back to the client's own preview.
    pub use_builtin_preview: bool,
    _subscriptions: Vec<Subscription>,
}

/// The state of tabs, panes, commands, and presence in a workbench.
pub struct Editing<B: Hooks> {
    pub layout: Layout,
    /// Saved tab layouts remembered per workspace so switching workspaces
    /// cleanly closes the previous workspace's open state and restores the
    /// target workspace's tabs when returning.
    pub(crate) workspace_layouts: BTreeMap<ItemId, Layout>,
    /// Device-local temporary notes with auto-expiration timers.
    pub(crate) scratch: super::scratch::ScratchStore,
    scratch_loaded: bool,
    save_scratch: Option<Task<()>>,
    /// Whether expired temporary notes should be pruned on the next render.
    pub(crate) pending_scratch_prune: bool,
    /// Whether `layout` was swapped without a window handle and needs its
    /// editors/title synced on the next frame (or immediately when a window is
    /// available).
    pub(crate) pending_layout_sync: bool,
    /// The sizes of the panes of each split, by the split's key, so that
    /// commands can resize them as dragging their dividers does.
    splits: std::cell::RefCell<BTreeMap<u64, Entity<ResizableState>>>,
    pub(crate) open: BTreeMap<TabKey, OpenTab<B>>,
    pub keymap: Keymap,
    pub peers: Peers,
    pub(crate) shortcuts: Option<WeakEntity<ShortcutsView<B>>>,
    /// Whether the stored layout and keymap have been read; nothing is
    /// saved before, so that they are not overwritten.
    layout_loaded: bool,
    save_layout: Option<Task<()>>,
    /// The selection last sent, and the timer of the next message.
    sent: Option<(Document, (usize, usize))>,
    send: Option<Task<()>>,
    tasks: Vec<Task<()>>,
    /// The width of each pane's body in the last frame, by pane, which
    /// decides whether its side panels fit beside the document.
    pub(crate) pane_widths: Rc<std::cell::RefCell<BTreeMap<u32, Pixels>>>,
    /// Whether the next document opened goes to a new tab rather than in
    /// place of the focused tab's.
    pub(crate) new_tab: bool,
    /// Whether the next document opened should skip automatically spawning a
    /// linked preview pane (used when dropping a document into a specific pane).
    pub(crate) no_auto_split: bool,
    /// How documents open, as this device's setting says.
    pub open_mode: OpenMode,
    /// The ranges the threads of each document comment on, as the comments
    /// view marks them.
    pub(crate) marks: BTreeMap<Document, Vec<super::comments::Mark>>,
    /// How far each pane of a split view was last scrolled to keep it in
    /// step with the other, so that following it is not taken for the user
    /// scrolling it.
    pub(crate) scrolled: BTreeMap<PaneId, f32>,
}

/// The width of a plugin's panes beside a document, and the narrowest a
/// document is shown beside them, in rem, so that they grow with the text:
/// narrower than that, as in a window 320 pixels wide or with text at 200%,
/// the panes take the document's place (WCAG 1.4.10, 1.4.4).
pub(crate) const PLUGIN_PANES_WIDTH: f32 = 17.5;
pub(crate) const NARROWEST_DOCUMENT: f32 = 20.;

impl<B: Hooks> Default for Editing<B> {
    fn default() -> Self {
        Self {
            layout: Layout::default(),
            workspace_layouts: BTreeMap::new(),
            scratch: Default::default(),
            scratch_loaded: false,
            save_scratch: None,
            pending_scratch_prune: false,
            pending_layout_sync: false,
            splits: Default::default(),
            open: BTreeMap::new(),
            keymap: Keymap::default(),
            peers: Peers::default(),
            shortcuts: None,
            layout_loaded: false,
            save_layout: None,
            sent: None,
            send: None,
            tasks: Vec::new(),
            pane_widths: Default::default(),
            new_tab: false,
            no_auto_split: false,
            open_mode: OpenMode::default(),
            scrolled: BTreeMap::new(),
            marks: BTreeMap::new(),
        }
    }
}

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
        let scratch_reply = self.backend.setting(super::scratch::SETTING);
        settle_in(
            self,
            window,
            cx,
            scratch_reply,
            |this, result, window, cx| {
                let now_ms = super::text::now_millis();
                if let Ok(Some(text)) = result {
                    let loaded = super::scratch::ScratchStore::from_json(&text, now_ms);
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
                            if let Ok(Some(text)) = result
                            && let Some(mut stored) = Layout::from_json(&text)
                            // Nothing was opened before it arrived.
                            && this.editing.layout.is_empty()
                            {
                                let target_ws = stored
                                    .active_tab()
                                    .and_then(Tab::document)
                                    .filter(|(ws, _)| !super::scratch::is_scratch_workspace(*ws))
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
            if !super::scratch::is_scratch_workspace(key.1) {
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
        self.check_open_documents(window, cx);
    }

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
            let editable = super::scratch::is_scratch_workspace(key.1) || self.can_edit_in(key.1);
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
        let scratch = super::scratch::is_scratch_workspace(workspace);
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
            let commands: super::editor::MenuCommands = Rc::new(move |cx: &App| {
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
            let paste_handler: super::editor::PasteHandler = Rc::new(move |item, window, cx| {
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
                    let mut note =
                        super::scratch::ScratchNote::new(resource, super::text::now_millis());
                    note.title = title.clone();
                    self.editing.scratch.insert(note);
                    (title.clone(), String::new())
                }
            });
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
                    None => DocumentEditor::new(backend, workspace, resource, &title, window, cx),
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
                        .filter(|kind| super::plugins::parse_kind(kind).is_some())
                })
                .flatten();
            let view = kind
                .clone()
                .and_then(|kind| self.type_view(document, &kind, cx));
            let subscriptions = vec![
                cx.subscribe_in(&editor, window, move |this, editor, event, window, cx| {
                    match event {
                        EditorEvent::Saved { title_changed } => {
                            let text = editor.read(cx).body().read(cx).value();
                            if scratch {
                                let title = editor.read(cx).title_input().read(cx).value();
                                let title_str = title.trim().to_owned();
                                let now = super::text::now_millis();
                                if let Some(note) = this.editing.scratch.get_mut(resource) {
                                    note.title = title_str.clone();
                                    note.body = text.to_string();
                                    note.updated_at_ms = now;
                                } else {
                                    let mut note = super::scratch::ScratchNote::new(resource, now);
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
                            this.refresh_others(editor, &text, *title_changed, window, cx);
                            this.comments_saved(document, text, cx);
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
            super::suggestions::Suggestions::install_with_plugins(
                vec![
                    super::doclinks::link_trigger(move |query, cx| {
                        this.upgrade()
                            .map(|this| this.read(cx).link_suggestions(workspace, resource, query))
                            .unwrap_or_default()
                    }),
                    super::features::slash_trigger(move |cx| {
                        this_slash
                            .upgrade()
                            .is_some_and(|this| this.read(cx).features.slash_commands)
                    }),
                ],
                self.plugin_host(),
                Some(super::plugins::document_id(workspace, resource)),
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
    fn prepare_mode(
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
            let rendered = cx.new(|cx| {
                let mut view = RenderedEditor::new(backend, editor.clone(), window, cx);
                view.set_display_mode(display_mode, cx);
                view
            });
            let input = rendered.read(cx).input().clone();
            let subscription = cx.observe(&input, |this, _, cx| this.selection_moved(cx));
            let links = super::doclinks::watch(&input, window, cx);
            let scrolled = cx.subscribe(
                &rendered,
                move |this, _, _: &super::rendered::Scrolled, cx| {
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
        let (text, selection) = {
            let body = open.editor.read(cx).body().read(cx);
            let range = body.selected_range();
            (body.value(), (range.start, range.end))
        };
        if let Some((_, _, plugin_preview)) = open.plugin_preview.clone()
            && !open.use_builtin_preview
        {
            plugin_preview.update(cx, |view, cx| view.send_text(&text, selection, cx));
        }
        // Keep read-only preview panes of the same document (e.g. split view)
        // in sync as the user types in the source pane.
        let peers: Vec<_> = self
            .editing
            .open
            .iter()
            .filter(|(other, _)| *other != &key && other.1 == key.1 && other.2 == key.2)
            .filter_map(|(_, open)| open.rendered.clone())
            .collect();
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
        let offered = super::plugins::previews(&super::plugins::enabled(host.as_ref()));
        let keys: Vec<TabKey> = self.editing.open.keys().copied().collect();
        let mut created = Vec::new();
        for key in keys {
            if super::scratch::is_scratch_workspace(key.1) {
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
                        let doc_id = super::plugins::document_id(key.1, key.2);
                        let elem = format!("plugin-preview-{}-{}", preview.plugin, preview.id);
                        let view = cx.new(|cx| {
                            super::plugins::view::PluginView::open(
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

    fn is_open_elsewhere(&self, document: Document, except: Option<TabKey>) -> bool {
        self.editing
            .open
            .keys()
            .any(|key| (key.1, key.2) == document && Some(*key) != except)
    }

    /// Gives the focused pane a view that follows it on its right, unless it
    /// has one, as a split view does.
    fn ensure_view_pane(&mut self) {
        let leader = self.editing.layout.focused;
        if self.editing.layout.follower_of(leader).is_some() {
            return;
        }
        let view = self
            .editing
            .layout
            .split_with(leader, super::layout::Side::Right, Tab::blank());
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

    /// Whether a document is of a plugin's type, which shows in its
    /// plugin's view, so far as the documents listed say.
    pub(crate) fn is_typed(&self, document: Document) -> bool {
        self.kind_of_tab(document)
            .is_some_and(|kind| super::plugins::parse_kind(&kind).is_some())
    }

    /// Shows in each view of a split view the document of the pane it
    /// follows, as the view; a view whose pane is gone stops following,
    /// and one beside a document of a plugin's type, which has no view of
    /// its own to show beside it, closes.
    fn sync_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
    fn plain_scrolled(&mut self, key: TabKey, cx: &mut Context<Self>) {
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
    fn view_scrolled(&mut self, key: TabKey, cx: &mut Context<Self>) {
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
    fn share_text(&mut self, from: TabKey, cx: &mut Context<Self>) {
        let Some(text) = self
            .editing
            .open
            .get(&from)
            .map(|open| open.editor.read(cx).body().read(cx).value())
        else {
            return;
        };
        let views: Vec<Entity<RenderedEditor<B>>> = self
            .editing
            .open
            .iter()
            .filter(|(key, _)| (key.1, key.2) == (from.1, from.2) && **key != from)
            .filter_map(|(_, open)| open.rendered.clone())
            .collect();
        for view in views {
            let next = text.to_string();
            view.update(cx, |rendered, cx| rendered.preview_text(next, cx));
        }
    }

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
                && !super::scratch::is_scratch_workspace(workspace)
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
            let shown = |pane: Option<&super::layout::Pane>, index: usize| {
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
            let scratch = super::scratch::is_scratch_workspace(workspace);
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
    fn forget_hidden_tabs(&mut self, cx: &mut Context<Self>) {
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
            if !super::scratch::is_scratch_workspace(document.0)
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

    /// Switches the focused tab between reading and editing.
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
        super::backend::settle(self, cx, reply, |_, _, _| {});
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

    fn cycle_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.save_editor(cx);
        self.editing.layout.cycle_tab(forward);
        let pane = self.editing.layout.focused_pane();
        let (id, index) = (pane.id, pane.active);
        self.activate_tab(id, index, window, cx);
    }

    fn cycle_pane(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.save_editor(cx);
        self.editing.layout.cycle_pane(forward);
        self.focus_active(window, cx);
        self.sync_editor(window, cx);
        self.layout_changed(cx);
    }

    #[cfg(test)]
    pub fn close_active_tab_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_active_tab(window, cx);
    }

    fn close_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    /// The title of a tab: its document's current title, the one it was
    /// opened with until that is known, or New tab.
    pub(crate) fn tab_title(&self, tab: &Tab) -> String {
        if let Some(view) = &tab.plugin_view {
            return self.own_view_title(view);
        }
        let Some(page) = &tab.page else {
            return tr("tabs.new_tab").to_string();
        };
        if super::scratch::is_scratch_workspace(page.workspace) {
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

fn is_modifier(key: &str) -> bool {
    matches!(
        key,
        "shift"
            | "control"
            | "ctrl"
            | "alt"
            | "option"
            | "cmd"
            | "platform"
            | "super"
            | "fn"
            | "capslock"
    )
}

/// The open editors of a workbench, for tests.
#[cfg(test)]
impl<B: Hooks> Editing<B> {
    pub fn open_count(&self) -> usize {
        self.open.len()
    }
}

/// An entry of the command palette.
enum Entry<B: Hooks> {
    Command(Command),
    Plugin(super::plugins::ui::PluginAction),
    Client(ClientRun<B>),
}

/// What a client's command does.
type ClientRun<B> = Rc<dyn Fn(&mut Workbench<B>, &mut Window, &mut Context<Workbench<B>>)>;

/// A command palette entry with its active-language title, translations in
/// other interface languages for cross-language search, and its action.
struct PaletteEntry<B: Hooks> {
    title: SharedString,
    aliases: Vec<SharedString>,
    entry: Entry<B>,
}

/// A matched palette entry: score, matched title byte positions, optional
/// matched other-language alias + byte positions, original order, and entry.
type Scored<'a, B> = (
    i32,
    Vec<usize>,
    Option<(SharedString, Vec<usize>)>,
    usize,
    &'a PaletteEntry<B>,
);

impl<B: Hooks> Clone for Entry<B> {
    fn clone(&self) -> Self {
        match self {
            Self::Command(command) => Self::Command(*command),
            Self::Plugin(action) => Self::Plugin(action.clone()),
            Self::Client(run) => Self::Client(run.clone()),
        }
    }
}

/// What a picker does with the item chosen.
pub(crate) type Chooser<T> = Rc<dyn Fn(&mut T, ItemId, &mut Window, &mut Context<T>)>;

/// The base text size, which rem-based sizes of text and controls follow,
/// and how far the zoom commands change it.
const ZOOM_DEFAULT: f32 = 16.;
const ZOOM_MIN: f32 = 12.;
const ZOOM_MAX: f32 = 32.;
const ZOOM_STEP: f32 = 2.;
/// The device setting that keeps the zoom.
pub const ZOOM_SETTING: &str = "zoom";

pub(crate) fn reset_zoom(cx: &mut App) {
    apply_zoom(ZOOM_DEFAULT, cx);
}

/// Sets the base text size of every window.
pub fn apply_zoom(size: f32, cx: &mut App) {
    let size = size.clamp(ZOOM_MIN, ZOOM_MAX);
    if f32::from(cx.theme().font_size) != size {
        gpui_kit::component::Theme::global_mut(cx).font_size = px(size);
    }
}

/// How much a pane grows or shrinks by a command.
const PANE_STEP: f32 = 80.;

/// The key of a split: its first pane, or its depth for a nested split, and
/// its depth.
fn split_key(first: u32, depth: usize) -> u64 {
    u64::from(first) << 8 | depth as u64
}

/// The innermost split that holds `pane`, as its key and the index of the
/// child that holds the pane.
fn split_of(node: &Node, pane: PaneId, depth: usize) -> Option<(u64, usize)> {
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

/// How far plain Markdown is scrolled through its text, from 0 to 1; `None`
/// before it is laid out or when it fits without scrolling.
fn plain_fraction(body: &gpui_kit::component::input::EditorState) -> Option<f32> {
    let view = body.input_bounds().size.height;
    let range = body.content_height_f64() - f64::from(f32::from(view));
    super::preview::scroll_fraction(px(-body.scroll_y_f64() as f32), px(range as f32))
}
