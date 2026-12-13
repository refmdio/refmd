//! Infinite JSON Canvas & sketching surface for `refmd-canvas`
//! (docs/plugins.md, section 5.10).

pub mod model;
mod paint;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::{Disableable as _, TestSupportExt as _};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use crate::i18n::{tr, tr_with};

pub use model::{
    AlignOp, BoardSnapshot, CanvasEdge, CanvasNode, EdgeSide, NodeKind, PRESET_COLORS, Shape,
    ShapeKind, Tool, align_nodes, parse_edges, parse_nodes, parse_shapes, parse_tools,
    resolve_canvas_color,
};

/// Callback used to open links clicked inside canvas Markdown cards through
/// `PluginView::follow_markdown` (preserving C11 confinement).
pub type LinkHandler = Arc<dyn Fn(&str, &mut Window, &mut App) + Send + Sync>;

/// Events emitted by [`PluginCanvas`] to [`PluginView`].
pub enum CanvasEvent {
    /// Legacy vector shapes delta (`shapes`-only plugins).
    Shapes {
        added: Vec<Value>,
        changed: Vec<Value>,
        removed: Vec<String>,
    },
    /// Full atomic JSON Canvas board snapshot (`nodes` + `edges` + `shapes`).
    Board {
        nodes: Vec<Value>,
        edges: Vec<Value>,
        shapes: Vec<Value>,
    },
    /// User clicked "Open" on a `file` node referencing a RefMD document.
    OpenDocument(String),
    /// User clicked or dragged "+ Note" in the dock to pick a workspace document
    /// at an optional canvas center coordinate `(x, y)`.
    RequestAddFile {
        pos: Option<(f32, f32)>,
        force_open: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResizeHandle {
    Nw,
    N,
    Ne,
    E,
    Se,
    S,
    Sw,
    W,
}

impl ResizeHandle {
    fn cursor(self) -> CursorStyle {
        match self {
            Self::Nw | Self::Se => CursorStyle::ResizeUpLeftDownRight,
            Self::Ne | Self::Sw => CursorStyle::ResizeUpRightDownLeft,
            Self::E | Self::W => CursorStyle::ResizeLeftRight,
            Self::N | Self::S => CursorStyle::ResizeUpDown,
        }
    }
}

enum Dragging {
    Draw {
        shape: Shape,
        anchor: (f32, f32),
    },
    MoveShape {
        id: String,
        last: (f32, f32),
        moved: bool,
    },
    MoveNodes {
        ids: Vec<String>,
        last: (f32, f32),
        moved: bool,
    },
    ResizeNode {
        id: String,
        handle: ResizeHandle,
        start_mouse: (f32, f32),
        orig: (f32, f32, f32, f32),
        moved: bool,
    },
    ConnectEdge {
        from_node: String,
        from_side: EdgeSide,
        cursor: (f32, f32),
        snap_target: Option<(String, EdgeSide)>,
    },
    ReconnectEdge {
        edge_id: String,
        moving_from: bool,
        cursor: (f32, f32),
        snap_target: Option<(String, EdgeSide)>,
    },
    SpawnFromDock {
        kind: NodeKind,
        start_screen: Point<Pixels>,
        cursor: (f32, f32),
        dragged: bool,
    },
    Marquee {
        start: (f32, f32),
        current: (f32, f32),
        additive: bool,
    },
    Pan {
        last: Point<Pixels>,
    },
}

enum InlineEditTarget {
    NodeText(String),
    GroupLabel(String),
    EdgeLabel(String),
}

enum InlineInput {
    Line(Entity<InputState>),
    Area(Entity<TextareaState>),
}

struct InlineEditor {
    target: InlineEditTarget,
    input: InlineInput,
    _sub: Subscription,
}

/// Interactive infinite JSON Canvas & drawing surface for `refmd-canvas`.
pub struct PluginCanvas {
    board_mode: bool,
    editable: bool,
    locked: bool,
    snap_to_grid: bool,
    snap_to_objects: bool,
    show_help: bool,
    show_color_palette: bool,
    space_held: bool,
    context_canvas_pos: Option<(f32, f32)>,
    last_synced_revision: u64,
    on_link: LinkHandler,
    nodes: Vec<CanvasNode>,
    edges: Vec<CanvasEdge>,
    shapes: Vec<Shape>,
    tools: Vec<Tool>,
    active_tool: Tool,
    show_sketch_tools: bool,
    selected_nodes: Vec<String>,
    selected_edge: Option<String>,
    selected_shape: Option<String>,
    hovered_node: Option<String>,
    hovered_port: Option<String>,
    clipboard: Vec<CanvasNode>,
    clipboard_edges: Vec<CanvasEdge>,
    undo_stack: Vec<BoardSnapshot>,
    redo_stack: Vec<BoardSnapshot>,
    zoom: f32,
    pan: (f32, f32),
    dragging: Option<Dragging>,
    snap_guides: Vec<(Option<f32>, Option<f32>)>,
    editor: Option<InlineEditor>,
    markdown_cache: RefCell<HashMap<String, (String, Entity<TextViewState>)>>,
    viewport: Rc<Cell<Bounds<Pixels>>>,
    focus: FocusHandle,
    next_id: u64,
}

impl EventEmitter<CanvasEvent> for PluginCanvas {}

impl PluginCanvas {
    #[allow(clippy::too_many_arguments)]
    pub fn new_board(
        board_mode: bool,
        editable: bool,
        revision: u64,
        board: BoardSnapshot,
        tools: Vec<Tool>,
        on_link: LinkHandler,
        cx: &mut Context<Self>,
    ) -> Self {
        let active_tool = if board_mode {
            Tool::Select
        } else {
            tools.first().copied().unwrap_or(Tool::Select)
        };
        Self {
            board_mode,
            editable,
            locked: false,
            snap_to_grid: false,
            snap_to_objects: true,
            show_help: false,
            show_color_palette: false,
            space_held: false,
            context_canvas_pos: None,
            last_synced_revision: revision,
            on_link,
            nodes: board.nodes,
            edges: board.edges,
            shapes: board.shapes,
            tools,
            active_tool,
            show_sketch_tools: !board_mode,
            selected_nodes: Vec::new(),
            selected_edge: None,
            selected_shape: None,
            hovered_node: None,
            hovered_port: None,
            clipboard: Vec::new(),
            clipboard_edges: Vec::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            zoom: 1.,
            pan: (0., 0.),
            dragging: None,
            snap_guides: Vec::new(),
            editor: None,
            markdown_cache: RefCell::default(),
            viewport: Rc::new(Cell::new(Bounds::new(
                point(px(0.), px(0.)),
                size(px(800.), px(600.)),
            ))),
            focus: cx.focus_handle(),
            next_id: 1,
        }
    }

    fn can_edit(&self) -> bool {
        self.editable && !self.locked
    }

    /// Synchronizes data from the plugin only when the host's `data_revision`
    /// has actually advanced and no local drag/edit is in progress (prevents
    /// snap-back against stale pre-reply `self.data`).
    #[allow(clippy::too_many_arguments)]
    pub fn sync_board(
        &mut self,
        board_mode: bool,
        editable: bool,
        revision: u64,
        board: BoardSnapshot,
        tools: Vec<Tool>,
        cx: &mut Context<Self>,
    ) {
        self.board_mode = board_mode;
        self.editable = editable;
        if revision != self.last_synced_revision && self.dragging.is_none() && self.editor.is_none()
        {
            self.last_synced_revision = revision;
            let changed = self.nodes != board.nodes
                || self.edges != board.edges
                || self.shapes != board.shapes;
            if changed {
                self.nodes = board.nodes;
                self.edges = board.edges;
                self.shapes = board.shapes;
                self.prune_markdown_cache();
                cx.notify();
            }
        }
        if self.tools != tools {
            self.tools = tools;
            if !self.tools.contains(&self.active_tool) {
                self.active_tool = Tool::Select;
            }
            cx.notify();
        }
    }

    fn prune_markdown_cache(&self) {
        let mut cache = self.markdown_cache.borrow_mut();
        cache.retain(|k, _| {
            let id = k.strip_prefix("file-").unwrap_or(k);
            self.nodes.iter().any(|n| n.id == id)
        });
    }

    fn snapshot(&self) -> BoardSnapshot {
        BoardSnapshot {
            nodes: self.nodes.clone(),
            edges: self.edges.clone(),
            shapes: self.shapes.clone(),
        }
    }

    fn push_undo(&mut self) {
        let snap = self.snapshot();
        if self.undo_stack.last() != Some(&snap) {
            self.undo_stack.push(snap);
            if self.undo_stack.len() > 50 {
                self.undo_stack.remove(0);
            }
        }
        self.redo_stack.clear();
    }

    fn emit_board(&self, cx: &mut Context<Self>) {
        if self.board_mode {
            cx.emit(CanvasEvent::Board {
                nodes: self.nodes.iter().map(CanvasNode::to_json).collect(),
                edges: self.edges.iter().map(CanvasEdge::to_json).collect(),
                shapes: self.shapes.iter().map(Shape::to_json).collect(),
            });
        }
    }

    fn to_canvas(&self, pos: Point<Pixels>) -> (f32, f32) {
        let origin = self.viewport.get().origin;
        let x = (f32::from(pos.x - origin.x) - self.pan.0) / self.zoom;
        let y = (f32::from(pos.y - origin.y) - self.pan.1) / self.zoom;
        (x, y)
    }

    fn viewport_center_screen(&self) -> Point<Pixels> {
        let vp = self.viewport.get();
        point(
            vp.origin.x + vp.size.width * 0.5,
            vp.origin.y + vp.size.height * 0.5,
        )
    }

    fn viewport_center_canvas(&self) -> (f32, f32) {
        self.to_canvas(self.viewport_center_screen())
    }

    fn next_uid(&mut self, prefix: &str) -> String {
        loop {
            let candidate = format!(
                "{prefix}-{}-{}",
                self.nodes.len() + self.edges.len() + 1,
                self.next_id
            );
            self.next_id += 1;
            let taken = self.nodes.iter().any(|n| n.id == candidate)
                || self.edges.iter().any(|e| e.id == candidate)
                || self.shapes.iter().any(|s| s.id == candidate);
            if !taken {
                return candidate;
            }
        }
    }

    fn zoom_at(&mut self, factor: f32, anchor: Point<Pixels>, cx: &mut Context<Self>) {
        let old_zoom = self.zoom;
        let new_zoom = (old_zoom * factor).clamp(0.2, 4.0);
        if (new_zoom - old_zoom).abs() < 1e-4 {
            return;
        }
        let origin = self.viewport.get().origin;
        let sx = f32::from(anchor.x - origin.x);
        let sy = f32::from(anchor.y - origin.y);
        let cx_pt = (sx - self.pan.0) / old_zoom;
        let cy_pt = (sy - self.pan.1) / old_zoom;
        self.zoom = new_zoom;
        self.pan.0 = sx - cx_pt * new_zoom;
        self.pan.1 = sy - cy_pt * new_zoom;
        cx.notify();
    }

    fn fit_rect_to_view(
        &mut self,
        min_x: f32,
        min_y: f32,
        max_x: f32,
        max_y: f32,
        cx: &mut Context<Self>,
    ) {
        if !min_x.is_finite() {
            self.zoom = 1.;
            self.pan = (0., 0.);
            cx.notify();
            return;
        }
        let vp = self.viewport.get();
        let vw = f32::from(vp.size.width).max(320.);
        let vh = f32::from(vp.size.height).max(240.);
        let content_w = (max_x - min_x).max(80.);
        let content_h = (max_y - min_y).max(80.);
        let pad = 64.;
        let z = ((vw - pad * 2.) / content_w)
            .min((vh - pad * 2.) / content_h)
            .clamp(0.25, 1.5);
        self.zoom = z;
        self.pan.0 = (vw - content_w * z) * 0.5 - min_x * z;
        self.pan.1 = (vh - content_h * z) * 0.5 - min_y * z;
        cx.notify();
    }

    fn fit_to_view(&mut self, cx: &mut Context<Self>) {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for n in &self.nodes {
            min_x = min_x.min(n.x);
            min_y = min_y.min(n.y);
            max_x = max_x.max(n.x + n.width);
            max_y = max_y.max(n.y + n.height);
        }
        for s in &self.shapes {
            let (x, y, w, h) = s.bounds();
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x + w);
            max_y = max_y.max(y + h);
        }
        self.fit_rect_to_view(min_x, min_y, max_x, max_y, cx);
    }

    fn fit_selection_to_view(&mut self, cx: &mut Context<Self>) {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for n in &self.nodes {
            if self.selected_nodes.contains(&n.id) {
                min_x = min_x.min(n.x);
                min_y = min_y.min(n.y);
                max_x = max_x.max(n.x + n.width);
                max_y = max_y.max(n.y + n.height);
            }
        }
        if !min_x.is_finite()
            && let Some(eid) = &self.selected_edge
            && let Some(edge) = self.edges.iter().find(|e| &e.id == eid)
            && let Some((p0, _, _, p3)) = edge.bezier_points(&self.nodes)
        {
            min_x = p0.0.min(p3.0) - 40.;
            min_y = p0.1.min(p3.1) - 40.;
            max_x = p0.0.max(p3.0) + 40.;
            max_y = p0.1.max(p3.1) + 40.;
        }
        if min_x.is_finite() {
            self.fit_rect_to_view(min_x, min_y, max_x, max_y, cx);
        } else {
            self.fit_to_view(cx);
        }
    }

    fn snap_grid_val(&self, v: f32) -> f32 {
        if self.snap_to_grid {
            (v / 24.).round() * 24.
        } else {
            v
        }
    }

    /// Computes screen-space `(center_x, top_y, bottom_y)` anchor for the
    /// floating contextual selection bar directly above the selected item(s).
    fn selection_anchor_screen(&self) -> Option<(f32, f32, f32)> {
        if !self.selected_nodes.is_empty() {
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            for n in &self.nodes {
                if self.selected_nodes.contains(&n.id) {
                    min_x = min_x.min(n.x);
                    min_y = min_y.min(n.y);
                    max_x = max_x.max(n.x + n.width);
                    max_y = max_y.max(n.y + n.height);
                }
            }
            if min_x.is_finite() {
                let has_group = self
                    .nodes
                    .iter()
                    .any(|n| self.selected_nodes.contains(&n.id) && n.kind == NodeKind::Group);
                let cx = ((min_x + max_x) * 0.5) * self.zoom + self.pan.0;
                let mut top = min_y * self.zoom + self.pan.1;
                if has_group {
                    // Leave clearance for the exterior floating group label pill.
                    top -= 28.;
                }
                let bottom = max_y * self.zoom + self.pan.1;
                return Some((cx, top, bottom));
            }
        }
        if let Some(eid) = &self.selected_edge
            && let Some(edge) = self.edges.iter().find(|e| &e.id == eid)
            && let Some((p0, c1, c2, p3)) = edge.bezier_points(&self.nodes)
        {
            let (mx, my) = CanvasEdge::sample_point(p0, c1, c2, p3, 0.5);
            let sx = mx * self.zoom + self.pan.0;
            let sy = my * self.zoom + self.pan.1;
            return Some((sx, sy - 8., sy + 8.));
        }
        None
    }

    fn group_selection(&mut self, cx: &mut Context<Self>) {
        if !self.can_edit() || self.selected_nodes.is_empty() {
            return;
        }
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for n in &self.nodes {
            if self.selected_nodes.contains(&n.id) {
                min_x = min_x.min(n.x);
                min_y = min_y.min(n.y);
                max_x = max_x.max(n.x + n.width);
                max_y = max_y.max(n.y + n.height);
            }
        }
        if !min_x.is_finite() {
            return;
        }
        self.push_undo();
        let pad = 28.;
        let id = self.next_uid("group");
        let group = CanvasNode {
            id: id.clone(),
            kind: NodeKind::Group,
            x: (min_x - pad).round(),
            y: (min_y - pad).round(),
            width: ((max_x - min_x) + pad * 2.).max(180.).round(),
            height: ((max_y - min_y) + pad * 2.).max(120.).round(),
            color: Some("4".to_owned()),
            text: None,
            file: None,
            title: None,
            preview: None,
            label: Some(tr("canvas.default_group").to_string()),
        };
        self.nodes.insert(0, group);
        self.selected_nodes = vec![id];
        self.selected_edge = None;
        self.show_color_palette = false;
        self.emit_board(cx);
        cx.notify();
    }

    fn bring_selection_to_front(&mut self, cx: &mut Context<Self>) {
        if !self.can_edit() || self.selected_nodes.is_empty() {
            return;
        }
        self.push_undo();
        let selected: Vec<CanvasNode> = self
            .nodes
            .iter()
            .filter(|n| self.selected_nodes.contains(&n.id))
            .cloned()
            .collect();
        self.nodes.retain(|n| !self.selected_nodes.contains(&n.id));
        self.nodes.extend(selected);
        self.emit_board(cx);
        cx.notify();
    }

    fn send_selection_to_back(&mut self, cx: &mut Context<Self>) {
        if !self.can_edit() || self.selected_nodes.is_empty() {
            return;
        }
        self.push_undo();
        let mut selected: Vec<CanvasNode> = self
            .nodes
            .iter()
            .filter(|n| self.selected_nodes.contains(&n.id))
            .cloned()
            .collect();
        self.nodes.retain(|n| !self.selected_nodes.contains(&n.id));
        selected.append(&mut self.nodes);
        self.nodes = selected;
        self.emit_board(cx);
        cx.notify();
    }

    fn set_edge_arrows(&mut self, from_end: &str, to_end: &str, cx: &mut Context<Self>) {
        if !self.can_edit() {
            return;
        }
        if let Some(eid) = self.selected_edge.clone()
            && self.edges.iter().any(|e| e.id == eid)
        {
            self.push_undo();
            if let Some(edge) = self.edges.iter_mut().find(|e| e.id == eid) {
                edge.from_end = from_end.to_owned();
                edge.to_end = to_end.to_owned();
            }
            self.emit_board(cx);
            cx.notify();
        }
    }

    fn start_inline_edit(
        &mut self,
        target: InlineEditTarget,
        initial: String,
        multiline: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_edit() {
            return;
        }
        self.commit_inline_edit(cx);
        let (input, sub) = if multiline {
            let state = cx.new(|cx| TextareaState::new(window, cx).default_value(initial));
            state.update(cx, |s, cx| s.focus(window, cx));
            let sub = cx.subscribe(&state, |this, _, event: &InputEvent, cx| {
                if matches!(
                    event,
                    InputEvent::Blur
                        | InputEvent::PressEnter {
                            secondary: true,
                            ..
                        }
                ) {
                    this.commit_inline_edit(cx);
                }
            });
            (InlineInput::Area(state), sub)
        } else {
            let state = cx.new(|cx| InputState::new(window, cx).default_value(initial));
            state.update(cx, |s, cx| s.focus(window, cx));
            let sub = cx.subscribe(&state, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                    this.commit_inline_edit(cx);
                }
            });
            (InlineInput::Line(state), sub)
        };
        self.editor = Some(InlineEditor {
            target,
            input,
            _sub: sub,
        });
        cx.notify();
    }

    fn commit_inline_edit(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.take() else {
            return;
        };
        let value = match &editor.input {
            InlineInput::Line(s) => s.read(cx).value().to_string(),
            InlineInput::Area(s) => s.read(cx).value().to_string(),
        };
        let mut changed = false;
        match editor.target {
            InlineEditTarget::NodeText(id) => {
                if let Some(node) = self.nodes.iter_mut().find(|n| n.id == id)
                    && node.text.as_deref() != Some(value.as_str())
                {
                    self.push_undo();
                    if let Some(node) = self.nodes.iter_mut().find(|n| n.id == id) {
                        node.text = Some(value);
                        changed = true;
                    }
                }
            }
            InlineEditTarget::GroupLabel(id) => {
                if let Some(node) = self.nodes.iter_mut().find(|n| n.id == id)
                    && node.label.as_deref() != Some(value.as_str())
                {
                    self.push_undo();
                    if let Some(node) = self.nodes.iter_mut().find(|n| n.id == id) {
                        node.label = Some(value);
                        changed = true;
                    }
                }
            }
            InlineEditTarget::EdgeLabel(id) => {
                let trimmed = value.trim().to_owned();
                let next = (!trimmed.is_empty()).then_some(trimmed);
                if let Some(edge) = self.edges.iter_mut().find(|e| e.id == id)
                    && edge.label != next
                {
                    self.push_undo();
                    if let Some(edge) = self.edges.iter_mut().find(|e| e.id == id) {
                        edge.label = next;
                        changed = true;
                    }
                }
            }
        }
        if changed {
            self.emit_board(cx);
        }
        cx.notify();
    }

    fn add_text_card_at(
        &mut self,
        cx_pos: f32,
        cy_pos: f32,
        edit_immediately: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_edit() {
            return;
        }
        self.push_undo();
        let id = self.next_uid("card");
        let node = CanvasNode {
            id: id.clone(),
            kind: NodeKind::Text,
            x: self.snap_grid_val((cx_pos - 130.).round()),
            y: self.snap_grid_val((cy_pos - 70.).round()),
            width: 260.,
            height: 140.,
            color: None,
            text: Some(String::new()),
            file: None,
            title: None,
            preview: None,
            label: None,
        };
        self.nodes.push(node);
        self.selected_nodes = vec![id.clone()];
        self.selected_edge = None;
        self.show_color_palette = false;
        self.emit_board(cx);
        if edit_immediately {
            self.start_inline_edit(
                InlineEditTarget::NodeText(id),
                String::new(),
                true,
                window,
                cx,
            );
        } else {
            cx.notify();
        }
    }

    fn add_group_at(&mut self, cx_pos: f32, cy_pos: f32, cx: &mut Context<Self>) {
        if !self.can_edit() {
            return;
        }
        self.push_undo();
        let id = self.next_uid("group");
        let node = CanvasNode {
            id: id.clone(),
            kind: NodeKind::Group,
            x: self.snap_grid_val((cx_pos - 220.).round()),
            y: self.snap_grid_val((cy_pos - 150.).round()),
            width: 440.,
            height: 300.,
            color: Some("4".to_owned()),
            text: None,
            file: None,
            title: None,
            preview: None,
            label: Some(tr("canvas.default_group").to_string()),
        };
        self.nodes.insert(0, node);
        self.selected_nodes = vec![id];
        self.selected_edge = None;
        self.show_color_palette = false;
        self.emit_board(cx);
        cx.notify();
    }

    fn delete_selection(&mut self, cx: &mut Context<Self>) {
        if !self.can_edit() {
            return;
        }
        if !self.selected_nodes.is_empty() {
            self.push_undo();
            let doomed = self.selected_nodes.clone();
            self.nodes.retain(|n| !doomed.contains(&n.id));
            self.edges
                .retain(|e| !doomed.contains(&e.from_node) && !doomed.contains(&e.to_node));
            self.selected_nodes.clear();
            self.prune_markdown_cache();
            self.emit_board(cx);
            cx.notify();
        } else if let Some(edge_id) = self.selected_edge.take() {
            self.push_undo();
            self.edges.retain(|e| e.id != edge_id);
            self.emit_board(cx);
            cx.notify();
        } else if let Some(shape_id) = self.selected_shape.take()
            && let Some(pos) = self.shapes.iter().position(|s| s.id == shape_id)
        {
            self.push_undo();
            self.shapes.remove(pos);
            if self.board_mode {
                self.emit_board(cx);
            } else {
                cx.emit(CanvasEvent::Shapes {
                    added: Vec::new(),
                    changed: Vec::new(),
                    removed: vec![shape_id],
                });
            }
            cx.notify();
        }
    }

    fn duplicate_selection(&mut self, cx: &mut Context<Self>) {
        if !self.can_edit() || self.selected_nodes.is_empty() {
            return;
        }
        let originals: Vec<CanvasNode> = self
            .nodes
            .iter()
            .filter(|n| self.selected_nodes.contains(&n.id))
            .cloned()
            .collect();
        if originals.is_empty() {
            return;
        }
        self.push_undo();
        let mut id_map: HashMap<String, String> = HashMap::new();
        let mut new_selected = Vec::new();
        for mut n in originals {
            let old_id = n.id.clone();
            let new_id = self.next_uid(n.kind.as_str());
            n.id = new_id.clone();
            n.x += 28.;
            n.y += 28.;
            id_map.insert(old_id, new_id.clone());
            new_selected.push(new_id);
            if n.kind == NodeKind::Group {
                self.nodes.insert(0, n);
            } else {
                self.nodes.push(n);
            }
        }
        let cloned_edges: Vec<CanvasEdge> = self
            .edges
            .iter()
            .filter_map(|e| {
                let from = id_map.get(&e.from_node)?.clone();
                let to = id_map.get(&e.to_node)?.clone();
                let mut ne = e.clone();
                ne.from_node = from;
                ne.to_node = to;
                Some(ne)
            })
            .collect();
        for mut ne in cloned_edges {
            ne.id = self.next_uid("edge");
            self.edges.push(ne);
        }
        self.selected_nodes = new_selected;
        self.emit_board(cx);
        cx.notify();
    }

    fn active_selection_color(&self) -> Option<Option<&str>> {
        if let Some(first_id) = self.selected_nodes.first() {
            return self
                .nodes
                .iter()
                .find(|n| &n.id == first_id)
                .map(|n| n.color.as_deref());
        }
        if let Some(eid) = &self.selected_edge {
            return self
                .edges
                .iter()
                .find(|e| &e.id == eid)
                .map(|e| e.color.as_deref());
        }
        None
    }

    fn set_selection_color(&mut self, color: Option<String>, cx: &mut Context<Self>) {
        if !self.can_edit() {
            return;
        }
        if !self.selected_nodes.is_empty() {
            self.push_undo();
            for n in &mut self.nodes {
                if self.selected_nodes.contains(&n.id) {
                    n.color = color.clone();
                }
            }
            self.emit_board(cx);
            cx.notify();
        } else if let Some(edge_id) = self.selected_edge.clone()
            && self.edges.iter().any(|e| e.id == edge_id)
        {
            self.push_undo();
            if let Some(edge) = self.edges.iter_mut().find(|e| e.id == edge_id) {
                edge.color = color;
            }
            self.emit_board(cx);
            cx.notify();
        }
    }

    fn apply_align(&mut self, op: AlignOp, cx: &mut Context<Self>) {
        if !self.can_edit() || self.selected_nodes.len() < 2 {
            return;
        }
        self.push_undo();
        if align_nodes(&mut self.nodes, &self.selected_nodes, op) {
            self.emit_board(cx);
            cx.notify();
        }
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        if !self.can_edit() {
            return;
        }
        let Some(prev) = self.undo_stack.pop() else {
            return;
        };
        self.redo_stack.push(self.snapshot());
        self.nodes = prev.nodes;
        self.edges = prev.edges;
        self.shapes = prev.shapes;
        self.selected_nodes.clear();
        self.selected_edge = None;
        self.show_color_palette = false;
        self.prune_markdown_cache();
        self.emit_board(cx);
        cx.notify();
    }

    fn redo(&mut self, cx: &mut Context<Self>) {
        if !self.can_edit() {
            return;
        }
        let Some(next) = self.redo_stack.pop() else {
            return;
        };
        self.undo_stack.push(self.snapshot());
        self.nodes = next.nodes;
        self.edges = next.edges;
        self.shapes = next.shapes;
        self.selected_nodes.clear();
        self.selected_edge = None;
        self.show_color_palette = false;
        self.prune_markdown_cache();
        self.emit_board(cx);
        cx.notify();
    }

    fn move_set_for(&self, base_ids: &[String]) -> Vec<String> {
        let mut ids = base_ids.to_vec();
        let groups: Vec<&CanvasNode> = self
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Group && base_ids.contains(&n.id))
            .collect();
        if !groups.is_empty() {
            for n in &self.nodes {
                if n.kind != NodeKind::Group && !ids.contains(&n.id) {
                    let (cx, cy) = n.center();
                    if groups.iter().any(|g| g.contains(cx, cy)) {
                        ids.push(n.id.clone());
                    }
                }
            }
        }
        ids
    }

    fn on_scroll_wheel(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(20.));
        if event.modifiers.control || event.modifiers.platform || self.space_held {
            let dy = f32::from(delta.y).clamp(-80., 80.);
            let factor = (1. + dy * 0.0045).clamp(0.75, 1.35);
            self.zoom_at(factor, event.position, cx);
        } else if event.modifiers.shift {
            // Only map vertical wheel to horizontal pan when the platform has not
            // already converted Shift+wheel into `delta.x`.
            let dx = f32::from(delta.x);
            let dy = f32::from(delta.y);
            if dx.abs() < 0.01 {
                self.pan.0 += dy;
            } else {
                self.pan.0 += dx;
                self.pan.1 += dy;
            }
            cx.notify();
        } else {
            self.pan.0 += f32::from(delta.x);
            self.pan.1 += f32::from(delta.y);
            cx.notify();
        }
    }

    fn on_surface_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_inline_edit(cx);
        self.show_help = false;
        self.show_color_palette = false;
        window.focus(&self.focus, cx);

        if event.button == MouseButton::Middle || self.space_held || self.active_tool == Tool::Pan {
            self.dragging = Some(Dragging::Pan {
                last: event.position,
            });
            cx.notify();
            return;
        }

        let (x, y) = self.to_canvas(event.position);
        let editable = self.can_edit();

        if self.board_mode && self.active_tool == Tool::Select {
            if let Some(edge) = self
                .edges
                .iter()
                .rev()
                .find(|e| e.hit(x, y, self.zoom, &self.nodes))
                .cloned()
            {
                self.selected_edge = Some(edge.id.clone());
                self.selected_nodes.clear();
                self.selected_shape = None;
                if event.click_count == 2 && editable {
                    self.start_inline_edit(
                        InlineEditTarget::EdgeLabel(edge.id),
                        edge.label.unwrap_or_default(),
                        false,
                        window,
                        cx,
                    );
                } else {
                    cx.notify();
                }
                return;
            }
            if let Some(shape) = self.shapes.iter().rev().find(|s| s.hit(x, y)) {
                let id = shape.id.clone();
                self.selected_shape = Some(id.clone());
                self.selected_nodes.clear();
                self.selected_edge = None;
                if editable {
                    self.dragging = Some(Dragging::MoveShape {
                        id,
                        last: (x, y),
                        moved: false,
                    });
                }
                cx.notify();
                return;
            }
            if event.click_count == 2 && editable {
                self.add_text_card_at(x, y, true, window, cx);
                return;
            }
            let additive = event.modifiers.shift;
            if !additive {
                self.selected_nodes.clear();
            }
            self.selected_edge = None;
            self.selected_shape = None;
            self.dragging = Some(Dragging::Marquee {
                start: (x, y),
                current: (x, y),
                additive,
            });
            cx.notify();
            return;
        }

        if !editable {
            return;
        }

        match self.active_tool {
            Tool::Select => {
                let hit = self
                    .shapes
                    .iter()
                    .rev()
                    .find(|s| s.hit(x, y))
                    .map(|s| s.id.clone());
                self.selected_shape = hit.clone();
                if let Some(id) = hit {
                    self.dragging = Some(Dragging::MoveShape {
                        id,
                        last: (x, y),
                        moved: false,
                    });
                }
                cx.notify();
            }
            Tool::Eraser => {
                if let Some(pos) = self.shapes.iter().rposition(|s| s.hit(x, y)) {
                    self.push_undo();
                    let removed = self.shapes.remove(pos).id;
                    if self.selected_shape.as_deref() == Some(&removed) {
                        self.selected_shape = None;
                    }
                    if self.board_mode {
                        self.emit_board(cx);
                    } else {
                        cx.emit(CanvasEvent::Shapes {
                            added: Vec::new(),
                            changed: Vec::new(),
                            removed: vec![removed],
                        });
                    }
                    cx.notify();
                }
            }
            Tool::Text => {
                if self.board_mode {
                    self.add_text_card_at(x, y, true, window, cx);
                    self.active_tool = Tool::Select;
                } else {
                    let id = self.next_uid("s");
                    let shape = Shape {
                        id,
                        kind: ShapeKind::Text,
                        points: Vec::new(),
                        x,
                        y,
                        width: 120.,
                        height: 24.,
                        stroke: None,
                        fill: None,
                        stroke_width: 1.,
                        text: Some(tr("canvas.tool.text").to_string()),
                        src: None,
                    };
                    self.shapes.push(shape.clone());
                    cx.emit(CanvasEvent::Shapes {
                        added: vec![shape.to_json()],
                        changed: Vec::new(),
                        removed: Vec::new(),
                    });
                    cx.notify();
                }
            }
            tool => {
                let kind = match tool {
                    Tool::Pen => ShapeKind::Path,
                    Tool::Line => ShapeKind::Line,
                    Tool::Arrow => ShapeKind::Arrow,
                    Tool::Rect => ShapeKind::Rect,
                    Tool::Ellipse => ShapeKind::Ellipse,
                    _ => return,
                };
                let id = self.next_uid("s");
                let shape = Shape {
                    id,
                    kind,
                    points: if matches!(kind, ShapeKind::Path | ShapeKind::Line | ShapeKind::Arrow)
                    {
                        vec![(x, y), (x, y)]
                    } else {
                        Vec::new()
                    },
                    x,
                    y,
                    width: 0.,
                    height: 0.,
                    stroke: None,
                    fill: None,
                    stroke_width: 2.,
                    text: None,
                    src: None,
                };
                self.dragging = Some(Dragging::Draw {
                    shape,
                    anchor: (x, y),
                });
                cx.notify();
            }
        }
    }

    fn on_node_down(
        &mut self,
        id: String,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editor.as_ref().is_some_and(|e| match &e.target {
            InlineEditTarget::NodeText(eid) | InlineEditTarget::GroupLabel(eid) => eid == &id,
            _ => false,
        }) {
            return;
        }
        self.commit_inline_edit(cx);
        self.show_help = false;
        window.focus(&self.focus, cx);

        if event.button == MouseButton::Middle || self.space_held || self.active_tool == Tool::Pan {
            self.dragging = Some(Dragging::Pan {
                last: event.position,
            });
            cx.notify();
            return;
        }
        if self.active_tool != Tool::Select {
            return;
        }

        let editable = self.can_edit();

        // Double-click: open File node even in read-only mode; edit Text/Group when editable.
        if event.click_count == 2
            && let Some(node) = self.nodes.iter().find(|n| n.id == id).cloned()
        {
            match node.kind {
                NodeKind::File => {
                    if let Some(doc) = node.file {
                        cx.emit(CanvasEvent::OpenDocument(doc));
                    }
                    return;
                }
                NodeKind::Text if editable => {
                    self.start_inline_edit(
                        InlineEditTarget::NodeText(id),
                        node.text.unwrap_or_default(),
                        true,
                        window,
                        cx,
                    );
                    return;
                }
                NodeKind::Group if editable => {
                    self.start_inline_edit(
                        InlineEditTarget::GroupLabel(id),
                        node.label.unwrap_or_default(),
                        false,
                        window,
                        cx,
                    );
                    return;
                }
                _ => {}
            }
        }

        self.selected_edge = None;
        self.selected_shape = None;
        self.show_color_palette = false;
        if event.modifiers.shift {
            if let Some(pos) = self.selected_nodes.iter().position(|n| n == &id) {
                self.selected_nodes.remove(pos);
            } else {
                self.selected_nodes.push(id.clone());
            }
        } else if !self.selected_nodes.contains(&id) {
            self.selected_nodes = vec![id.clone()];
        }

        if editable && !self.selected_nodes.is_empty() {
            // Alt + drag duplicates the selected node(s) AND any cards inside selected groups.
            if event.modifiers.alt {
                let source_ids = self.move_set_for(&self.selected_nodes);
                let originals: Vec<CanvasNode> = self
                    .nodes
                    .iter()
                    .filter(|n| source_ids.contains(&n.id))
                    .cloned()
                    .collect();
                if !originals.is_empty() {
                    self.push_undo();
                    let mut id_map: HashMap<String, String> = HashMap::new();
                    let mut dup_ids = Vec::new();
                    for mut n in originals {
                        let old_id = n.id.clone();
                        let new_id = self.next_uid(n.kind.as_str());
                        n.id = new_id.clone();
                        id_map.insert(old_id, new_id.clone());
                        dup_ids.push(new_id);
                        if n.kind == NodeKind::Group {
                            self.nodes.insert(0, n);
                        } else {
                            self.nodes.push(n);
                        }
                    }
                    let cloned_edges: Vec<CanvasEdge> = self
                        .edges
                        .iter()
                        .filter_map(|e| {
                            let from = id_map.get(&e.from_node)?.clone();
                            let to = id_map.get(&e.to_node)?.clone();
                            let mut ne = e.clone();
                            ne.from_node = from;
                            ne.to_node = to;
                            Some(ne)
                        })
                        .collect();
                    for mut ne in cloned_edges {
                        ne.id = self.next_uid("edge");
                        self.edges.push(ne);
                    }
                    self.selected_nodes = dup_ids;
                    let ids = self.move_set_for(&self.selected_nodes);
                    let (x, y) = self.to_canvas(event.position);
                    self.dragging = Some(Dragging::MoveNodes {
                        ids,
                        last: (x, y),
                        moved: true,
                    });
                    cx.notify();
                    return;
                }
            }
            let ids = self.move_set_for(&self.selected_nodes);
            let (x, y) = self.to_canvas(event.position);
            self.dragging = Some(Dragging::MoveNodes {
                ids,
                last: (x, y),
                moved: false,
            });
        }
        cx.notify();
    }

    fn snap_target_for(
        &self,
        cursor: (f32, f32),
        exclude_node: &str,
    ) -> Option<(String, EdgeSide)> {
        let pad = (14. / self.zoom).clamp(8., 28.);
        self.nodes
            .iter()
            .rev()
            .find(|n| {
                n.id != exclude_node
                    && cursor.0 >= n.x - pad
                    && cursor.0 <= n.x + n.width + pad
                    && cursor.1 >= n.y - pad
                    && cursor.1 <= n.y + n.height + pad
            })
            .map(|n| (n.id.clone(), n.nearest_side(cursor.0, cursor.1)))
    }

    fn on_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(mut drag) = self.dragging.take() else {
            return;
        };
        self.snap_guides.clear();
        match &mut drag {
            Dragging::Pan { last } => {
                self.pan.0 += f32::from(event.position.x - last.x);
                self.pan.1 += f32::from(event.position.y - last.y);
                *last = event.position;
            }
            Dragging::MoveNodes { ids, last, moved } => {
                let (x, y) = self.to_canvas(event.position);
                let (mut dx, mut dy) = (x - last.0, y - last.1);
                if dx.abs() > 0.1 || dy.abs() > 0.1 {
                    if !*moved {
                        self.push_undo();
                        *moved = true;
                    }
                    let mut snapped_x = false;
                    let mut snapped_y = false;
                    let thresh = (7. / self.zoom).clamp(4., 14.);
                    if self.snap_to_objects && !event.modifiers.alt && ids.len() == 1 {
                        let moving_id = &ids[0];
                        if let Some(moving) = self.nodes.iter().find(|n| &n.id == moving_id) {
                            let mx0 = moving.x + dx;
                            let mx1 = mx0 + moving.width;
                            let mxc = mx0 + moving.width * 0.5;
                            let my0 = moving.y + dy;
                            let my1 = my0 + moving.height;
                            let myc = my0 + moving.height * 0.5;
                            let mut best_x: Option<(f32, f32, f32)> = None;
                            let mut best_y: Option<(f32, f32, f32)> = None;
                            for other in &self.nodes {
                                if &other.id == moving_id {
                                    continue;
                                }
                                let oxs =
                                    [other.x, other.x + other.width * 0.5, other.x + other.width];
                                let mxs = [mx0, mxc, mx1];
                                for &ox in &oxs {
                                    for &mx in &mxs {
                                        let diff = (mx - ox).abs();
                                        if diff < thresh && best_x.is_none_or(|(d, _, _)| diff < d)
                                        {
                                            best_x = Some((diff, ox - mx, ox));
                                        }
                                    }
                                }
                                let oys = [
                                    other.y,
                                    other.y + other.height * 0.5,
                                    other.y + other.height,
                                ];
                                let mys = [my0, myc, my1];
                                for &oy in &oys {
                                    for &my in &mys {
                                        let diff = (my - oy).abs();
                                        if diff < thresh && best_y.is_none_or(|(d, _, _)| diff < d)
                                        {
                                            best_y = Some((diff, oy - my, oy));
                                        }
                                    }
                                }
                            }
                            if let Some((_, adj, guide)) = best_x {
                                dx += adj;
                                snapped_x = true;
                                self.snap_guides.push((Some(guide), None));
                            }
                            if let Some((_, adj, guide)) = best_y {
                                dy += adj;
                                snapped_y = true;
                                self.snap_guides.push((None, Some(guide)));
                            }
                        }
                    }
                    if self.snap_to_grid
                        && !event.modifiers.alt
                        && let Some(first) = self.nodes.iter().find(|n| ids.contains(&n.id))
                    {
                        if !snapped_x {
                            dx = ((first.x + dx) / 24.).round() * 24. - first.x;
                        }
                        if !snapped_y {
                            dy = ((first.y + dy) / 24.).round() * 24. - first.y;
                        }
                    }
                    for n in &mut self.nodes {
                        if ids.contains(&n.id) {
                            n.x += dx;
                            n.y += dy;
                        }
                    }
                    *last = (last.0 + dx, last.1 + dy);
                }
            }
            Dragging::ResizeNode {
                id,
                handle,
                start_mouse,
                orig,
                moved,
            } => {
                let (x, y) = self.to_canvas(event.position);
                let dx = x - start_mouse.0;
                let dy = y - start_mouse.1;
                if !*moved && (dx.abs() > 1. || dy.abs() > 1.) {
                    self.push_undo();
                    *moved = true;
                }
                let snap_grid = self.snap_to_grid && !event.modifiers.alt;
                let snap_obj = self.snap_to_objects && !event.modifiers.alt;
                let thresh = (7. / self.zoom).clamp(4., 14.);
                let other_xs: Vec<f32> = if snap_obj {
                    self.nodes
                        .iter()
                        .filter(|n| &n.id != id)
                        .flat_map(|n| [n.x, n.x + n.width])
                        .collect()
                } else {
                    Vec::new()
                };
                let other_ys: Vec<f32> = if snap_obj {
                    self.nodes
                        .iter()
                        .filter(|n| &n.id != id)
                        .flat_map(|n| [n.y, n.y + n.height])
                        .collect()
                } else {
                    Vec::new()
                };
                let mut guides = Vec::new();
                if let Some(node) = self.nodes.iter_mut().find(|n| &n.id == id) {
                    let min_w = if node.kind == NodeKind::Group {
                        180.
                    } else {
                        120.
                    };
                    let min_h = if node.kind == NodeKind::Group {
                        120.
                    } else {
                        60.
                    };
                    let (ox, oy, ow, oh) = *orig;
                    let mut nx = ox;
                    let mut ny = oy;
                    let mut nw = ow;
                    let mut nh = oh;
                    match handle {
                        ResizeHandle::E | ResizeHandle::Ne | ResizeHandle::Se => {
                            let mut right = ox + (ow + dx).max(min_w);
                            if let Some(&gx) =
                                other_xs.iter().find(|&&v| (v - right).abs() < thresh)
                            {
                                right = gx;
                                guides.push((Some(gx), None));
                            } else if snap_grid {
                                right = (right / 24.).round() * 24.;
                            }
                            nw = (right - ox).max(min_w);
                        }
                        ResizeHandle::W | ResizeHandle::Nw | ResizeHandle::Sw => {
                            let right = ox + ow;
                            let mut left = right - (ow - dx).max(min_w);
                            if let Some(&gx) = other_xs.iter().find(|&&v| (v - left).abs() < thresh)
                            {
                                left = gx;
                                guides.push((Some(gx), None));
                            } else if snap_grid {
                                left = (left / 24.).round() * 24.;
                            }
                            nw = (right - left).max(min_w);
                            nx = right - nw;
                        }
                        _ => {}
                    }
                    match handle {
                        ResizeHandle::S | ResizeHandle::Se | ResizeHandle::Sw => {
                            let mut bottom = oy + (oh + dy).max(min_h);
                            if let Some(&gy) =
                                other_ys.iter().find(|&&v| (v - bottom).abs() < thresh)
                            {
                                bottom = gy;
                                guides.push((None, Some(gy)));
                            } else if snap_grid {
                                bottom = (bottom / 24.).round() * 24.;
                            }
                            nh = (bottom - oy).max(min_h);
                        }
                        ResizeHandle::N | ResizeHandle::Ne | ResizeHandle::Nw => {
                            let bottom = oy + oh;
                            let mut top = bottom - (oh - dy).max(min_h);
                            if let Some(&gy) = other_ys.iter().find(|&&v| (v - top).abs() < thresh)
                            {
                                top = gy;
                                guides.push((None, Some(gy)));
                            } else if snap_grid {
                                top = (top / 24.).round() * 24.;
                            }
                            nh = (bottom - top).max(min_h);
                            ny = bottom - nh;
                        }
                        _ => {}
                    }
                    node.x = nx;
                    node.y = ny;
                    node.width = nw;
                    node.height = nh;
                }
                self.snap_guides.extend(guides);
            }
            Dragging::ConnectEdge {
                from_node,
                cursor,
                snap_target,
                ..
            } => {
                *cursor = self.to_canvas(event.position);
                *snap_target = self.snap_target_for(*cursor, from_node);
            }
            Dragging::ReconnectEdge {
                edge_id,
                moving_from,
                cursor,
                snap_target,
            } => {
                *cursor = self.to_canvas(event.position);
                let anchor_node = self
                    .edges
                    .iter()
                    .find(|e| &e.id == edge_id)
                    .map(|e| {
                        if *moving_from {
                            e.to_node.clone()
                        } else {
                            e.from_node.clone()
                        }
                    })
                    .unwrap_or_default();
                *snap_target = self.snap_target_for(*cursor, &anchor_node);
            }
            Dragging::SpawnFromDock {
                start_screen,
                cursor,
                dragged,
                ..
            } => {
                let dist = f32::from(event.position.x - start_screen.x)
                    .hypot(f32::from(event.position.y - start_screen.y));
                if dist > 8. {
                    *dragged = true;
                }
                *cursor = self.to_canvas(event.position);
            }
            Dragging::Marquee { current, .. } => {
                *current = self.to_canvas(event.position);
            }
            Dragging::MoveShape { id, last, moved } => {
                let (x, y) = self.to_canvas(event.position);
                let (dx, dy) = (x - last.0, y - last.1);
                if dx.abs() > 0.1 || dy.abs() > 0.1 {
                    if !*moved && self.board_mode {
                        self.push_undo();
                    }
                    if let Some(shape) = self.shapes.iter_mut().find(|s| s.id == *id) {
                        shape.translate(dx, dy);
                    }
                    *last = (x, y);
                    *moved = true;
                }
            }
            Dragging::Draw { shape, anchor } => {
                let (x, y) = self.to_canvas(event.position);
                match shape.kind {
                    ShapeKind::Path => shape.points.push((x, y)),
                    ShapeKind::Line | ShapeKind::Arrow => {
                        if shape.points.len() >= 2 {
                            shape.points[1] = (x, y);
                        }
                    }
                    ShapeKind::Rect | ShapeKind::Ellipse => {
                        shape.x = anchor.0.min(x);
                        shape.y = anchor.1.min(y);
                        shape.width = (x - anchor.0).abs();
                        shape.height = (y - anchor.1).abs();
                    }
                    _ => {}
                }
            }
        }
        self.dragging = Some(drag);
        cx.notify();
    }

    fn on_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.snap_guides.clear();
        let Some(drag) = self.dragging.take() else {
            return;
        };
        match drag {
            Dragging::Pan { .. } => {}
            Dragging::MoveNodes { moved, .. } | Dragging::ResizeNode { moved, .. } => {
                if moved {
                    self.emit_board(cx);
                }
            }
            Dragging::ConnectEdge {
                from_node,
                from_side,
                cursor,
                snap_target,
            } => {
                if let Some((target_id, to_side)) = snap_target {
                    self.push_undo();
                    let edge_id = self.next_uid("edge");
                    self.edges.push(CanvasEdge {
                        id: edge_id.clone(),
                        from_node,
                        from_side,
                        to_node: target_id,
                        to_side,
                        from_end: "none".to_owned(),
                        to_end: "arrow".to_owned(),
                        color: None,
                        label: None,
                    });
                    self.selected_edge = Some(edge_id);
                    self.selected_nodes.clear();
                    self.show_color_palette = false;
                    self.emit_board(cx);
                } else if self.can_edit()
                    && let Some(src) = self.nodes.iter().find(|n| n.id == from_node).cloned()
                {
                    let p0 = src.side_point(from_side);
                    let drag_dist = (cursor.0 - p0.0).hypot(cursor.1 - p0.1);
                    let min_dist = (28. / self.zoom).clamp(12., 80.);
                    if drag_dist >= min_dist {
                        // Drop on empty canvas: auto-create connected card and start editing!
                        let card_w = 260.;
                        let card_h = 140.;
                        let to_side = from_side.opposite();
                        let (nx, ny) = match to_side {
                            EdgeSide::Left => (cursor.0, cursor.1 - card_h * 0.5),
                            EdgeSide::Right => (cursor.0 - card_w, cursor.1 - card_h * 0.5),
                            EdgeSide::Top => (cursor.0 - card_w * 0.5, cursor.1),
                            EdgeSide::Bottom => (cursor.0 - card_w * 0.5, cursor.1 - card_h),
                        };
                        self.push_undo();
                        let card_id = self.next_uid("card");
                        self.nodes.push(CanvasNode {
                            id: card_id.clone(),
                            kind: NodeKind::Text,
                            x: self.snap_grid_val(nx.round()),
                            y: self.snap_grid_val(ny.round()),
                            width: card_w,
                            height: card_h,
                            color: None,
                            text: Some(String::new()),
                            file: None,
                            title: None,
                            preview: None,
                            label: None,
                        });
                        let edge_id = self.next_uid("edge");
                        self.edges.push(CanvasEdge {
                            id: edge_id,
                            from_node,
                            from_side,
                            to_node: card_id.clone(),
                            to_side,
                            from_end: "none".to_owned(),
                            to_end: "arrow".to_owned(),
                            color: None,
                            label: None,
                        });
                        self.selected_nodes = vec![card_id.clone()];
                        self.selected_edge = None;
                        self.show_color_palette = false;
                        self.emit_board(cx);
                        self.start_inline_edit(
                            InlineEditTarget::NodeText(card_id),
                            String::new(),
                            true,
                            window,
                            cx,
                        );
                        return;
                    }
                }
            }
            Dragging::ReconnectEdge {
                edge_id,
                moving_from,
                snap_target,
                ..
            } => {
                if let Some((target_id, side)) = snap_target {
                    self.push_undo();
                    if let Some(edge) = self.edges.iter_mut().find(|e| e.id == edge_id) {
                        if moving_from {
                            edge.from_node = target_id;
                            edge.from_side = side;
                        } else {
                            edge.to_node = target_id;
                            edge.to_side = side;
                        }
                    }
                    self.emit_board(cx);
                }
            }
            Dragging::SpawnFromDock {
                kind,
                cursor,
                dragged,
                ..
            } => {
                let (x, y) = if dragged {
                    cursor
                } else {
                    self.viewport_center_canvas()
                };
                match kind {
                    NodeKind::Text => {
                        self.add_text_card_at(x, y, true, window, cx);
                        return;
                    }
                    NodeKind::Group => {
                        self.add_group_at(x, y, cx);
                        return;
                    }
                    NodeKind::File => {
                        cx.emit(CanvasEvent::RequestAddFile {
                            pos: Some((x, y)),
                            force_open: dragged,
                        });
                    }
                }
            }
            Dragging::Marquee {
                start,
                current,
                additive,
            } => {
                let rx = start.0.min(current.0);
                let ry = start.1.min(current.1);
                let rw = (current.0 - start.0).abs();
                let rh = (current.1 - start.1).abs();
                if rw > 4. || rh > 4. {
                    let hit: Vec<String> = self
                        .nodes
                        .iter()
                        .filter(|n| n.intersects_rect(rx, ry, rw, rh))
                        .map(|n| n.id.clone())
                        .collect();
                    if additive {
                        for id in hit {
                            if !self.selected_nodes.contains(&id) {
                                self.selected_nodes.push(id);
                            }
                        }
                    } else {
                        self.selected_nodes = hit;
                    }
                }
            }
            Dragging::MoveShape { id, moved, .. } => {
                if moved {
                    if self.board_mode {
                        self.emit_board(cx);
                    } else if let Some(shape) = self.shapes.iter().find(|s| s.id == id) {
                        cx.emit(CanvasEvent::Shapes {
                            added: Vec::new(),
                            changed: vec![shape.to_json()],
                            removed: Vec::new(),
                        });
                    }
                }
            }
            Dragging::Draw { shape, .. } => {
                if self.board_mode {
                    self.push_undo();
                }
                self.shapes.push(shape.clone());
                if self.board_mode {
                    self.emit_board(cx);
                } else {
                    cx.emit(CanvasEvent::Shapes {
                        added: vec![shape.to_json()],
                        changed: Vec::new(),
                        removed: Vec::new(),
                    });
                }
            }
        }
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.editor.is_some() {
            if event.keystroke.key == "escape" {
                self.commit_inline_edit(cx);
            }
            return;
        }
        let primary = event.keystroke.modifiers.platform || event.keystroke.modifiers.control;
        let editable = self.can_edit();
        match event.keystroke.key.as_str() {
            "space" | " " if !primary => {
                if !self.space_held {
                    self.space_held = true;
                    cx.notify();
                }
            }
            "1" | "!" if event.keystroke.modifiers.shift && !primary => {
                self.fit_to_view(cx);
            }
            "2" | "@" | "\"" if event.keystroke.modifiers.shift && !primary => {
                self.fit_selection_to_view(cx);
            }
            "0" if primary => {
                let center = self.viewport_center_screen();
                let factor = 1. / self.zoom;
                self.zoom_at(factor, center, cx);
            }
            "=" | "+" if primary => {
                let center = self.viewport_center_screen();
                self.zoom_at(1.25, center, cx);
            }
            "-" if primary => {
                let center = self.viewport_center_screen();
                self.zoom_at(1. / 1.25, center, cx);
            }
            "z" if primary && event.keystroke.modifiers.shift => self.redo(cx),
            "y" if primary => self.redo(cx),
            "z" if primary => self.undo(cx),
            "a" if primary && self.board_mode => {
                self.selected_nodes = self.nodes.iter().map(|n| n.id.clone()).collect();
                self.selected_edge = None;
                cx.notify();
            }
            "c" if primary && self.board_mode => {
                self.clipboard = self
                    .nodes
                    .iter()
                    .filter(|n| self.selected_nodes.contains(&n.id))
                    .cloned()
                    .collect();
                self.clipboard_edges = self
                    .edges
                    .iter()
                    .filter(|e| {
                        self.selected_nodes.contains(&e.from_node)
                            && self.selected_nodes.contains(&e.to_node)
                    })
                    .cloned()
                    .collect();
            }
            "v" if primary && self.board_mode && !self.clipboard.is_empty() && editable => {
                self.push_undo();
                let mut id_map: HashMap<String, String> = HashMap::new();
                let mut pasted = Vec::new();
                for mut n in self.clipboard.clone() {
                    let old_id = n.id.clone();
                    let id = self.next_uid(n.kind.as_str());
                    n.id = id.clone();
                    n.x += 32.;
                    n.y += 32.;
                    id_map.insert(old_id, id.clone());
                    pasted.push(id);
                    if n.kind == NodeKind::Group {
                        self.nodes.insert(0, n);
                    } else {
                        self.nodes.push(n);
                    }
                }
                for e in self.clipboard_edges.clone() {
                    if let (Some(from), Some(to)) =
                        (id_map.get(&e.from_node), id_map.get(&e.to_node))
                    {
                        let mut ne = e;
                        ne.id = self.next_uid("edge");
                        ne.from_node = from.clone();
                        ne.to_node = to.clone();
                        self.edges.push(ne);
                    }
                }
                self.selected_nodes = pasted;
                self.emit_board(cx);
                cx.notify();
            }
            "d" if primary && self.board_mode => self.duplicate_selection(cx),
            "escape" => {
                self.selected_nodes.clear();
                self.selected_edge = None;
                self.selected_shape = None;
                self.show_color_palette = false;
                self.show_help = false;
                self.active_tool = Tool::Select;
                cx.notify();
            }
            "backspace" | "delete" => self.delete_selection(cx),
            "left" | "right" | "up" | "down" if editable => {
                let step = if event.keystroke.modifiers.shift {
                    20.
                } else {
                    10.
                };
                let (dx, dy) = match event.keystroke.key.as_str() {
                    "left" => (-step, 0.),
                    "right" => (step, 0.),
                    "up" => (0., -step),
                    "down" => (0., step),
                    _ => (0., 0.),
                };
                if !self.selected_nodes.is_empty() {
                    self.push_undo();
                    let ids = self.move_set_for(&self.selected_nodes);
                    for n in &mut self.nodes {
                        if ids.contains(&n.id) {
                            n.x += dx;
                            n.y += dy;
                        }
                    }
                    self.emit_board(cx);
                    cx.notify();
                } else if let Some(selected) = self.selected_shape.clone()
                    && let Some(shape) = self.shapes.iter_mut().find(|s| s.id == selected)
                {
                    shape.translate(dx, dy);
                    let updated = shape.to_json();
                    if self.board_mode {
                        self.emit_board(cx);
                    } else {
                        cx.emit(CanvasEvent::Shapes {
                            added: Vec::new(),
                            changed: vec![updated],
                            removed: Vec::new(),
                        });
                    }
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    fn on_key_up(&mut self, event: &KeyUpEvent, cx: &mut Context<Self>) {
        if matches!(event.keystroke.key.as_str(), "space" | " ") && self.space_held {
            self.space_held = false;
            cx.notify();
        }
    }

    fn markdown_state(
        &self,
        key: &str,
        source: &str,
        cx: &mut Context<Self>,
    ) -> Entity<TextViewState> {
        let mut cache = self.markdown_cache.borrow_mut();
        match cache.get(key) {
            Some((known, state)) if known == source => state.clone(),
            Some((_, state)) => {
                let state = state.clone();
                state.update(cx, |s, cx| s.set_text(source, cx));
                cache.insert(key.to_owned(), (source.to_owned(), state.clone()));
                state
            }
            None => {
                let state = cx.new(|cx| TextViewState::markdown(source, cx));
                cache.insert(key.to_owned(), (source.to_owned(), state.clone()));
                state
            }
        }
    }
}

impl Render for PluginCanvas {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.space_held && !self.focus.is_focused(window) {
            self.space_held = false;
        }
        let mut all_shapes = self.shapes.clone();
        if let Some(Dragging::Draw { shape, .. }) = &self.dragging {
            all_shapes.push(shape.clone());
        }
        let text_shapes: Vec<(String, f32, f32, String)> = all_shapes
            .iter()
            .filter(|s| s.kind == ShapeKind::Text)
            .filter_map(|s| Some((s.id.clone(), s.x, s.y, s.text.clone()?)))
            .collect();

        let nodes_paint = self.nodes.clone();
        let edges_paint = self.edges.clone();
        let selected_edge_paint = self.selected_edge.clone();
        let selected_shape_paint = self.selected_shape.clone();
        let pan = self.pan;
        let zoom = self.zoom;
        let default_stroke = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let border_color = cx.theme().border;
        let accent = cx.theme().primary;
        let bg = cx.theme().background;
        let popover_bg = cx.theme().popover;
        let secondary_bg = cx.theme().secondary;
        let radius_lg = cx.theme().radius_lg;
        let viewport_cell = self.viewport.clone();
        let snap_guides = self.snap_guides.clone();

        let editable = self.can_edit();
        let snap_port_highlight: Option<(String, EdgeSide)> = match &self.dragging {
            Some(Dragging::ConnectEdge { snap_target, .. })
            | Some(Dragging::ReconnectEdge { snap_target, .. }) => snap_target.clone(),
            _ => None,
        };
        let preview_edge = match &self.dragging {
            Some(Dragging::ConnectEdge {
                from_node,
                from_side,
                cursor,
                snap_target,
            }) => self.nodes.iter().find(|n| &n.id == from_node).map(|n| {
                let p0 = n.side_point(*from_side);
                let (p3, to_normal) = if let Some((tid, tside)) = snap_target
                    && let Some(tn) = self.nodes.iter().find(|x| &x.id == tid)
                {
                    (tn.side_point(*tside), Some(tside.normal()))
                } else {
                    (*cursor, None)
                };
                let dist = ((p3.0 - p0.0).hypot(p3.1 - p0.1) * 0.45).clamp(32., 160.);
                let (nx0, ny0) = from_side.normal();
                let c1 = (p0.0 + nx0 * dist, p0.1 + ny0 * dist);
                let c2 = match to_normal {
                    Some((nx1, ny1)) => (p3.0 + nx1 * dist, p3.1 + ny1 * dist),
                    None => p3,
                };
                (p0, c1, c2, p3, false, true)
            }),
            Some(Dragging::ReconnectEdge {
                edge_id,
                moving_from,
                cursor,
                snap_target,
            }) => self
                .edges
                .iter()
                .find(|e| &e.id == edge_id)
                .and_then(|edge| {
                    let (anchor_node_id, anchor_side) = if *moving_from {
                        (&edge.to_node, edge.to_side)
                    } else {
                        (&edge.from_node, edge.from_side)
                    };
                    let anchor_node = self.nodes.iter().find(|n| &n.id == anchor_node_id)?;
                    let anchor_pt = anchor_node.side_point(anchor_side);
                    let (moving_pt, moving_normal) = if let Some((tid, tside)) = snap_target
                        && let Some(tn) = self.nodes.iter().find(|x| &x.id == tid)
                    {
                        (tn.side_point(*tside), Some(tside.normal()))
                    } else {
                        (*cursor, None)
                    };
                    let (p0, p3, n0, n1) = if *moving_from {
                        (
                            moving_pt,
                            anchor_pt,
                            moving_normal,
                            Some(anchor_side.normal()),
                        )
                    } else {
                        (
                            anchor_pt,
                            moving_pt,
                            Some(anchor_side.normal()),
                            moving_normal,
                        )
                    };
                    let dist = ((p3.0 - p0.0).hypot(p3.1 - p0.1) * 0.45).clamp(32., 160.);
                    let c1 = match n0 {
                        Some((nx, ny)) => (p0.0 + nx * dist, p0.1 + ny * dist),
                        None => p0,
                    };
                    let c2 = match n1 {
                        Some((nx, ny)) => (p3.0 + nx * dist, p3.1 + ny * dist),
                        None => p3,
                    };
                    Some((
                        p0,
                        c1,
                        c2,
                        p3,
                        edge.from_end == "arrow",
                        edge.to_end != "none",
                    ))
                }),
            _ => None,
        };
        let dock_ghost = match &self.dragging {
            Some(Dragging::SpawnFromDock {
                kind,
                cursor,
                dragged: true,
                ..
            }) => {
                let (w, h) = match kind {
                    NodeKind::Group => (440., 300.),
                    NodeKind::File => (300., 200.),
                    NodeKind::Text => (260., 140.),
                };
                Some((cursor.0 - w * 0.5, cursor.1 - h * 0.5, w, h))
            }
            _ => None,
        };
        let marquee_rect = match &self.dragging {
            Some(Dragging::Marquee { start, current, .. }) => Some((
                start.0.min(current.0),
                start.1.min(current.1),
                (current.0 - start.0).abs(),
                (current.1 - start.1).abs(),
            )),
            _ => None,
        };
        let reconnecting_edge_id: Option<String> = match &self.dragging {
            Some(Dragging::ReconnectEdge { edge_id, .. }) => Some(edge_id.clone()),
            _ => None,
        };

        let mut ordered_nodes: Vec<CanvasNode> = self.nodes.clone();
        ordered_nodes.sort_by_key(|n| if n.kind == NodeKind::Group { 0 } else { 1 });

        let single_selected_id =
            (self.selected_nodes.len() == 1).then(|| self.selected_nodes[0].clone());
        let entity_weak = cx.entity().downgrade();

        let node_elements: Vec<AnyElement> = ordered_nodes
            .into_iter()
            .map(|node| {
                let node_id = node.id.clone();
                let selected = self.selected_nodes.contains(&node_id);
                let hovered = self.hovered_node.as_deref() == Some(&node_id);
                let port_hovered = self.hovered_port.as_deref() == Some(&node_id);
                let is_snap_node = snap_port_highlight
                    .as_ref()
                    .is_some_and(|(sid, _)| sid == &node_id);
                let show_handles =
                    editable && (selected || hovered || port_hovered || is_snap_node);
                let show_resize = editable && single_selected_id.as_deref() == Some(&node_id);

                let sx = node.x * zoom + pan.0;
                let sy = node.y * zoom + pan.1;
                let sw = (node.width * zoom).max(40.);
                let sh = (node.height * zoom).max(24.);

                let node_accent = resolve_canvas_color(node.color.as_deref(), border_color);
                let card_border = if selected {
                    accent
                } else if hovered {
                    if node.color.is_some() {
                        node_accent
                    } else {
                        accent.opacity(0.55)
                    }
                } else if node.color.is_some() {
                    node_accent
                } else {
                    border_color
                };
                let card_bg = match node.kind {
                    NodeKind::Group => {
                        if node.color.is_some() {
                            node_accent.opacity(0.08)
                        } else {
                            secondary_bg.opacity(0.35)
                        }
                    }
                    NodeKind::Text | NodeKind::File => {
                        if node.color.is_some() {
                            bg.blend(node_accent.opacity(0.08))
                        } else {
                            bg
                        }
                    }
                };

                let is_editing = self.editor.as_ref().is_some_and(|e| match &e.target {
                    InlineEditTarget::NodeText(eid) | InlineEditTarget::GroupLabel(eid) => {
                        eid == &node_id
                    }
                    _ => false,
                });

                let zoom_font = px((13. * zoom).clamp(9., 18.));
                let compact_zoom = zoom < 0.45 && !is_editing;

                let body: AnyElement = match node.kind {
                    NodeKind::Group => {
                        // Exterior floating pill label above the group box (never overlaps cards).
                        let label = node
                            .label
                            .clone()
                            .unwrap_or_else(|| tr("canvas.default_group").to_string());
                        if is_editing
                            && let Some(ed) = &self.editor
                            && let InlineInput::Line(input) = &ed.input
                        {
                            div()
                                .absolute()
                                .top(px(-30.))
                                .left_0()
                                .w(px(180.))
                                .bg(popover_bg)
                                .border_1()
                                .border_color(accent)
                                .rounded(cx.theme().radius)
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(Input::new(input).xsmall())
                                .into_any_element()
                        } else {
                            let glabel_id = node_id.clone();
                            div()
                                .id(SharedString::from(format!("canvas-glabel-{node_id}")))
                                .absolute()
                                .top(px(-26.))
                                .left_0()
                                .px_2()
                                .py_0p5()
                                .rounded(cx.theme().radius)
                                .bg(if node.color.is_some() {
                                    node_accent.opacity(0.18)
                                } else {
                                    popover_bg
                                })
                                .border_1()
                                .border_color(if node.color.is_some() {
                                    node_accent.opacity(0.45)
                                } else {
                                    border_color
                                })
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if node.color.is_some() {
                                    node_accent
                                } else {
                                    muted
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        this.on_node_down(glabel_id.clone(), event, window, cx);
                                    }),
                                )
                                .child(label)
                                .into_any_element()
                        }
                    }
                    NodeKind::Text => {
                        if is_editing
                            && let Some(ed) = &self.editor
                            && let InlineInput::Area(area) = &ed.input
                        {
                            div()
                                .size_full()
                                .p_2()
                                .child(Textarea::new(area).h_full().appearance(false))
                                .into_any_element()
                        } else {
                            let md_text = node.text.clone().unwrap_or_default();
                            if md_text.trim().is_empty() {
                                div()
                                    .p_3()
                                    .text_xs()
                                    .text_color(muted)
                                    .when(editable, |d| d.child(tr("canvas.card_placeholder")))
                                    .into_any_element()
                            } else if compact_zoom {
                                let headline = md_text
                                    .lines()
                                    .find(|l| !l.trim().is_empty())
                                    .unwrap_or("")
                                    .trim_start_matches('#')
                                    .trim()
                                    .to_owned();
                                div()
                                    .size_full()
                                    .overflow_hidden()
                                    .p_2()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(default_stroke)
                                    .child(headline)
                                    .into_any_element()
                            } else {
                                let md_state = self.markdown_state(&node_id, &md_text, cx);
                                let link_cb = self.on_link.clone();
                                let mut content_box = div()
                                    .id(SharedString::from(format!("canvas-card-scroll-{node_id}")))
                                    .size_full()
                                    .p_2()
                                    .text_size(zoom_font)
                                    .child(
                                        TextView::new(&md_state)
                                            .on_link_click(move |url, _, window, cx| {
                                                link_cb(url, window, cx);
                                            })
                                            .image_source(crate::shared::links::image_source)
                                            .link_tooltip(crate::shared::links::hover_tooltip),
                                    );
                                content_box = if selected {
                                    content_box.overflow_y_scroll().on_scroll(cx.listener(
                                        |this, event: &ScrollEvent, _, cx| {
                                            if !event.modifiers.control
                                                && !event.modifiers.platform
                                                && !this.space_held
                                            {
                                                cx.stop_propagation();
                                            }
                                        },
                                    ))
                                } else {
                                    content_box.overflow_hidden()
                                };
                                content_box.into_any_element()
                            }
                        }
                    }
                    NodeKind::File => {
                        let title = node
                            .title
                            .clone()
                            .unwrap_or_else(|| tr("canvas.default_document").to_string());
                        let preview = node.preview.clone().unwrap_or_default();
                        let file_doc = node.file.clone();
                        let md_state =
                            self.markdown_state(&format!("file-{node_id}"), &preview, cx);
                        let link_cb = self.on_link.clone();
                        let mut preview_box = div()
                            .id(SharedString::from(format!("canvas-file-scroll-{node_id}")))
                            .flex_1()
                            .p_2()
                            .text_size(zoom_font)
                            .child(
                                TextView::new(&md_state)
                                    .on_link_click(move |url, _, window, cx| {
                                        link_cb(url, window, cx);
                                    })
                                    .image_source(crate::shared::links::image_source)
                                    .link_tooltip(crate::shared::links::hover_tooltip),
                            );
                        preview_box = if selected {
                            preview_box.overflow_y_scroll().on_scroll(cx.listener(
                                |this, event: &ScrollEvent, _, cx| {
                                    if !event.modifiers.control
                                        && !event.modifiers.platform
                                        && !this.space_held
                                    {
                                        cx.stop_propagation();
                                    }
                                },
                            ))
                        } else {
                            preview_box.overflow_hidden()
                        };
                        v_flex()
                            .size_full()
                            .overflow_hidden()
                            .child(
                                h_flex()
                                    .px_2()
                                    .py_1()
                                    .gap_1()
                                    .items_center()
                                    .justify_between()
                                    .border_b_1()
                                    .border_color(border_color)
                                    .bg(secondary_bg.opacity(0.6))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .truncate()
                                            .child(title),
                                    )
                                    .when_some(file_doc, |row, doc| {
                                        row.child(
                                            Button::new(SharedString::from(format!(
                                                "canvas-open-{node_id}"
                                            )))
                                            .ghost()
                                            .xsmall()
                                            .icon(IconName::ExternalLink)
                                            .tooltip(tr("canvas.open_note"))
                                            .accessibility_label(tr("canvas.open_note"))
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                cx.emit(CanvasEvent::OpenDocument(doc.clone()));
                                            })),
                                        )
                                    }),
                            )
                            .when(!compact_zoom, |v| v.child(preview_box))
                            .into_any_element()
                    }
                };

                let hover_id = node_id.clone();
                let down_id = node_id.clone();
                let ctx_node = node.clone();
                let ctx_view = entity_weak.clone();
                let ctx_editable = editable;
                let ctx_multi = self.selected_nodes.len() >= 2;
                let mut card = div()
                    .id(SharedString::from(format!("canvas-node-{node_id}")))
                    .absolute()
                    .left(px(sx))
                    .top(px(sy))
                    .w(px(sw))
                    .h(px(sh))
                    .rounded(radius_lg)
                    .border(if selected { px(2.) } else { px(1.) })
                    .border_color(card_border)
                    .bg(card_bg)
                    .when(node.kind != NodeKind::Group, |d| d.shadow_sm())
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered {
                            this.hovered_node = Some(hover_id.clone());
                        } else if this.hovered_node.as_deref() == Some(hover_id.as_str()) {
                            this.hovered_node = None;
                        }
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.on_node_down(down_id.clone(), event, window, cx);
                        }),
                    )
                    .child(body);

                // Invisible perimeter resize hit zones (4 edges + 4 corners) placed
                // BEFORE connection ports so 4-side edge dots are never blocked.
                if show_resize {
                    let orig = (node.x, node.y, node.width, node.height);
                    let edge_t = 6.;
                    let corner = 12.;
                    let zones: [(ResizeHandle, f32, f32, f32, f32); 8] = [
                        (
                            ResizeHandle::N,
                            corner,
                            -edge_t * 0.5,
                            (sw - corner * 2.).max(0.),
                            edge_t,
                        ),
                        (
                            ResizeHandle::S,
                            corner,
                            sh - edge_t * 0.5,
                            (sw - corner * 2.).max(0.),
                            edge_t,
                        ),
                        (
                            ResizeHandle::W,
                            -edge_t * 0.5,
                            corner,
                            edge_t,
                            (sh - corner * 2.).max(0.),
                        ),
                        (
                            ResizeHandle::E,
                            sw - edge_t * 0.5,
                            corner,
                            edge_t,
                            (sh - corner * 2.).max(0.),
                        ),
                        (
                            ResizeHandle::Nw,
                            -corner * 0.5,
                            -corner * 0.5,
                            corner,
                            corner,
                        ),
                        (
                            ResizeHandle::Ne,
                            sw - corner * 0.5,
                            -corner * 0.5,
                            corner,
                            corner,
                        ),
                        (
                            ResizeHandle::Se,
                            sw - corner * 0.5,
                            sh - corner * 0.5,
                            corner,
                            corner,
                        ),
                        (
                            ResizeHandle::Sw,
                            -corner * 0.5,
                            sh - corner * 0.5,
                            corner,
                            corner,
                        ),
                    ];
                    for (idx, (handle, zx, zy, zw, zh)) in zones.into_iter().enumerate() {
                        if zw <= 0. || zh <= 0. {
                            continue;
                        }
                        let rid = node_id.clone();
                        card = card.child(
                            div()
                                .id(SharedString::from(format!("canvas-rsz-{node_id}-{idx}")))
                                .absolute()
                                .left(px(zx))
                                .top(px(zy))
                                .w(px(zw))
                                .h(px(zh))
                                .cursor(handle.cursor())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        let start_mouse = this.to_canvas(event.position);
                                        this.dragging = Some(Dragging::ResizeNode {
                                            id: rid.clone(),
                                            handle,
                                            start_mouse,
                                            orig,
                                            moved: false,
                                        });
                                        cx.notify();
                                    }),
                                ),
                        );
                    }
                }

                // 4-side circular edge connection ports placed AFTER resize strips so
                // dragging an edge from any selected or hovered card always works cleanly.
                if show_handles {
                    for side in EdgeSide::ALL {
                        let is_snapped = snap_port_highlight
                            .as_ref()
                            .is_some_and(|(sid, s)| sid == &node_id && *s == side);
                        let d = if is_snapped { 14. } else { 10. };
                        let r = d * 0.5;
                        let out = 1.;
                        let (hx, hy) = match side {
                            EdgeSide::Top => (sw * 0.5 - r, -out - r),
                            EdgeSide::Right => (sw + out - r, sh * 0.5 - r),
                            EdgeSide::Bottom => (sw * 0.5 - r, sh + out - r),
                            EdgeSide::Left => (-out - r, sh * 0.5 - r),
                        };
                        let from_id = node_id.clone();
                        let port_hover_id = node_id.clone();
                        card = card.child(
                            div()
                                .id(SharedString::from(format!(
                                    "canvas-port-{node_id}-{}",
                                    side.as_str()
                                )))
                                .absolute()
                                .left(px(hx))
                                .top(px(hy))
                                .w(px(d))
                                .h(px(d))
                                .rounded_full()
                                .bg(if is_snapped { accent } else { bg })
                                .border_2()
                                .border_color(accent)
                                .cursor_crosshair()
                                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                    if *hovered {
                                        this.hovered_port = Some(port_hover_id.clone());
                                    } else if this.hovered_port.as_deref()
                                        == Some(port_hover_id.as_str())
                                    {
                                        this.hovered_port = None;
                                    }
                                    cx.notify();
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        let cursor = this.to_canvas(event.position);
                                        this.dragging = Some(Dragging::ConnectEdge {
                                            from_node: from_id.clone(),
                                            from_side: side,
                                            cursor,
                                            snap_target: None,
                                        });
                                        cx.notify();
                                    }),
                                ),
                        );
                    }
                }

                // Right-click desktop context menu only when at least one action applies.
                if ctx_editable || ctx_node.file.is_some() {
                    card.context_menu(move |mut menu, _, _| {
                        let n = ctx_node.clone();
                        if let Some(doc) = n.file.clone() {
                            let v = ctx_view.clone();
                            menu = menu.item(PopupMenuItem::new(tr("canvas.open_note")).on_click(
                                move |_, _, cx| {
                                    v.update(cx, |_, cx| {
                                        cx.emit(CanvasEvent::OpenDocument(doc.clone()))
                                    })
                                    .ok();
                                },
                            ));
                        }
                        if ctx_editable {
                            if matches!(n.kind, NodeKind::Text | NodeKind::Group) {
                                let v = ctx_view.clone();
                                let nid = n.id.clone();
                                let kind = n.kind;
                                let initial = if kind == NodeKind::Text {
                                    n.text.clone().unwrap_or_default()
                                } else {
                                    n.label.clone().unwrap_or_default()
                                };
                                menu = menu.item(PopupMenuItem::new(tr("canvas.edit")).on_click(
                                    move |_, window, cx| {
                                        v.update(cx, |this, cx| {
                                            let target = if kind == NodeKind::Text {
                                                InlineEditTarget::NodeText(nid.clone())
                                            } else {
                                                InlineEditTarget::GroupLabel(nid.clone())
                                            };
                                            this.start_inline_edit(
                                                target,
                                                initial.clone(),
                                                kind == NodeKind::Text,
                                                window,
                                                cx,
                                            );
                                        })
                                        .ok();
                                    },
                                ));
                            }
                            let v_zoom = ctx_view.clone();
                            let nid_zoom = n.id.clone();
                            menu = menu.item(
                                PopupMenuItem::new(tr("canvas.zoom_selection")).on_click(
                                    move |_, _, cx| {
                                        v_zoom
                                            .update(cx, |this, cx| {
                                                if !this.selected_nodes.contains(&nid_zoom) {
                                                    this.selected_nodes = vec![nid_zoom.clone()];
                                                }
                                                this.fit_selection_to_view(cx);
                                            })
                                            .ok();
                                    },
                                ),
                            );
                            if ctx_multi {
                                let v_grp = ctx_view.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(tr("canvas.group_selection")).on_click(
                                        move |_, _, cx| {
                                            v_grp
                                                .update(cx, |this, cx| this.group_selection(cx))
                                                .ok();
                                        },
                                    ),
                                );
                            }
                            let v_front = ctx_view.clone();
                            let nid_front = n.id.clone();
                            menu = menu.item(
                                PopupMenuItem::new(tr("canvas.bring_to_front")).on_click(
                                    move |_, _, cx| {
                                        v_front
                                            .update(cx, |this, cx| {
                                                if !this.selected_nodes.contains(&nid_front) {
                                                    this.selected_nodes = vec![nid_front.clone()];
                                                }
                                                this.bring_selection_to_front(cx);
                                            })
                                            .ok();
                                    },
                                ),
                            );
                            let v_back = ctx_view.clone();
                            let nid_back = n.id.clone();
                            menu =
                                menu.item(PopupMenuItem::new(tr("canvas.send_to_back")).on_click(
                                    move |_, _, cx| {
                                        v_back
                                            .update(cx, |this, cx| {
                                                if !this.selected_nodes.contains(&nid_back) {
                                                    this.selected_nodes = vec![nid_back.clone()];
                                                }
                                                this.send_selection_to_back(cx);
                                            })
                                            .ok();
                                    },
                                ));
                            let v_dup = ctx_view.clone();
                            let nid_dup = n.id.clone();
                            menu = menu.item(PopupMenuItem::new(tr("canvas.duplicate")).on_click(
                                move |_, _, cx| {
                                    v_dup
                                        .update(cx, |this, cx| {
                                            if !this.selected_nodes.contains(&nid_dup) {
                                                this.selected_nodes = vec![nid_dup.clone()];
                                            }
                                            this.duplicate_selection(cx);
                                        })
                                        .ok();
                                },
                            ));
                            let v_del = ctx_view.clone();
                            let nid_del = n.id.clone();
                            menu = menu.item(PopupMenuItem::new(tr("canvas.delete")).on_click(
                                move |_, _, cx| {
                                    v_del
                                        .update(cx, |this, cx| {
                                            if !this.selected_nodes.contains(&nid_del) {
                                                this.selected_nodes = vec![nid_del.clone()];
                                            }
                                            this.delete_selection(cx);
                                        })
                                        .ok();
                                },
                            ));
                        }
                        menu
                    })
                    .into_any_element()
                } else {
                    card.into_any_element()
                }
            })
            .collect();

        // Draggable endpoint handles for a selected edge (reconnect either end).
        let edge_endpoint_handles: Vec<AnyElement> = if editable
            && let Some(sel_eid) = &self.selected_edge
            && reconnecting_edge_id.as_deref() != Some(sel_eid.as_str())
            && let Some(edge) = self.edges.iter().find(|e| &e.id == sel_eid)
            && let Some((p0, _, _, p3)) = edge.bezier_points(&self.nodes)
        {
            [
                (true, p0, format!("canvas-eend-from-{sel_eid}")),
                (false, p3, format!("canvas-eend-to-{sel_eid}")),
            ]
            .into_iter()
            .map(|(moving_from, pt, dom_id)| {
                let eid = sel_eid.clone();
                let sx = pt.0 * zoom + pan.0 - 6.;
                let sy = pt.1 * zoom + pan.1 - 6.;
                div()
                    .id(SharedString::from(dom_id))
                    .absolute()
                    .left(px(sx))
                    .top(px(sy))
                    .w(px(12.))
                    .h(px(12.))
                    .rounded_full()
                    .bg(bg)
                    .border_2()
                    .border_color(accent)
                    .cursor_crosshair()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            let cursor = this.to_canvas(event.position);
                            this.dragging = Some(Dragging::ReconnectEdge {
                                edge_id: eid.clone(),
                                moving_from,
                                cursor,
                                snap_target: None,
                            });
                            cx.notify();
                        }),
                    )
                    .into_any_element()
            })
            .collect()
        } else {
            Vec::new()
        };

        // Edge labels positioned at Bezier midpoint (wide-char aware centering).
        let edge_labels: Vec<AnyElement> = self
            .edges
            .iter()
            .filter_map(|edge| {
                let (p0, c1, c2, p3) = edge.bezier_points(&self.nodes)?;
                let (mx, my) = CanvasEdge::sample_point(p0, c1, c2, p3, 0.5);
                let sx = mx * zoom + pan.0;
                let sy = my * zoom + pan.1;
                let is_editing = matches!(
                    self.editor.as_ref().map(|e| &e.target),
                    Some(InlineEditTarget::EdgeLabel(eid)) if eid == &edge.id
                );
                if is_editing
                    && let Some(ed) = &self.editor
                    && let InlineInput::Line(input) = &ed.input
                {
                    return Some(
                        div()
                            .id(SharedString::from(format!(
                                "canvas-elabel-edit-{}",
                                edge.id
                            )))
                            .absolute()
                            .left(px(sx - 68.))
                            .top(px(sy - 14.))
                            .w(px(136.))
                            .bg(popover_bg)
                            .border_1()
                            .border_color(accent)
                            .rounded(cx.theme().radius)
                            .shadow_sm()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(Input::new(input).xsmall())
                            .into_any_element(),
                    );
                }
                let label = edge.label.as_ref()?;
                let edge_id = edge.id.clone();
                let cur_label = label.clone();
                let text_w: f32 = label
                    .chars()
                    .map(|c| if c.is_ascii() { 6.5 } else { 12. })
                    .sum();
                let est_half_w = (text_w * 0.5 + 10.).clamp(20., 140.);
                Some(
                    div()
                        .id(SharedString::from(format!("canvas-elabel-{edge_id}")))
                        .absolute()
                        .left(px(sx - est_half_w))
                        .top(px(sy - 11.))
                        .px_2()
                        .py_0p5()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(border_color)
                        .bg(popover_bg)
                        .text_xs()
                        .text_color(default_stroke)
                        .child(label.clone())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.selected_edge = Some(edge_id.clone());
                                this.selected_nodes.clear();
                                if event.click_count == 2 && this.can_edit() {
                                    this.start_inline_edit(
                                        InlineEditTarget::EdgeLabel(edge_id.clone()),
                                        cur_label.clone(),
                                        false,
                                        window,
                                        cx,
                                    );
                                } else {
                                    cx.notify();
                                }
                            }),
                        )
                        .into_any_element(),
                )
            })
            .collect();

        let has_node_sel = !self.selected_nodes.is_empty();
        let multi_sel = self.selected_nodes.len() >= 2;
        let has_edge_sel = self.selected_edge.is_some();
        let single_node = if self.selected_nodes.len() == 1 {
            self.nodes
                .iter()
                .find(|n| n.id == self.selected_nodes[0])
                .cloned()
        } else {
            None
        };
        let selected_edge_obj = self
            .selected_edge
            .as_ref()
            .and_then(|eid| self.edges.iter().find(|e| &e.id == eid).cloned());
        let active_color = self.active_selection_color();
        let is_empty_board = self.board_mode && self.nodes.is_empty() && self.shapes.is_empty();

        let vp = self.viewport.get();
        let vw = f32::from(vp.size.width).max(320.);
        let vh = f32::from(vp.size.height).max(240.);

        // Floating contextual selection bar positioned directly ABOVE selected node(s) or edge.
        let sel_bar_pos = self.selection_anchor_screen().map(|(cx_s, top_s, bot_s)| {
            let mut est_w: f32 = if has_edge_sel { 220. } else { 180. };
            if self.show_color_palette {
                est_w += 180.;
            }
            if multi_sel {
                est_w += 250.;
            }
            est_w = est_w.min(vw - 24.);
            let left = (cx_s - est_w * 0.5).clamp(12., (vw - est_w - 12.).max(12.));
            let top = if top_s >= 56. {
                top_s - 44.
            } else {
                (bot_s + 10.).min(vh - 96.)
            };
            (left, top)
        });

        let dock_w = 216.;
        let dock_left = ((vw - dock_w) * 0.5).max(12.);
        let sketch_bar_w = (self.tools.len() as f32 * 56. + 16.).clamp(220., vw - 24.);
        let sketch_left = ((vw - sketch_bar_w) * 0.5).max(12.);

        let is_panning = matches!(self.dragging, Some(Dragging::Pan { .. }));
        let surface_cursor = if is_panning {
            Some(CursorStyle::ClosedHand)
        } else if self.space_held || self.active_tool == Tool::Pan {
            Some(CursorStyle::OpenHand)
        } else {
            None
        };

        let surface_ctx_view = entity_weak.clone();

        let surface = div()
            .id("canvas-surface")
            .relative()
            .flex_1()
            .min_h(px(280.))
            .w_full()
            .bg(bg)
            .overflow_hidden()
            .when_some(surface_cursor, |d, c| d.cursor(c))
            .on_scroll(
                cx.listener(|this, event: &ScrollEvent, _, cx| this.on_scroll_wheel(event, cx)),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.on_surface_down(event, window, cx)
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.on_surface_down(event, window, cx)
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    let (x, y) = this.to_canvas(event.position);
                    this.context_canvas_pos = Some((x, y));
                    if this.board_mode
                        && let Some(edge) = this
                            .edges
                            .iter()
                            .rev()
                            .find(|e| e.hit(x, y, this.zoom, &this.nodes))
                            .cloned()
                    {
                        this.selected_edge = Some(edge.id);
                        this.selected_nodes.clear();
                    } else {
                        this.selected_edge = None;
                    }
                    cx.notify();
                }),
            )
            .on_mouse_move(
                cx.listener(|this, event: &MouseMoveEvent, _, cx| this.on_move(event, cx)),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.on_up(window, cx)),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|this, _, window, cx| this.on_up(window, cx)),
            )
            .child(
                canvas(
                    move |bounds, _, _| {
                        viewport_cell.set(bounds);
                    },
                    move |bounds, _, window, _| {
                        let dot_color = border_color.opacity(0.65);
                        paint::paint_dot_grid(bounds, pan, zoom, dot_color, window);
                        for edge in &edges_paint {
                            if reconnecting_edge_id.as_deref() == Some(edge.id.as_str()) {
                                continue;
                            }
                            paint::paint_edge(
                                edge,
                                &nodes_paint,
                                bounds.origin,
                                pan,
                                zoom,
                                muted,
                                accent,
                                selected_edge_paint.as_deref() == Some(edge.id.as_str()),
                                window,
                            );
                        }
                        if let Some((p0, c1, c2, p3, fa, ta)) = preview_edge {
                            paint::paint_bezier_edge(
                                p0,
                                c1,
                                c2,
                                p3,
                                fa,
                                ta,
                                accent,
                                bounds.origin,
                                pan,
                                zoom,
                                true,
                                window,
                            );
                        }
                        for shape in &all_shapes {
                            paint::paint_shape(
                                shape,
                                bounds.origin,
                                pan,
                                zoom,
                                default_stroke,
                                selected_shape_paint.as_deref() == Some(shape.id.as_str()),
                                accent,
                                window,
                            );
                        }
                        if !snap_guides.is_empty() {
                            paint::paint_snap_guides(
                                &snap_guides,
                                bounds,
                                pan,
                                zoom,
                                accent,
                                window,
                            );
                        }
                        if let Some(rect) = dock_ghost {
                            paint::paint_dock_ghost(rect, bounds.origin, pan, zoom, accent, window);
                        }
                        if let Some(rect) = marquee_rect {
                            paint::paint_marquee(rect, bounds.origin, pan, zoom, accent, window);
                        }
                    },
                )
                .size_full(),
            )
            .when(is_empty_board, |s| {
                s.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .px_4()
                                .py_2()
                                .rounded(radius_lg)
                                .bg(popover_bg.opacity(0.9))
                                .border_1()
                                .border_color(border_color)
                                .text_xs()
                                .text_color(muted)
                                .child(if editable {
                                    tr("canvas.empty_hint")
                                } else {
                                    tr("canvas.empty_readonly")
                                }),
                        ),
                )
            })
            .children(node_elements)
            .children(edge_endpoint_handles)
            .children(edge_labels)
            .children(text_shapes.into_iter().map(|(id, x, y, text)| {
                div()
                    .id(SharedString::from(format!("canvas-text-{id}")))
                    .absolute()
                    .left(px(x * zoom + pan.0))
                    .top(px(y * zoom + pan.1))
                    .text_sm()
                    .text_color(default_stroke)
                    .child(text)
            }))
            // Floating contextual selection menu centered directly ABOVE selected node(s) or edge.
            .when(
                self.board_mode
                    && editable
                    && (has_node_sel || has_edge_sel)
                    && sel_bar_pos.is_some(),
                |s| {
                    let (bar_left, bar_top) = sel_bar_pos.unwrap_or((12., 12.));
                    let is_editing_sel = self.editor.is_some();
                    s.child(
                        h_flex()
                            .id("canvas-selection-bar")
                            .absolute()
                            .left(px(bar_left))
                            .top(px(bar_top))
                            .px_1p5()
                            .py_1()
                            .gap_0p5()
                            .items_center()
                            .rounded(radius_lg)
                            .border_1()
                            .border_color(border_color)
                            .bg(popover_bg)
                            .shadow_md()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            // Compact color toggle + inline swatch strip when expanded.
                            .child(
                                Button::new("canvas-color-toggle")
                                    .ghost()
                                    .xsmall()
                                    .selected(self.show_color_palette)
                                    .icon(IconName::Palette)
                                    .tooltip(tr("canvas.color"))
                                    .accessibility_label(tr("canvas.color"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_color_palette = !this.show_color_palette;
                                        cx.notify();
                                    })),
                            )
                            .when(self.show_color_palette, |bar| {
                                bar.child(
                                    Button::new("canvas-color-none")
                                        .ghost()
                                        .xsmall()
                                        .selected(active_color == Some(None))
                                        .icon(IconName::Ban)
                                        .tooltip(tr("canvas.color_default"))
                                        .accessibility_label(tr("canvas.color_default"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.set_selection_color(None, cx);
                                            this.show_color_palette = false;
                                        })),
                                )
                                .children(
                                    PRESET_COLORS.iter().map(|(key, hex)| {
                                        let c = crate::shared::theme_values::parse_color(hex)
                                            .unwrap_or(accent);
                                        let k = (*key).to_owned();
                                        let is_active = active_color == Some(Some(*key));
                                        let label = tr_with("canvas.color_preset", &[("n", *key)]);
                                        Button::new(SharedString::from(format!("canvas-clr-{key}")))
                                            .ghost()
                                            .xsmall()
                                            .tooltip(label.clone())
                                            .accessibility_label(label)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.set_selection_color(Some(k.clone()), cx);
                                                this.show_color_palette = false;
                                            }))
                                            .child(
                                                div()
                                                    .w(px(14.))
                                                    .h(px(14.))
                                                    .rounded_full()
                                                    .bg(c)
                                                    .when(is_active, |d| {
                                                        d.border_2().border_color(default_stroke)
                                                    }),
                                            )
                                    }),
                                )
                            })
                            // Single-node Edit / Open actions.
                            .when_some(single_node.clone(), |bar, sn| {
                                let bar = if matches!(sn.kind, NodeKind::Text | NodeKind::Group) {
                                    let nid = sn.id.clone();
                                    let kind = sn.kind;
                                    let initial = if kind == NodeKind::Text {
                                        sn.text.clone().unwrap_or_default()
                                    } else {
                                        sn.label.clone().unwrap_or_default()
                                    };
                                    bar.child(
                                        Button::new("canvas-sel-edit")
                                            .ghost()
                                            .xsmall()
                                            .selected(is_editing_sel)
                                            .icon(if is_editing_sel {
                                                IconName::Check
                                            } else {
                                                IconName::Pencil
                                            })
                                            .tooltip(if is_editing_sel {
                                                tr("canvas.done_editing")
                                            } else {
                                                tr("canvas.edit")
                                            })
                                            .accessibility_label(tr("canvas.edit"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if this.editor.is_some() {
                                                    this.commit_inline_edit(cx);
                                                } else {
                                                    let target = if kind == NodeKind::Text {
                                                        InlineEditTarget::NodeText(nid.clone())
                                                    } else {
                                                        InlineEditTarget::GroupLabel(nid.clone())
                                                    };
                                                    this.start_inline_edit(
                                                        target,
                                                        initial.clone(),
                                                        kind == NodeKind::Text,
                                                        window,
                                                        cx,
                                                    );
                                                }
                                            })),
                                    )
                                } else {
                                    bar
                                };
                                if let Some(doc) = sn.file.clone() {
                                    bar.child(
                                        Button::new("canvas-sel-open-note")
                                            .ghost()
                                            .xsmall()
                                            .icon(IconName::ExternalLink)
                                            .tooltip(tr("canvas.open_note"))
                                            .accessibility_label(tr("canvas.open_note"))
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                cx.emit(CanvasEvent::OpenDocument(doc.clone()));
                                            })),
                                    )
                                } else {
                                    bar
                                }
                            })
                            // Multi-selection group + alignment tools.
                            .when(multi_sel, |bar| {
                                bar.child(
                                    Button::new("canvas-sel-group")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Group)
                                        .tooltip(tr("canvas.group_selection"))
                                        .accessibility_label(tr("canvas.group_selection"))
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.group_selection(cx)),
                                        ),
                                )
                                .child(
                                    Button::new("canvas-align-l")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::AlignStartVertical)
                                        .tooltip(tr("canvas.align_left"))
                                        .accessibility_label(tr("canvas.align_left"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.apply_align(AlignOp::Left, cx)
                                        })),
                                )
                                .child(
                                    Button::new("canvas-align-cx")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::AlignCenterVertical)
                                        .tooltip(tr("canvas.align_center_x"))
                                        .accessibility_label(tr("canvas.align_center_x"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.apply_align(AlignOp::CenterX, cx)
                                        })),
                                )
                                .child(
                                    Button::new("canvas-align-r")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::AlignEndVertical)
                                        .tooltip(tr("canvas.align_right"))
                                        .accessibility_label(tr("canvas.align_right"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.apply_align(AlignOp::Right, cx)
                                        })),
                                )
                                .child(
                                    Button::new("canvas-align-t")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::AlignStartHorizontal)
                                        .tooltip(tr("canvas.align_top"))
                                        .accessibility_label(tr("canvas.align_top"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.apply_align(AlignOp::Top, cx)
                                        })),
                                )
                                .child(
                                    Button::new("canvas-align-cy")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::AlignCenterHorizontal)
                                        .tooltip(tr("canvas.align_center_y"))
                                        .accessibility_label(tr("canvas.align_center_y"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.apply_align(AlignOp::CenterY, cx)
                                        })),
                                )
                                .child(
                                    Button::new("canvas-align-b")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::AlignEndHorizontal)
                                        .tooltip(tr("canvas.align_bottom"))
                                        .accessibility_label(tr("canvas.align_bottom"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.apply_align(AlignOp::Bottom, cx)
                                        })),
                                )
                                .child(
                                    Button::new("canvas-dist-x")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::AlignHorizontalDistributeCenter)
                                        .tooltip(tr("canvas.distribute_x"))
                                        .accessibility_label(tr("canvas.distribute_x"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.apply_align(AlignOp::DistributeX, cx)
                                        })),
                                )
                                .child(
                                    Button::new("canvas-dist-y")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::AlignVerticalDistributeCenter)
                                        .tooltip(tr("canvas.distribute_y"))
                                        .accessibility_label(tr("canvas.distribute_y"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.apply_align(AlignOp::DistributeY, cx)
                                        })),
                                )
                            })
                            // Edge-specific controls: label + 4 explicit arrow directions.
                            .when_some(selected_edge_obj.clone(), |bar, edge| {
                                let is_none = edge.from_end != "arrow" && edge.to_end == "none";
                                let is_fwd = edge.from_end != "arrow" && edge.to_end != "none";
                                let is_bwd = edge.from_end == "arrow" && edge.to_end == "none";
                                let is_both = edge.from_end == "arrow" && edge.to_end != "none";
                                bar.child(
                                    Button::new("canvas-edge-label")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Tag)
                                        .tooltip(tr("canvas.edit_label"))
                                        .accessibility_label(tr("canvas.edit_label"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            if let Some(eid) = this.selected_edge.clone() {
                                                let cur = this
                                                    .edges
                                                    .iter()
                                                    .find(|e| e.id == eid)
                                                    .and_then(|e| e.label.clone())
                                                    .unwrap_or_default();
                                                this.start_inline_edit(
                                                    InlineEditTarget::EdgeLabel(eid),
                                                    cur,
                                                    false,
                                                    window,
                                                    cx,
                                                );
                                            }
                                        })),
                                )
                                .child(
                                    Button::new("canvas-edge-none")
                                        .ghost()
                                        .xsmall()
                                        .selected(is_none)
                                        .icon(IconName::Minus)
                                        .tooltip(tr("canvas.arrow_none"))
                                        .accessibility_label(tr("canvas.arrow_none"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.set_edge_arrows("none", "none", cx)
                                        })),
                                )
                                .child(
                                    Button::new("canvas-edge-fwd")
                                        .ghost()
                                        .xsmall()
                                        .selected(is_fwd)
                                        .icon(IconName::ArrowRight)
                                        .tooltip(tr("canvas.arrow_forward"))
                                        .accessibility_label(tr("canvas.arrow_forward"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.set_edge_arrows("none", "arrow", cx)
                                        })),
                                )
                                .child(
                                    Button::new("canvas-edge-bwd")
                                        .ghost()
                                        .xsmall()
                                        .selected(is_bwd)
                                        .icon(IconName::ArrowLeft)
                                        .tooltip(tr("canvas.arrow_backward"))
                                        .accessibility_label(tr("canvas.arrow_backward"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.set_edge_arrows("arrow", "none", cx)
                                        })),
                                )
                                .child(
                                    Button::new("canvas-edge-both")
                                        .ghost()
                                        .xsmall()
                                        .selected(is_both)
                                        .icon(IconName::ArrowLeftRight)
                                        .tooltip(tr("canvas.arrow_both"))
                                        .accessibility_label(tr("canvas.arrow_both"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.set_edge_arrows("arrow", "arrow", cx)
                                        })),
                                )
                            })
                            .child(
                                Button::new("canvas-sel-zoom")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Focus)
                                    .tooltip(tr("canvas.zoom_selection"))
                                    .accessibility_label(tr("canvas.zoom_selection"))
                                    .on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.fit_selection_to_view(cx)
                                        }),
                                    ),
                            )
                            .when(has_node_sel, |bar| {
                                bar.child(
                                    Button::new("canvas-dup")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Copy)
                                        .tooltip(tr("canvas.duplicate"))
                                        .accessibility_label(tr("canvas.duplicate"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.duplicate_selection(cx)
                                        })),
                                )
                            })
                            .child(
                                Button::new("canvas-del")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Trash)
                                    .tooltip(tr("canvas.delete"))
                                    .accessibility_label(tr("canvas.delete"))
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.delete_selection(cx)),
                                    ),
                            ),
                    )
                },
            )
            // Floating sketch sub-pill directly ABOVE the bottom-center dock (zero layout shift).
            .when(self.board_mode && self.show_sketch_tools && editable, |s| {
                s.child(
                    h_flex()
                        .id("canvas-sketch-bar")
                        .absolute()
                        .bottom(px(56.))
                        .left(px(sketch_left))
                        .px_1p5()
                        .py_1()
                        .gap_0p5()
                        .items_center()
                        .rounded(radius_lg)
                        .border_1()
                        .border_color(border_color)
                        .bg(popover_bg)
                        .shadow_md()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .children(self.tools.iter().copied().enumerate().map(|(idx, tool)| {
                            let active = self.active_tool == tool;
                            Button::new(("canvas-tool", idx))
                                .ghost()
                                .xsmall()
                                .selected(active)
                                .label(tr(tool.label_key()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.active_tool = tool;
                                    cx.notify();
                                }))
                        })),
                )
            })
            // Bottom-center floating compact icon dock (click OR drag-and-drop to place).
            .when(self.board_mode && editable, |s| {
                s.child(
                    h_flex()
                        .id("canvas-dock")
                        .absolute()
                        .bottom_3()
                        .left(px(dock_left))
                        .px_2()
                        .py_1()
                        .gap_1()
                        .items_center()
                        .rounded(radius_lg)
                        .border_1()
                        .border_color(border_color)
                        .bg(popover_bg)
                        .shadow_md()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .id("dock-add-card")
                                .test_support()
                                .flex()
                                .items_center()
                                .justify_center()
                                .w(px(26.))
                                .h(px(26.))
                                .rounded(cx.theme().radius)
                                .text_color(default_stroke)
                                .hover(move |s| s.bg(secondary_bg))
                                .tooltip(move |window, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(tr(
                                        "canvas.add_card_tip",
                                    ))
                                    .build(window, cx)
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        let cursor = this.to_canvas(event.position);
                                        this.dragging = Some(Dragging::SpawnFromDock {
                                            kind: NodeKind::Text,
                                            start_screen: event.position,
                                            cursor,
                                            dragged: false,
                                        });
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    gpui_kit::component::Icon::new(IconName::StickyNote).small(),
                                ),
                        )
                        .child(
                            div()
                                .id("dock-add-note")
                                .test_support()
                                .flex()
                                .items_center()
                                .justify_center()
                                .w(px(26.))
                                .h(px(26.))
                                .rounded(cx.theme().radius)
                                .text_color(default_stroke)
                                .hover(move |s| s.bg(secondary_bg))
                                .tooltip(move |window, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(tr(
                                        "canvas.add_note_tip",
                                    ))
                                    .build(window, cx)
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        let cursor = this.to_canvas(event.position);
                                        this.dragging = Some(Dragging::SpawnFromDock {
                                            kind: NodeKind::File,
                                            start_screen: event.position,
                                            cursor,
                                            dragged: false,
                                        });
                                        cx.notify();
                                    }),
                                )
                                .child(gpui_kit::component::Icon::new(IconName::FilePlus).small()),
                        )
                        .child(
                            div()
                                .id("dock-add-group")
                                .test_support()
                                .flex()
                                .items_center()
                                .justify_center()
                                .w(px(26.))
                                .h(px(26.))
                                .rounded(cx.theme().radius)
                                .text_color(default_stroke)
                                .hover(move |s| s.bg(secondary_bg))
                                .tooltip(move |window, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(tr(
                                        "canvas.add_group_tip",
                                    ))
                                    .build(window, cx)
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        let cursor = this.to_canvas(event.position);
                                        this.dragging = Some(Dragging::SpawnFromDock {
                                            kind: NodeKind::Group,
                                            start_screen: event.position,
                                            cursor,
                                            dragged: false,
                                        });
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    gpui_kit::component::Icon::new(IconName::SquareDashed).small(),
                                ),
                        )
                        .child(div().w(px(1.)).h(px(16.)).bg(border_color))
                        .child(
                            Button::new("dock-toggle-sketch")
                                .ghost()
                                .xsmall()
                                .selected(self.show_sketch_tools)
                                .icon(IconName::PenTool)
                                .tooltip(tr("canvas.draw_tip"))
                                .accessibility_label(tr("canvas.draw"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_sketch_tools = !this.show_sketch_tools;
                                    if !this.show_sketch_tools {
                                        this.active_tool = Tool::Select;
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("dock-undo")
                                .ghost()
                                .xsmall()
                                .disabled(self.undo_stack.is_empty())
                                .icon(IconName::Undo)
                                .tooltip(tr("canvas.undo"))
                                .accessibility_label(tr("canvas.undo"))
                                .on_click(cx.listener(|this, _, _, cx| this.undo(cx))),
                        )
                        .child(
                            Button::new("dock-redo")
                                .ghost()
                                .xsmall()
                                .disabled(self.redo_stack.is_empty())
                                .icon(IconName::Redo)
                                .tooltip(tr("canvas.redo"))
                                .accessibility_label(tr("canvas.redo"))
                                .on_click(cx.listener(|this, _, _, cx| this.redo(cx))),
                        ),
                )
            })
            // Top-right vertical floating control stack (Zoom + Snap / Lock / Help).
            .child(
                v_flex()
                    .id("canvas-controls-stack")
                    .absolute()
                    .top_3()
                    .right_3()
                    .gap_2()
                    .items_center()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    // Group 1: Zoom controls.
                    .child(
                        v_flex()
                            .id("canvas-zoom-hud")
                            .w(px(42.))
                            .p_0p5()
                            .gap_0p5()
                            .items_center()
                            .rounded(radius_lg)
                            .border_1()
                            .border_color(border_color)
                            .bg(popover_bg)
                            .shadow_sm()
                            .child(
                                Button::new("canvas-zoom-in")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Plus)
                                    .tooltip(tr("canvas.zoom_in"))
                                    .accessibility_label(tr("canvas.zoom_in"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let center = this.viewport_center_screen();
                                        this.zoom_at(1.25, center, cx);
                                    })),
                            )
                            .child(
                                Button::new("canvas-zoom-reset")
                                    .ghost()
                                    .xsmall()
                                    .label(format!("{}%", (self.zoom * 100.).round() as i32))
                                    .tooltip(tr("canvas.zoom_reset"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let center = this.viewport_center_screen();
                                        let factor = 1. / this.zoom;
                                        this.zoom_at(factor, center, cx);
                                    })),
                            )
                            .child(
                                Button::new("canvas-zoom-fit")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Maximize2)
                                    .tooltip(tr("canvas.zoom_fit_tip"))
                                    .accessibility_label(tr("canvas.zoom_fit_tip"))
                                    .on_click(cx.listener(|this, _, _, cx| this.fit_to_view(cx))),
                            )
                            .child(
                                Button::new("canvas-zoom-out")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Minus)
                                    .tooltip(tr("canvas.zoom_out"))
                                    .accessibility_label(tr("canvas.zoom_out"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let center = this.viewport_center_screen();
                                        this.zoom_at(1. / 1.25, center, cx);
                                    })),
                            ),
                    )
                    // Group 2: Canvas settings (Snap to grid, Snap to objects, Read-only lock, Help).
                    .when(self.board_mode, |stack| {
                        stack.child(
                            v_flex()
                                .id("canvas-settings-hud")
                                .w(px(42.))
                                .p_0p5()
                                .gap_0p5()
                                .items_center()
                                .rounded(radius_lg)
                                .border_1()
                                .border_color(border_color)
                                .bg(popover_bg)
                                .shadow_sm()
                                .child(
                                    Button::new("canvas-snap-grid")
                                        .ghost()
                                        .xsmall()
                                        .selected(self.snap_to_grid)
                                        .icon(IconName::Grid2x2)
                                        .tooltip(tr("canvas.snap_grid"))
                                        .accessibility_label(tr("canvas.snap_grid"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.snap_to_grid = !this.snap_to_grid;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("canvas-snap-objects")
                                        .ghost()
                                        .xsmall()
                                        .selected(self.snap_to_objects)
                                        .icon(IconName::Magnet)
                                        .tooltip(tr("canvas.snap_objects"))
                                        .accessibility_label(tr("canvas.snap_objects"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.snap_to_objects = !this.snap_to_objects;
                                            cx.notify();
                                        })),
                                )
                                .when(self.editable, |g| {
                                    g.child(
                                        Button::new("canvas-readonly-lock")
                                            .ghost()
                                            .xsmall()
                                            .selected(self.locked)
                                            .icon(if self.locked {
                                                IconName::Lock
                                            } else {
                                                IconName::LockOpen
                                            })
                                            .tooltip(tr("canvas.readonly_lock"))
                                            .accessibility_label(tr("canvas.readonly_lock"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.commit_inline_edit(cx);
                                                this.locked = !this.locked;
                                                cx.notify();
                                            })),
                                    )
                                })
                                .child(
                                    Button::new("canvas-help-btn")
                                        .ghost()
                                        .xsmall()
                                        .selected(self.show_help)
                                        .icon(IconName::CircleQuestionMark)
                                        .tooltip(tr("canvas.help_tip"))
                                        .accessibility_label(tr("canvas.help_tip"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.show_help = !this.show_help;
                                            cx.notify();
                                        })),
                                ),
                        )
                    }),
            )
            // Floating shortcuts & controls help popover.
            .when(self.show_help, |s| {
                s.child(
                    v_flex()
                        .id("canvas-help-popover")
                        .absolute()
                        .top_3()
                        .right(px(58.))
                        .w(px(272.))
                        .p_3()
                        .gap_1()
                        .rounded(radius_lg)
                        .border_1()
                        .border_color(border_color)
                        .bg(popover_bg)
                        .shadow_md()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(default_stroke)
                                .child(tr("canvas.help_title")),
                        )
                        .children(
                            [
                                "canvas.help_pan",
                                "canvas.help_zoom",
                                "canvas.help_fit",
                                "canvas.help_create",
                                "canvas.help_connect",
                                "canvas.help_dup",
                            ]
                            .into_iter()
                            .map(|k| div().text_xs().text_color(muted).child(tr(k))),
                        ),
                )
            })
            .context_menu(move |mut menu, _, cx| {
                // Read fresh canvas state so right-clicking an edge or empty space
                // never uses stale state from the previous frame.
                let (live_editable, live_edge) = surface_ctx_view
                    .read_with(cx, |this, _| {
                        let edge = this
                            .selected_edge
                            .as_ref()
                            .and_then(|eid| this.edges.iter().find(|e| &e.id == eid).cloned());
                        (this.can_edit(), edge)
                    })
                    .unwrap_or((false, None));
                if live_editable && let Some(edge) = live_edge {
                    let v_lbl = surface_ctx_view.clone();
                    let eid_lbl = edge.id.clone();
                    let cur_lbl = edge.label.clone().unwrap_or_default();
                    menu = menu.item(PopupMenuItem::new(tr("canvas.edit_label")).on_click(
                        move |_, window, cx| {
                            v_lbl
                                .update(cx, |this, cx| {
                                    this.start_inline_edit(
                                        InlineEditTarget::EdgeLabel(eid_lbl.clone()),
                                        cur_lbl.clone(),
                                        false,
                                        window,
                                        cx,
                                    );
                                })
                                .ok();
                        },
                    ));
                    let v_fwd = surface_ctx_view.clone();
                    menu = menu.item(PopupMenuItem::new(tr("canvas.arrow_forward")).on_click(
                        move |_, _, cx| {
                            v_fwd
                                .update(cx, |this, cx| this.set_edge_arrows("none", "arrow", cx))
                                .ok();
                        },
                    ));
                    let v_bwd = surface_ctx_view.clone();
                    menu = menu.item(PopupMenuItem::new(tr("canvas.arrow_backward")).on_click(
                        move |_, _, cx| {
                            v_bwd
                                .update(cx, |this, cx| this.set_edge_arrows("arrow", "none", cx))
                                .ok();
                        },
                    ));
                    let v_both = surface_ctx_view.clone();
                    menu = menu.item(PopupMenuItem::new(tr("canvas.arrow_both")).on_click(
                        move |_, _, cx| {
                            v_both
                                .update(cx, |this, cx| this.set_edge_arrows("arrow", "arrow", cx))
                                .ok();
                        },
                    ));
                    let v_none = surface_ctx_view.clone();
                    menu = menu.item(PopupMenuItem::new(tr("canvas.arrow_none")).on_click(
                        move |_, _, cx| {
                            v_none
                                .update(cx, |this, cx| this.set_edge_arrows("none", "none", cx))
                                .ok();
                        },
                    ));
                    let v_del = surface_ctx_view.clone();
                    menu = menu.item(PopupMenuItem::new(tr("canvas.delete")).on_click(
                        move |_, _, cx| {
                            v_del.update(cx, |this, cx| this.delete_selection(cx)).ok();
                        },
                    ));
                    return menu;
                }
                if live_editable {
                    let v1 = surface_ctx_view.clone();
                    menu = menu.item(PopupMenuItem::new(tr("canvas.menu_add_card")).on_click(
                        move |_, window, cx| {
                            v1.update(cx, |this, cx| {
                                let (x, y) = this
                                    .context_canvas_pos
                                    .unwrap_or_else(|| this.viewport_center_canvas());
                                this.add_text_card_at(x, y, true, window, cx);
                            })
                            .ok();
                        },
                    ));
                    let v2 = surface_ctx_view.clone();
                    menu = menu.item(PopupMenuItem::new(tr("canvas.add_note_tip")).on_click(
                        move |_, _, cx| {
                            v2.update(cx, |this, cx| {
                                let pos = this
                                    .context_canvas_pos
                                    .unwrap_or_else(|| this.viewport_center_canvas());
                                cx.emit(CanvasEvent::RequestAddFile {
                                    pos: Some(pos),
                                    force_open: true,
                                });
                            })
                            .ok();
                        },
                    ));
                    let v3 = surface_ctx_view.clone();
                    menu = menu.item(PopupMenuItem::new(tr("canvas.add_group_tip")).on_click(
                        move |_, _, cx| {
                            v3.update(cx, |this, cx| {
                                let (x, y) = this
                                    .context_canvas_pos
                                    .unwrap_or_else(|| this.viewport_center_canvas());
                                this.add_group_at(x, y, cx);
                            })
                            .ok();
                        },
                    ));
                }
                let v4 = surface_ctx_view.clone();
                menu.item(PopupMenuItem::new(tr("canvas.zoom_fit_tip")).on_click(
                    move |_, _, cx| {
                        v4.update(cx, |this, cx| this.fit_to_view(cx)).ok();
                    },
                ))
            });

        v_flex()
            .id("refmd-canvas")
            .test_support()
            .size_full()
            .min_h(px(360.))
            .when(!self.board_mode, |root| {
                root.border_1()
                    .border_color(border_color)
                    .rounded(cx.theme().radius)
            })
            .overflow_hidden()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| this.on_key(event, cx)))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, _, cx| this.on_key_up(event, cx)))
            .when(
                !self.board_mode && self.show_sketch_tools && editable,
                |root| {
                    root.child(
                        h_flex()
                            .w_full()
                            .px_2()
                            .py_1()
                            .gap_1()
                            .border_b_1()
                            .border_color(border_color)
                            .bg(secondary_bg)
                            .children(self.tools.iter().copied().enumerate().map(|(idx, tool)| {
                                let active = self.active_tool == tool;
                                Button::new(("canvas-tool", idx))
                                    .ghost()
                                    .xsmall()
                                    .selected(active)
                                    .label(tr(tool.label_key()))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.active_tool = tool;
                                        cx.notify();
                                    }))
                            })),
                    )
                },
            )
            .child(surface)
    }
}
