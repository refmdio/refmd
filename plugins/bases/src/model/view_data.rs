//! Template data projection (`build_view_data`) for Bases views.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use super::query::{DocRow, compare_rows_by, compute_column_summary, is_hex_color};
use super::schema::{
    BUILTIN_COLUMN_PROPS, BaseConfig, ComputedIndex, FilterOp, SortRule, UiState,
    is_builtin_property, layout_icon_name, property_label,
};

/// Computes the view template data and index mappings.
pub fn build_view_data(
    cfg: &BaseConfig,
    all_rows: &[DocRow],
    ui: &UiState,
    editable: bool,
    needs_grant: bool,
    language: &str,
) -> (Value, ComputedIndex) {
    let view = cfg.active();
    let effective_editable = editable && !ui.embedded;
    let mut all_tags = BTreeSet::new();
    let mut all_folders = BTreeSet::new();
    let mut prop_counts: BTreeMap<String, usize> = BTreeMap::new();
    for row in all_rows {
        for t in &row.tags {
            all_tags.insert(t.clone());
        }
        if !row.folder.is_empty() {
            all_folders.insert(row.folder.clone());
        }
        for k in row.properties.keys() {
            *prop_counts.entry(k.clone()).or_insert(0) += 1;
        }
    }
    if !view.tag.trim().is_empty() && !all_tags.contains(view.tag.trim()) {
        all_tags.insert(view.tag.trim().to_owned());
    }
    if !view.folder.trim().is_empty() && !all_folders.contains(view.folder.trim()) {
        all_folders.insert(view.folder.trim().to_owned());
    }

    let frontmatter_properties: Vec<String> = prop_counts.keys().cloned().collect();
    let mut all_properties: Vec<String> = frontmatter_properties.clone();
    for builtin in BUILTIN_COLUMN_PROPS {
        if !all_properties.iter().any(|p| p == builtin) {
            all_properties.push((*builtin).to_owned());
        }
    }
    for col in &view.columns {
        if !all_properties.iter().any(|p| p == col) {
            all_properties.push(col.clone());
        }
    }

    let columns: Vec<String> = if !view.columns.is_empty() {
        view.columns.clone()
    } else {
        let mut ranked: Vec<(String, usize)> = prop_counts.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.into_iter().take(4).map(|(k, _)| k).collect()
    };

    let mut rows: Vec<&DocRow> = all_rows.iter().filter(|r| r.matches(view)).collect();

    let default_sort = [SortRule {
        field: "title".to_owned(),
        desc: false,
    }];
    let active_sorts: &[SortRule] = if view.sorts.is_empty() {
        &default_sort
    } else {
        &view.sorts
    };

    rows.sort_by(|a, b| {
        for rule in active_sorts {
            let ord = compare_rows_by(a, b, &rule.field);
            let ord = if rule.desc { ord.reverse() } else { ord };
            if ord != Ordering::Equal {
                return ord;
            }
        }
        a.title.to_lowercase().cmp(&b.title.to_lowercase())
    });

    let matched_count = rows.len();
    if let Some(limit) = view.limit {
        rows.truncate(limit);
    }
    let is_limited = view.limit.is_some() && matched_count > rows.len();

    let total_tasks: usize = rows.iter().map(|r| r.tasks_total).sum();
    let done_tasks: usize = rows.iter().map(|r| r.tasks_done).sum();
    let row_docs: Vec<String> = rows.iter().map(|r| r.document.clone()).collect();

    let primary_sort = active_sorts.first();
    let sort_indicator_for = |field: &str| -> &'static str {
        if let Some(s) = primary_sort
            && s.field == field
        {
            if s.desc { " ▼" } else { " ▲" }
        } else {
            ""
        }
    };

    let column_summaries: Vec<Value> = columns
        .iter()
        .enumerate()
        .map(|(idx, col)| {
            let mode = view.summaries.get(col).map(String::as_str);
            let summary = compute_column_summary(&rows, col, mode);
            json!({
                "index": idx,
                "key": col,
                "mode": mode.unwrap_or("auto"),
                "summary": summary,
            })
        })
        .collect();

    let columns_json: Vec<Value> = columns
        .iter()
        .enumerate()
        .map(|(idx, col)| {
            json!({
                "index": idx,
                "name": col,
                "label": property_label(col, language),
                "sort_indicator": sort_indicator_for(col),
            })
        })
        .collect();

    let title_sort = sort_indicator_for("title");

    let rows_json: Vec<Value> = rows
        .iter()
        .enumerate()
        .map(|(row_idx, row)| {
            let mut cells = Vec::with_capacity(columns.len());
            let mut kanban_cells = Vec::new();
            let mut non_empty_cells = Vec::new();

            for (col_idx, col) in columns.iter().enumerate() {
                let val = row.display_value(col);
                let trimmed = val.trim();
                let is_bool = !is_builtin_property(col) && matches!(trimmed, "true" | "false");
                let items = row.array_items(col).unwrap_or_default();
                let is_list = !items.is_empty();
                let is_number = !is_bool
                    && !is_list
                    && !trimmed.is_empty()
                    && trimmed.parse::<f64>().is_ok_and(f64::is_finite);
                let cell_editable = effective_editable && !is_builtin_property(col);
                let editing = cell_editable
                    && ui
                        .editing_cell
                        .as_ref()
                        .is_some_and(|(d, k)| d == &row.document && k == col);
                let cell_json = json!({
                    "row_idx": row_idx,
                    "col_idx": col_idx,
                    "key": col,
                    "label": property_label(col, language),
                    "value": val,
                    "is_bool": is_bool,
                    "checked": trimmed == "true",
                    "is_list": is_list,
                    "items": items,
                    "is_number": is_number,
                    "editable": cell_editable,
                    "editing": editing,
                });
                if !trimmed.is_empty() {
                    non_empty_cells.push(cell_json.clone());
                    if col != &view.group_by {
                        kanban_cells.push(cell_json.clone());
                    }
                }
                cells.push(cell_json);
            }

            let (cover_kind, cover_value) = if !view.card_image_prop.is_empty() {
                if let Some(resolved) = row.resolved_covers.get(&view.card_image_prop) {
                    ("image", resolved.clone())
                } else {
                    let raw = row.property(&view.card_image_prop).trim();
                    if is_hex_color(raw) {
                        ("color", raw.to_owned())
                    } else if raw.len() > "data:image/".len()
                        && raw[.."data:image/".len()].eq_ignore_ascii_case("data:image/")
                    {
                        ("image", raw.to_owned())
                    } else {
                        ("", String::new())
                    }
                }
            } else {
                ("", String::new())
            };

            let tasks_label = if row.tasks_total > 0 {
                format!("{}/{}", row.tasks_done, row.tasks_total)
            } else {
                String::new()
            };

            json!({
                "row_idx": row_idx,
                "document": row.document,
                "title": row.title,
                "path": row.path,
                "folder": row.folder,
                "modified": row.modified,
                "tags": row.tags,
                "cells": cells,
                "non_empty_cells": non_empty_cells,
                "kanban_cells": kanban_cells,
                "cover_kind": cover_kind,
                "cover_value": cover_value,
                "tasks": tasks_label,
            })
        })
        .collect();

    // Build Kanban groups by `view.group_by` property.
    // Order: user-pinned `custom_lanes` first, then discovered non-empty buckets
    // (sorted asc or desc by `view.group_desc`), then the unset sentinel (`None`) last.
    let mut named_buckets: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut unset_items: Vec<Value> = Vec::new();
    for (row, row_json) in rows.iter().zip(rows_json.iter()) {
        let bucket = row.display_value(&view.group_by);
        let bucket = bucket.trim();
        if bucket.is_empty() {
            unset_items.push(row_json.clone());
        } else {
            named_buckets
                .entry(bucket.to_owned())
                .or_default()
                .push(row_json.clone());
        }
    }

    struct LaneSpec {
        raw: Option<String>,
        display: String,
        items: Vec<Value>,
        custom_idx: Option<usize>,
    }

    let mut ordered_lanes: Vec<LaneSpec> = Vec::new();
    let mut seen_custom: BTreeSet<String> = BTreeSet::new();
    let custom_total = view.custom_lanes.len();
    for (c_idx, lane) in view.custom_lanes.iter().enumerate() {
        let trimmed = lane.trim();
        if trimmed.is_empty() || !seen_custom.insert(trimmed.to_lowercase()) {
            continue;
        }
        let items = named_buckets.remove(trimmed).unwrap_or_default();
        ordered_lanes.push(LaneSpec {
            raw: Some(trimmed.to_owned()),
            display: trimmed.to_owned(),
            items,
            custom_idx: Some(c_idx),
        });
    }
    let mut discovered: Vec<(String, Vec<Value>)> = named_buckets.into_iter().collect();
    if view.group_desc {
        discovered.reverse();
    }
    for (name, items) in discovered {
        ordered_lanes.push(LaneSpec {
            raw: Some(name.clone()),
            display: name,
            items,
            custom_idx: None,
        });
    }
    if !unset_items.is_empty() {
        let unset_label = crate::locale::t(language, "unset");
        ordered_lanes.push(LaneSpec {
            raw: None,
            display: unset_label,
            items: unset_items,
            custom_idx: None,
        });
    }

    let lanes: Vec<Option<String>> = ordered_lanes.iter().map(|l| l.raw.clone()).collect();
    let groups_json: Vec<Value> = ordered_lanes
        .into_iter()
        .enumerate()
        .map(|(lane_idx, lane)| {
            let is_custom = lane.custom_idx.is_some();
            let c_idx = lane.custom_idx.unwrap_or(0);
            json!({
                "lane_idx": lane_idx,
                "name": lane.display,
                "count": lane.items.len(),
                "items": lane.items,
                "is_custom": is_custom,
                "custom_idx": c_idx,
                "renaming": effective_editable && is_custom && ui.renaming_lane == Some(c_idx),
                "can_move_left": is_custom && c_idx > 0,
                "can_move_right": is_custom && c_idx + 1 < custom_total,
            })
        })
        .collect();

    let tags_vec: Vec<String> = all_tags.into_iter().collect();
    let tags_json: Vec<Value> = tags_vec
        .iter()
        .enumerate()
        .map(|(idx, tag)| {
            json!({
                "index": idx,
                "name": tag,
                "selected": view.tag.eq_ignore_ascii_case(tag),
            })
        })
        .collect();

    let folders_vec: Vec<String> = all_folders.into_iter().collect();
    let folders_json: Vec<Value> = folders_vec
        .iter()
        .enumerate()
        .map(|(idx, folder)| {
            json!({
                "index": idx,
                "name": folder,
                "selected": view.folder.eq_ignore_ascii_case(folder),
            })
        })
        .collect();

    // Visible properties (ordered) and hidden properties for the Properties checklist,
    // optionally filtered by the ephemeral `ui.prop_search` query while preserving real indices.
    let prop_q = ui.prop_search.trim().to_lowercase();
    let prop_matches = |name: &str, label: &str| -> bool {
        prop_q.is_empty()
            || name.to_lowercase().contains(&prop_q)
            || label.to_lowercase().contains(&prop_q)
    };

    let visible_props: Vec<Value> = columns
        .iter()
        .enumerate()
        .filter_map(|(col_idx, col)| {
            let label = property_label(col, language);
            prop_matches(col, &label).then(|| {
                json!({
                    "col_idx": col_idx,
                    "name": col,
                    "label": label,
                    "is_first": col_idx == 0,
                    "is_last": col_idx + 1 == columns.len(),
                })
            })
        })
        .collect();

    let hidden_props: Vec<Value> = all_properties
        .iter()
        .enumerate()
        .filter(|(_, prop)| !columns.iter().any(|c| c == *prop))
        .filter_map(|(prop_idx, prop)| {
            let label = property_label(prop, language);
            prop_matches(prop, &label).then(|| {
                json!({
                    "prop_idx": prop_idx,
                    "name": prop,
                    "label": label,
                })
            })
        })
        .collect();

    // Field option lists for Sort, Filter, Group, and Card Image selectors.
    let mut sort_field_keys: Vec<String> = vec![
        "title".to_owned(),
        "modified".to_owned(),
        "folder".to_owned(),
        "path".to_owned(),
        "tasks".to_owned(),
        "tags".to_owned(),
    ];
    for p in &frontmatter_properties {
        if !sort_field_keys.iter().any(|k| k == p) {
            sort_field_keys.push(p.clone());
        }
    }
    for s in &view.sorts {
        if !sort_field_keys.iter().any(|k| k == &s.field) {
            sort_field_keys.push(s.field.clone());
        }
    }
    let sort_fields: Vec<Value> = sort_field_keys
        .iter()
        .map(|k| json!({ "value": k, "label": property_label(k, language) }))
        .collect();

    let sorts_json: Vec<Value> = view
        .sorts
        .iter()
        .enumerate()
        .map(|(idx, s)| {
            json!({
                "index": idx,
                "field": s.field,
                "desc": s.desc,
            })
        })
        .collect();

    let mut filter_field_keys: Vec<String> = frontmatter_properties.clone();
    for builtin in ["title", "folder", "tags", "modified", "path", "tasks"] {
        if !filter_field_keys.iter().any(|k| k == builtin) {
            filter_field_keys.push(builtin.to_owned());
        }
    }
    let filter_fields: Vec<Value> = filter_field_keys
        .iter()
        .map(|k| json!({ "value": k, "label": property_label(k, language) }))
        .collect();

    let filters_json: Vec<Value> = view
        .filters
        .iter()
        .enumerate()
        .map(|(idx, f)| {
            let mut opts = filter_fields.clone();
            if !filter_field_keys.iter().any(|k| k == &f.field) {
                opts.insert(
                    0,
                    json!({ "value": f.field, "label": property_label(&f.field, language) }),
                );
            }
            json!({
                "index": idx,
                "field": f.field,
                "op_key": f.op.as_str(),
                "op": crate::locale::t(language, f.op.locale_key()),
                "needs_value": f.op.needs_value(),
                "value": f.value,
                "field_options": opts,
            })
        })
        .collect();

    let mut group_field_keys: Vec<String> = frontmatter_properties.clone();
    for candidate in [view.group_by.as_str(), "status", "folder"] {
        if !candidate.is_empty() && !group_field_keys.iter().any(|k| k == candidate) {
            group_field_keys.push(candidate.to_owned());
        }
    }
    let group_fields: Vec<Value> = group_field_keys
        .iter()
        .map(|k| json!({ "value": k, "label": property_label(k, language) }))
        .collect();

    let mut card_image_props: Vec<String> = frontmatter_properties.clone();
    if !view.card_image_prop.is_empty()
        && !card_image_props.iter().any(|k| k == &view.card_image_prop)
    {
        card_image_props.insert(0, view.card_image_prop.clone());
    }

    let views_json: Vec<Value> = cfg
        .views
        .iter()
        .enumerate()
        .map(|(idx, v)| {
            json!({
                "index": idx,
                "name": v.name,
                "layout": v.layout,
                "layout_icon": layout_icon_name(&v.layout),
                "active": idx == cfg.active_view,
            })
        })
        .collect();

    let layout_key = match view.layout.as_str() {
        "cards" => "cards",
        "list" => "list",
        "kanban" => "kanban",
        _ => "table",
    };
    let filter_mode_label = crate::locale::t(
        language,
        if view.filter_mode == "or" {
            "or"
        } else {
            "and"
        },
    );

    let draft_filter_field_select = if ui.draft_filter_field_select.is_empty() {
        filter_field_keys
            .first()
            .cloned()
            .unwrap_or_else(|| "title".to_owned())
    } else {
        ui.draft_filter_field_select.clone()
    };
    let draft_filter_op = if ui.draft_filter_op.is_empty() {
        "contains".to_owned()
    } else {
        ui.draft_filter_op.clone()
    };
    let draft_filter_needs_value = FilterOp::parse(&draft_filter_op).needs_value();

    let filter_count = view.filters.len()
        + usize::from(!view.folder.is_empty())
        + usize::from(!view.tag.is_empty());

    let card_image_ratio_slug = view.card_image_ratio.replace('/', "-");

    let kanban_draggable = effective_editable && !is_builtin_property(&view.group_by);

    let mut data = Map::new();
    data.insert("editable".into(), json!(effective_editable));
    data.insert("kanban_draggable".into(), json!(kanban_draggable));
    data.insert("embedded".into(), json!(ui.embedded));
    data.insert("views".into(), json!(views_json));
    data.insert("can_delete_view".into(), json!(cfg.views.len() > 1));
    data.insert("view".into(), json!(view.layout));
    data.insert(
        "layout_label".into(),
        json!(crate::locale::t(language, layout_key)),
    );
    data.insert("layout_icon".into(), json!(layout_icon_name(&view.layout)));
    data.insert("view_name".into(), json!(view.name));
    data.insert("search".into(), json!(view.search));
    data.insert(
        "show_search".into(),
        json!((ui.show_search || !view.search.is_empty()) && !ui.embedded),
    );
    data.insert("tag".into(), json!(view.tag));
    data.insert("folder".into(), json!(view.folder));
    data.insert("filter_mode".into(), json!(view.filter_mode));
    data.insert("filter_mode_label".into(), json!(filter_mode_label));
    data.insert("filters".into(), json!(filters_json));
    data.insert("filter_fields".into(), json!(filter_fields));
    data.insert("filter_count".into(), json!(filter_count));
    data.insert("sorts".into(), json!(sorts_json));
    data.insert("sort_fields".into(), json!(sort_fields));
    data.insert("sort_count".into(), json!(view.sorts.len()));
    data.insert("sort_by".into(), json!(view.sort_by));
    data.insert("sort_desc".into(), json!(view.sort_desc));
    data.insert("title_sort".into(), json!(title_sort));
    data.insert("group_by".into(), json!(view.group_by));
    data.insert(
        "group_by_label".into(),
        json!(property_label(&view.group_by, language)),
    );
    data.insert(
        "group_order".into(),
        json!(if view.group_desc { "desc" } else { "asc" }),
    );
    data.insert("group_fields".into(), json!(group_fields));
    data.insert("columns".into(), json!(columns_json));
    data.insert("column_summaries".into(), json!(column_summaries));
    data.insert("visible_props".into(), json!(visible_props));
    data.insert("hidden_props".into(), json!(hidden_props));
    data.insert("custom_columns".into(), json!(!view.columns.is_empty()));
    data.insert("rows".into(), json!(rows_json));
    data.insert("groups".into(), json!(groups_json));
    data.insert("tags".into(), json!(tags_json));
    data.insert("folders".into(), json!(folders_json));
    data.insert("count".into(), json!(rows.len()));
    data.insert("matched_count".into(), json!(matched_count));
    data.insert("total_count".into(), json!(all_rows.len()));
    data.insert("is_limited".into(), json!(is_limited));
    data.insert(
        "limit_value".into(),
        json!(view.limit.map(|n| n.to_string()).unwrap_or_default()),
    );
    data.insert("row_height".into(), json!(view.row_height));
    data.insert("card_size".into(), json!(view.card_size));
    data.insert("card_image_prop".into(), json!(view.card_image_prop));
    data.insert("card_image_props".into(), json!(card_image_props));
    data.insert("card_image_fit".into(), json!(view.card_image_fit));
    data.insert("card_image_ratio".into(), json!(view.card_image_ratio));
    data.insert("card_image_ratio_slug".into(), json!(card_image_ratio_slug));
    data.insert("list_markers".into(), json!(view.list_markers));
    data.insert(
        "list_indent_properties".into(),
        json!(view.list_indent_properties),
    );
    data.insert("list_separator".into(), json!(view.list_separator));
    data.insert(
        "tasks_summary".into(),
        json!(if total_tasks > 0 {
            format!("{done_tasks}/{total_tasks}")
        } else {
            String::new()
        }),
    );
    data.insert("needs_grant".into(), json!(needs_grant));
    data.insert("show_views".into(), json!(ui.show_views && !ui.embedded));
    data.insert(
        "show_results".into(),
        json!(ui.show_results && !ui.embedded),
    );
    data.insert("show_sort".into(), json!(ui.show_sort && !ui.embedded));
    data.insert(
        "show_group".into(),
        json!(ui.show_group && view.layout == "kanban" && !ui.embedded),
    );
    data.insert(
        "show_filters".into(),
        json!(ui.show_filters && !ui.embedded),
    );
    data.insert(
        "show_columns".into(),
        json!(ui.show_columns && !ui.embedded),
    );
    data.insert(
        "renaming_view".into(),
        json!(ui.renaming_view && effective_editable),
    );
    data.insert("rename_view_draft".into(), json!(ui.rename_view_draft));
    data.insert(
        "confirm_delete_view".into(),
        json!(ui.confirm_delete_view && effective_editable && cfg.views.len() > 1),
    );
    data.insert(
        "adding_lane".into(),
        json!(ui.adding_lane && effective_editable),
    );
    data.insert("draft_lane_name".into(), json!(ui.draft_lane_name));
    data.insert("rename_lane_draft".into(), json!(ui.rename_lane_draft));
    data.insert("prop_search".into(), json!(ui.prop_search));
    data.insert(
        "draft_filter_field_select".into(),
        json!(draft_filter_field_select),
    );
    data.insert("draft_filter_field".into(), json!(ui.draft_filter_field));
    data.insert("draft_filter_op".into(), json!(draft_filter_op));
    data.insert(
        "draft_filter_needs_value".into(),
        json!(draft_filter_needs_value),
    );
    data.insert("draft_filter_value".into(), json!(ui.draft_filter_value));
    data.insert("draft_column".into(), json!(ui.draft_column));
    data.insert("edit_cell_value".into(), json!(ui.edit_cell_value));
    data.insert("notice".into(), json!(ui.notice));

    let index = ComputedIndex {
        frontmatter_properties,
        all_properties,
        columns,
        row_docs,
        lanes,
    };

    (Value::Object(data), index)
}
