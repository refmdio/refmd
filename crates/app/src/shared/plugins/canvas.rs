//! Drawing surface for plugin views (`refmd-canvas`, docs/plugins.md,
//! section 5.10): draws vector shapes (`path`, `line`, `arrow`, `rect`,
//! `ellipse`, `text`, `image`), handles local drawing, selection, movement
//! (pointer and arrow keys), erasing, panning, and zooming, and emits
//! `shapes` events (`{"added", "changed", "removed"}`) when an action ends.

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{
    ActiveTheme as _, IconName, Selectable as _, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

/// A tool offered by a `refmd-canvas` toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Select,
    Pen,
    Line,
    Arrow,
    Rect,
    Ellipse,
    Text,
    Eraser,
}

impl Tool {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "select" => Self::Select,
            "pen" => Self::Pen,
            "line" => Self::Line,
            "arrow" => Self::Arrow,
            "rect" => Self::Rect,
            "ellipse" => Self::Ellipse,
            "text" => Self::Text,
            "eraser" => Self::Eraser,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Select => "Select",
            Self::Pen => "Pen",
            Self::Line => "Line",
            Self::Arrow => "Arrow",
            Self::Rect => "Rect",
            Self::Ellipse => "Ellipse",
            Self::Text => "Text",
            Self::Eraser => "Eraser",
        }
    }
}

/// The kind of a shape on a `refmd-canvas`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShapeKind {
    Path,
    Line,
    Arrow,
    Rect,
    Ellipse,
    Text,
    Image,
}

impl ShapeKind {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "path" => Self::Path,
            "line" => Self::Line,
            "arrow" => Self::Arrow,
            "rect" => Self::Rect,
            "ellipse" => Self::Ellipse,
            "text" => Self::Text,
            "image" => Self::Image,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Path => "path",
            Self::Line => "line",
            Self::Arrow => "arrow",
            Self::Rect => "rect",
            Self::Ellipse => "ellipse",
            Self::Text => "text",
            Self::Image => "image",
        }
    }
}

/// One shape on a drawing surface.
#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    pub id: String,
    pub kind: ShapeKind,
    pub points: Vec<(f32, f32)>,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub stroke: Option<String>,
    pub fill: Option<String>,
    pub stroke_width: f32,
    pub text: Option<String>,
    pub src: Option<String>,
}

impl Shape {
    pub fn from_json(value: &Value) -> Option<Self> {
        let id = value["id"].as_str()?.to_owned();
        let kind = ShapeKind::parse(value["kind"].as_str()?)?;
        let points = value["points"]
            .as_array()
            .map(|pts| {
                pts.iter()
                    .filter_map(|pt| {
                        if let Some(arr) = pt.as_array() {
                            Some((arr.first()?.as_f64()? as f32, arr.get(1)?.as_f64()? as f32))
                        } else {
                            Some((pt["x"].as_f64()? as f32, pt["y"].as_f64()? as f32))
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            id,
            kind,
            points,
            x: value["x"].as_f64().unwrap_or(0.) as f32,
            y: value["y"].as_f64().unwrap_or(0.) as f32,
            width: value["width"].as_f64().unwrap_or(0.) as f32,
            height: value["height"].as_f64().unwrap_or(0.) as f32,
            stroke: value["stroke"].as_str().map(str::to_owned),
            fill: value["fill"].as_str().map(str::to_owned),
            stroke_width: value["stroke_width"]
                .as_f64()
                .or_else(|| {
                    value["width"].as_f64().filter(|_| {
                        matches!(kind, ShapeKind::Path | ShapeKind::Line | ShapeKind::Arrow)
                    })
                })
                .unwrap_or(2.) as f32,
            text: value["text"].as_str().map(str::to_owned),
            src: value["src"].as_str().map(str::to_owned),
        })
    }

    pub fn to_json(&self) -> Value {
        let mut obj = json!({
            "id": self.id,
            "kind": self.kind.as_str(),
        });
        if !self.points.is_empty() {
            obj["points"] =
                Value::Array(self.points.iter().map(|(x, y)| json!([*x, *y])).collect());
        }
        if matches!(
            self.kind,
            ShapeKind::Rect | ShapeKind::Ellipse | ShapeKind::Text | ShapeKind::Image
        ) {
            obj["x"] = json!(self.x);
            obj["y"] = json!(self.y);
            obj["width"] = json!(self.width);
            obj["height"] = json!(self.height);
        }
        if let Some(stroke) = &self.stroke {
            obj["stroke"] = stroke.clone().into();
        }
        if let Some(fill) = &self.fill {
            obj["fill"] = fill.clone().into();
        }
        if let Some(text) = &self.text {
            obj["text"] = text.clone().into();
        }
        if let Some(src) = &self.src {
            obj["src"] = src.clone().into();
        }
        obj
    }

    fn bounds(&self) -> (f32, f32, f32, f32) {
        match self.kind {
            ShapeKind::Path | ShapeKind::Line | ShapeKind::Arrow if !self.points.is_empty() => {
                let mut min_x = f32::INFINITY;
                let mut min_y = f32::INFINITY;
                let mut max_x = f32::NEG_INFINITY;
                let mut max_y = f32::NEG_INFINITY;
                for &(x, y) in &self.points {
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                }
                (
                    min_x,
                    min_y,
                    (max_x - min_x).max(8.),
                    (max_y - min_y).max(8.),
                )
            }
            _ => {
                let w = self.width.max(16.);
                let h = self.height.max(16.);
                (self.x, self.y, w, h)
            }
        }
    }

    fn hit(&self, x: f32, y: f32) -> bool {
        let (bx, by, bw, bh) = self.bounds();
        let pad = 6.;
        x >= bx - pad && x <= bx + bw + pad && y >= by - pad && y <= by + bh + pad
    }

    fn translate(&mut self, dx: f32, dy: f32) {
        self.x += dx;
        self.y += dy;
        for (px, py) in &mut self.points {
            *px += dx;
            *py += dy;
        }
    }
}

/// Parses a `tools` attribute (`"select pen rect"` or comma-separated).
pub fn parse_tools(attr: Option<&str>) -> Vec<Tool> {
    let parsed: Vec<Tool> = attr
        .unwrap_or("select pen line arrow rect ellipse text eraser")
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter_map(Tool::parse)
        .collect();
    if parsed.is_empty() {
        vec![Tool::Select, Tool::Pen, Tool::Rect, Tool::Eraser]
    } else {
        parsed
    }
}

/// Parses a `shapes` array from view data.
pub fn parse_shapes(value: &Value) -> Vec<Shape> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Shape::from_json)
        .collect()
}

/// Emitted by [`PluginCanvas`] when the user finishes drawing, moving, or
/// erasing shapes.
pub enum CanvasEvent {
    Shapes {
        added: Vec<Value>,
        changed: Vec<Value>,
        removed: Vec<String>,
    },
}

enum Dragging {
    Draw(Shape),
    Move {
        id: String,
        last: (f32, f32),
        moved: bool,
    },
    Pan {
        last: Point<Pixels>,
    },
}

/// Interactive drawing surface for `refmd-canvas`.
pub struct PluginCanvas {
    shapes: Vec<Shape>,
    tools: Vec<Tool>,
    active_tool: Tool,
    selected: Option<String>,
    zoom: f32,
    pan: (f32, f32),
    dragging: Option<Dragging>,
    origin: std::rc::Rc<std::cell::Cell<Point<Pixels>>>,
    focus: FocusHandle,
    next_id: u64,
}

impl EventEmitter<CanvasEvent> for PluginCanvas {}

impl PluginCanvas {
    pub fn new(shapes: Vec<Shape>, tools: Vec<Tool>, cx: &mut Context<Self>) -> Self {
        let active_tool = tools.first().copied().unwrap_or(Tool::Select);
        Self {
            shapes,
            tools,
            active_tool,
            selected: None,
            zoom: 1.,
            pan: (0., 0.),
            dragging: None,
            origin: Default::default(),
            focus: cx.focus_handle(),
            next_id: 1,
        }
    }

    /// Updates shapes and tools from the plugin's latest data unless a
    /// local stroke is currently in progress.
    pub fn sync(&mut self, shapes: Vec<Shape>, tools: Vec<Tool>, cx: &mut Context<Self>) {
        if self.dragging.is_none() && self.shapes != shapes {
            self.shapes = shapes;
            cx.notify();
        }
        if self.tools != tools {
            self.tools = tools;
            if !self.tools.contains(&self.active_tool) {
                self.active_tool = self.tools.first().copied().unwrap_or(Tool::Select);
            }
            cx.notify();
        }
    }

    fn to_canvas(&self, pos: Point<Pixels>) -> (f32, f32) {
        let origin = self.origin.get();
        let x = (f32::from(pos.x - origin.x) - self.pan.0) / self.zoom;
        let y = (f32::from(pos.y - origin.y) - self.pan.1) / self.zoom;
        (x, y)
    }

    fn next_shape_id(&mut self) -> String {
        let id = format!("s-{}", self.next_id);
        self.next_id += 1;
        id
    }

    fn on_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if event.button == MouseButton::Middle {
            self.dragging = Some(Dragging::Pan {
                last: event.position,
            });
            return;
        }
        let (x, y) = self.to_canvas(event.position);
        match self.active_tool {
            Tool::Select => {
                let hit = self
                    .shapes
                    .iter()
                    .rev()
                    .find(|s| s.hit(x, y))
                    .map(|s| s.id.clone());
                self.selected = hit.clone();
                if let Some(id) = hit {
                    self.dragging = Some(Dragging::Move {
                        id,
                        last: (x, y),
                        moved: false,
                    });
                }
                cx.notify();
            }
            Tool::Eraser => {
                if let Some(pos) = self.shapes.iter().rposition(|s| s.hit(x, y)) {
                    let removed = self.shapes.remove(pos).id;
                    if self.selected.as_deref() == Some(&removed) {
                        self.selected = None;
                    }
                    cx.emit(CanvasEvent::Shapes {
                        added: Vec::new(),
                        changed: Vec::new(),
                        removed: vec![removed],
                    });
                    cx.notify();
                }
            }
            Tool::Text => {
                let id = self.next_shape_id();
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
                    text: Some("Text".to_owned()),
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
            tool => {
                let kind = match tool {
                    Tool::Pen => ShapeKind::Path,
                    Tool::Line => ShapeKind::Line,
                    Tool::Arrow => ShapeKind::Arrow,
                    Tool::Rect => ShapeKind::Rect,
                    Tool::Ellipse => ShapeKind::Ellipse,
                    _ => return,
                };
                let id = self.next_shape_id();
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
                self.dragging = Some(Dragging::Draw(shape));
                cx.notify();
            }
        }
    }

    fn on_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(mut drag) = self.dragging.take() else {
            return;
        };
        match &mut drag {
            Dragging::Pan { last } => {
                self.pan.0 += f32::from(event.position.x - last.x);
                self.pan.1 += f32::from(event.position.y - last.y);
                *last = event.position;
            }
            Dragging::Move { id, last, moved } => {
                let (x, y) = self.to_canvas(event.position);
                let (dx, dy) = (x - last.0, y - last.1);
                if dx.abs() > 0.1 || dy.abs() > 0.1 {
                    if let Some(shape) = self.shapes.iter_mut().find(|s| s.id == *id) {
                        shape.translate(dx, dy);
                    }
                    *last = (x, y);
                    *moved = true;
                }
            }
            Dragging::Draw(shape) => {
                let (x, y) = self.to_canvas(event.position);
                match shape.kind {
                    ShapeKind::Path => shape.points.push((x, y)),
                    ShapeKind::Line | ShapeKind::Arrow => {
                        if shape.points.len() >= 2 {
                            shape.points[1] = (x, y);
                        }
                    }
                    ShapeKind::Rect | ShapeKind::Ellipse => {
                        shape.width = (x - shape.x).abs();
                        shape.height = (y - shape.y).abs();
                        if x < shape.x {
                            shape.x = x;
                        }
                        if y < shape.y {
                            shape.y = y;
                        }
                    }
                    _ => {}
                }
            }
        }
        self.dragging = Some(drag);
        cx.notify();
    }

    fn on_up(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.dragging.take() else {
            return;
        };
        match drag {
            Dragging::Pan { .. } => {}
            Dragging::Move { id, moved, .. } => {
                if moved && let Some(shape) = self.shapes.iter().find(|s| s.id == id) {
                    cx.emit(CanvasEvent::Shapes {
                        added: Vec::new(),
                        changed: vec![shape.to_json()],
                        removed: Vec::new(),
                    });
                }
            }
            Dragging::Draw(shape) => {
                self.shapes.push(shape.clone());
                cx.emit(CanvasEvent::Shapes {
                    added: vec![shape.to_json()],
                    changed: Vec::new(),
                    removed: Vec::new(),
                });
            }
        }
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let Some(selected) = self.selected.clone() else {
            return;
        };
        let step = 10.;
        match event.keystroke.key.as_str() {
            "escape" => {
                self.selected = None;
                cx.notify();
            }
            "backspace" | "delete" => {
                if let Some(pos) = self.shapes.iter().position(|s| s.id == selected) {
                    self.shapes.remove(pos);
                    self.selected = None;
                    cx.emit(CanvasEvent::Shapes {
                        added: Vec::new(),
                        changed: Vec::new(),
                        removed: vec![selected],
                    });
                    cx.notify();
                }
            }
            "left" | "right" | "up" | "down" => {
                let (dx, dy) = match event.keystroke.key.as_str() {
                    "left" => (-step, 0.),
                    "right" => (step, 0.),
                    "up" => (0., -step),
                    "down" => (0., step),
                    _ => (0., 0.),
                };
                if let Some(shape) = self.shapes.iter_mut().find(|s| s.id == selected) {
                    shape.translate(dx, dy);
                    let updated = shape.to_json();
                    cx.emit(CanvasEvent::Shapes {
                        added: Vec::new(),
                        changed: vec![updated],
                        removed: Vec::new(),
                    });
                    cx.notify();
                }
            }
            _ => {}
        }
    }
}

fn parse_color(text: Option<&str>, fallback: Hsla) -> Hsla {
    let Some(hex) = text.and_then(|t| t.strip_prefix('#')) else {
        return fallback;
    };
    let (r, g, b) = match hex.len() {
        3 => {
            let Ok(r) = u8::from_str_radix(&hex[0..1], 16) else {
                return fallback;
            };
            let Ok(g) = u8::from_str_radix(&hex[1..2], 16) else {
                return fallback;
            };
            let Ok(b) = u8::from_str_radix(&hex[2..3], 16) else {
                return fallback;
            };
            (r * 17, g * 17, b * 17)
        }
        6 => {
            let Ok(r) = u8::from_str_radix(&hex[0..2], 16) else {
                return fallback;
            };
            let Ok(g) = u8::from_str_radix(&hex[2..4], 16) else {
                return fallback;
            };
            let Ok(b) = u8::from_str_radix(&hex[4..6], 16) else {
                return fallback;
            };
            (r, g, b)
        }
        _ => return fallback,
    };
    Hsla::from(Rgba {
        r: f32::from(r) / 255.,
        g: f32::from(g) / 255.,
        b: f32::from(b) / 255.,
        a: 1.,
    })
}

#[allow(clippy::too_many_arguments)]
fn paint_shape(
    shape: &Shape,
    origin: Point<Pixels>,
    pan: (f32, f32),
    zoom: f32,
    default_stroke: Hsla,
    selected: bool,
    accent: Hsla,
    window: &mut Window,
) {
    let pt = |x: f32, y: f32| {
        point(
            origin.x + px(x * zoom + pan.0),
            origin.y + px(y * zoom + pan.1),
        )
    };
    let stroke = if selected {
        accent
    } else {
        parse_color(shape.stroke.as_deref(), default_stroke)
    };
    let sw = px((shape.stroke_width * zoom).max(1.));
    match shape.kind {
        ShapeKind::Rect | ShapeKind::Image => {
            let b = Bounds::new(
                pt(shape.x, shape.y),
                size(px(shape.width * zoom), px(shape.height * zoom)),
            );
            let bg = shape
                .fill
                .as_deref()
                .map(|f| parse_color(Some(f), transparent_black()))
                .unwrap_or_else(transparent_black);
            window.paint_quad(quad(
                b,
                px(2.),
                bg,
                Edges::all(sw),
                stroke,
                BorderStyle::Solid,
            ));
        }
        ShapeKind::Ellipse => {
            let b = Bounds::new(
                pt(shape.x, shape.y),
                size(px(shape.width * zoom), px(shape.height * zoom)),
            );
            let radius = px((shape.width.min(shape.height) * zoom * 0.5).max(1.));
            let bg = shape
                .fill
                .as_deref()
                .map(|f| parse_color(Some(f), transparent_black()))
                .unwrap_or_else(transparent_black);
            window.paint_quad(quad(
                b,
                radius,
                bg,
                Edges::all(sw),
                stroke,
                BorderStyle::Solid,
            ));
        }
        ShapeKind::Path | ShapeKind::Line | ShapeKind::Arrow => {
            if shape.points.len() >= 2 {
                let mut builder = PathBuilder::stroke(sw);
                let (x0, y0) = shape.points[0];
                builder.move_to(pt(x0, y0));
                for &(x, y) in &shape.points[1..] {
                    builder.line_to(pt(x, y));
                }
                if shape.kind == ShapeKind::Arrow {
                    let (ax, ay) = shape.points[shape.points.len() - 2];
                    let (bx, by) = shape.points[shape.points.len() - 1];
                    let angle = (by - ay).atan2(bx - ax);
                    let head = 10.;
                    for delta in [2.6f32, -2.6f32] {
                        builder.move_to(pt(bx, by));
                        builder.line_to(pt(
                            bx + head * (angle + delta).cos(),
                            by + head * (angle + delta).sin(),
                        ));
                    }
                }
                if let Ok(path) = builder.build() {
                    window.paint_path(path, stroke);
                }
            }
        }
        ShapeKind::Text => {
            // Text shapes are rendered as accessible positioned labels in the DOM layer.
            if selected {
                let (bx, by, bw, bh) = shape.bounds();
                let b = Bounds::new(pt(bx, by), size(px(bw * zoom), px(bh * zoom)));
                window.paint_quad(quad(
                    b,
                    px(2.),
                    transparent_black(),
                    Edges::all(px(1.)),
                    accent,
                    BorderStyle::Dashed,
                ));
            }
        }
    }
}

impl Render for PluginCanvas {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut all_shapes = self.shapes.clone();
        if let Some(Dragging::Draw(preview)) = &self.dragging {
            all_shapes.push(preview.clone());
        }
        let text_shapes: Vec<(String, f32, f32, String)> = all_shapes
            .iter()
            .filter(|s| s.kind == ShapeKind::Text)
            .filter_map(|s| Some((s.id.clone(), s.x, s.y, s.text.clone()?)))
            .collect();
        let pan = self.pan;
        let zoom = self.zoom;
        let selected = self.selected.clone();
        let selected_paint = selected.clone();
        let default_stroke = cx.theme().foreground;
        let accent = cx.theme().primary;
        let origin_cell = self.origin.clone();

        v_flex()
            .id("refmd-canvas")
            .test_support()
            .w_full()
            .min_h(px(240.))
            .border_1()
            .border_color(cx.theme().border)
            .rounded(cx.theme().radius)
            .overflow_hidden()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| this.on_key(event, cx)))
            .child(
                h_flex()
                    .w_full()
                    .px_2()
                    .py_1()
                    .gap_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().secondary)
                    .children(self.tools.iter().copied().enumerate().map(|(idx, tool)| {
                        let active = self.active_tool == tool;
                        Button::new(("canvas-tool", idx))
                            .ghost()
                            .xsmall()
                            .selected(active)
                            .label(tool.label())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.active_tool = tool;
                                cx.notify();
                            }))
                    }))
                    .child(div().flex_1())
                    .child(
                        Button::new("canvas-zoom-out")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Minus)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.zoom = (this.zoom / 1.25).max(0.25);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{}%", (self.zoom * 100.).round() as i32)),
                    )
                    .child(
                        Button::new("canvas-zoom-in")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Plus)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.zoom = (this.zoom * 1.25).min(4.);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id("canvas-surface")
                    .relative()
                    .flex_1()
                    .min_h(px(200.))
                    .w_full()
                    .bg(cx.theme().background)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            this.on_down(event, window, cx)
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            this.on_down(event, window, cx)
                        }),
                    )
                    .on_mouse_move(
                        cx.listener(|this, event: &MouseMoveEvent, _, cx| this.on_move(event, cx)),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.on_up(cx)),
                    )
                    .on_mouse_up(
                        MouseButton::Middle,
                        cx.listener(|this, _, _, cx| this.on_up(cx)),
                    )
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                origin_cell.set(bounds.origin);
                                bounds
                            },
                            move |bounds, _, window, _| {
                                for shape in &all_shapes {
                                    let is_selected = selected_paint.as_deref() == Some(&shape.id);
                                    paint_shape(
                                        shape,
                                        bounds.origin,
                                        pan,
                                        zoom,
                                        default_stroke,
                                        is_selected,
                                        accent,
                                        window,
                                    );
                                }
                            },
                        )
                        .absolute()
                        .size_full(),
                    )
                    .children(text_shapes.into_iter().map(|(id, x, y, text)| {
                        div()
                            .id(SharedString::from(format!("canvas-text-{id}")))
                            .absolute()
                            .left(px(x * zoom + pan.0))
                            .top(px(y * zoom + pan.1))
                            .text_sm()
                            .when(selected.as_deref() == Some(id.as_str()), |this| {
                                this.text_color(accent)
                            })
                            .child(text)
                    })),
            )
    }
}
