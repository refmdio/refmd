use std::collections::BTreeMap;

use serde_json::json;

use super::*;

#[test]
fn migrates_legacy_v1_and_round_trips_v2_multi_view() {
    let v1 = r#"```json
{"view":"kanban","search":"alpha","tag":"project","folder":"Work","sort_by":"priority","sort_desc":true,"group_by":"status","columns":["status","priority"]}
```"#;
    let cfg = BaseConfig::from_document(v1);
    assert_eq!(cfg.version, 2);
    assert_eq!(cfg.views.len(), 1);
    assert_eq!(cfg.active().layout, "kanban");
    assert_eq!(cfg.active().folder, "Work");
    assert_eq!(
        cfg.active().sorts,
        vec![SortRule {
            field: "priority".to_owned(),
            desc: true
        }]
    );

    let mut cfg2 = cfg;
    let mut summaries = BTreeMap::new();
    summaries.insert("points".to_owned(), "sum".to_owned());
    cfg2.views.push(BaseView {
        name: "Done Items".to_owned(),
        layout: "cards".to_owned(),
        filters: vec![FilterRule {
            field: "status".to_owned(),
            op: FilterOp::Equals,
            value: "Done".to_owned(),
        }],
        limit: Some(25),
        card_size: "lg".to_owned(),
        card_image_prop: "cover".to_owned(),
        card_image_fit: "contain".to_owned(),
        card_image_ratio: "4/3".to_owned(),
        summaries,
        ..BaseView::default()
    });
    cfg2.views.push(BaseView {
        name: "Reading List".to_owned(),
        layout: "list".to_owned(),
        list_markers: "number".to_owned(),
        list_indent_properties: true,
        ..BaseView::default()
    });
    let doc = cfg2.to_document();
    assert_eq!(BaseConfig::from_document(&doc), cfg2);
}

#[test]
fn formats_epoch_dates_and_validates_hex_colors() {
    assert_eq!(format_epoch_date(0), "");
    assert_eq!(format_epoch_date(1_704_067_200_000), "2024-01-01");
    assert_eq!(format_epoch_date(1_709_164_800_000), "2024-02-29");
    assert_eq!(format_epoch_date(1_735_689_600), "2025-01-01");
    assert!(is_hex_color("#fff"));
    assert!(is_hex_color("#3b82f6"));
    assert!(is_hex_color("#3b82f6aa"));
    assert!(!is_hex_color("#12345"));
    assert!(!is_hex_color("https://example.com/a.png"));
    assert!(!is_hex_color("#gggggg"));
}

#[test]
fn filters_multi_sorts_limits_summarizes_and_groups_workspace_rows() {
    let rows = vec![
        DocRow::from_query_item(&json!({
            "document": "d1",
            "title": "Beta",
            "path": "Projects/Beta",
            "modified": 1_704_153_600_000_u64,
            "tags": ["work"],
            "front_matter": { "status": "In Progress", "points": 8, "cover": "#3b82f6" },
            "tasks": [{ "text": "a", "done": true }, { "text": "b", "done": false }]
        }))
        .unwrap(),
        DocRow::from_query_item(&json!({
            "document": "d2",
            "title": "Alpha",
            "path": "Projects/Alpha",
            "modified": 1_704_067_200_000_u64,
            "tags": ["work", "urgent"],
            "front_matter": { "status": "Done", "points": 4, "cover": "data:image/png;base64,iVBORw0KGgo=" },
            "tasks": [{ "text": "c", "done": true }]
        }))
        .unwrap(),
        DocRow::from_query_item(&json!({
            "document": "d3",
            "title": "Personal",
            "path": "Notes/Personal",
            "modified": 1_704_240_000_000_u64,
            "tags": ["home"],
            "front_matter": { "status": "Done", "points": 2 }
        }))
        .unwrap(),
    ];

    let mut cfg = BaseConfig::default();
    cfg.active_mut().folder = "Projects".to_owned();
    cfg.active_mut().columns = vec![
        "status".to_owned(),
        "points".to_owned(),
        "modified".to_owned(),
    ];
    cfg.active_mut().card_image_prop = "cover".to_owned();
    cfg.active_mut().filters.push(FilterRule {
        field: "points".to_owned(),
        op: FilterOp::GreaterThan,
        value: "3".to_owned(),
    });

    let (data, idx) = build_view_data(&cfg, &rows, &UiState::default(), true, false, "en");
    assert_eq!(data["count"], 2);
    assert_eq!(data["matched_count"], 2);
    assert_eq!(data["rows"][0]["title"], "Alpha");
    assert_eq!(data["rows"][0]["modified"], "2024-01-01");
    assert_eq!(data["rows"][0]["cover_kind"], "image");
    assert_eq!(data["rows"][1]["title"], "Beta");
    assert_eq!(data["rows"][1]["cover_kind"], "color");
    assert_eq!(data["rows"][1]["cover_value"], "#3b82f6");
    assert_eq!(data["tasks_summary"], "2/3");
    assert_eq!(data["column_summaries"][1]["summary"], "Σ 12 · μ 6.0");
    assert_eq!(idx.lanes.len(), 2);
    // Built-in column `modified` is read-only; frontmatter column `points` is editable.
    assert_eq!(data["rows"][0]["cells"][1]["editable"], true);
    assert_eq!(data["rows"][0]["cells"][2]["editable"], false);
    assert_eq!(data["rows"][0]["cells"][1]["is_number"], true);

    // Per-column summary overrides and multi-rule sorting + limit.
    cfg.active_mut()
        .summaries
        .insert("points".to_owned(), "max".to_owned());
    cfg.active_mut().sorts = vec![SortRule {
        field: "modified".to_owned(),
        desc: true,
    }];
    cfg.active_mut().limit = Some(1);
    let (limited, _) = build_view_data(&cfg, &rows, &UiState::default(), true, false, "en");
    assert_eq!(limited["count"], 1);
    assert_eq!(limited["matched_count"], 2);
    assert_eq!(limited["is_limited"], true);
    assert_eq!(limited["rows"][0]["title"], "Beta");
    assert_eq!(limited["column_summaries"][1]["summary"], "max 8");

    // Custom lanes persist even when empty, and kanban_cells excludes group_by.
    cfg.active_mut().limit = None;
    cfg.active_mut().custom_lanes = vec!["Backlog".to_owned(), "Done".to_owned()];
    let (ja_data, ja_idx) = build_view_data(&cfg, &rows, &UiState::default(), true, false, "ja");
    assert_eq!(ja_idx.lanes[0], Some("Backlog".to_owned()));
    assert_eq!(ja_data["groups"][0]["count"], 0);
    assert_eq!(ja_data["groups"][0]["is_custom"], true);
    assert_eq!(ja_idx.lanes[1], Some("Done".to_owned()));
    assert_eq!(ja_data["filter_mode_label"], "すべて一致 (AND)");
    let kcells = ja_data["rows"][0]["kanban_cells"].as_array().unwrap();
    assert!(kcells.iter().all(|c| c["key"] != "status"));
}

#[test]
fn supports_multi_rule_tiebreak_builtin_props_array_pills_and_kanban_group_desc() {
    let rows = vec![
        DocRow::from_query_item(&json!({
            "document": "d1",
            "title": "Zeta",
            "path": "Work/Zeta",
            "tags": ["alpha", "beta"],
            "front_matter": { "priority": 1, "status": "Active", "labels": ["ui", "core"], "done": true }
        }))
        .unwrap(),
        DocRow::from_query_item(&json!({
            "document": "d2",
            "title": "Alpha",
            "path": "Work/Alpha",
            "tags": ["gamma"],
            "front_matter": { "priority": 1, "status": "Blocked", "done": false }
        }))
        .unwrap(),
        DocRow::from_query_item(&json!({
            "document": "d3",
            "title": "Mid",
            "path": "Work/Mid",
            "front_matter": { "priority": 2, "status": "Active" }
        }))
        .unwrap(),
    ];

    let mut cfg = BaseConfig::default();
    cfg.active_mut().columns = vec![
        "priority".to_owned(),
        "tags".to_owned(),
        "labels".to_owned(),
        "done".to_owned(),
    ];
    cfg.active_mut().sorts = vec![
        SortRule {
            field: "priority".to_owned(),
            desc: false,
        },
        SortRule {
            field: "title".to_owned(),
            desc: true,
        },
    ];
    cfg.active_mut().group_by = "status".to_owned();
    cfg.active_mut().group_desc = true;

    let (data, _) = build_view_data(&cfg, &rows, &UiState::default(), true, false, "en");
    // Priority 1 rows tiebreak by title DESC -> Zeta before Alpha, then Mid (priority 2).
    assert_eq!(data["rows"][0]["title"], "Zeta");
    assert_eq!(data["rows"][1]["title"], "Alpha");
    assert_eq!(data["rows"][2]["title"], "Mid");
    // Tags and array frontmatter render as pill lists; booleans are marked is_bool.
    assert_eq!(data["rows"][0]["cells"][1]["is_list"], true);
    assert_eq!(data["rows"][0]["cells"][2]["is_list"], true);
    assert_eq!(data["rows"][0]["cells"][3]["is_bool"], true);
    assert_eq!(data["rows"][0]["cells"][3]["checked"], true);
    // Kanban discovered lanes sorted descending: Blocked before Active.
    assert_eq!(data["groups"][0]["name"], "Blocked");
    assert_eq!(data["groups"][1]["name"], "Active");
    // Hidden properties include built-ins not in columns (folder, path, tasks, modified).
    let hidden: Vec<&str> = data["hidden_props"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["name"].as_str())
        .collect();
    assert!(hidden.contains(&"folder"));
    assert!(hidden.contains(&"modified"));
    assert!(hidden.contains(&"tasks"));

    // Non-data:image/ URLs do not render broken card cover images; folder Kanban disables drag.
    cfg.active_mut().card_image_prop = "cover".to_owned();
    cfg.active_mut().group_by = "folder".to_owned();
    cfg.active_mut().folder = "Archived/Missing".to_owned();
    cfg.active_mut().tag = "missing-tag".to_owned();
    let rows_with_http = vec![
        DocRow::from_query_item(&json!({
            "document": "d9",
            "title": "Http Cover",
            "path": "Archived/Missing/Http",
            "tags": ["missing-tag"],
            "front_matter": { "cover": "https://example.com/pic.png" }
        }))
        .unwrap(),
    ];
    let ui_search = UiState {
        prop_search: "mod".to_owned(),
        ..UiState::default()
    };
    let (d_folder, _) = build_view_data(&cfg, &rows_with_http, &ui_search, true, false, "en");
    assert_eq!(d_folder["rows"][0]["cover_kind"], "");
    assert_eq!(d_folder["kanban_draggable"], false);
    assert_eq!(d_folder["hidden_props"].as_array().unwrap().len(), 1);
    assert_eq!(d_folder["hidden_props"][0]["name"], "modified");

    // Persisted folder/tag remain selectable even when no rows match.
    let (d_empty, _) = build_view_data(&cfg, &[], &UiState::default(), true, false, "en");
    assert!(
        d_empty["folders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["name"] == "Archived/Missing")
    );
    assert!(
        d_empty["tags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "missing-tag")
    );
}
