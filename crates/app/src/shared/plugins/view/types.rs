//! Core data types and state structures for [`super::PluginView`].

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::component::text::TextViewState;
use gpui_kit::*;
use serde_json::Value;

use crate::shared::plugins::Host;
use crate::shared::theme_style::{PartStyle, States, Stylesheet, Variables};

/// Specification for opening a sidebar editor pane [`super::PluginView`].
pub struct PaneViewSpec {
    pub host: Host,
    pub plugin: String,
    pub view: String,
    pub workspace: Option<String>,
    pub document: Option<String>,
    pub editable: bool,
    pub id: SharedString,
}

pub enum PluginViewEvent {
    /// The plugin changed documents or data.
    Wrote,
    /// The plugin answered an event of the view, in which it may have
    /// opened a document or a view.
    Answered,
    /// The user clicked an attach button (`data-action="attach"`) inside the
    /// plugin view; the host should pick a file, encrypt/attach it to this
    /// document, and call [`super::PluginView::deliver_attachment`].
    AttachRequest { target: String },
    /// The user triggered a host wikilink picker (`data-suggest="wikilinks"`
    /// typing `[[` or `data-action="wikilink"`) inside an editable document
    /// view; the host should pick a workspace document and call
    /// [`super::PluginView::deliver_wikilink`] without exposing the workspace
    /// list to the plugin.
    WikilinkRequest {
        target: String,
        replace_trigger: usize,
    },
}

/// The state of a field: one line, or several.
#[derive(Clone)]
pub(super) enum FieldState {
    Line(Entity<InputState>),
    Area(Entity<TextareaState>),
}

impl FieldState {
    pub(super) fn value(&self, cx: &App) -> String {
        match self {
            Self::Line(state) => state.read(cx).value().to_string(),
            Self::Area(state) => state.read(cx).value().to_string(),
        }
    }

    pub(super) fn focused(&self, window: &Window, cx: &App) -> bool {
        match self {
            Self::Line(state) => state.focus_handle(cx).is_focused(window),
            Self::Area(state) => state.focus_handle(cx).is_focused(window),
        }
    }

    pub(super) fn set_value(&self, value: String, window: &mut Window, cx: &mut App) {
        match self {
            Self::Line(state) => state.update(cx, |state, cx| state.set_value(value, window, cx)),
            Self::Area(state) => state.update(cx, |state, cx| state.set_value(value, window, cx)),
        }
    }

    pub(super) fn focus(&self, window: &mut Window, cx: &mut App) {
        match self {
            Self::Line(state) => state.update(cx, |state, cx| state.focus(window, cx)),
            Self::Area(state) => state.update(cx, |state, cx| state.focus(window, cx)),
        }
    }

    pub(super) fn is_composing(&self, window: &mut Window, cx: &mut App) -> bool {
        use gpui_kit::EntityInputHandler as _;
        match self {
            Self::Line(state) => state.update(cx, |state, cx| {
                state.marked_text_range(window, cx).is_some()
            }),
            Self::Area(state) => state.update(cx, |state, cx| {
                state.marked_text_range(window, cx).is_some()
            }),
        }
    }
}

/// Three-state optimistic control coordinator (`local`, `in_flight`, `synced`)
/// so user edits survive concurrent plugin answers, reconcile cleanly once
/// confirmed, and roll back on failed/timed-out events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ControlState<T> {
    pub(super) local: T,
    pub(super) in_flight: Option<T>,
    pub(super) synced: T,
}

impl<T: Clone + PartialEq> ControlState<T> {
    pub(super) fn new(initial: T) -> Self {
        Self {
            local: initial.clone(),
            in_flight: None,
            synced: initial,
        }
    }

    pub(super) fn reconcile_from_markup(&mut self, value: T) {
        if self.local == self.synced && self.in_flight.is_none() {
            self.local = value.clone();
            self.synced = value;
        }
    }

    pub(super) fn begin_in_flight(&mut self) {
        if self.local != self.synced {
            self.in_flight = Some(self.local.clone());
        }
    }

    pub(super) fn commit_in_flight(&mut self) {
        if let Some(sent) = self.in_flight.take() {
            self.synced = sent;
        }
    }

    pub(super) fn rollback_in_flight(&mut self) {
        if let Some(sent) = self.in_flight.take()
            && self.local == sent
        {
            self.local = self.synced.clone();
        }
    }
}

/// A queued user interaction waiting to be dispatched in the serialized session.
pub(super) struct QueuedEvent {
    pub(super) target: String,
    pub(super) kind: String,
    pub(super) value: Value,
    pub(super) modifiers: Vec<String>,
}

pub(super) struct Field {
    pub(super) state: FieldState,
    /// Value currently in flight inside an active `view.event` request.
    pub(super) in_flight: Option<String>,
    /// The value last confirmed by the plugin or received from it.
    pub(super) synced: String,
    /// The value the markup gave last.
    pub(super) given: String,
    /// Whether typing `[[` in this field asks the host to open its wikilink
    /// document picker (`data-suggest="wikilinks"`).
    pub(super) suggest_wikilinks: bool,
    /// Deduplicates queued `InputEvent::Change` notifications for the same
    /// `(value, caret)` wikilink trigger.
    pub(super) last_wikilink_trigger: Option<(String, usize)>,
    pub(super) _subscriptions: Vec<Subscription>,
}

/// An element being dragged: the view, the element, and its kind.
#[derive(Clone)]
pub(super) struct Dragged {
    pub(super) view: EntityId,
    pub(super) id: String,
    pub(super) kind: String,
    pub(super) label: SharedString,
}

impl Render for Dragged {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_2()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .shadow_md()
            .text_sm()
            .child(self.label.clone())
    }
}

/// A part of the chain an element's style is computed for.
#[derive(Clone)]
pub(super) struct Step {
    pub(super) tag: String,
    pub(super) attributes: Vec<(String, String)>,
    pub(super) states: States,
}

/// Cached resolved styles for a [`super::PluginView`], invalidated only when dark
/// mode, contrast enforcement, theme stylesheet, theme variables, or relevant
/// viewport dimensions (breakpoints / viewport units) actually change.
pub(super) struct StyleMemo {
    pub(super) initialized: bool,
    pub(super) dark: bool,
    pub(super) enforce_contrast: bool,
    pub(super) width_tenths: i32,
    pub(super) height_tenths: i32,
    /// `(<= w, < w)` partition pair so `< bp`, `== bp`, and `> bp` are all
    /// distinct buckets for both `min-width` and `max-width` media queries.
    pub(super) breakpoint_bucket: (usize, usize),
    pub(super) uses_viewport_units: bool,
    pub(super) media_breakpoints: Vec<f32>,
    pub(super) theme_ptr: usize,
    pub(super) variables: Rc<Variables>,
    pub(super) theme_sheet: Option<Rc<Stylesheet>>,
    pub(super) selector_attrs: HashSet<String>,
    pub(super) styles: HashMap<(u64, u32), Rc<PartStyle>>,
    pub(super) interactive: HashMap<(u64, u32), (Option<StyleRefinement>, Option<StyleRefinement>)>,
}

impl Default for StyleMemo {
    fn default() -> Self {
        Self {
            initialized: false,
            dark: false,
            enforce_contrast: false,
            width_tenths: 0,
            height_tenths: 0,
            breakpoint_bucket: (0, 0),
            uses_viewport_units: false,
            media_breakpoints: Vec::new(),
            theme_ptr: 0,
            variables: Rc::new(Variables::default()),
            theme_sheet: None,
            selector_attrs: HashSet::new(),
            styles: HashMap::new(),
            interactive: HashMap::new(),
        }
    }
}

/// Cached `<refmd-markdown>` state for a single rendered markdown node.
pub(super) struct MarkdownEntry {
    pub(super) raw_text: String,
    pub(super) marks_pattern: Option<String>,
    pub(super) flags: u8,
    pub(super) prepared: crate::shared::rendered_markdown::PreparedMarkdown,
    pub(super) state: Entity<TextViewState>,
    pub(super) marked: Option<String>,
    pub(super) made: u64,
}

#[derive(Default)]
pub(super) struct SpanCollector {
    pub(super) text: String,
    pub(super) spans: Vec<(std::ops::Range<usize>, HighlightStyle)>,
    pub(super) clicks: Vec<(std::ops::Range<usize>, String)>,
}

pub(super) struct InteractiveStyles {
    pub(super) base: StyleRefinement,
    pub(super) hover: Option<StyleRefinement>,
    pub(super) active: Option<StyleRefinement>,
}
