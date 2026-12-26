//! Interactive Workspace & Local Link Graph View: renders a force-directed
//! document link graph (with optional shared-tag edges, 1-hop/2-hop local scope,
//! zoom/pan, search filtering, and click-to-open navigation) identically on
//! Desktop and Web.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::shared::model::ItemId;
use crate::shared::text::display_title;

/// One node in a workspace link graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphNodeItem {
    pub resource: ItemId,
    pub title: String,
    pub tags: Vec<String>,
}

/// Complete graph snapshot for a workspace.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceGraphData {
    pub nodes: Vec<GraphNodeItem>,
    pub edges: Vec<(ItemId, ItemId)>,
}

/// Scope of the rendered graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphScope {
    Workspace,
    Local1Hop,
    Local2Hop,
}

/// Events emitted by [`GraphView`].
pub enum GraphEvent {
    OpenDocument(ItemId),
    Close,
}

#[derive(Clone, Debug)]
struct PositionedNode {
    resource: ItemId,
    title: String,
    degree: usize,
    x: f32,
    y: f32,
}

/// Deterministic Fruchterman-Reingold force-directed layout producing normalized
/// coordinates in `[-1.0, 1.0]`.
pub fn compute_layout(nodes: &[GraphNodeItem], edges: &[(usize, usize)]) -> Vec<(f32, f32)> {
    let n = nodes.len();
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![(0.0, 0.0)];
    }
    let mut pos: Vec<(f32, f32)> = (0..n)
        .map(|i| {
            let angle = (i as f32) * std::f32::consts::TAU / (n as f32);
            let r = 0.55 + ((i % 3) as f32) * 0.12;
            (angle.cos() * r, angle.sin() * r)
        })
        .collect();

    let area = 4.0_f32;
    let k = (area / (n as f32)).sqrt().max(0.18);
    let iterations = if n > 160 { 45 } else { 85 };

    for step in 0..iterations {
        let mut disp = vec![(0.0_f32, 0.0_f32); n];
        // Repulsive forces between pairs (capped O(n^2) for reasonable vaults).
        let stride = if n > 240 { (n / 180).max(1) } else { 1 };
        for i in 0..n {
            let mut j = i + 1;
            while j < n {
                let dx = pos[i].0 - pos[j].0;
                let dy = pos[i].1 - pos[j].1;
                let dist = (dx * dx + dy * dy).sqrt().max(0.02);
                let force = (k * k) / dist;
                let fx = (dx / dist) * force;
                let fy = (dy / dist) * force;
                disp[i].0 += fx;
                disp[i].1 += fy;
                disp[j].0 -= fx;
                disp[j].1 -= fy;
                j += stride;
            }
        }
        // Attractive forces along edges.
        for &(a, b) in edges {
            if a >= n || b >= n || a == b {
                continue;
            }
            let dx = pos[a].0 - pos[b].0;
            let dy = pos[a].1 - pos[b].1;
            let dist = (dx * dx + dy * dy).sqrt().max(0.02);
            let force = (dist * dist) / k;
            let fx = (dx / dist) * force * 0.6;
            let fy = (dy / dist) * force * 0.6;
            disp[a].0 -= fx;
            disp[a].1 -= fy;
            disp[b].0 += fx;
            disp[b].1 += fy;
        }
        // Gentle gravity toward center so disconnected components stay in frame.
        for i in 0..n {
            disp[i].0 -= pos[i].0 * 0.18;
            disp[i].1 -= pos[i].1 * 0.18;
        }
        let temp = 0.22 * (1.0 - (step as f32) / (iterations as f32)).max(0.05);
        for i in 0..n {
            let len = (disp[i].0 * disp[i].0 + disp[i].1 * disp[i].1)
                .sqrt()
                .max(0.001);
            let capped = len.min(temp);
            pos[i].0 += (disp[i].0 / len) * capped;
            pos[i].1 += (disp[i].1 / len) * capped;
        }
    }

    // Normalize bounding box into [-0.88, 0.88].
    let (mut min_x, mut max_x) = (f32::INFINITY, f32::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
    for &(x, y) in &pos {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    let span_x = (max_x - min_x).max(0.01);
    let span_y = (max_y - min_y).max(0.01);
    let cx = (min_x + max_x) * 0.5;
    let cy = (min_y + max_y) * 0.5;
    for (x, y) in &mut pos {
        *x = ((*x - cx) / (span_x * 0.5)) * 0.85;
        *y = ((*y - cy) / (span_y * 0.5)) * 0.82;
    }
    pos
}

/// Computes the subset of node indices within `max_hops` undirected steps of
/// `center`.
pub fn local_neighborhood(
    node_count: usize,
    edges: &[(usize, usize)],
    center: usize,
    max_hops: usize,
) -> BTreeSet<usize> {
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); node_count];
    for &(a, b) in edges {
        if a < node_count && b < node_count {
            adj[a].push(b);
            adj[b].push(a);
        }
    }
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    if center < node_count {
        visited.insert(center);
        queue.push_back((center, 0usize));
    }
    while let Some((node, depth)) = queue.pop_front() {
        if depth >= max_hops {
            continue;
        }
        for &next in &adj[node] {
            if visited.insert(next) {
                queue.push_back((next, depth + 1));
            }
        }
    }
    visited
}

pub struct GraphView {
    data: WorkspaceGraphData,
    active_doc: Option<ItemId>,
    scope: GraphScope,
    include_tags: bool,
    zoom: f32,
    pan: (f32, f32),
    pan_drag_start: Option<(Point<Pixels>, (f32, f32))>,
    canvas_size: Rc<Cell<(f32, f32)>>,
    hovered: Option<ItemId>,
    filter: Entity<InputState>,
    positioned: Vec<PositionedNode>,
    edges: Vec<(usize, usize, bool)>,
    _sub: Subscription,
}

impl EventEmitter<GraphEvent> for GraphView {}

impl GraphView {
    pub fn new(
        data: WorkspaceGraphData,
        active_doc: Option<ItemId>,
        scope: GraphScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("graph.filter_placeholder")));
        let _sub = cx.subscribe_in(&filter, window, |this, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.rebuild_layout(cx);
                cx.notify();
            }
        });
        let mut view = Self {
            data,
            active_doc,
            scope,
            include_tags: false,
            zoom: 1.0,
            pan: (0.0, 0.0),
            pan_drag_start: None,
            canvas_size: Rc::new(Cell::new((920.0, 560.0))),
            hovered: None,
            filter,
            positioned: Vec::new(),
            edges: Vec::new(),
            _sub,
        };
        view.rebuild_layout(cx);
        view
    }

    pub fn set_data(
        &mut self,
        data: WorkspaceGraphData,
        active_doc: Option<ItemId>,
        cx: &mut Context<Self>,
    ) {
        self.data = data;
        self.active_doc = active_doc;
        self.rebuild_layout(cx);
        cx.notify();
    }

    pub fn set_scope(&mut self, scope: GraphScope, cx: &mut Context<Self>) {
        self.scope = scope;
        self.rebuild_layout(cx);
        cx.notify();
    }

    fn rebuild_layout(&mut self, cx: &App) {
        let query = self.filter.read(cx).value().trim().to_lowercase();
        let all_index: HashMap<ItemId, usize> = self
            .data
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.resource, i))
            .collect();

        let mut raw_edges: Vec<(usize, usize, bool)> = Vec::new();
        for &(src, dst) in &self.data.edges {
            if let (Some(&a), Some(&b)) = (all_index.get(&src), all_index.get(&dst)) {
                raw_edges.push((a, b, false));
            }
        }
        if self.include_tags {
            let mut by_tag: BTreeMap<String, Vec<usize>> = BTreeMap::new();
            for (idx, node) in self.data.nodes.iter().enumerate() {
                for tag in &node.tags {
                    by_tag
                        .entry(tag.to_ascii_lowercase())
                        .or_default()
                        .push(idx);
                }
            }
            for members in by_tag.values() {
                if members.len() < 2 || members.len() > 24 {
                    continue;
                }
                for pair in members.windows(2) {
                    raw_edges.push((pair[0], pair[1], true));
                }
            }
        }

        let mut kept_indices: BTreeSet<usize> = match (self.scope, self.active_doc) {
            (GraphScope::Local1Hop, Some(center_id)) => all_index
                .get(&center_id)
                .map(|&c| {
                    let simple: Vec<(usize, usize)> =
                        raw_edges.iter().map(|&(a, b, _)| (a, b)).collect();
                    local_neighborhood(self.data.nodes.len(), &simple, c, 1)
                })
                .unwrap_or_default(),
            (GraphScope::Local2Hop, Some(center_id)) => all_index
                .get(&center_id)
                .map(|&c| {
                    let simple: Vec<(usize, usize)> =
                        raw_edges.iter().map(|&(a, b, _)| (a, b)).collect();
                    local_neighborhood(self.data.nodes.len(), &simple, c, 2)
                })
                .unwrap_or_default(),
            _ => (0..self.data.nodes.len()).collect(),
        };

        if !query.is_empty() {
            kept_indices.retain(|&i| {
                let node = &self.data.nodes[i];
                node.title.to_lowercase().contains(&query)
                    || node
                        .tags
                        .iter()
                        .any(|t| t.to_lowercase().contains(query.trim_start_matches('#')))
            });
        }

        let mut old_to_new: HashMap<usize, usize> = HashMap::new();
        let mut sub_nodes = Vec::with_capacity(kept_indices.len());
        for old_idx in kept_indices {
            let new_idx = sub_nodes.len();
            old_to_new.insert(old_idx, new_idx);
            sub_nodes.push(self.data.nodes[old_idx].clone());
        }

        let mut sub_edges: Vec<(usize, usize, bool)> = Vec::new();
        let mut degrees = vec![0usize; sub_nodes.len()];
        for (a, b, is_tag) in raw_edges {
            if let (Some(&na), Some(&nb)) = (old_to_new.get(&a), old_to_new.get(&b))
                && na != nb
            {
                sub_edges.push((na, nb, is_tag));
                degrees[na] += 1;
                degrees[nb] += 1;
            }
        }
        let simple_edges: Vec<(usize, usize)> = sub_edges.iter().map(|&(a, b, _)| (a, b)).collect();
        let coords = compute_layout(&sub_nodes, &simple_edges);

        self.positioned = sub_nodes
            .into_iter()
            .zip(coords)
            .enumerate()
            .map(|(idx, (node, (x, y)))| PositionedNode {
                resource: node.resource,
                title: node.title,
                degree: degrees[idx],
                x,
                y,
            })
            .collect();
        self.edges = sub_edges;
    }
}

impl Render for GraphView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let has_active = self.active_doc.is_some();
        let node_count = self.positioned.len();
        let edge_count = self.edges.len();
        let zoom = self.zoom;
        let pan = self.pan;
        let active_doc = self.active_doc;
        let hovered = self.hovered;

        let nodes_for_canvas = self.positioned.clone();
        let edges_for_canvas = self.edges.clone();
        let link_color = theme.border;
        let active_edge_color = theme.primary;
        let tag_edge_color = theme.muted_foreground.opacity(0.45);

        let canvas_size_ref = self.canvas_size.clone();
        let edge_layer = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                if bounds.size.width <= px(1.) || bounds.size.height <= px(1.) {
                    return;
                }
                let bw = f32::from(bounds.size.width);
                let bh = f32::from(bounds.size.height);
                let prev = canvas_size_ref.get();
                if (prev.0 - bw).abs() > 1.0 || (prev.1 - bh).abs() > 1.0 {
                    canvas_size_ref.set((bw, bh));
                    window.refresh();
                }
                let cx_pt = f32::from(bounds.origin.x) + bw * 0.5 + pan.0;
                let cy_pt = f32::from(bounds.origin.y) + bh * 0.5 + pan.1;
                let half_w = bw * 0.44 * zoom;
                let half_h = bh * 0.42 * zoom;

                for &(a, b, is_tag) in &edges_for_canvas {
                    let (Some(na), Some(nb)) = (nodes_for_canvas.get(a), nodes_for_canvas.get(b))
                    else {
                        continue;
                    };
                    let p1 = point(px(cx_pt + na.x * half_w), px(cy_pt + na.y * half_h));
                    let p2 = point(px(cx_pt + nb.x * half_w), px(cy_pt + nb.y * half_h));
                    let highlighted = hovered.is_some_and(|h| na.resource == h || nb.resource == h)
                        || active_doc.is_some_and(|a| na.resource == a || nb.resource == a);
                    let color = if highlighted {
                        active_edge_color
                    } else if is_tag {
                        tag_edge_color
                    } else {
                        link_color
                    };
                    let mut builder = PathBuilder::stroke(px(if highlighted { 2.0 } else { 1.2 }));
                    builder.move_to(p1);
                    builder.line_to(p2);
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, color);
                    }
                }
            },
        )
        .absolute()
        .inset_0();

        const NODE_WRAP_W: f32 = 140.0;
        let (canvas_w, canvas_h) = self.canvas_size.get();
        let half_w = canvas_w * 0.44 * zoom;
        let half_h = canvas_h * 0.42 * zoom;
        let node_elements: Vec<AnyElement> = self
            .positioned
            .iter()
            .enumerate()
            .map(|(idx, node)| {
                let is_active = active_doc == Some(node.resource);
                let is_hovered = hovered == Some(node.resource);
                let radius = (5.0 + (node.degree.min(12) as f32) * 0.8) * zoom.clamp(0.7, 1.5);
                let center_x = canvas_w * 0.5 + pan.0 + node.x * half_w;
                let center_y = canvas_h * 0.5 + pan.1 + node.y * half_h;
                let res = node.resource;
                let label: SharedString = display_title(&node.title).into();
                let dot_color = if is_active || is_hovered {
                    theme.primary
                } else if node.degree > 0 {
                    theme.foreground.opacity(0.8)
                } else {
                    theme.muted_foreground.opacity(0.6)
                };
                div()
                    .id(("graph-node", idx))
                    .test_support()
                    .absolute()
                    .left(px(center_x - NODE_WRAP_W * 0.5))
                    .top(px(center_y - radius))
                    .w(px(NODE_WRAP_W))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(2.))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_hover(cx.listener(move |this, entered: &bool, _, cx| {
                        this.hovered = (*entered).then_some(res);
                        cx.notify();
                    }))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(GraphEvent::OpenDocument(res));
                    }))
                    .child(
                        div()
                            .w(px(radius * 2.0))
                            .h(px(radius * 2.0))
                            .rounded(px(999.))
                            .bg(dot_color)
                            .border_1()
                            .border_color(theme.background),
                    )
                    .child(
                        div()
                            .px(px(4.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(theme.background.opacity(0.82))
                            .text_xs()
                            .text_color(if is_active || is_hovered {
                                theme.primary
                            } else {
                                theme.foreground
                            })
                            .max_w(px(140.))
                            .truncate()
                            .child(label),
                    )
                    .into_any_element()
            })
            .collect();

        v_flex()
            .id("graph-view")
            .test_support()
            .size_full()
            .bg(theme.background)
            .child(
                h_flex()
                    .w_full()
                    .px_4()
                    .py_2()
                    .gap_2()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(Icon::new(IconName::Folder).size(px(16.)))
                            .child(
                                Label::new(tr("graph.title"))
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .child(
                                Label::new(format!("{node_count} · {edge_count}"))
                                    .text_xs()
                                    .text_color(theme.muted_foreground),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("graph-scope-workspace")
                                    .ghost()
                                    .xsmall()
                                    .label(tr("graph.scope_workspace"))
                                    .when(self.scope == GraphScope::Workspace, |b| b.primary())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_scope(GraphScope::Workspace, cx);
                                    })),
                            )
                            .when(has_active, |bar| {
                                bar.child(
                                    Button::new("graph-scope-local-1")
                                        .ghost()
                                        .xsmall()
                                        .label(tr("graph.scope_local"))
                                        .when(self.scope == GraphScope::Local1Hop, |b| b.primary())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.set_scope(GraphScope::Local1Hop, cx);
                                        })),
                                )
                                .child(
                                    Button::new("graph-scope-local-2")
                                        .ghost()
                                        .xsmall()
                                        .label(tr("graph.scope_local_2"))
                                        .when(self.scope == GraphScope::Local2Hop, |b| b.primary())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.set_scope(GraphScope::Local2Hop, cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new("graph-toggle-tags")
                                    .ghost()
                                    .xsmall()
                                    .label(tr("graph.show_tags"))
                                    .when(self.include_tags, |b| b.primary())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.include_tags = !this.include_tags;
                                        this.rebuild_layout(cx);
                                        cx.notify();
                                    })),
                            )
                            .child(div().w(px(160.)).child(Input::new(&self.filter).small()))
                            .child(
                                Button::new("graph-zoom-out")
                                    .ghost()
                                    .xsmall()
                                    .label("−")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.zoom = (this.zoom / 1.2).clamp(0.4, 3.0);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("graph-zoom-reset")
                                    .ghost()
                                    .xsmall()
                                    .label(format!("{}%", (self.zoom * 100.0).round() as i32))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.zoom = 1.0;
                                        this.pan = (0.0, 0.0);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("graph-zoom-in")
                                    .ghost()
                                    .xsmall()
                                    .label("+")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.zoom = (this.zoom * 1.2).clamp(0.4, 3.0);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("graph-close")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Close)
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(GraphEvent::Close);
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, _| {
                            this.pan_drag_start = Some((event.position, this.pan));
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                        if let Some((start_pos, start_pan)) = this.pan_drag_start {
                            if event.pressed_button == Some(MouseButton::Left) {
                                let dx = f32::from(event.position.x - start_pos.x);
                                let dy = f32::from(event.position.y - start_pos.y);
                                this.pan = (start_pan.0 + dx, start_pan.1 + dy);
                                cx.notify();
                            } else {
                                this.pan_drag_start = None;
                            }
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| {
                            this.pan_drag_start = None;
                        }),
                    )
                    .child(edge_layer)
                    .when(self.positioned.is_empty(), |area| {
                        area.flex().items_center().justify_center().child(
                            Label::new(tr("graph.empty"))
                                .text_sm()
                                .text_color(theme.muted_foreground),
                        )
                    })
                    .children(node_elements),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{GraphNodeItem, ItemId, compute_layout, local_neighborhood};

    #[test]
    fn layout_and_local_neighborhood_are_deterministic_and_bounded() {
        let nodes = vec![
            GraphNodeItem {
                resource: ItemId([1; 16]),
                title: "A".into(),
                tags: vec!["rust".into()],
            },
            GraphNodeItem {
                resource: ItemId([2; 16]),
                title: "B".into(),
                tags: vec!["rust".into()],
            },
            GraphNodeItem {
                resource: ItemId([3; 16]),
                title: "C".into(),
                tags: Vec::new(),
            },
            GraphNodeItem {
                resource: ItemId([4; 16]),
                title: "Isolated".into(),
                tags: Vec::new(),
            },
        ];
        let edges = vec![(0, 1), (1, 2)];
        let coords = compute_layout(&nodes, &edges);
        assert_eq!(coords.len(), 4);
        for (x, y) in coords {
            assert!(x.is_finite() && (-1.0..=1.0).contains(&x));
            assert!(y.is_finite() && (-1.0..=1.0).contains(&y));
        }
        assert_eq!(local_neighborhood(4, &edges, 0, 1), BTreeSet::from([0, 1]));
        assert_eq!(
            local_neighborhood(4, &edges, 0, 2),
            BTreeSet::from([0, 1, 2])
        );
    }
}
