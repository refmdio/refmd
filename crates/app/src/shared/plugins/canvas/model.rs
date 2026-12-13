//! Data model, JSON Canvas 1.0 node/edge types, freehand shapes, geometry,
//! alignment/distribution helpers, and preset color palette for `refmd-canvas`.

use gpui_kit::*;
use serde_json::{Value, json};

/// A tool offered by a `refmd-canvas` toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Select,
    Pan,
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
            "pan" | "hand" => Self::Pan,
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

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Select => "canvas.tool.select",
            Self::Pan => "canvas.tool.pan",
            Self::Pen => "canvas.tool.pen",
            Self::Line => "canvas.tool.line",
            Self::Arrow => "canvas.tool.arrow",
            Self::Rect => "canvas.tool.rect",
            Self::Ellipse => "canvas.tool.ellipse",
            Self::Text => "canvas.tool.text",
            Self::Eraser => "canvas.tool.eraser",
        }
    }
}

/// JSON Canvas 6 preset accent colors (`"1"`..`"6"`).
pub const PRESET_COLORS: [(&str, &str); 6] = [
    ("1", "#e06c75"), // Red
    ("2", "#d19a66"), // Orange
    ("3", "#e5c07b"), // Yellow
    ("4", "#98c379"), // Green
    ("5", "#56b6c2"), // Cyan
    ("6", "#c678dd"), // Purple
];

pub fn resolve_canvas_color(color: Option<&str>, fallback: Hsla) -> Hsla {
    let Some(raw) = color.map(str::trim).filter(|s| !s.is_empty()) else {
        return fallback;
    };
    let hex = PRESET_COLORS
        .iter()
        .find_map(|(k, v)| (*k == raw).then_some(*v))
        .unwrap_or(raw);
    crate::shared::theme_values::parse_color(hex).unwrap_or(fallback)
}

/// JSON Canvas 1.0 node kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    Text,
    File,
    Group,
}

impl NodeKind {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "text" => Self::Text,
            "file" => Self::File,
            "group" => Self::Group,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::File => "file",
            Self::Group => "group",
        }
    }
}

/// Which side of a node an edge attaches to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeSide {
    Top,
    Right,
    Bottom,
    Left,
}

impl EdgeSide {
    pub const ALL: [Self; 4] = [Self::Top, Self::Right, Self::Bottom, Self::Left];

    pub fn parse(name: &str) -> Self {
        match name {
            "top" => Self::Top,
            "bottom" => Self::Bottom,
            "left" => Self::Left,
            _ => Self::Right,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Right => "right",
            Self::Bottom => "bottom",
            Self::Left => "left",
        }
    }

    pub fn normal(self) -> (f32, f32) {
        match self {
            Self::Top => (0., -1.),
            Self::Right => (1., 0.),
            Self::Bottom => (0., 1.),
            Self::Left => (-1., 0.),
        }
    }

    pub fn opposite(self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::Right => Self::Left,
            Self::Bottom => Self::Top,
            Self::Left => Self::Right,
        }
    }
}

/// One JSON Canvas node (unified Markdown card, workspace file card, or group).
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasNode {
    pub id: String,
    pub kind: NodeKind,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub color: Option<String>,
    pub text: Option<String>,
    pub file: Option<String>,
    pub title: Option<String>,
    pub preview: Option<String>,
    pub label: Option<String>,
}

impl CanvasNode {
    pub fn from_json(value: &Value) -> Option<Self> {
        let id = value["id"].as_str()?.to_owned();
        let kind = NodeKind::parse(value["type"].as_str().unwrap_or("text"))?;
        let min_w = if kind == NodeKind::Group { 180. } else { 120. };
        let min_h = if kind == NodeKind::Group { 120. } else { 60. };
        Some(Self {
            id,
            kind,
            x: value["x"].as_f64().unwrap_or(0.) as f32,
            y: value["y"].as_f64().unwrap_or(0.) as f32,
            width: (value["width"].as_f64().unwrap_or(260.) as f32).max(min_w),
            height: (value["height"].as_f64().unwrap_or(140.) as f32).max(min_h),
            color: value["color"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            text: value["text"].as_str().map(str::to_owned),
            file: value["file"].as_str().map(str::to_owned),
            title: value["title"].as_str().map(str::to_owned),
            preview: value["preview"].as_str().map(str::to_owned),
            label: value["label"].as_str().map(str::to_owned),
        })
    }

    pub fn to_json(&self) -> Value {
        let mut obj = json!({
            "id": self.id,
            "type": self.kind.as_str(),
            "x": self.x.round(),
            "y": self.y.round(),
            "width": self.width.round(),
            "height": self.height.round(),
        });
        if let Some(color) = &self.color {
            obj["color"] = color.clone().into();
        }
        if let Some(text) = &self.text {
            obj["text"] = text.clone().into();
        }
        if let Some(file) = &self.file {
            obj["file"] = file.clone().into();
        }
        if let Some(title) = &self.title {
            obj["title"] = title.clone().into();
        }
        if let Some(preview) = &self.preview {
            obj["preview"] = preview.clone().into();
        }
        if let Some(label) = &self.label {
            obj["label"] = label.clone().into();
        }
        obj
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x <= self.x + self.width && y >= self.y && y <= self.y + self.height
    }

    pub fn center(&self) -> (f32, f32) {
        (self.x + self.width * 0.5, self.y + self.height * 0.5)
    }

    pub fn intersects_rect(&self, rx: f32, ry: f32, rw: f32, rh: f32) -> bool {
        self.x < rx + rw
            && self.x + self.width > rx
            && self.y < ry + rh
            && self.y + self.height > ry
    }

    pub fn side_point(&self, side: EdgeSide) -> (f32, f32) {
        match side {
            EdgeSide::Top => (self.x + self.width * 0.5, self.y),
            EdgeSide::Right => (self.x + self.width, self.y + self.height * 0.5),
            EdgeSide::Bottom => (self.x + self.width * 0.5, self.y + self.height),
            EdgeSide::Left => (self.x, self.y + self.height * 0.5),
        }
    }

    pub fn nearest_side(&self, x: f32, y: f32) -> EdgeSide {
        EdgeSide::ALL
            .into_iter()
            .min_by(|a, b| {
                let (ax, ay) = self.side_point(*a);
                let (bx, by) = self.side_point(*b);
                let da = (ax - x).hypot(ay - y);
                let db = (bx - x).hypot(by - y);
                da.total_cmp(&db)
            })
            .unwrap_or(EdgeSide::Left)
    }
}

/// One JSON Canvas edge connecting two nodes on specific sides.
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasEdge {
    pub id: String,
    pub from_node: String,
    pub from_side: EdgeSide,
    pub to_node: String,
    pub to_side: EdgeSide,
    pub from_end: String,
    pub to_end: String,
    pub color: Option<String>,
    pub label: Option<String>,
}

/// Cubic Bezier control points `(p0, c1, c2, p3)` in canvas coordinates.
pub type CubicBezier = ((f32, f32), (f32, f32), (f32, f32), (f32, f32));

impl CanvasEdge {
    pub fn from_json(value: &Value) -> Option<Self> {
        let id = value["id"].as_str()?.to_owned();
        let from_node = value["fromNode"].as_str()?.to_owned();
        let to_node = value["toNode"].as_str()?.to_owned();
        Some(Self {
            id,
            from_node,
            from_side: EdgeSide::parse(value["fromSide"].as_str().unwrap_or("right")),
            to_node,
            to_side: EdgeSide::parse(value["toSide"].as_str().unwrap_or("left")),
            from_end: value["fromEnd"].as_str().unwrap_or("none").to_owned(),
            to_end: value["toEnd"].as_str().unwrap_or("arrow").to_owned(),
            color: value["color"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            label: value["label"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        })
    }

    pub fn to_json(&self) -> Value {
        let mut obj = json!({
            "id": self.id,
            "fromNode": self.from_node,
            "fromSide": self.from_side.as_str(),
            "toNode": self.to_node,
            "toSide": self.to_side.as_str(),
            "fromEnd": self.from_end,
            "toEnd": self.to_end,
        });
        if let Some(color) = &self.color {
            obj["color"] = color.clone().into();
        }
        if let Some(label) = &self.label {
            obj["label"] = label.clone().into();
        }
        obj
    }

    /// Computes cubic Bezier control points `(p0, c1, c2, p3)` between connected nodes.
    pub fn bezier_points(&self, nodes: &[CanvasNode]) -> Option<CubicBezier> {
        let from = nodes.iter().find(|n| n.id == self.from_node)?;
        let to = nodes.iter().find(|n| n.id == self.to_node)?;
        let p0 = from.side_point(self.from_side);
        let p3 = to.side_point(self.to_side);
        let dist = ((p3.0 - p0.0).hypot(p3.1 - p0.1) * 0.45).clamp(36., 180.);
        let (nx0, ny0) = self.from_side.normal();
        let (nx3, ny3) = self.to_side.normal();
        let c1 = (p0.0 + nx0 * dist, p0.1 + ny0 * dist);
        let c2 = (p3.0 + nx3 * dist, p3.1 + ny3 * dist);
        Some((p0, c1, c2, p3))
    }

    /// Evaluates a point on the edge curve at `t in [0, 1]`.
    pub fn sample_point(
        p0: (f32, f32),
        c1: (f32, f32),
        c2: (f32, f32),
        p3: (f32, f32),
        t: f32,
    ) -> (f32, f32) {
        let u = 1. - t;
        let x = u * u * u * p0.0 + 3. * u * u * t * c1.0 + 3. * u * t * t * c2.0 + t * t * t * p3.0;
        let y = u * u * u * p0.1 + 3. * u * u * t * c1.1 + 3. * u * t * t * c2.1 + t * t * t * p3.1;
        (x, y)
    }

    /// Hit-tests `(x, y)` against sampled segments of the edge curve using a
    /// zoom-compensated screen tolerance (~8px at any zoom level).
    pub fn hit(&self, x: f32, y: f32, zoom: f32, nodes: &[CanvasNode]) -> bool {
        let Some((p0, c1, c2, p3)) = self.bezier_points(nodes) else {
            return false;
        };
        let tol = (8. / zoom.max(0.2)).clamp(6., 28.);
        let steps = 16;
        let mut prev = p0;
        for i in 1..=steps {
            let cur = Self::sample_point(p0, c1, c2, p3, i as f32 / steps as f32);
            if point_to_segment(x, y, prev, cur) <= tol {
                return true;
            }
            prev = cur;
        }
        false
    }
}

/// Freehand/vector shape kind (kept for backward compatibility & sketching layer).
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

/// One freehand/vector shape on a drawing surface.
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
        obj["stroke_width"] = json!(self.stroke_width);
        obj
    }

    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        if matches!(
            self.kind,
            ShapeKind::Path | ShapeKind::Line | ShapeKind::Arrow
        ) && !self.points.is_empty()
        {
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
        } else {
            let w = self.width.max(if self.kind == ShapeKind::Text {
                60.
            } else {
                8.
            });
            let h = self.height.max(if self.kind == ShapeKind::Text {
                20.
            } else {
                8.
            });
            (self.x, self.y, w, h)
        }
    }

    pub fn hit(&self, x: f32, y: f32) -> bool {
        let (bx, by, bw, bh) = self.bounds();
        let pad = 6.;
        x >= bx - pad && x <= bx + bw + pad && y >= by - pad && y <= by + bh + pad
    }

    pub fn translate(&mut self, dx: f32, dy: f32) {
        self.x += dx;
        self.y += dy;
        for pt in &mut self.points {
            pt.0 += dx;
            pt.1 += dy;
        }
    }
}

/// Parse shapes JSON array from plugin data.
pub fn parse_shapes(value: &Value) -> Vec<Shape> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(Shape::from_json).collect())
        .unwrap_or_default()
}

/// Parse JSON Canvas nodes array from plugin data.
pub fn parse_nodes(value: &Value) -> Vec<CanvasNode> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(CanvasNode::from_json).collect())
        .unwrap_or_default()
}

/// Parse JSON Canvas edges array from plugin data.
pub fn parse_edges(value: &Value) -> Vec<CanvasEdge> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(CanvasEdge::from_json).collect())
        .unwrap_or_default()
}

/// Parse space-separated tool names from the `tools` attribute.
pub fn parse_tools(attr: Option<&str>) -> Vec<Tool> {
    let parsed: Vec<Tool> = attr
        .unwrap_or("select pen line arrow rect ellipse text eraser")
        .split_ascii_whitespace()
        .filter_map(Tool::parse)
        .collect();
    if parsed.is_empty() {
        vec![Tool::Select, Tool::Pen]
    } else {
        parsed
    }
}

/// Alignment / distribution operations for multi-selected nodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlignOp {
    Left,
    CenterX,
    Right,
    Top,
    CenterY,
    Bottom,
    DistributeX,
    DistributeY,
}

/// Applies `op` to all nodes whose id is in `selected_ids`.
pub fn align_nodes(nodes: &mut [CanvasNode], selected_ids: &[String], op: AlignOp) -> bool {
    let indices: Vec<usize> = nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| selected_ids.iter().any(|id| id == &n.id))
        .map(|(i, _)| i)
        .collect();
    if indices.len() < 2 {
        return false;
    }
    match op {
        AlignOp::Left => {
            let target = indices
                .iter()
                .map(|&i| nodes[i].x)
                .fold(f32::INFINITY, f32::min);
            for &i in &indices {
                nodes[i].x = target;
            }
        }
        AlignOp::Right => {
            let target = indices
                .iter()
                .map(|&i| nodes[i].x + nodes[i].width)
                .fold(f32::NEG_INFINITY, f32::max);
            for &i in &indices {
                nodes[i].x = target - nodes[i].width;
            }
        }
        AlignOp::CenterX => {
            let min_x = indices
                .iter()
                .map(|&i| nodes[i].x)
                .fold(f32::INFINITY, f32::min);
            let max_x = indices
                .iter()
                .map(|&i| nodes[i].x + nodes[i].width)
                .fold(f32::NEG_INFINITY, f32::max);
            let mid = (min_x + max_x) * 0.5;
            for &i in &indices {
                nodes[i].x = mid - nodes[i].width * 0.5;
            }
        }
        AlignOp::Top => {
            let target = indices
                .iter()
                .map(|&i| nodes[i].y)
                .fold(f32::INFINITY, f32::min);
            for &i in &indices {
                nodes[i].y = target;
            }
        }
        AlignOp::Bottom => {
            let target = indices
                .iter()
                .map(|&i| nodes[i].y + nodes[i].height)
                .fold(f32::NEG_INFINITY, f32::max);
            for &i in &indices {
                nodes[i].y = target - nodes[i].height;
            }
        }
        AlignOp::CenterY => {
            let min_y = indices
                .iter()
                .map(|&i| nodes[i].y)
                .fold(f32::INFINITY, f32::min);
            let max_y = indices
                .iter()
                .map(|&i| nodes[i].y + nodes[i].height)
                .fold(f32::NEG_INFINITY, f32::max);
            let mid = (min_y + max_y) * 0.5;
            for &i in &indices {
                nodes[i].y = mid - nodes[i].height * 0.5;
            }
        }
        AlignOp::DistributeX if indices.len() >= 3 => {
            let mut sorted = indices.clone();
            sorted.sort_by(|&a, &b| nodes[a].x.total_cmp(&nodes[b].x));
            let first = sorted[0];
            let last = *sorted.last().unwrap();
            let total_span = (nodes[last].x + nodes[last].width) - nodes[first].x;
            let sum_w: f32 = sorted.iter().map(|&i| nodes[i].width).sum();
            let gap = ((total_span - sum_w) / (sorted.len() - 1) as f32).max(16.);
            let mut cursor = nodes[first].x + nodes[first].width + gap;
            for &i in &sorted[1..sorted.len() - 1] {
                nodes[i].x = cursor;
                cursor += nodes[i].width + gap;
            }
        }
        AlignOp::DistributeY if indices.len() >= 3 => {
            let mut sorted = indices.clone();
            sorted.sort_by(|&a, &b| nodes[a].y.total_cmp(&nodes[b].y));
            let first = sorted[0];
            let last = *sorted.last().unwrap();
            let total_span = (nodes[last].y + nodes[last].height) - nodes[first].y;
            let sum_h: f32 = sorted.iter().map(|&i| nodes[i].height).sum();
            let gap = ((total_span - sum_h) / (sorted.len() - 1) as f32).max(16.);
            let mut cursor = nodes[first].y + nodes[first].height + gap;
            for &i in &sorted[1..sorted.len() - 1] {
                nodes[i].y = cursor;
                cursor += nodes[i].height + gap;
            }
        }
        _ => return false,
    }
    true
}

/// Snapshot for Undo/Redo history.
#[derive(Clone, Debug, PartialEq)]
pub struct BoardSnapshot {
    pub nodes: Vec<CanvasNode>,
    pub edges: Vec<CanvasEdge>,
    pub shapes: Vec<Shape>,
}

fn point_to_segment(px: f32, py: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len_sq = dx * dx + dy * dy;
    if len_sq < 1e-6 {
        return (px - a.0).hypot(py - a.1);
    }
    let t = (((px - a.0) * dx + (py - a.1) * dy) / len_sq).clamp(0., 1.);
    let proj_x = a.0 + t * dx;
    let proj_y = a.1 + t * dy;
    (px - proj_x).hypot(py - proj_y)
}

#[cfg(test)]
mod tests {
    use super::{AlignOp, EdgeSide, NodeKind, align_nodes, parse_edges, parse_nodes};
    use serde_json::json;

    #[test]
    fn parses_json_canvas_nodes_edges_and_aligns() {
        let mut nodes = parse_nodes(&json!([
            { "id": "n1", "type": "text", "x": 100, "y": 50, "width": 200, "height": 100, "text": "# Hello" },
            { "id": "n2", "type": "file", "x": 400, "y": 120, "width": 220, "height": 120, "file": "ws/doc", "title": "Spec" }
        ]));
        let edges = parse_edges(&json!([
            { "id": "e1", "fromNode": "n1", "fromSide": "right", "toNode": "n2", "toSide": "left", "label": "refs" }
        ]));
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].kind, NodeKind::Text);
        assert_eq!(nodes[1].kind, NodeKind::File);
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].from_side, EdgeSide::Right);
        assert!(edges[0].bezier_points(&nodes).is_some());

        let ids = vec!["n1".to_owned(), "n2".to_owned()];
        assert!(align_nodes(&mut nodes, &ids, AlignOp::Top));
        assert_eq!(nodes[0].y, 50.);
        assert_eq!(nodes[1].y, 50.);
    }
}
