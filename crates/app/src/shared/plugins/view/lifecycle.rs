//! Constructors, context management, capability checks, and session lifecycle for [`super::PluginView`].

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Value, json};

use super::caches::{format_style_report, record_plugin_report, sheet, templates_of};
use super::helpers;
use super::types::{FieldState, PaneViewSpec};
use super::virtual_list::VirtualLists;
use super::{
    DEFAULT_STYLESHEET, MAX_VIEW_ACTION_LABEL_CHARS, NEXT_INSTANCE, PluginView, RENDER_WIDTH,
    localized,
};
use crate::shared::plugins::Host;
use crate::shared::plugins::markup::{self, Node};

impl PluginView {
    fn blank(
        host: Host,
        plugin: String,
        view: String,
        place: &'static str,
        document: Option<String>,
        id: SharedString,
        cx: &mut Context<Self>,
    ) -> Self {
        let templates = templates_of(&host, &plugin);
        let default_sheet = sheet(&plugin, DEFAULT_STYLESHEET);
        let installed_self = host
            .installed()
            .into_iter()
            .find(|installed| installed.id == plugin);
        let plugin_sheet = installed_self
            .as_ref()
            .and_then(|installed| installed.manifest.style.as_deref())
            .map(|text| sheet(&plugin, text));
        let plugin_display_name =
            Self::compute_plugin_display_name(installed_self.as_ref(), &plugin);
        let mut report: Vec<String> = templates
            .errors
            .iter()
            .map(|(name, error)| format!("the template {name} could not be read: {error}"))
            .collect();
        if let Some(sheet) = &plugin_sheet {
            report.extend(format_style_report(sheet.report()));
        }
        report.dedup();
        if !report.is_empty() {
            record_plugin_report(&plugin, report.iter().cloned());
        }
        let popover_focus = cx.focus_handle();
        let instance = format!(
            "{}",
            NEXT_INSTANCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        if let Some(calls) = host.client_calls() {
            calls.set_view(&instance, Some(&plugin));
        }
        let presence_depart: super::PresenceDepartHook = Rc::default();
        let attachment_audios: Arc<std::sync::Mutex<HashMap<String, Arc<[u8]>>>> = Arc::default();
        // The plugin forgets the instance once it is gone, and any active
        // `view.presence` session broadcasts an immediate departure.
        cx.on_release({
            let (host, plugin, instance) = (host.clone(), plugin.clone(), instance.clone());
            let presence_depart = presence_depart.clone();
            let attachment_audios_cleanup = attachment_audios.clone();
            move |_, cx| {
                if let Ok(mut audios) = attachment_audios_cleanup.lock() {
                    audios.clear();
                }
                if let Some(mut depart) = presence_depart.borrow_mut().take() {
                    depart();
                }
                if let Some(calls) = host.client_calls() {
                    calls.set_view(&instance, None);
                }
                drop(host.request(
                    &plugin,
                    "view.close",
                    json!({ "instance": instance }),
                    Vec::new(),
                    cx,
                ));
            }
        })
        .detach();
        Self {
            host,
            plugin,
            view,
            instance,
            place,
            document,
            workspace: None,
            attachment: None,
            fragment: None,
            author: None,
            editable: true,
            file_drop_active: false,
            id,
            language: crate::i18n::current(),
            templates,
            default_sheet,
            plugin_sheet,
            plugin_display_name,
            style_memo: RefCell::default(),
            structural_index: helpers::StructuralIndex::default(),
            vlists: VirtualLists::default(),
            markup: Vec::new(),
            markup_revision: 0,
            synced_markup_revision: 0,
            data: Value::Null,
            data_revision: 0,
            title: None,
            actions: Vec::new(),
            fields: HashMap::new(),
            input_debounce: HashMap::new(),
            checked: HashMap::new(),
            selects: HashMap::new(),
            details_open: HashMap::new(),
            fired_visible: HashSet::new(),
            fired_timers: HashSet::new(),
            focus: RefCell::default(),
            scrolls: RefCell::default(),
            open_popover: None,
            hovered_popover: None,
            focus_popover: None,
            dismissed_focus_popover: None,
            trigger_bounds: Rc::default(),
            pointer_active: false,
            reported_sizes: Rc::default(),
            popover_focus,
            scroll_matched_this_frame: Cell::new(false),
            nvim_focus_tracked: Cell::new(false),
            wanted_focus: None,
            wanted_scroll: None,
            drop_children: Rc::default(),
            drop_bounds: Rc::default(),
            busy: false,
            queue: VecDeque::new(),
            pending_reopen: false,
            pending_theme: None,
            session_generation: 0,
            theme_generation: 0,
            sending: false,
            error: None,
            report,
            theme: crate::shared::plugins::view_theme(cx).to_string(),
            _theme: None,
            size: Rc::new(Cell::new((RENDER_WIDTH as f32, 600.))),
            ticking: None,
            user_timers: HashMap::new(),
            in_flight_timer: None,
            presence_depart,
            last_presence_sent_ms: None,
            pending_outbound_presence: None,
            presence_throttle_task: None,
            peer_presence: BTreeMap::new(),
            pending_presence_notify: false,
            presence_ttl_task: None,
            markdowns: RefCell::default(),
            attachment_images: Arc::default(),
            attachment_audios,
            audio_players: RefCell::default(),
            audio_poll_task: None,
            attachment_generation: 0,
            focused_field: None,
            focused_path: None,
            scroll: ScrollHandle::new(),
            pending_text: None,
            sending_text: false,
            last_text_sent: None,
            last_text: None,
            last_selection: None,
            nvim: super::nvim::PluginNvimState::new(cx),
            block_renderer: None,
            math_pending: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            _math_watch: None,
        }
    }

    /// A view a plugin returned, such as for a command, shown in a dialog.
    pub fn new(
        host: Host,
        plugin: impl Into<String>,
        view: impl Into<String>,
        answer: Value,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::blank(
            host,
            plugin.into(),
            view.into(),
            "dialog",
            None,
            "plugin-view".into(),
            cx,
        );
        this.follow_theme(cx);
        this.answer(answer, cx);
        this
    }

    /// A small inline view returned by `inline.render` (section 6.4).
    pub fn inline(
        host: Host,
        plugin: impl Into<String>,
        view: impl Into<String>,
        document: String,
        answer: Value,
        id: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::blank(
            host,
            plugin.into(),
            view.into(),
            "inline",
            Some(document),
            id.into(),
            cx,
        );
        this.follow_theme(cx);
        this.answer(answer, cx);
        this
    }

    /// A view of the plugin's own, not of a document, in a tab or a sidebar,
    /// given the workspace shown.
    pub fn open_own(
        host: Host,
        plugin: impl Into<String>,
        view: impl Into<String>,
        place: &'static str,
        workspace: Option<String>,
        id: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::blank(host, plugin.into(), view.into(), place, None, id.into(), cx);
        this.workspace = workspace;
        this.follow_theme(cx);
        this.reopen(cx);
        this
    }

    /// A view of a document, or of a pane beside it, which the plugin
    /// returns for `view.open`; `id` names its element.
    pub fn open(
        host: Host,
        plugin: impl Into<String>,
        view: impl Into<String>,
        place: &'static str,
        document: Option<String>,
        id: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::blank(
            host,
            plugin.into(),
            view.into(),
            place,
            document,
            id.into(),
            cx,
        );
        this.follow_theme(cx);
        this.reopen(cx);
        this
    }

    /// A view of a sidebar editor pane, carrying both the active workspace
    /// (so document-type plugins can resolve their workspace documents) and
    /// the active document.
    pub fn open_pane(spec: PaneViewSpec, cx: &mut Context<Self>) -> Self {
        let mut this = Self::blank(
            spec.host,
            spec.plugin,
            spec.view,
            "pane",
            spec.document,
            spec.id,
            cx,
        );
        this.workspace = spec.workspace;
        this.editable = spec.editable;
        this.follow_theme(cx);
        this.reopen(cx);
        this
    }

    /// A view of a document of a plugin-defined type, with the current
    /// user's label (`author`) and whether the user may edit it (`editable`).
    #[allow(clippy::too_many_arguments)]
    pub fn open_document(
        host: Host,
        plugin: impl Into<String>,
        view: impl Into<String>,
        document: String,
        author: Option<String>,
        editable: bool,
        id: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::blank(
            host,
            plugin.into(),
            view.into(),
            "document",
            Some(document),
            id.into(),
            cx,
        );
        this.author = author.filter(|a| !a.trim().is_empty());
        this.editable = editable;
        this.follow_theme(cx);
        this.reopen(cx);
        this
    }

    /// Updates the signed-in user's display name once loaded from the backend.
    pub fn set_author(&mut self, author: Option<String>) {
        self.author = author.filter(|a| !a.trim().is_empty());
    }

    /// Caches a decrypted image attachment of this view's document so
    /// `<refmd-markdown>` can draw `![alt](./attachments/...)` inline.
    pub fn insert_attachment_image(
        &mut self,
        key: String,
        image: Arc<Image>,
        cx: &mut Context<Self>,
    ) {
        if let Ok(mut map) = self.attachment_images.lock() {
            map.insert(key, image);
        }
        self.attachment_generation = self.attachment_generation.wrapping_add(1);
        cx.notify();
    }

    /// Clears cached decrypted image and audio attachments (e.g. when this view
    /// switches to another document), stops any playing `<refmd-audio>` tracks,
    /// and bumps `attachment_generation`.
    fn clear_attachment_images(&mut self) {
        if let Ok(mut map) = self.attachment_images.lock() {
            map.clear();
        }
        self.clear_attachment_audios();
        self.attachment_generation = self.attachment_generation.wrapping_add(1);
    }

    /// Sanitized display name of this view's plugin for host attribution chrome.
    pub fn plugin_display_name(&self) -> &str {
        &self.plugin_display_name
    }

    /// Live check against `self.host.installed()` for whether this plugin is
    /// currently enabled and granted `documents:read` (so revocations and
    /// workspace switches take effect immediately without stale caching).
    fn live_can_read_documents(&self) -> bool {
        self.host.installed().into_iter().any(|info| {
            info.id == self.plugin
                && info.enabled
                && info
                    .grants
                    .allows(&refmd_plugins::capability::Capability::ReadDocuments)
        })
    }

    /// Whether this view renders a user document (`document`, `preview`,
    /// `fullscreen` bound to a document, or an editor `pane` in a workspace),
    /// uniformly for preinstalled and third-party plugins.
    pub(crate) fn is_document_markdown_view(&self) -> bool {
        (self.place == "pane" && (self.document.is_some() || self.workspace.is_some()))
            || (self.document.is_some()
                && matches!(self.place, "document" | "preview" | "fullscreen"))
    }

    /// Whether `<refmd-markdown>` in this view may resolve `[[wikilink]]`s.
    /// Allowed uniformly for any plugin granted `documents:read` as well as
    /// document-bound views (`is_document_markdown_view`), since link
    /// rewriting and user-click navigation run entirely in the host without
    /// exposing workspace data to the plugin.
    pub(crate) fn can_resolve_wikilinks(&self) -> bool {
        self.live_can_read_documents() || self.is_document_markdown_view()
    }

    /// Whether external `http`/`https`/`mailto` links inside `<refmd-markdown>`
    /// follow the standard full-URL confirmation dialog (C11) instead of
    /// requiring a per-origin `Capability::Network` grant. Applies uniformly
    /// to document-bound views so user-authored URLs in document/preview views
    /// work without granting network capability to the plugin.
    pub(crate) fn can_open_markdown_external_links(&self) -> bool {
        self.is_document_markdown_view()
    }

    /// Whether `<refmd-markdown>` in this view may render and open attachments
    /// strictly scoped to `self.document` (uniform for every plugin).
    pub(crate) fn can_render_document_attachments(&self) -> bool {
        self.document.is_some()
            && matches!(
                self.place,
                "document" | "preview" | "pane" | "attachment" | "fullscreen"
            )
    }

    /// Whether this view may invoke host-mediated user-choice pickers
    /// (`data-action="attach"`, `data-action="wikilink"`,
    /// `data-suggest="wikilinks"`).
    pub(crate) fn can_use_document_pickers(&self) -> bool {
        self.editable && self.is_document_markdown_view()
    }

    pub(super) fn compute_plugin_display_name(
        installed: Option<&crate::shared::plugins::PluginInfo>,
        plugin_id: &str,
    ) -> String {
        let raw_name = installed
            .map(|info| localized(&info.manifest.name))
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| plugin_id.to_owned());
        helpers::sanitize_chrome_text(&raw_name, MAX_VIEW_ACTION_LABEL_CHARS)
    }

    /// Delivers a host-created E2EE attachment Markdown link (e.g. from the
    /// file picker or drag-and-drop) back to the plugin view as an `"attached"`
    /// event on `target`.
    pub fn deliver_attachment(&mut self, target: &str, link: String, cx: &mut Context<Self>) {
        self.event(target, "attached", Value::String(link), cx);
    }

    /// Inserts a user-selected `[[title]]` wikilink into `target`'s text field
    /// at the current caret (replacing `replace_trigger` bytes immediately
    /// before the caret, such as a typed `[[`), without exposing any other
    /// workspace document names to the plugin.
    pub fn deliver_wikilink(
        &mut self,
        target: &str,
        title: &str,
        replace_trigger: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let clean = title.trim();
        if clean.is_empty() {
            return;
        }
        let insertion = format!("[[{clean}]]");
        let Some(field) = self.fields.get(target) else {
            return;
        };
        let state = field.state.clone();
        match state {
            FieldState::Area(area) => {
                area.update(cx, |input, cx| {
                    let value = input.value().to_string();
                    let range = input.selected_range();
                    let mut start = range.start.saturating_sub(replace_trigger).min(value.len());
                    while start > 0 && !value.is_char_boundary(start) {
                        start -= 1;
                    }
                    let mut end = range.end.min(value.len());
                    while end < value.len() && !value.is_char_boundary(end) {
                        end += 1;
                    }
                    let mut next = String::with_capacity(value.len() + insertion.len());
                    next.push_str(&value[..start]);
                    next.push_str(&insertion);
                    next.push_str(&value[end..]);
                    let caret = start + insertion.len();
                    input.set_value(next, window, cx);
                    input.set_selected_range(caret..caret, cx);
                    input.focus(window, cx);
                });
            }
            FieldState::Line(line) => {
                line.update(cx, |input, cx| {
                    let value = input.value().to_string();
                    let mut next = value;
                    if replace_trigger > 0 && next.len() >= replace_trigger {
                        let mut cut = next.len() - replace_trigger;
                        while cut > 0 && !next.is_char_boundary(cut) {
                            cut -= 1;
                        }
                        next.truncate(cut);
                    }
                    next.push_str(&insertion);
                    input.set_value(next, window, cx);
                    input.focus(window, cx);
                });
            }
        }
        if let Some(field) = self.fields.get_mut(target) {
            field.last_wikilink_trigger = None;
        }
        self.input_debounce.remove(target);
        self.field_changed(target, cx);
        self.on_textarea_external_change(target, cx);
    }

    /// Highlights editable text areas in this plugin view while files are
    /// dragged over the window/pane.
    pub fn set_file_drop_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.file_drop_active != active {
            self.file_drop_active = active;
            cx.notify();
        }
    }

    /// An attachment viewer tab (section 6.19), given both the document and
    /// the attachment so `attachment.get` works without `documents:read`.
    pub fn open_attachment(
        host: Host,
        plugin: impl Into<String>,
        view: impl Into<String>,
        document: String,
        attachment: String,
        id: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::open_attachment_with_fragment(host, plugin, view, document, attachment, None, id, cx)
    }

    /// An attachment viewer with an optional URL fragment (such as
    /// `page=2&height=400`) forwarded in `view.open` parameters.
    #[allow(clippy::too_many_arguments)]
    pub fn open_attachment_with_fragment(
        host: Host,
        plugin: impl Into<String>,
        view: impl Into<String>,
        document: String,
        attachment: String,
        fragment: Option<String>,
        id: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::blank(
            host,
            plugin.into(),
            view.into(),
            "attachment",
            Some(document),
            id.into(),
            cx,
        );
        this.attachment = Some(attachment);
        this.fragment = fragment.filter(|f| !f.trim().is_empty());
        this.follow_theme(cx);
        this.reopen(cx);
        this
    }

    /// Tells the plugin when the theme changes, with `view.theme`, and shows
    /// the view it returns (section 5.12). Serialized and coalesced through
    /// the session coordinator so rapid theme switches cannot race.
    fn follow_theme(&mut self, cx: &mut Context<Self>) {
        self._theme = Some(cx.observe_global::<gpui_kit::component::Theme>(|this, cx| {
            let theme = crate::shared::plugins::view_theme(cx);
            let text = theme.to_string();
            if text == this.theme || this.markup.is_empty() {
                return;
            }
            this.theme = text;
            this.theme_generation = this.theme_generation.wrapping_add(1);
            this.pending_theme = Some((this.theme_generation, theme));
            this.pump_session(cx);
            cx.notify();
        }));
    }

    pub fn plugin(&self) -> &str {
        &self.plugin
    }

    pub fn view_id(&self) -> &str {
        &self.view
    }

    pub fn document(&self) -> Option<&str> {
        self.document.as_deref()
    }

    #[cfg(test)]
    pub fn workspace(&self) -> Option<&str> {
        self.workspace.as_deref()
    }

    pub fn instance(&self) -> &str {
        &self.instance
    }

    /// Dynamic title returned by the plugin's view answer (section 5.1).
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Whether the currently rendered markup contains an interactive pointer
    /// drag surface (`data-events="... pointermove ..."`).
    pub fn has_pointer_surface(&self) -> bool {
        self.structural_index.has_pointer_surface
    }

    /// Header action buttons returned by the plugin's view answer (section 5.1):
    /// `(action_id, sanitized_title, parsed_icon)`.
    pub fn actions(
        &self,
    ) -> &[(
        String,
        String,
        Option<crate::shared::plugins::icon::PluginIcon>,
    )] {
        &self.actions
    }

    /// What each request gives the plugin: the view's document, and the
    /// workspace shown for a view of its own.
    pub(super) fn give(&self, params: &mut Value) {
        if let Some(document) = &self.document {
            params["document"] = document.clone().into();
        }
        if let Some(workspace) = &self.workspace {
            params["workspace"] = workspace.clone().into();
        }
        if let Some(attachment) = &self.attachment {
            params["attachment"] = attachment.clone().into();
        }
        if let Some(fragment) = &self.fragment {
            params["fragment"] = fragment.clone().into();
        }
        if let Some(author) = &self.author {
            params["author"] = author.clone().into();
        }
        let (vw, vh) = self.size.get();
        if vw > 0. && vh > 0. {
            params["viewport"] = json!({ "width": vw, "height": vh });
        }
        params["editable"] = self.editable.into();
    }

    pub(super) fn context(&self) -> Vec<String> {
        // C10: Passive ambient chrome views (`header` and `status`) open
        // automatically on every viewed document; mark `self.document` as
        // `DATA_ONLY` so plugins without `documents:read` can still store/read
        // plugin data (`data.get` / `data.set`) without gaining implicit
        // plaintext `document.get` / `attachments.*` reads.
        let passive_chrome = matches!(self.place, "header" | "status");
        let editable_doc = self.editable && matches!(self.place, "preview" | "document");
        let mut out = Vec::new();
        if let Some(id) = &self.document {
            if passive_chrome {
                out.push(format!("{}{id}", crate::shared::plugins::DATA_ONLY));
            } else {
                out.push(id.clone());
                if editable_doc {
                    out.push(format!("editable:{id}"));
                }
            }
        }
        out.extend(self.workspace.iter().cloned());
        out.extend(self.attachment.iter().cloned());
        out
    }

    /// Shows a view of the plugin's own for another workspace.
    pub fn set_workspace(&mut self, workspace: Option<String>, cx: &mut Context<Self>) {
        if self.workspace != workspace {
            self.workspace = workspace;
            self.reset_transient_session();
            self.reopen(cx);
        }
    }

    /// Shows the view for another document and workspace, as a pane does.
    pub fn set_pane_context(
        &mut self,
        workspace: Option<String>,
        document: Option<String>,
        editable: bool,
        cx: &mut Context<Self>,
    ) {
        if self.workspace != workspace || self.document != document || self.editable != editable {
            let document_changed = self.document != document;
            self.workspace = workspace;
            self.document = document;
            self.editable = editable;
            if document_changed {
                self.clear_attachment_images();
            }
            self.reset_transient_session();
            self.reopen(cx);
        }
    }

    /// Shows the view for another document, as a pane does when another
    /// document becomes active.
    pub fn set_document(&mut self, document: Option<String>, cx: &mut Context<Self>) {
        if self.document != document {
            self.document = document;
            self.clear_attachment_images();
            self.reset_transient_session();
            self.reopen(cx);
        }
    }

    fn reset_transient_session(&mut self) {
        if let Some(mut depart) = self.presence_depart.borrow_mut().take() {
            depart();
        }
        self.presence_throttle_task = None;
        self.pending_outbound_presence = None;
        self.last_presence_sent_ms = None;
        self.peer_presence.clear();
        self.pending_presence_notify = false;
        self.presence_ttl_task = None;
        self.audio_poll_task = None;
        self.audio_players.borrow_mut().clear();
        self.session_generation = self.session_generation.wrapping_add(1);
        self.queue.clear();
        self.input_debounce.clear();
        self.fired_visible.clear();
        self.fired_timers.clear();
        self.open_popover = None;
        self.hovered_popover = None;
        self.focus_popover = None;
        self.dismissed_focus_popover = None;
        self.wanted_focus = None;
        self.wanted_scroll = None;
        self.title = None;
        self.actions.clear();
        self.vlists.row_overlay.clear();
    }

    /// Refreshes cached manifest templates, plugin stylesheet, and official
    /// document view flag (e.g. after a plugin reload or upgrade).
    fn refresh_manifest_assets(&mut self) {
        self.templates = templates_of(&self.host, &self.plugin);
        let installed_self = self
            .host
            .installed()
            .into_iter()
            .find(|installed| installed.id == self.plugin);
        let next_sheet = installed_self
            .as_ref()
            .and_then(|installed| installed.manifest.style.as_deref())
            .map(|text| sheet(&self.plugin, text));
        let sheet_changed = match (&self.plugin_sheet, &next_sheet) {
            (Some(a), Some(b)) => !Rc::ptr_eq(a, b),
            (None, None) => false,
            _ => true,
        };
        self.plugin_sheet = next_sheet;
        self.plugin_display_name =
            Self::compute_plugin_display_name(installed_self.as_ref(), &self.plugin);
        if sheet_changed {
            self.style_memo.borrow_mut().initialized = false;
            if let Some(sheet) = &self.plugin_sheet {
                self.note(format_style_report(sheet.report()));
            }
        }
    }

    /// Asks the plugin for the view again, as when its document changed.
    /// Serialized behind any in-flight event and coalesced if called repeatedly.
    pub fn reopen(&mut self, cx: &mut Context<Self>) {
        self.refresh_manifest_assets();
        self.pending_reopen = true;
        self.busy = true;
        cx.notify();
        self.pump_session(cx);
    }

    /// The markup the view shows.
    #[cfg(test)]
    pub fn markup(&self) -> &[Node] {
        &self.markup
    }

    /// Root markup plus all currently cached virtualized `<refmd-list>` row
    /// nodes, in list order, for integration tests.
    #[cfg(test)]
    pub fn all_rendered_nodes(&self) -> Vec<Node> {
        let mut out = self.markup.clone();
        let stores = self.vlists.stores.borrow();
        for store in stores.values() {
            for key in &store.keys {
                if let Some(row) = store.row_cache.get(key) {
                    out.extend(row.nodes.iter().cloned());
                }
            }
        }
        out
    }

    /// The text of the markup, for tests.
    #[cfg(test)]
    pub fn text(&self) -> String {
        markup::Element {
            tag: "div".into(),
            attributes: Vec::new(),
            children: self.markup.clone(),
        }
        .text()
    }

    #[cfg(test)]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Fills `template` with `data`, and reads the markup.
    pub(super) fn fill(&mut self, template: &str, data: &Value, cx: &App) -> Option<Vec<Node>> {
        let theme = crate::shared::plugins::view_theme(cx);
        match self
            .templates
            .fill(template, data, crate::i18n::current().tag(), &theme)
        {
            Ok(html) => {
                let mut report = Vec::new();
                let nodes = markup::parse(&html, &mut report);
                self.note(report);
                Some(nodes)
            }
            Err(error) => {
                self.note([format!("the template {template} failed: {error}")]);
                self.error = Some(crate::i18n::tr_with(
                    "plugins.view_failed",
                    &[("plugin", &self.plugin)],
                ));
                None
            }
        }
    }
}
