//! Low-level GPUI quad/path painters for `refmd-canvas`: infinite dot grid
//! with zoom LOD, cubic Bezier edges with filled triangular arrowheads,
//! freehand shapes, selection marquee, dock-drag ghost, and snap alignment
//! guides.

use gpui_kit::*;

use super::model::{CanvasEdge, CanvasNode, Shape, ShapeKind, resolve_canvas_color};

/// Paints a subtle infinite dot grid that smoothly doubles its grid spacing
/// when zoomed out instead of disappearing abruptly.
pub fn paint_dot_grid(
    bounds: Bounds<Pixels>,
    pan: (f32, f32),
    zoom: f32,
    dot_color: Hsla,
    window: &mut Window,
) {
    let mut step = 24. * zoom;
    while step < 12. {
        step *= 2.;
        if step > 200. {
            return;
        }
    }
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let start_x = pan.0.rem_euclid(step);
    let start_y = pan.1.rem_euclid(step);
    let dot = (1.9 * zoom).clamp(1.3, 3.0);
    let mut y = start_y;
    while y < h {
        let mut x = start_x;
        while x < w {
            window.paint_quad(fill(
                Bounds::new(
                    point(bounds.origin.x + px(x), bounds.origin.y + px(y)),
                    size(px(dot), px(dot)),
                ),
                dot_color,
            ));
            x += step;
        }
        y += step;
    }
}

/// Paints a cubic Bezier edge connecting two nodes (or a live preview curve)
/// with filled triangular arrowheads.
#[allow(clippy::too_many_arguments)]
pub fn paint_bezier_edge(
    p0: (f32, f32),
    c1: (f32, f32),
    c2: (f32, f32),
    p3: (f32, f32),
    from_arrow: bool,
    to_arrow: bool,
    color: Hsla,
    origin: Point<Pixels>,
    pan: (f32, f32),
    zoom: f32,
    selected: bool,
    window: &mut Window,
) {
    let pt = |x: f32, y: f32| {
        point(
            origin.x + px(x * zoom + pan.0),
            origin.y + px(y * zoom + pan.1),
        )
    };
    let sw = px(((if selected { 3.0 } else { 2.0 }) * zoom).clamp(1.2, 6.));
    let mut builder = PathBuilder::stroke(sw);
    builder.move_to(pt(p0.0, p0.1));
    let steps = 28;
    for i in 1..=steps {
        let s = CanvasEdge::sample_point(p0, c1, c2, p3, i as f32 / steps as f32);
        builder.line_to(pt(s.0, s.1));
    }
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
    if to_arrow {
        let prev = CanvasEdge::sample_point(p0, c1, c2, p3, 0.93);
        paint_filled_arrowhead(prev, p3, color, &pt, window);
    }
    if from_arrow {
        let next = CanvasEdge::sample_point(p0, c1, c2, p3, 0.07);
        paint_filled_arrowhead(next, p0, color, &pt, window);
    }
}

fn paint_filled_arrowhead(
    from: (f32, f32),
    tip: (f32, f32),
    color: Hsla,
    pt: &impl Fn(f32, f32) -> Point<Pixels>,
    window: &mut Window,
) {
    let angle = (tip.1 - from.1).atan2(tip.0 - from.0);
    let head = 11.;
    let spread = 0.44f32;
    let left = (
        tip.0 - head * (angle - spread).cos(),
        tip.1 - head * (angle - spread).sin(),
    );
    let right = (
        tip.0 - head * (angle + spread).cos(),
        tip.1 - head * (angle + spread).sin(),
    );
    let mut fill_builder = PathBuilder::fill();
    fill_builder.move_to(pt(tip.0, tip.1));
    fill_builder.line_to(pt(left.0, left.1));
    fill_builder.line_to(pt(right.0, right.1));
    fill_builder.close();
    if let Ok(path) = fill_builder.build() {
        window.paint_path(path, color);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn paint_edge(
    edge: &CanvasEdge,
    nodes: &[CanvasNode],
    origin: Point<Pixels>,
    pan: (f32, f32),
    zoom: f32,
    default_color: Hsla,
    accent: Hsla,
    selected: bool,
    window: &mut Window,
) {
    let Some((p0, c1, c2, p3)) = edge.bezier_points(nodes) else {
        return;
    };
    let color = if selected {
        accent
    } else {
        resolve_canvas_color(edge.color.as_deref(), default_color)
    };
    paint_bezier_edge(
        p0,
        c1,
        c2,
        p3,
        edge.from_end == "arrow",
        edge.to_end != "none",
        color,
        origin,
        pan,
        zoom,
        selected,
        window,
    );
}

/// Paints a translucent box-selection marquee rectangle in canvas coordinates.
pub fn paint_marquee(
    rect: (f32, f32, f32, f32),
    origin: Point<Pixels>,
    pan: (f32, f32),
    zoom: f32,
    accent: Hsla,
    window: &mut Window,
) {
    let (rx, ry, rw, rh) = rect;
    let b = Bounds::new(
        point(
            origin.x + px(rx * zoom + pan.0),
            origin.y + px(ry * zoom + pan.1),
        ),
        size(px(rw * zoom), px(rh * zoom)),
    );
    window.paint_quad(quad(
        b,
        px(4.),
        accent.opacity(0.12),
        Edges::all(px(1.)),
        accent,
        BorderStyle::Solid,
    ));
}

/// Paints a dashed ghost preview rectangle when dragging a card/group from the
/// bottom dock onto the canvas.
pub fn paint_dock_ghost(
    rect: (f32, f32, f32, f32),
    origin: Point<Pixels>,
    pan: (f32, f32),
    zoom: f32,
    accent: Hsla,
    window: &mut Window,
) {
    let (rx, ry, rw, rh) = rect;
    let b = Bounds::new(
        point(
            origin.x + px(rx * zoom + pan.0),
            origin.y + px(ry * zoom + pan.1),
        ),
        size(px(rw * zoom), px(rh * zoom)),
    );
    window.paint_quad(quad(
        b,
        px(8.),
        accent.opacity(0.08),
        Edges::all(px(1.5)),
        accent.opacity(0.8),
        BorderStyle::Dashed,
    ));
}

/// Paints smart alignment guide lines while dragging or resizing nodes.
pub fn paint_snap_guides(
    guides: &[(Option<f32>, Option<f32>)],
    bounds: Bounds<Pixels>,
    pan: (f32, f32),
    zoom: f32,
    accent: Hsla,
    window: &mut Window,
) {
    let guide_color = accent.opacity(0.6);
    for &(gx, gy) in guides {
        if let Some(x) = gx {
            let sx = bounds.origin.x + px(x * zoom + pan.0);
            window.paint_quad(fill(
                Bounds::new(point(sx, bounds.origin.y), size(px(1.), bounds.size.height)),
                guide_color,
            ));
        }
        if let Some(y) = gy {
            let sy = bounds.origin.y + px(y * zoom + pan.1);
            window.paint_quad(fill(
                Bounds::new(point(bounds.origin.x, sy), size(bounds.size.width, px(1.))),
                guide_color,
            ));
        }
    }
}

/// Paints a freehand/vector shape (backward-compatible sketching layer).
#[allow(clippy::too_many_arguments)]
pub fn paint_shape(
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
        resolve_canvas_color(shape.stroke.as_deref(), default_stroke)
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
                .map(|f| resolve_canvas_color(Some(f), transparent_black()))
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
                .map(|f| resolve_canvas_color(Some(f), transparent_black()))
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
                if let Ok(path) = builder.build() {
                    window.paint_path(path, stroke);
                }
                if shape.kind == ShapeKind::Arrow {
                    let prev = shape.points[shape.points.len() - 2];
                    let tip = shape.points[shape.points.len() - 1];
                    paint_filled_arrowhead(prev, tip, stroke, &pt, window);
                }
            }
        }
        ShapeKind::Text => {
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
