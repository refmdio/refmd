//! What the shared plugin layer reads from manifests and from plugins'
//! replies.

use refmd_plugins::manifest::Manifest;
use serde_json::{Value, json};

use super::decorations::{Decoration, DecorationStyle, read_decorations, within};
use super::processing::{read_exported, read_imported, read_text};
use super::*;

fn plugin(contributes: Value, enabled: bool) -> PluginInfo {
    let manifest: Manifest = serde_json::from_value(json!({
        "id": "org.example.kanban",
        "name": { "en": "Kanban", "ja": "かんばん" },
        "version": "1.0.0",
        "publisher": "Example", "format": 1,
        "contributes": contributes,
    }))
    .unwrap();
    PluginInfo {
        id: manifest.id.clone(),
        manifest,
        enabled,
        grants: Default::default(),
    }
}

#[test]
fn reads_the_contributions_of_plugins_that_are_turned_on() {
    let contributes = json!({
        "commands": [
            { "id": "kanban.new", "title": "New board", "icon": "kanban", "ribbon": true, "menus": ["folder", "nowhere", "editor"] },
            { "id": "a/b" },
        ],
        "document_types": [{ "id": "board", "name": { "en": "Board" }, "extension": "board" }, { "id": "" }],
        "editor": { "panes": [{ "id": "outline", "title": "Outline" }], "decorations": true, "insertions": true },
        "processing": [
            { "id": "format", "title": "Format document" },
            { "id": "import-opml", "kind": "import", "extensions": ["opml", ".OPML", "../x"] },
            { "id": "export-pdf", "kind": "export", "extension": "pdf" },
            { "id": "bad", "kind": "export", "extension": "p/d" },
            { "id": "none", "kind": "import", "extensions": [] },
            { "id": "odd", "kind": "print" },
        ],
    });
    let on = [plugin(contributes.clone(), true)];
    assert_eq!(
        commands(&on),
        vec![PluginCommand {
            plugin: "org.example.kanban".into(),
            id: "kanban.new".into(),
            title: "New board".into(),
            icon: super::icon::PluginIcon::Named(gpui_kit::assets::IconName::SquareKanban),
            ribbon: true,
            menus: vec!["folder".into(), "editor".into()],
        }]
    );
    let types = document_types(&on);
    assert_eq!(types.len(), 1);
    assert_eq!(types[0].kind(), "org.example.kanban/board");
    assert_eq!(types[0].extension.as_deref(), Some("board"));
    assert_eq!(panes(&on)[0].title, "Outline");
    assert_eq!(decorators(&on), vec!["org.example.kanban".to_owned()]);
    assert!(inserts(&on, "org.example.kanban"));
    let found = processors(&on);
    assert_eq!(
        found
            .iter()
            .map(|p| (p.id.as_str(), &p.kind))
            .collect::<Vec<_>>(),
        vec![
            ("format", &ProcessorKind::Convert),
            (
                "import-opml",
                &ProcessorKind::Import {
                    extensions: vec!["opml".into(), "opml".into()]
                }
            ),
            (
                "export-pdf",
                &ProcessorKind::Export {
                    extension: "pdf".into()
                }
            ),
        ]
    );
    // Titles default to the format.
    assert_eq!(found[2].title, "Export as PDF…");

    // A plugin that is turned off contributes nothing.
    let off = [plugin(contributes, false)];
    assert!(commands(&off).is_empty() && document_types(&off).is_empty());
    assert!(panes(&off).is_empty() && processors(&off).is_empty());
    assert!(decorators(&off).is_empty() && !inserts(&off, "org.example.kanban"));
}

#[test]
fn names_documents_and_their_types() {
    assert_eq!(
        parse_kind("org.example.kanban/board"),
        Some(("org.example.kanban", "board"))
    );
    assert_eq!(parse_kind("markdown"), None);
    assert_eq!(parse_kind("org.example.kanban/"), None);
    assert_eq!(parse_kind("a/b/c"), None);
    let (workspace, resource) = (ItemId([1; 16]), ItemId([2; 16]));
    assert_eq!(
        parse_document_id(&document_id(workspace, resource)),
        Some((workspace, resource))
    );
    assert_eq!(parse_document_id("nothing"), None);
}

#[test]
fn keeps_only_decorations_within_the_text() {
    let text = "# Plan — TODO";
    let decorations = read_decorations(
        &json!({ "decorations": [
            { "start": 0, "end": 6, "style": "emphasis" },
            { "start": 10, "end": 15, "style": "warning" },
            { "start": 8, "end": 9, "style": "error" },
            { "start": 0, "end": 99, "style": "info" },
            { "start": 3, "end": 3, "style": "muted" },
            { "start": 0, "end": 2, "style": "blink" },
        ] }),
        text,
    );
    assert_eq!(
        decorations,
        vec![
            Decoration {
                range: 0..6,
                style: DecorationStyle::Emphasis
            },
            Decoration {
                range: 10..15,
                style: DecorationStyle::Warning
            },
        ]
    );
    // Within the block that rendered editing edits, relative to its start.
    assert_eq!(
        within(&decorations, 4..12),
        vec![
            Decoration {
                range: 0..2,
                style: DecorationStyle::Emphasis
            },
            Decoration {
                range: 6..8,
                style: DecorationStyle::Warning
            },
        ]
    );
}

#[test]
fn checks_what_processors_return() {
    assert_eq!(read_text(&json!({ "text": "NEW" })).unwrap(), "NEW");
    assert!(read_text(&json!({ "body": "NEW" })).is_err());

    let documents = read_imported(&json!({ "documents": [
        { "path": "Ideas/2026/First", "text": "one" },
        { "path": "Second", "text": "two" },
    ] }))
    .unwrap();
    assert_eq!(
        documents[0].folders,
        vec!["Ideas".to_owned(), "2026".to_owned()]
    );
    assert_eq!(
        (documents[0].title.as_str(), documents[0].text.as_str()),
        ("First", "one")
    );
    assert!(documents[1].folders.is_empty());
    for path in ["", "/abs", "a//b", "../x", "a/./b", "a/\u{0}"] {
        assert!(
            read_imported(&json!({ "documents": [{ "path": path, "text": "" }] })).is_err(),
            "{path:?}"
        );
    }

    let file = read_exported(&json!({ "name": "Plan.pdf", "content": "aGk=" }), "pdf").unwrap();
    assert_eq!(
        (file.name.as_str(), file.content.as_slice()),
        ("Plan.pdf", b"hi".as_slice())
    );
    // Names are plain file names with the format's extension.
    let file = read_exported(&json!({ "name": "../../etc/passwd", "content": "" }), "pdf").unwrap();
    assert_eq!(file.name, "export.pdf");
    let file = read_exported(&json!({ "name": "Plan", "content": "" }), "pdf").unwrap();
    assert_eq!(file.name, "Plan.pdf");
    assert!(read_exported(&json!({ "name": "Plan.pdf", "content": "%%" }), "pdf").is_err());
}
