#![recursion_limit = "256"]
//! The official Bases plugin (`org.refmd.bases`): a multi-view property
//! database (Table, Cards, List, and Kanban) with a unified toolbar, multi-rule
//! sorting, inline filter editing, property checklist & reordering, per-column
//! summaries, inline YAML frontmatter editing, Kanban lane drag-and-drop,
//! and 1-click note creation.

pub mod crdt;
mod events;
mod export;
pub mod frontmatter;
pub mod model;
mod state;

use std::collections::HashMap;

use refmd_sdk::host::{self, CreateDocument, OpenTarget};
use refmd_sdk::{Error, Plugin};
use serde_json::Value;

use crdt::{BasesCrdtSnapshot, apply_type_document_patch, deterministic_view_id, markdown_hash};
use model::BaseConfig;
use state::ViewState;

refmd_sdk::manifest!(include_str!("../manifest.json"));

refmd_sdk::locales! {
    "en" => include_str!("../locales/en.json"),
    "ja" => include_str!("../locales/ja.json"),
    "de" => include_str!("../locales/de.json"),
    "fr" => include_str!("../locales/fr.json"),
    "ko" => include_str!("../locales/ko.json"),
    "zh-CN" => include_str!("../locales/zh-CN.json"),
}

refmd_sdk::templates! {
    "base" => include_str!("../templates/base.html"),
}

refmd_sdk::style!(include_str!("../style.css"));

refmd_sdk::plugin!(crate::BasesPlugin);

#[derive(Default)]
pub struct BasesPlugin {
    views: HashMap<String, ViewState>,
    language: String,
    can_read_documents: Option<bool>,
}

impl Plugin for BasesPlugin {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        if let Some(language) = params["language"].as_str() {
            self.language = language.to_owned();
        }
        let key = refmd_sdk::view_key(&params);
        match method {
            "plugin.activate" => {
                if let Some(caps) = params["capabilities"].as_array() {
                    let granted = caps.iter().any(|c| c.as_str() == Some("documents:read"));
                    self.can_read_documents = Some(granted);
                    for view in self.views.values_mut() {
                        view.can_read_documents = granted;
                    }
                }
                Ok(Value::Null)
            }
            "plugin.deactivate" | "event" => Ok(Value::Null),
            "command.run" if params["command"] == "new-base" => {
                if let Some(ws) = params["workspace"].as_str() {
                    let title = crate::locale::t(&self.language, "untitled_base");
                    let cfg = BaseConfig::default();
                    let md = cfg.to_document();
                    let created = host::document_create(&CreateDocument {
                        workspace: ws.to_owned(),
                        title,
                        kind: Some("base".into()),
                        parent: None,
                        text: Some(md.clone()),
                    })?;
                    let ids = vec![deterministic_view_id(0, &cfg.views[0].name)];
                    let snap = BasesCrdtSnapshot::from_config(&cfg, &ids, Some(markdown_hash(&md)));
                    let _ = apply_type_document_patch(&created.document, &snap.diff_ops(None));
                    let _ = host::workspace_open(&OpenTarget {
                        document: Some(created.document),
                        place: Some("new_tab".into()),
                        ..Default::default()
                    });
                }
                Ok(Value::Null)
            }
            "view.open" | "view.update" => {
                let state = self.views.entry(key).or_default();
                state.can_read_documents = self.can_read_documents != Some(false);
                if let Some(editable) = params["editable"].as_bool() {
                    state.editable = editable;
                }
                if let Some(ws) = params["workspace"].as_str() {
                    state.workspace = Some(ws.to_owned());
                }
                if let Some(doc) = params["document"].as_str() {
                    state.load_document(doc);
                }
                state.query_workspace(&self.language);
                Ok(state.render(&self.language))
            }
            "view.event" => {
                let Some(state) = self.views.get_mut(&key) else {
                    return Ok(Value::Null);
                };
                let lang = self.language.clone();
                Ok(events::handle_view_event(state, &params["event"], &lang))
            }
            "view.theme" => {
                let Some(state) = self.views.get_mut(&key) else {
                    return Ok(Value::Null);
                };
                Ok(state.render(&self.language))
            }
            "process.export" => Ok(export::handle_export(&params, &self.language)),
            "view.close" => {
                self.views.remove(&key);
                Ok(Value::Null)
            }
            _ => Err(Error::new("not_found", method)),
        }
    }
}

#[cfg(test)]
mod bases_extra_tests {
    use serde_json::json;

    use crate::export::{export_view_csv, export_view_json};
    use crate::model::{
        BaseConfig, BaseView, DocRow, FilterGroup, FilterOp, FilterRule, UiState, build_view_data,
        parse_date_key,
    };

    #[test]
    fn date_comparison_filter_groups_cover_urls_and_csv_json_export() {
        assert_eq!(parse_date_key("2026-03-15"), Some((2026, 3, 15, 0, 0, 0)));
        assert!(FilterOp::GreaterThan.matches("2026-04-01", "2026-03-31"));
        assert!(FilterOp::LessThan.matches("2026-03-31T09:00:00Z", "2026-03-31T10:00:00Z"));

        let mut view = BaseView {
            card_image_prop: "cover".into(),
            ..BaseView::default()
        };
        view.filter_groups.push(FilterGroup {
            mode: "or".into(),
            rules: vec![
                FilterRule {
                    field: "status".into(),
                    op: FilterOp::Equals,
                    value: "done".into(),
                },
                FilterRule {
                    field: "due".into(),
                    op: FilterOp::GreaterThan,
                    value: "2026-05-01".into(),
                },
            ],
        });
        let mut row = DocRow::from_query_item_in(
            &json!({
                "document": "ws/d1",
                "title": "Launch, Plan",
                "front_matter": {
                    "status": "todo",
                    "due": "2026-06-01",
                    "cover": "./attachments/banner.png"
                }
            }),
            "en",
        )
        .unwrap();
        row.resolved_covers
            .insert("cover".into(), "data:image/png;base64,AAAA".into());
        assert!(row.matches(&view));
        let cfg = BaseConfig {
            version: 1,
            views: vec![view],
            active_view: 0,
        };
        let (data, _) = build_view_data(&cfg, &[row], &UiState::default(), false, false, "en");
        assert_eq!(data["rows"][0]["cover_kind"], "image");
        assert_eq!(data["rows"][0]["cover_value"], "data:image/png;base64,AAAA");

        let csv = export_view_csv(&data);
        assert!(csv.contains("\"Launch, Plan\""), "{csv}");
        let js = export_view_json(&data);
        assert!(js.contains("Launch, Plan"), "{js}");
    }
}
