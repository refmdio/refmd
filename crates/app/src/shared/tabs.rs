//! The documents open in the workbench: tabs in panes that split the window,
//! each tab showing its document as Markdown source, rendered editing, or a
//! preview; the commands that act on them, the command palette, the
//! keyboard shortcuts, and the carets of others.

use crate::shared::theme_parts::dialog_part;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::command::{Command as Palette, CommandItem, CommandState};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::label::Label;
use gpui_kit::component::resizable::{ResizableState, h_resizable, resizable_panel, v_resizable};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::backend::settle_in;
use super::commands::{self, Command, Keymap};
use super::editor::{DocumentEditor, EditorEvent};
use super::layout::{self, Axis, Layout, Mode, Node, OpenMode, PaneId, Tab};
use super::model::{ItemId, PresenceUpdate};
use super::presence::{self, HEARTBEAT_SECONDS, Peers};
use super::rendered::RenderedEditor;
use super::shortcuts::ShortcutsView;
use super::text::display_title;
use super::theme_parts::{Themed as _, chain};
use super::workbench::{Hooks, Place, Workbench};
use crate::i18n::tr;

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
    /// The client's preview, when it has one.
    pub preview: Option<AnyView>,
    /// A plugin's preview for a matching Markdown document (section 6.12).
    pub plugin_preview: Option<(String, String, Entity<super::plugins::view::PluginView>)>,
    /// Whether the user switched back to the client's own preview.
    pub use_builtin_preview: bool,
    _subscriptions: Vec<Subscription>,
}

/// The state of tabs, panes, commands, and presence in a workbench.
pub struct Editing<B: Hooks> {
    pub layout: Layout,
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
        let reply = self.backend.setting(layout::OPEN_MODE_SETTING);
        settle_in(self, window, cx, reply, |this, result, _, _| {
            if let Ok(Some(tag)) = result
                && let Some(mode) = OpenMode::from_tag(&tag)
            {
                this.editing.open_mode = mode;
            }
        });
        let reply = self.backend.setting(commands::SETTING);
        settle_in(self, window, cx, reply, |this, result, _, cx| {
            if let Ok(Some(text)) = result
                && let Some(keymap) = Keymap::from_json(&text)
            {
                this.editing.keymap = keymap;
                cx.notify();
            }
        });
        let reply = self.backend.setting(layout::SETTING);
        settle_in(self, window, cx, reply, |this, result, window, cx| {
            if let Ok(Some(text)) = result
                && let Some(stored) = Layout::from_json(&text)
                // Nothing was opened before it arrived.
                && this
                    .editing
                    .layout
                    .tabs()
                    .iter()
                    .all(|(_, _, tab)| tab.is_blank())
            {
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
            this.editing.layout_loaded = true;
            cx.notify();
        });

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
    pub fn layout(&self) -> &Layout {
        &self.editing.layout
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
        tab.mode = open_mode.mode();
        if std::mem::take(&mut self.editing.new_tab) {
            self.editing.layout.open(tab);
        } else {
            self.editing.layout.navigate(tab);
        }
        if !open_already {
            let pane = self.editing.layout.focused_pane();
            let (id, index) = (pane.id, pane.active);
            self.editing.layout.set_mode(id, index, open_mode.mode());
            if open_mode == OpenMode::Split {
                self.ensure_view_pane();
            }
        }
        self.forget_hidden_tabs(cx);
        self.nvim_config_editor = None;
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
            let editable = self.can_edit_in(key.1);
            let Some(open) = self.editing.open.get(&key) else {
                continue;
            };
            let (editor, rendered) = (open.editor.clone(), open.rendered.clone());
            editor.update(cx, |editor, cx| editor.set_editable(editable, cx));
            if let Some(rendered) = rendered {
                rendered.update(cx, |_, cx| cx.notify());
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
        let document = (workspace, resource);
        let key = (pane, workspace, resource);
        if !self.editing.open.contains_key(&key) {
            if !self.is_open_elsewhere(document, None) {
                self.backend.open_presence(workspace, resource);
            }
            let backend = self.backend.clone();
            let title = page.title.clone();
            let editable = self.can_edit_in(workspace);
            // Plugins' commands for its menu, as they are when it opens.
            let workbench = cx.entity().downgrade();
            let commands: super::editor::MenuCommands = Rc::new(move |cx: &App| {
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
            let nvim_runtime = self.nvim_runtime.clone();
            let editor = cx.new(|cx| {
                let mut editor =
                    DocumentEditor::new(backend, workspace, resource, &title, window, cx);
                editor.set_editable(editable, cx);
                editor.set_menu_commands(commands);
                if let Some(rt) = nvim_runtime {
                    editor.set_nvim(Some(rt), window, cx);
                }
                editor
            });
            let body = editor.read(cx).body().clone();
            let kind = self
                .kind_of_tab(document)
                .filter(|kind| super::plugins::parse_kind(kind).is_some());
            let view = kind
                .clone()
                .and_then(|kind| self.type_view(document, &kind, cx));
            let subscriptions = vec![
                cx.subscribe_in(&editor, window, move |this, editor, event, window, cx| {
                    match event {
                        EditorEvent::Saved { title_changed } => {
                            let text = editor.read(cx).body().read(cx).value();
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
                        EditorEvent::NvimStateChanged => {
                            cx.notify();
                        }
                    }
                }),
                // The caret moves without an event; the text shows in the
                // document's views in other panes as it is typed.
                cx.observe(&body, move |this, _, cx| {
                    this.selection_moved(cx);
                    this.share_text(key, cx);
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
            super::suggestions::Suggestions::install_with_plugins(
                vec![super::doclinks::link_trigger(move |query, cx| {
                    this.upgrade()
                        .map(|this| this.read(cx).link_suggestions(workspace, resource, query))
                        .unwrap_or_default()
                })],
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
                    preview: None,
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
        match mode {
            Mode::Source => {}
            Mode::Rendered | Mode::Preview => {
                let read_only = mode == Mode::Preview;
                if let Some(rendered) = open.rendered.clone() {
                    rendered.update(cx, |r, cx| r.set_read_only(read_only, cx));
                } else {
                    let backend = self.backend.clone();
                    let rendered = cx.new(|cx| {
                        let mut view = RenderedEditor::new(backend, editor.clone(), window, cx);
                        view.set_read_only(read_only, cx);
                        view
                    });
                    let input = rendered.read(cx).input().clone();
                    let subscription = cx.observe(&input, |this, _, cx| this.selection_moved(cx));
                    let links = super::doclinks::watch(&input, window, cx);
                    if let Some(open) = self.editing.open.get_mut(&key) {
                        open.rendered = Some(rendered);
                        open._subscriptions.push(subscription);
                        open._subscriptions.push(links);
                    }
                    self.show_carets((key.1, key.2), cx);
                }
                if mode == Mode::Preview {
                    let text: SharedString = editor.read(cx).body().read(cx).value();
                    let existing_preview = self
                        .editing
                        .open
                        .get(&key)
                        .and_then(|open| open.preview.clone());
                    match existing_preview {
                        Some(view) => B::update_markdown_view(&view, text, cx),
                        None => {
                            let view = B::markdown_view(&self.backend, text, key.1, window, cx);
                            let scrolled = view
                                .clone()
                                .and_then(|view| view.downcast::<super::preview::Preview>().ok())
                                .map(|preview| {
                                    cx.subscribe(
                                        &preview,
                                        move |this, _, _: &super::preview::Scrolled, cx| {
                                            this.view_scrolled(key, cx)
                                        },
                                    )
                                });
                            if let Some(open) = self.editing.open.get_mut(&key) {
                                open.preview = view;
                                open._subscriptions.extend(scrolled);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Shows the tab's current text in its preview, if it has one.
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
        if let Some(view) = open.preview.clone() {
            B::update_markdown_view(&view, text, cx);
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
            if let Some(open) = self.editing.open.get_mut(&key) {
                open.plugin_preview = Some((plugin, id, view));
            }
            if opens
                && let Some(pane) = self.editing.layout.pane_mut(key.0)
                && let Some(tab) = pane
                    .tabs
                    .iter_mut()
                    .find(|tab| tab.document() == Some((key.1, key.2)))
                && tab.mode == Mode::Rendered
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

    /// The view of a split view, and its preview, that follows the pane of
    /// `key` and shows the same document.
    fn view_of(&self, key: TabKey) -> Option<(PaneId, Entity<super::preview::Preview>)> {
        let view = self.editing.layout.follower_of(key.0)?;
        let shown = self.editing.layout.pane(view)?.active_tab()?;
        if shown.mode != Mode::Preview || shown.document() != Some((key.1, key.2)) {
            return None;
        }
        let preview = self
            .editing
            .open
            .get(&(view, key.1, key.2))?
            .preview
            .clone()?;
        Some((view, preview.downcast::<super::preview::Preview>().ok()?))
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
        let Some(body) = self
            .editing
            .open
            .get(&key)
            .map(|open| open.editor.read(cx).body().clone())
        else {
            return;
        };
        let Some(fraction) = plain_fraction(body.read(cx)) else {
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
        let Some(body) = self
            .editing
            .open
            .get(&leading)
            .map(|open| open.editor.read(cx).body().clone())
        else {
            return;
        };
        self.editing.scrolled.insert(leader, fraction);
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
        let views: Vec<AnyView> = self
            .editing
            .open
            .iter()
            .filter(|(key, _)| (key.1, key.2) == (from.1, from.2) && **key != from)
            .filter_map(|(_, open)| open.preview.clone())
            .collect();
        for view in views {
            B::update_markdown_view(&view, text.clone(), cx);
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
                && self.workspace != Some(workspace)
            {
                self.workspace = Some(workspace);
                self.refresh_lists(cx);
            }
            if changed {
                B::document_opened(self, window, cx);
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
            if let Some(open) = self.editing.open.remove(&(pane, workspace, resource)) {
                open.editor.update(cx, |editor, cx| editor.save_now(cx));
            }
            if !self.is_open_elsewhere((workspace, resource), None) {
                self.backend.close_presence(workspace, resource);
                self.editing.peers.forget((workspace, resource));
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
            if !self.is_open_elsewhere(document, None) {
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
        self.nvim_config_editor = None;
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
            (Mode::Rendered, Some(rendered)) => {
                let rendered = rendered.clone();
                let nvim_non_insert = self.nvim_enabled && !open.editor.read(cx).nvim_is_insert();
                if nvim_non_insert {
                    window.focus(&rendered.focus_handle(cx), cx);
                } else {
                    match rendered.read(cx).active_range() {
                        Some(_) => {
                            let input = rendered.read(cx).input().clone();
                            input.update(cx, |input, cx| input.focus(window, cx));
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
            self.close_tab(id, index, window, cx);
        }
    }

    /// Runs a command.
    pub fn run_command(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if command.needs_document() && self.editing.layout.active_tab().is_none() {
            return;
        }
        match command {
            Command::ShowCommands => self.show_palette(window, cx),
            Command::KeyboardShortcuts => self.show_shortcuts(window, cx),
            Command::GoToDocument => self.go_to_document(window, cx),
            Command::SwitchWorkspace => self.switch_workspace(window, cx),
            Command::NewDocument => self.new_document(window, cx),
            Command::NewFolder => self.new_folder(window, cx),
            Command::NewWorkspace => self.new_workspace(window, cx),
            Command::LinkToDocument => self.link_to_document(0, window, cx),
            Command::SearchDocuments => self.focus_search(window, cx),
            Command::GoBack => self.go_back(window, cx),
            Command::GoForward => self.go_forward(window, cx),
            Command::NewTab => self.new_tab(window, cx),
            Command::ToggleLeftSidebar => self.toggle_left_sidebar(cx),
            Command::ToggleRightSidebar => self.toggle_right_sidebar(cx),
            Command::EditSource => self.set_mode(Mode::Source, window, cx),
            Command::EditRendered => match self.mode() {
                Some(Mode::Rendered) => self.set_mode(Mode::Source, window, cx),
                _ => self.set_mode(Mode::Rendered, window, cx),
            },
            Command::ShowPreview => self.set_mode(Mode::Preview, window, cx),
            Command::TogglePreview => self.toggle_preview_mode(window, cx),
            Command::ToggleNvimMode => self.toggle_nvim_mode(window, cx),
            Command::SplitView => self.split_view(window, cx),
            Command::AddComment => self.add_comment(window, cx),
            Command::ToggleComments => self.toggle_comments(window, cx),
            Command::SplitRight => self.split(Axis::Row, window, cx),
            Command::SplitDown => self.split(Axis::Column, window, cx),
            Command::CloseTab => self.close_active_tab(window, cx),
            Command::NextTab => self.cycle_tab(true, window, cx),
            Command::PreviousTab => self.cycle_tab(false, window, cx),
            Command::FocusNextPane => self.cycle_pane(true, window, cx),
            Command::FocusPreviousPane => self.cycle_pane(false, window, cx),
            Command::MoveTabToNextPane => self.move_tab_to_next_pane(window, cx),
            Command::ClosePane => self.close_pane(window, cx),
            Command::ZoomIn => self.zoom(Some(ZOOM_STEP), cx),
            Command::ZoomOut => self.zoom(Some(-ZOOM_STEP), cx),
            Command::ResetZoom => self.zoom(None, cx),
            Command::UseDefaultTheme => {
                crate::shared::appearance::Appearance::use_default_theme(Some(window), cx)
            }
            Command::GrowPane => self.resize_focused_pane(PANE_STEP, window, cx),
            Command::ShrinkPane => self.resize_focused_pane(-PANE_STEP, window, cx),
        }
    }

    /// Handles a keystroke before key bindings do; returns whether it was
    /// handled.
    fn intercept(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let shortcut = commands::canonical(keystroke);
        // A shortcut being recorded takes every keystroke.
        if let Some(view) = self
            .editing
            .shortcuts
            .as_ref()
            .and_then(WeakEntity::upgrade)
            && view.read(cx).is_recording()
        {
            if is_modifier(&keystroke.key) {
                return false;
            }
            view.update(cx, |view, cx| view.record(&shortcut, window, cx));
            return true;
        }
        // Shortcuts act only while focus is in the workbench, not in a
        // dialog.
        if !self.focus.contains_focused(window, cx) {
            return false;
        }
        // When Neovim mode is active and the document editor (Source or
        // Rendered) is focused, yield standard Vim Ctrl-* keys to Neovim
        // instead of triggering workbench shortcuts such as CloseTab (ctrl-w)
        // or GoToDocument (ctrl-o).
        let nvim_claims_ctrl = self.nvim_enabled
            && matches!(self.mode(), Some(Mode::Source | Mode::Rendered))
            && keystroke.modifiers.control
            && !keystroke.modifiers.shift
            && !keystroke.modifiers.alt
            && !keystroke.modifiers.platform
            && matches!(
                keystroke.key.as_str(),
                "w" | "o"
                    | "n"
                    | "p"
                    | "r"
                    | "u"
                    | "d"
                    | "f"
                    | "b"
                    | "e"
                    | "y"
                    | "v"
                    | "a"
                    | "x"
                    | "c"
                    | "h"
                    | "t"
                    | "["
            )
            && self.active_tab().is_some_and(|open| match self.mode() {
                Some(Mode::Source) => open.editor.read(cx).is_body_focused(window, cx),
                Some(Mode::Rendered) => open
                    .rendered
                    .as_ref()
                    .is_some_and(|r| r.read(cx).is_focused(window, cx)),
                _ => false,
            });
        if !nvim_claims_ctrl
            && let Some(command) = self.editing.keymap.command_for(&shortcut)
        {
            self.run_command(command, window, cx);
            return true;
        }
        let plain = keystroke.modifiers == Modifiers::default();
        // Escape leaves the document's text, where Tab indents, for the
        // controls before it (WCAG 2.1.2); first it closes suggestions.
        // When Neovim mode is active, Escape belongs to Neovim.
        if plain
            && !self.nvim_enabled
            && keystroke.key == "escape"
            && let Some(open) = self.active_tab()
            && self.mode() == Some(Mode::Source)
        {
            let body = open.editor.read(cx).body().clone();
            let busy = {
                let body = body.read(cx);
                body.is_composing() || body.completion_menu_state().open
            };
            if body.focus_handle(cx).is_focused(window) && !busy {
                window.focus_prev(cx);
                return true;
            }
        }
        let rendered = self
            .active_tab()
            .and_then(|open| open.rendered.clone())
            .filter(|_| self.mode() == Some(Mode::Rendered));
        // Cross-line selection handling in Rendered mode (when Neovim is off).
        if let Some(rendered) = &rendered
            && !self.nvim_enabled
            && rendered.read(cx).is_focused(window, cx)
        {
            let shift_only = keystroke.modifiers.shift
                && !keystroke.modifiers.control
                && !keystroke.modifiers.alt
                && !keystroke.modifiers.platform;
            let secondary = keystroke.modifiers.secondary(cx)
                && !keystroke.modifiers.alt
                && !keystroke.modifiers.shift;
            if secondary && keystroke.key == "a" {
                return rendered.update(cx, |r, cx| r.select_all(window, cx));
            }
            if shift_only {
                match keystroke.key.as_str() {
                    "up" | "down" => {
                        let up = keystroke.key == "up";
                        if rendered.update(cx, |r, cx| r.extend_selection_vertical(up, window, cx))
                        {
                            return true;
                        }
                    }
                    "left" | "right" => {
                        let left = keystroke.key == "left";
                        if rendered
                            .update(cx, |r, cx| r.extend_selection_horizontal(left, window, cx))
                        {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
            if rendered.read(cx).has_doc_selection() {
                if secondary {
                    match keystroke.key.as_str() {
                        "c" => return rendered.update(cx, |r, cx| r.copy_doc_selection(cx)),
                        "x" => {
                            return rendered.update(cx, |r, cx| {
                                r.replace_doc_selection("", true, window, cx)
                            });
                        }
                        _ => {}
                    }
                }
                match (plain, keystroke.key.as_str()) {
                    (true, "backspace" | "delete") => {
                        return rendered.update(cx, |r, cx| {
                            r.replace_doc_selection("", false, window, cx)
                        });
                    }
                    (true, "up" | "left") => {
                        return rendered.update(cx, |r, cx| {
                            r.collapse_doc_selection(true, window, cx)
                        });
                    }
                    (true, "down" | "right") => {
                        return rendered.update(cx, |r, cx| {
                            r.collapse_doc_selection(false, window, cx)
                        });
                    }
                    (true, "escape") => {
                        rendered.update(cx, |r, cx| r.stop_editing(window, cx));
                        return true;
                    }
                    (true, "enter") => {
                        return rendered.update(cx, |r, cx| {
                            r.replace_doc_selection("\n", false, window, cx)
                        });
                    }
                    _ => {
                        if !keystroke.modifiers.control
                            && !keystroke.modifiers.alt
                            && !keystroke.modifiers.platform
                            && let Some(ch) = keystroke.key_char.as_deref()
                            && !ch.is_empty()
                            && !ch.chars().all(char::is_control)
                        {
                            return rendered.update(cx, |r, cx| {
                                r.replace_doc_selection(ch, false, window, cx)
                            });
                        }
                    }
                }
            }
        }
        // Enter starts editing a document drawn rendered (when Neovim is off).
        if let Some(rendered) = &rendered
            && !self.nvim_enabled
            && plain
            && keystroke.key == "enter"
            && rendered.focus_handle(cx).is_focused(window)
        {
            rendered.update(cx, |rendered, cx| rendered.resume(window, cx));
            return true;
        }
        if let Some(rendered) = rendered
            && rendered
                .read(cx)
                .input()
                .focus_handle(cx)
                .is_focused(window)
        {
            let secondary = keystroke.modifiers.secondary(cx) && !keystroke.modifiers.alt;
            if secondary && !nvim_claims_ctrl {
                let marker = match (keystroke.modifiers.shift, keystroke.key.as_str()) {
                    (false, "b") => Some("**"),
                    (false, "i") => Some("*"),
                    (false, "`") => Some("`"),
                    (true, "x") => Some("~~"),
                    _ => None,
                };
                if let Some(marker) = marker {
                    return rendered.update(cx, |rendered, cx| {
                        rendered.toggle_format(marker, window, cx)
                    });
                }
            }
            if !self.nvim_enabled {
                match (plain, keystroke.key.as_str()) {
                    (true, "up" | "down") => {
                        let up = keystroke.key == "up";
                        return rendered.update(cx, |rendered, cx| rendered.navigate(up, window, cx));
                    }
                    (true, "left" | "right") => {
                        let left = keystroke.key == "left";
                        return rendered.update(cx, |rendered, cx| {
                            rendered.navigate_horizontal(left, window, cx)
                        });
                    }
                    (true, "backspace") => {
                        return rendered.update(cx, |rendered, cx| {
                            rendered.merge_backward(window, cx)
                        });
                    }
                    (true, "delete") => {
                        return rendered.update(cx, |rendered, cx| {
                            rendered.merge_forward(window, cx)
                        });
                    }
                    (true, "escape") => {
                        rendered.update(cx, |rendered, cx| rendered.stop_editing(window, cx));
                        return true;
                    }
                    _ => {}
                }
            }
        }
        false
    }

    /// Changes the keymap and stores it.
    pub(crate) fn set_keymap(&mut self, keymap: Keymap, cx: &mut Context<Self>) {
        self.editing.keymap = keymap;
        let reply = self
            .backend
            .set_setting(commands::SETTING, self.editing.keymap.to_json());
        super::backend::settle(self, cx, reply, |_, _, _| {});
        cx.notify();
    }

    /// The commands that can run now, in the palette's order.
    fn available_commands(&self) -> Vec<Command> {
        let open = self.editing.layout.active_tab().is_some();
        Command::ALL
            .into_iter()
            .filter(|command| *command != Command::ShowCommands)
            .filter(|command| open || !command.needs_document())
            .collect()
    }

    /// Opens the command palette.
    pub fn show_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previous = window.focused(cx);
        let state = cx.new(|cx| CommandState::new(window, cx));
        state.update(cx, |state, cx| state.focus(window, cx));
        let this = cx.entity().downgrade();
        // The workbench's commands, then those of plugins (docs/plugins.md,
        // section 5), matched by their titles in the interface's language.
        let entries: Vec<(SharedString, Entry<B>)> = self
            .available_commands()
            .into_iter()
            .map(|command| (SharedString::from(command.title()), Entry::Command(command)))
            .chain(
                B::palette_commands(self, cx)
                    .into_iter()
                    .map(|(title, run)| (title, Entry::Client(run))),
            )
            .chain(
                self.plugin_actions(cx)
                    .into_iter()
                    .map(|action| (SharedString::from(action.title()), Entry::Plugin(action))),
            )
            .collect();
        window.open_dialog(
            cx,
            dialog_part(move |dialog, _, cx| {
                let query = state.read(cx).query(cx).to_string();
                let mut scored: Vec<Scored<'_, B>> = entries
                    .iter()
                    .enumerate()
                    .filter_map(|(order, entry)| {
                        commands::fuzzy_match(&query, &entry.0)
                            .map(|(score, _)| (score, order, entry))
                    })
                    .collect();
                scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                let found: Vec<(SharedString, Entry<B>)> = scored
                    .into_iter()
                    .map(|(_, _, entry)| entry.clone())
                    .collect();
                let keymap = this
                    .upgrade()
                    .map(|this| this.read(cx).editing.keymap.clone())
                    .unwrap_or_default();
                let items = found.iter().map(|(title, entry)| {
                    let title = title.clone();
                    let keystroke = match entry {
                        Entry::Command(command) => keymap
                            .shortcut(*command)
                            .and_then(|shortcut| commands::keystroke(&shortcut)),
                        Entry::Plugin(_) | Entry::Client(_) => None,
                    };
                    CommandItem::new().label(title.clone()).child(move |_, _| {
                        h_flex()
                            .w_full()
                            .justify_between()
                            .gap_4()
                            .child(Label::new(title.clone()))
                            .when_some(keystroke.clone(), |row, keystroke| {
                                row.child(Kbd::new(keystroke))
                            })
                    })
                });
                let confirm_this = this.clone();
                let cancel_this = this.clone();
                let (previous, cancel_previous) = (previous.clone(), previous.clone());
                let confirmed = found.clone();
                dialog
                    .title(tr("tabs.commands"))
                    .w(cx.theme().font_size * super::panes::READABLE)
                    .margin_top(px(135.))
                    .close_button(false)
                    .themed(&chain(&["window", "dialog"]), cx)
                    .child(
                        Palette::new(&state)
                            .themed(&chain(&["window", "dialog", "command-palette"]), cx)
                            .placeholder(tr("tabs.type_command"))
                            .filterable(false)
                            .items(items)
                            .on_query(|_, window, _| window.refresh())
                            .on_confirm(move |path, window, cx| {
                                let Some((_, entry)) = confirmed.get(path.row).cloned() else {
                                    return;
                                };
                                window.close_dialog(cx);
                                confirm_this
                                    .update(cx, |this, cx| {
                                        this.return_focus(previous.clone(), window, cx);
                                        match entry {
                                            Entry::Command(command) => {
                                                this.run_command(command, window, cx)
                                            }
                                            Entry::Plugin(action) => {
                                                this.run_plugin_action(action, window, cx)
                                            }
                                            Entry::Client(run) => run(this, window, cx),
                                        }
                                    })
                                    .ok();
                            })
                            .on_cancel(move |window, cx| {
                                window.close_dialog(cx);
                                cancel_this
                                    .update(cx, |this, cx| {
                                        this.return_focus(cancel_previous.clone(), window, cx)
                                    })
                                    .ok();
                            }),
                    )
            }),
        );
    }

    /// Opens a list to choose from by typing: the workspaces, or the
    /// documents and folders of the selected workspace. The sidebar's tree
    /// takes only the pointer, so this is how the keyboard reaches it.
    pub(crate) fn show_picker(
        &mut self,
        title: SharedString,
        placeholder: SharedString,
        entries: Vec<(SharedString, SharedString, ItemId)>,
        choose: Chooser<Self>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = window.focused(cx);
        let state = cx.new(|cx| CommandState::new(window, cx));
        state.update(cx, |state, cx| state.focus(window, cx));
        let this = cx.entity().downgrade();
        window.open_dialog(
            cx,
            dialog_part(move |dialog, _, cx| {
                let query = state.read(cx).query(cx).to_string();
                let mut found: Vec<(i32, usize, &(SharedString, SharedString, ItemId))> = entries
                    .iter()
                    .enumerate()
                    .filter_map(|(order, entry)| {
                        commands::fuzzy_match(&query, &entry.0)
                            .map(|(score, _)| (score, order, entry))
                    })
                    .collect();
                found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                let chosen: Vec<ItemId> = found.iter().map(|(_, _, entry)| entry.2).collect();
                let items = found.iter().map(|(_, _, (name, detail, _))| {
                    let (name, detail) = (name.clone(), detail.clone());
                    CommandItem::new().label(name.clone()).child(move |_, cx| {
                        h_flex()
                            .w_full()
                            .justify_between()
                            .gap_4()
                            .child(Label::new(name.clone()))
                            .child(
                                Label::new(detail.clone())
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground),
                            )
                    })
                });
                let (choose, this, cancel_this) = (choose.clone(), this.clone(), this.clone());
                let (previous, cancel_previous) = (previous.clone(), previous.clone());
                dialog
                    .title(title.clone())
                    .w(cx.theme().font_size * super::panes::READABLE)
                    .margin_top(px(135.))
                    .close_button(false)
                    .child(
                        Palette::new(&state)
                            .placeholder(placeholder.clone())
                            .filterable(false)
                            .items(items)
                            .on_query(|_, window, _| window.refresh())
                            .on_confirm(move |path, window, cx| {
                                let Some(item) = chosen.get(path.row).copied() else {
                                    return;
                                };
                                window.close_dialog(cx);
                                let choose = choose.clone();
                                this.update(cx, |this, cx| {
                                    this.return_focus(previous.clone(), window, cx);
                                    choose(this, item, window, cx)
                                })
                                .ok();
                            })
                            .on_cancel(move |window, cx| {
                                window.close_dialog(cx);
                                cancel_this
                                    .update(cx, |this, cx| {
                                        this.return_focus(cancel_previous.clone(), window, cx)
                                    })
                                    .ok();
                            }),
                    )
            }),
        );
    }

    /// Makes text and controls larger or smaller by `step` pixels of the
    /// base text size, or back to 16 pixels, up to twice that size (WCAG
    /// 1.4.4), and keeps the choice on this device.
    pub fn zoom(&mut self, step: Option<f32>, cx: &mut Context<Self>) {
        let size = match step {
            Some(step) => (f32::from(cx.theme().font_size) + step).clamp(ZOOM_MIN, ZOOM_MAX),
            None => ZOOM_DEFAULT,
        };
        apply_zoom(size, cx);
        let reply = self.backend.set_setting(ZOOM_SETTING, size.to_string());
        cx.spawn(async move |_, _| {
            let _ = reply.await;
        })
        .detach();
        cx.refresh_windows();
    }

    /// Makes the focused pane larger or smaller by `step`, along the split
    /// that holds it, as dragging its divider does (WCAG 2.1.1).
    fn resize_focused_pane(&mut self, step: f32, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.editing.layout.focused;
        let Some((key, index)) = split_of(&self.editing.layout.root, focused, 0) else {
            return;
        };
        let Some(state) = self.editing.splits.borrow().get(&key).cloned() else {
            return;
        };
        state.update(cx, |state, cx| {
            if let Some(size) = state.sizes().get(index).copied() {
                state.resize_panel(index, (size + px(step)).max(px(120.)), window, cx);
            }
        });
        cx.notify();
    }

    /// Gives focus back to what had it before a dialog opened, or to the
    /// workbench, so that the keyboard goes on from there (WCAG 2.4.3).
    pub(crate) fn return_focus(
        &mut self,
        previous: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match previous {
            Some(previous) => window.focus(&previous, cx),
            None => self.land_focus(window, cx),
        }
    }

    /// Opens a document or folder of the selected workspace by typing part
    /// of its name.
    pub fn go_to_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let titles: std::collections::HashMap<ItemId, (String, Option<ItemId>)> = self
            .documents
            .iter()
            .map(|document| (document.resource, (document.title.clone(), document.parent)))
            .collect();
        let path = |mut parent: Option<ItemId>| {
            let mut parts = Vec::new();
            while let Some((title, next)) = parent.and_then(|id| titles.get(&id)) {
                parts.push(super::text::display_title(title));
                parent = *next;
                if parts.len() > 32 {
                    break;
                }
            }
            parts.reverse();
            parts.join(" / ")
        };
        let entries = self
            .documents
            .iter()
            .map(|document| {
                (
                    SharedString::from(super::text::display_title(&document.title)),
                    SharedString::from(path(document.parent)),
                    document.resource,
                )
            })
            .collect();
        self.show_picker(
            tr("command.go_to_document"),
            tr("tabs.type_document"),
            entries,
            Rc::new(|this, resource, window, cx| {
                this.open_document(resource, window, cx);
                // The text of the document it opened, ready for typing.
                if let Some(editor) = this.editor().cloned() {
                    editor.update(cx, |editor, cx| {
                        editor.body().update(cx, |body, cx| body.focus(window, cx))
                    });
                }
            }),
            window,
            cx,
        );
    }

    /// Selects a workspace by typing part of its name.
    pub fn switch_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self
            .workspaces
            .iter()
            .map(|workspace| {
                (
                    super::workbench::workspace_name(workspace),
                    SharedString::default(),
                    workspace.workspace,
                )
            })
            .collect();
        self.show_picker(
            tr("command.switch_workspace"),
            tr("tabs.type_workspace"),
            entries,
            Rc::new(|this, workspace, _, cx| this.select_workspace(workspace, cx)),
            window,
            cx,
        );
    }

    /// Opens the keyboard shortcut settings.
    pub fn show_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let keymap = self.editing.keymap.clone();
        let view = cx.new(|cx| ShortcutsView::new(this, keymap, cx));
        self.editing.shortcuts = Some(view.downgrade());
        window.open_dialog(
            cx,
            dialog_part(move |dialog, _, _| {
                dialog
                    .title(tr("command.keyboard_shortcuts"))
                    .w(px(560.))
                    .child(view.clone())
            }),
        );
    }

    /// Saves the layout after a short pause.
    pub(crate) fn layout_changed(&mut self, cx: &mut Context<Self>) {
        if !self.editing.layout_loaded {
            return;
        }
        self.editing.save_layout = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_LAYOUT_DELAY).await;
            this.update(cx, |this, cx| {
                let reply = this
                    .backend
                    .set_setting(layout::SETTING, this.editing.layout.to_json());
                super::backend::settle(this, cx, reply, |_, _, _| {});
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
        let views: Vec<Entity<super::plugins::view::PluginView>> = self
            .editing
            .open
            .iter()
            .filter(|(key, _)| documents.contains(&(key.1, key.2)))
            .filter_map(|(_, open)| open.view.clone())
            .collect();
        for view in views {
            view.update(cx, |view, cx| view.reopen(cx));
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

    /// Reads the documents of the workspaces with open tabs again.
    pub(crate) fn check_open_documents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let workspaces: std::collections::BTreeSet<ItemId> = self
            .editing
            .layout
            .tabs()
            .iter()
            .filter_map(|(_, _, tab)| tab.document().map(|(workspace, _)| workspace))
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
                self.editing.layout.tabs().iter().any(|(_, _, tab)| {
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
        });
    }

    /// Updates tab titles from a workspace's documents and closes the tabs of
    /// documents that are gone or in the trash.
    fn documents_listed(
        &mut self,
        workspace: ItemId,
        documents: &[super::model::DocumentItem],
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
                documents
                    .iter()
                    .any(|d| d.resource == key.2 && super::plugins::parse_kind(&d.kind).is_some())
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
    fn kind_of_tab(&self, document: Document) -> Option<String> {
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
    fn refresh_others(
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
        for editor in others {
            if title_changed {
                editor.update(cx, |editor, cx| editor.refresh(window, cx));
            } else {
                let text = text.to_owned();
                editor.update(cx, |editor, cx| editor.sync_saved_text(text, window, cx));
            }
        }
    }

    fn presence_arrived(&mut self, update: PresenceUpdate, cx: &mut Context<Self>) {
        let document = (update.workspace, update.resource);
        let device = update.device.clone();
        let joined = self.editing.peers.update(update);
        self.show_carets(document, cx);
        cx.notify();
        if let Some(label_id) = joined {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(presence::BADGE_DURATION).await;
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

    fn heartbeat(&mut self, cx: &mut Context<Self>) {
        if self.editing.peers.tick() {
            let documents: Vec<Document> =
                self.editing.open.keys().map(|key| (key.1, key.2)).collect();
            for document in documents {
                self.show_carets(document, cx);
            }
            cx.notify();
        }
        // Others drop carets that are not repeated.
        self.editing.sent = None;
        self.send_presence(cx);
    }

    /// Draws the carets of others in the editors of a document.
    fn show_carets(&mut self, document: Document, cx: &mut Context<Self>) {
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
    pub fn carets(&self, document: Document) -> Vec<presence::Caret> {
        self.editing.peers.of(document)
    }

    fn selection_moved(&mut self, cx: &mut Context<Self>) {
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
    fn send_presence(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.editing.layout.active_tab().cloned() else {
            return;
        };
        let Some(open) = self.active_tab() else {
            return;
        };
        let selection = match (tab.mode, &open.rendered) {
            (Mode::Rendered, Some(rendered)) => rendered.read(cx).selection(cx),
            (Mode::Preview, _) => None,
            _ => Some(open.editor.read(cx).selection(cx)),
        };
        let Some(selection) = selection else {
            return;
        };
        let Some((workspace, resource)) = tab.document() else {
            return;
        };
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

    /// The panes and their tabs.
    pub(crate) fn render_panes(&self, cx: &mut Context<Self>) -> AnyElement {
        self.render_node(&self.editing.layout.root, 0, cx)
    }

    fn render_node(&self, node: &Node, depth: usize, cx: &mut Context<Self>) -> AnyElement {
        match node {
            Node::Pane(pane) => self.render_pane(pane.id, cx),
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
                        resizable_panel().child(self.render_node(child, depth + 1, cx))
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

/// A palette entry with its title, as found for a query: score, order.
type Scored<'a, B> = (i32, usize, &'a (SharedString, Entry<B>));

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
