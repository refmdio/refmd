//! Pointer, wheel, keyboard, toolbar, and note-picker event handlers for Canvas.

use refmd_sdk::host::{self, OpenTarget};
use serde_json::{Value, json};

use crate::state::{DragMode, MAX_UNDO, Tool, ViewState, excerpt};

fn has_modifier(event: &Value, name: &str) -> bool {
    event["modifiers"]
        .as_array()
        .is_some_and(|arr| arr.iter().any(|m| m.as_str() == Some(name)))
}

pub(crate) fn handle_view_event(state: &mut ViewState, event: &Value, language: &str) -> Value {
    let fields = event["fields"].as_object();
    if let Some(filter) = fields
        .and_then(|f| f.get("note-filter"))
        .and_then(Value::as_str)
    {
        state.note_filter = filter.to_owned();
    }
    if let Some(editing_id) = state.editing.as_deref() {
        let field_id = format!("edit-text:{editing_id}");
        if let Some(text) = fields
            .and_then(|f| f.get(&field_id))
            .and_then(Value::as_str)
        {
            state.editing_text = text.to_owned();
        }
    }
    let target = event["target"].as_str().unwrap_or_default();
    let kind = event["type"].as_str().unwrap_or_default();
    let val = &event["value"];
    let mut mutated = false;

    match (target, kind) {
        ("stage", "resize") => {
            state.update_stage_size(val);
        }
        // Viewport wheel: pan or Ctrl/Meta+wheel zoom
        ("stage", "wheel") => {
            state.update_stage_size(val);
            let sx = val["x"].as_f64().unwrap_or(state.stage_size.0 * 0.5);
            let sy = val["y"].as_f64().unwrap_or(state.stage_size.1 * 0.5);
            let dx = val["dx"].as_f64().unwrap_or(0.0);
            let dy = val["dy"].as_f64().unwrap_or(0.0);
            if has_modifier(event, "ctrl") || has_modifier(event, "meta") {
                let factor = (1.0 + dy.clamp(-80.0, 80.0) * 0.0045).clamp(0.75, 1.35);
                state.zoom_at(factor, sx, sy);
            } else if has_modifier(event, "shift") && dx.abs() < 0.01 {
                state.pan.0 += dy;
            } else {
                state.pan.0 += dx;
                state.pan.1 += dy;
            }
        }
        // Stage pointer down: pan or freehand pen
        ("stage", "pointerdown") => {
            state.update_stage_size(val);
            if state.editing.is_some() && state.commit_edit(fields) {
                mutated = true;
            }
            state.selected = None;
            state.connecting_from = None;
            let sx = val["x"].as_f64().unwrap_or(0.0);
            let sy = val["y"].as_f64().unwrap_or(0.0);
            let click_count = val["click_count"].as_u64().unwrap_or(1);
            if click_count == 2 && state.editable && state.tool == Tool::Select {
                state.push_undo();
                let world = state.screen_to_world(sx, sy);
                let id = state.board.add_text_node_at(world);
                state.start_editing(&id);
                mutated = true;
            } else if state.tool == Tool::Pen && state.editable {
                let world = state.screen_to_world(sx, sy);
                state.drag = Some(DragMode::DrawPen {
                    points: vec![world],
                });
            } else if state.tool == Tool::Eraser && state.editable {
                let world = state.screen_to_world(sx, sy);
                let radius = (14.0 / state.zoom).max(8.0);
                let mut erased = false;
                let snapshot = state.board.clone();
                if state.board.erase_stroke_near(world, radius) {
                    state.undo.push(snapshot);
                    if state.undo.len() > MAX_UNDO {
                        state.undo.remove(0);
                    }
                    state.redo.clear();
                    erased = true;
                    mutated = true;
                }
                state.drag = Some(DragMode::Erase { erased });
            } else {
                state.selected = None;
                state.selected_nodes.clear();
                state.selected_edge = None;
                state.drag = Some(DragMode::Pan {
                    start_x: sx,
                    start_y: sy,
                    orig_pan: state.pan,
                });
            }
        }
        // Stage pointer move: update active pan/move/resize/pen drag
        ("stage", "pointermove") => {
            state.update_stage_size(val);
            let sx = val["x"].as_f64().unwrap_or(0.0);
            let sy = val["y"].as_f64().unwrap_or(0.0);
            let world = state.screen_to_world(sx, sy);
            match state.drag.as_mut() {
                Some(DragMode::Pan {
                    start_x,
                    start_y,
                    orig_pan,
                }) => {
                    state.pan = (orig_pan.0 + (sx - *start_x), orig_pan.1 + (sy - *start_y));
                }
                Some(DragMode::MoveNode {
                    id,
                    start_world,
                    orig_pos,
                    peers,
                    moved,
                }) => {
                    let id = id.clone();
                    let peers = peers.clone();
                    let dx = (world.0 - start_world.0).round();
                    let dy = (world.1 - start_world.1).round();
                    let nx = (orig_pos.0 + dx).round();
                    let ny = (orig_pos.1 + dy).round();
                    if !*moved {
                        *moved = true;
                        let snapshot = state.board.clone();
                        state.undo.push(snapshot);
                        if state.undo.len() > MAX_UNDO {
                            state.undo.remove(0);
                        }
                        state.redo.clear();
                    }
                    if let Some(node) = state
                        .board
                        .nodes
                        .iter_mut()
                        .find(|n| n["id"].as_str() == Some(id.as_str()))
                    {
                        node["x"] = json!(nx);
                        node["y"] = json!(ny);
                    }
                    for (peer_id, (px, py)) in peers {
                        if let Some(peer) = state
                            .board
                            .nodes
                            .iter_mut()
                            .find(|n| n["id"].as_str() == Some(peer_id.as_str()))
                        {
                            peer["x"] = json!((px + dx).round());
                            peer["y"] = json!((py + dy).round());
                        }
                    }
                }
                Some(DragMode::ResizeNode {
                    id,
                    start_world,
                    orig_size,
                    moved,
                }) => {
                    let id = id.clone();
                    let nw = (orig_size.0 + (world.0 - start_world.0)).max(100.0).round();
                    let nh = (orig_size.1 + (world.1 - start_world.1)).max(64.0).round();
                    if !*moved {
                        *moved = true;
                        let snapshot = state.board.clone();
                        state.undo.push(snapshot);
                        if state.undo.len() > MAX_UNDO {
                            state.undo.remove(0);
                        }
                        state.redo.clear();
                    }
                    if let Some(node) = state
                        .board
                        .nodes
                        .iter_mut()
                        .find(|n| n["id"].as_str() == Some(id.as_str()))
                    {
                        node["width"] = json!(nw);
                        node["height"] = json!(nh);
                    }
                }
                Some(DragMode::DrawPen { points })
                    if points
                        .last()
                        .is_none_or(|(px, py)| (world.0 - px).hypot(world.1 - py) >= 3.0) =>
                {
                    points.push(world);
                }
                Some(DragMode::Erase { erased }) => {
                    let radius = (14.0 / state.zoom).max(8.0);
                    if !*erased {
                        let snapshot = state.board.clone();
                        if state.board.erase_stroke_near(world, radius) {
                            *erased = true;
                            state.undo.push(snapshot);
                            if state.undo.len() > MAX_UNDO {
                                state.undo.remove(0);
                            }
                            state.redo.clear();
                            mutated = true;
                        }
                    } else if state.board.erase_stroke_near(world, radius) {
                        mutated = true;
                    }
                }
                Some(DragMode::DrawPen { .. }) | None => {}
            }
        }
        ("stage", "pointerup") => match state.drag.take() {
            Some(DragMode::MoveNode { moved: true, .. })
            | Some(DragMode::ResizeNode { moved: true, .. }) => {
                mutated = true;
            }
            Some(DragMode::DrawPen { points }) if points.len() >= 2 => {
                state.push_undo();
                if state.board.add_pen_stroke(&points).is_some() {
                    mutated = true;
                }
            }
            Some(DragMode::Erase { erased: true }) => {
                mutated = true;
            }
            _ => {}
        },
        // Node pointer down: select, edit on double-click, connect, or start moving
        (t, "pointerdown") if t.starts_with("node:") => {
            let node_id = t["node:".len()..].to_owned();
            if state.editing.as_deref() == Some(node_id.as_str()) {
                // Keep the active editor undisturbed while clicking inside it.
            } else {
                if state.editing.is_some() && state.commit_edit(fields) {
                    mutated = true;
                }
                let click_count = val["click_count"].as_u64().unwrap_or(1);
                if click_count >= 2 && state.connecting_from.is_none() {
                    state.drag = None;
                    if let Some(node) = state
                        .board
                        .nodes
                        .iter()
                        .find(|n| n["id"].as_str() == Some(node_id.as_str()))
                        .cloned()
                    {
                        if node["type"].as_str() == Some("file") {
                            if let Some(doc) = node["file"].as_str() {
                                let _ = host::workspace_open(&OpenTarget {
                                    document: Some(doc.to_owned()),
                                    place: Some("new_tab".into()),
                                    ..Default::default()
                                });
                            }
                        } else if state.editable {
                            state.start_editing(&node_id);
                        }
                    }
                } else if let Some(from) = state.connecting_from.take()
                    && state.editable
                {
                    state.push_undo();
                    if state.board.add_edge(&from, &node_id).is_some() {
                        mutated = true;
                    }
                    state.select_single_node(node_id);
                } else {
                    let shift = val["shift"].as_bool().unwrap_or(false);
                    if shift {
                        state.toggle_node_selection(node_id.clone());
                    } else if !state.is_selected_node(&node_id) {
                        state.select_single_node(node_id.clone());
                    } else {
                        state.selected = Some(node_id.clone());
                        state.selected_edge = None;
                    }
                    if state.editable
                        && state.tool == Tool::Select
                        && let Some((nx, ny, _, _)) = state.board.node_rect(&node_id)
                    {
                        let lx = val["x"].as_f64().unwrap_or(0.0);
                        let ly = val["y"].as_f64().unwrap_or(0.0);
                        let (sx, sy) = state.world_to_screen(nx, ny);
                        let start_world = state.screen_to_world(sx.round() + lx, sy.round() + ly);
                        let mut peers: Vec<(String, (f64, f64))> = Vec::new();
                        let is_group = state
                            .board
                            .nodes
                            .iter()
                            .find(|n| n["id"].as_str() == Some(node_id.as_str()))
                            .and_then(|n| n["type"].as_str())
                            == Some("group");
                        if is_group {
                            peers.extend(state.board.enclosed_children(&node_id));
                        }
                        for sel_id in &state.selected_nodes {
                            if sel_id != &node_id
                                && !peers.iter().any(|(pid, _)| pid == sel_id)
                                && let Some((px, py, _, _)) = state.board.node_rect(sel_id)
                            {
                                peers.push((sel_id.clone(), (px, py)));
                            }
                        }
                        state.drag = Some(DragMode::MoveNode {
                            id: node_id,
                            start_world,
                            orig_pos: (nx, ny),
                            peers,
                            moved: false,
                        });
                    }
                }
            }
        }
        (t, "pointerdown") if t.starts_with("resize:") && state.editable => {
            let node_id = t["resize:".len()..].to_owned();
            if let Some((nx, ny, nw, nh)) = state.board.node_rect(&node_id) {
                let lx = val["x"].as_f64().unwrap_or(0.0);
                let ly = val["y"].as_f64().unwrap_or(0.0);
                let hw = val["width"].as_f64().unwrap_or(12.0);
                let hh = val["height"].as_f64().unwrap_or(12.0);
                let (sx, sy) = state.world_to_screen(nx, ny);
                let sw = (nw * state.zoom).round().max(48.0);
                let sh = (nh * state.zoom).round().max(32.0);
                let px = sx.round() + sw - 2.0 - hw + lx;
                let py = sy.round() + sh - 2.0 - hh + ly;
                let start_world = state.screen_to_world(px, py);
                state.drag = Some(DragMode::ResizeNode {
                    id: node_id,
                    start_world,
                    orig_size: (nw, nh),
                    moved: false,
                });
            }
        }
        // Toolbar & action buttons
        ("save-edit", "click") if state.editable => {
            if state.commit_edit(fields) {
                mutated = true;
            }
        }
        (t, "submit") if t.starts_with("edit-form:") && state.editable => {
            if state.commit_edit(fields) {
                mutated = true;
            }
        }
        ("tool:select", "click") => state.tool = Tool::Select,
        ("tool:pan", "click") => state.tool = Tool::Pan,
        ("tool:pen", "click") => state.tool = Tool::Pen,
        ("tool:eraser", "click") => state.tool = Tool::Eraser,
        (t, "click") if t.starts_with("edge:") => {
            let edge_id = t["edge:".len()..].to_owned();
            state.selected = None;
            state.selected_nodes.clear();
            state.edge_label_draft = state
                .board
                .edges
                .iter()
                .find(|e| e["id"].as_str() == Some(edge_id.as_str()))
                .and_then(|e| e["label"].as_str())
                .unwrap_or_default()
                .to_owned();
            state.selected_edge = Some(edge_id);
        }
        ("edge-label-input", "input" | "change") => {
            state.edge_label_draft = val.as_str().unwrap_or_default().to_owned();
        }
        ("edge-label-form", "submit") | ("save-edge-label", "click") if state.editable => {
            if let Some(edge_id) = state.selected_edge.clone() {
                let label = fields
                    .and_then(|f| f.get("edge-label-input"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| state.edge_label_draft.clone());
                state.push_undo();
                if state.board.set_edge_label(&edge_id, &label) {
                    state.edge_label_draft = label;
                    mutated = true;
                }
            }
        }
        ("add-link", "click") if state.editable => {
            state.push_undo();
            let center = state.viewport_center_world();
            let id = state.board.add_link_node_at(center, "https://");
            state.start_editing(&id);
            mutated = true;
        }
        ("add-image", "click") if state.editable => {
            state.push_undo();
            let center = state.viewport_center_world();
            let id = state.board.add_image_node_at(center, "");
            state.start_editing(&id);
            mutated = true;
        }
        ("add-card", "click") if state.editable => {
            state.push_undo();
            let center = state.viewport_center_world();
            let id = state.board.add_text_node_at(center);
            state.start_editing(&id);
            mutated = true;
        }
        ("add-group", "click") if state.editable => {
            state.push_undo();
            let center = state.viewport_center_world();
            let label = crate::locale::t(language, "default_group");
            let id = state.board.add_group_node_at(center, &label);
            state.select_single_node(id);
            mutated = true;
        }
        ("add-note", "click") if state.editable => {
            state.pending_file_pos = Some(state.viewport_center_world());
            state.picking_note = !state.picking_note;
            if state.picking_note {
                state.note_filter.clear();
                state.load_notes(language);
            }
        }
        ("act-edit", "click") if state.editable => {
            if let Some(id) = state.selected.clone() {
                state.start_editing(&id);
            }
        }
        ("act-open", "click") => {
            if let Some(id) = state.selected.as_deref()
                && let Some(doc) = state
                    .board
                    .nodes
                    .iter()
                    .find(|n| n["id"].as_str() == Some(id))
                    .and_then(|n| n["file"].as_str())
            {
                let _ = host::workspace_open(&OpenTarget {
                    document: Some(doc.to_owned()),
                    place: Some("new_tab".into()),
                    ..Default::default()
                });
            }
        }
        (t, "click") if t.starts_with("open-node:") => {
            let node_id = &t["open-node:".len()..];
            if let Some(doc) = state
                .board
                .nodes
                .iter()
                .find(|n| n["id"].as_str() == Some(node_id))
                .and_then(|n| n["file"].as_str())
            {
                let _ = host::workspace_open(&OpenTarget {
                    document: Some(doc.to_owned()),
                    place: Some("new_tab".into()),
                    ..Default::default()
                });
            }
        }
        ("act-connect", "click") if state.editable => {
            state.connecting_from = state.selected.clone();
        }
        ("cancel-connect", "click") => {
            state.connecting_from = None;
        }
        ("act-dup", "click") if state.editable => {
            if let Some(id) = state.selected.clone() {
                state.push_undo();
                if let Some(new_id) = state.board.duplicate_node(&id) {
                    state.select_single_node(new_id);
                    mutated = true;
                }
            }
        }
        ("act-del", "click") if state.editable => {
            if let Some(edge_id) = state.selected_edge.take() {
                state.push_undo();
                if state.board.delete_edge(&edge_id) {
                    mutated = true;
                }
            } else if !state.selected_nodes.is_empty() {
                let targets = std::mem::take(&mut state.selected_nodes);
                state.selected = None;
                state.push_undo();
                for id in targets {
                    if state.board.delete_node(&id) {
                        mutated = true;
                    }
                }
                state.editing = None;
            } else if let Some(id) = state.selected.take() {
                state.push_undo();
                if state.board.delete_node(&id) {
                    state.editing = None;
                    mutated = true;
                }
            }
        }
        (t, "click") if t.starts_with("color:") && state.editable => {
            let code = &t["color:".len()..];
            if let Some(id) = state.selected.clone() {
                state.push_undo();
                let color = (code != "0").then_some(code);
                if state.board.set_node_color(&id, color) {
                    mutated = true;
                }
            }
        }
        ("act-undo", "click") if state.editable => {
            if state.undo() {
                mutated = true;
            }
        }
        ("act-redo", "click") if state.editable => {
            if state.redo() {
                mutated = true;
            }
        }
        ("zoom-in", "click") => {
            state.zoom_at(1.2, state.stage_size.0 * 0.5, state.stage_size.1 * 0.5);
        }
        ("zoom-out", "click") => {
            state.zoom_at(
                1.0 / 1.2,
                state.stage_size.0 * 0.5,
                state.stage_size.1 * 0.5,
            );
        }
        ("zoom-reset", "click") => {
            let factor = 1.0 / state.zoom;
            state.zoom_at(factor, state.stage_size.0 * 0.5, state.stage_size.1 * 0.5);
        }
        ("zoom-fit", "click") => state.fit_to_content(),
        // Keyboard shortcuts
        ("canvas-root", "key") => match val.as_str().unwrap_or_default() {
            "Escape" => {
                if state.editing.is_some() && state.commit_edit(fields) {
                    mutated = true;
                }
                state.connecting_from = None;
                state.picking_note = false;
                state.selected = None;
                state.selected_nodes.clear();
                state.selected_edge = None;
            }
            "Backspace" | "Delete" if state.editable && state.editing.is_none() => {
                if let Some(edge_id) = state.selected_edge.take() {
                    state.push_undo();
                    if state.board.delete_edge(&edge_id) {
                        mutated = true;
                    }
                } else if !state.selected_nodes.is_empty() {
                    let targets = std::mem::take(&mut state.selected_nodes);
                    state.selected = None;
                    state.push_undo();
                    for id in targets {
                        if state.board.delete_node(&id) {
                            mutated = true;
                        }
                    }
                } else if let Some(id) = state.selected.take() {
                    state.push_undo();
                    if state.board.delete_node(&id) {
                        mutated = true;
                    }
                }
            }
            "Mod+z" if state.editable => {
                if state.undo() {
                    mutated = true;
                }
            }
            "Mod+Shift+z" if state.editable => {
                if state.redo() {
                    mutated = true;
                }
            }
            "Mod+d" if state.editable => {
                if let Some(id) = state.selected.clone() {
                    state.push_undo();
                    if let Some(new_id) = state.board.duplicate_node(&id) {
                        state.selected = Some(new_id);
                        mutated = true;
                    }
                }
            }
            _ => {}
        },
        // Note picker
        ("close-note-picker" | "picker-backdrop", "click") => {
            state.picking_note = false;
            state.pending_file_pos = None;
        }
        ("note-picker-form", "key") => {
            if val.as_str() == Some("Escape") {
                state.picking_note = false;
                state.pending_file_pos = None;
            }
        }
        ("note-filter", "input" | "change") => {
            state.note_filter = val.as_str().unwrap_or_default().to_owned();
        }
        (t, "click") if t.starts_with("pick-note:") && state.editable => {
            if let Ok(idx) = t["pick-note:".len()..].parse::<usize>()
                && let Some(note) = state.notes.get(idx).cloned()
            {
                let preview = host::document_get(&note.document)
                    .ok()
                    .map(|g| excerpt(&g.text))
                    .unwrap_or_default();
                state.push_undo();
                let pos = state.pending_file_pos.take();
                let id = state
                    .board
                    .add_file_node_at(&note.document, &note.title, &preview, pos);
                state.selected = Some(id);
                state.picking_note = false;
                mutated = true;
            }
        }
        _ => {}
    }

    if mutated {
        state.save();
    }
    state.render()
}
