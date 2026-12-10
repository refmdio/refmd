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
        official: false,
        hash: String::new(),
        source: None,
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
                plugin: String::new(),
                id: None,
                range: 0..6,
                style: DecorationStyle::Emphasis
            },
            Decoration {
                plugin: String::new(),
                id: None,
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
                plugin: String::new(),
                id: None,
                range: 0..2,
                style: DecorationStyle::Emphasis
            },
            Decoration {
                plugin: String::new(),
                id: None,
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

#[test]
fn matches_documents_and_reads_chrome_and_choice_contributions() {
    let contributes = json!({
        "status_bar": [{ "id": "words", "title": "Words", "follows": "selection" }],
        "headers": [{ "id": "banner", "when": { "front_matter": { "banner": "*" } } }],
        "file_tree": { "decorations": true, "folders": true },
        "settings": true,
    });
    let on = [plugin(contributes, true)];
    let status = status_bar_items(&on);
    assert_eq!(status.len(), 1);
    assert!(status[0].follows_selection);
    let headers = document_headers(&on);
    assert_eq!(headers.len(), 1);
    let matcher = headers[0].when.as_ref().unwrap();
    assert!(matcher.matches("---\nbanner: cover.png\n---\n# Hi\n", &[]));
    assert!(!matcher.matches("# No banner\n", &[]));

    let tagged = DocumentMatch::parse(&json!({
        "front_matter": { "slides": true },
        "tag": "#deck"
    }))
    .unwrap();
    assert!(tagged.matches("---\nslides: true\ntags: [deck]\n---\n", &[]));
    assert!(tagged.matches("---\nslides: true\n---\n", &["deck".into()]));
    assert!(!tagged.matches("---\nslides: false\ntags: [deck]\n---\n", &[]));

    assert_eq!(tree_decorators(&on), vec!["org.example.kanban"]);
    assert_eq!(folder_listeners(&on), vec!["org.example.kanban"]);
    assert!(has_settings(&on[0]));

    let choice = super::choice::Choice::parse(&json!({
        "choice": {
            "id": "template",
            "placeholder": "Pick one",
            "search": "dynamic",
            "text": true,
            "items": [{ "id": "daily", "label": "Daily", "detail": "Templates" }]
        }
    }))
    .unwrap();
    assert_eq!(choice.id, "template");
    assert!(choice.dynamic);
    assert!(choice.text);
    assert_eq!(choice.items.len(), 1);
    assert_eq!(choice.items[0].detail.as_deref(), Some("Templates"));

    assert_eq!(
        super::chrome::TreeColor::parse("accent"),
        Some(super::chrome::TreeColor::Accent)
    );
    assert!(matches!(
        super::chrome::TreeColor::parse("#336699"),
        Some(super::chrome::TreeColor::Hex(_))
    ));
    assert_eq!(super::chrome::TreeColor::parse("nope"), None);
}

#[test]
fn editor_extensions_inline_parts_completions_and_import_attachments() {
    use super::decorations::{read_decorations_for, read_widgets_for};
    use super::editor_ext::{
        InlineRender, apply_edits, block_context, find_inline_matches, mime_matches,
        parse_inline_results,
    };

    let md = "---\ntitle: Doc\n---\n# Heading\n\n| a | b |\n| - | - |\n\n- item\n\n```rust\nlet x = 1;\n```\n\n$$\nx^2\n$$\n\nPlain text\n";
    assert_eq!(block_context(md, 5).0, "front_matter");
    assert_eq!(
        block_context(md, md.find("# Heading").unwrap() + 2).0,
        "heading"
    );
    assert_eq!(block_context(md, md.find("| a").unwrap() + 1).0, "table");
    assert_eq!(block_context(md, md.find("- item").unwrap() + 2).0, "list");
    assert_eq!(block_context(md, md.find("let x").unwrap()).0, "code");
    assert_eq!(block_context(md, md.find("x^2").unwrap()).0, "math");
    assert_eq!(block_context(md, md.find("Plain").unwrap()).0, "paragraph");

    assert_eq!(
        apply_edits(
            "hello world",
            &[
                json!({ "start": 6, "end": 11, "insert": "RefMD" }),
                json!({ "start": 0, "end": 5, "insert": "hi" }),
            ]
        )
        .as_deref(),
        Some("hi RefMD")
    );
    assert!(
        apply_edits(
            "abcdef",
            &[
                json!({ "start": 1, "end": 4, "insert": "x" }),
                json!({ "start": 3, "end": 5, "insert": "y" }),
            ]
        )
        .is_none()
    );

    assert!(mime_matches("image/*", "image/png; charset=binary"));
    assert!(mime_matches("text/uri-list", "text/uri-list"));
    assert!(!mime_matches("image/*", "text/plain"));

    let inline_md = "---\nkey: `dice: 1d6`\n---\nRoll `dice: 2d6` here.\n```\n`dice: 9d9`\n```\n";
    let matches = find_inline_matches(inline_md, r"`dice: [^`]+`");
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].1, "`dice: 2d6`");
    let rendered = parse_inline_results(
        "org.example.dice",
        "dice",
        &matches,
        &json!({ "results": [{ "class": "roll", "click": true }] }),
    );
    assert!(matches!(
        rendered.first(),
        Some((_, InlineRender::Class { class, click: true, .. })) if class == "roll"
    ));

    let decs = read_decorations_for(
        "org.example.spell",
        &json!({ "decorations": [{ "start": 0, "end": 4, "style": "warning", "id": "typo-1" }] }),
        "tpyo ok",
    );
    assert_eq!(decs[0].plugin, "org.example.spell");
    assert_eq!(decs[0].id.as_deref(), Some("typo-1"));

    let widgets = read_widgets_for(
        "org.example.math",
        &json!({ "widgets": [
            { "at": 0, "block": true, "template": "box", "data": { "v": 1 } },
            { "start": 0, "end": 4, "template": "formula", "data": {} },
        ] }),
        "tpyo ok",
    );
    assert_eq!(widgets.len(), 2);
    assert!(widgets[0].block);
    assert_eq!(widgets[1].range, 0..4);

    let imported = read_imported(&json!({
        "documents": [{
            "path": "Notes/Pic",
            "text": "See {{attachment:1}}",
            "attachments": [{ "name": "a.png", "type": "image/png", "content": "aGk=" }]
        }]
    }))
    .unwrap();
    assert_eq!(imported[0].attachments.len(), 1);
    assert_eq!(imported[0].attachments[0].content, b"hi");

    let on = [plugin(
        json!({
            "inline": [{ "id": "dice", "pattern": "`dice: [^`]+`" }],
            "completion": [{ "id": "people", "trigger": "@" }, { "id": "words", "trigger": "word" }],
            "editor": {
                "widgets": true,
                "keys": [{ "key": "Tab", "context": ["table"] }],
                "paste": ["image/*"]
            }
        }),
        true,
    )];
    assert_eq!(inline_parts(&on).len(), 1);
    assert_eq!(completions(&on).len(), 2);
    assert_eq!(editor_keys(&on)[0].key, "tab");
    assert_eq!(editor_paste_handlers(&on)[0].1, vec!["image/*"]);
    assert!(has_widgets(&on[0]));

    let viewers_plugin = [plugin(
        json!({
            "viewers": [{ "id": "pdf", "title": "PDF", "types": ["application/pdf"] }]
        }),
        true,
    )];
    assert_eq!(attachment_viewers(&viewers_plugin).len(), 1);
    assert_eq!(
        viewer_for(&viewers_plugin, "application/pdf").unwrap().id,
        "pdf"
    );
    assert!(viewer_for(&viewers_plugin, "image/png").is_none());

    let shapes = super::canvas::parse_shapes(&json!([
        { "id": "r1", "kind": "rect", "x": 10, "y": 20, "width": 100, "height": 50, "stroke": "#336699" },
        { "id": "p1", "kind": "path", "points": [[0, 0], [10, 15]] },
        { "id": "t1", "kind": "text", "x": 5, "y": 5, "text": "Hello" },
    ]));
    assert_eq!(shapes.len(), 3);
    assert_eq!(shapes[0].to_json()["kind"], "rect");
    assert_eq!(
        super::canvas::parse_tools(Some("select pen eraser")),
        vec![
            super::canvas::Tool::Select,
            super::canvas::Tool::Pen,
            super::canvas::Tool::Eraser,
        ]
    );
}

#[test]
fn workspace_plugins_round_trips_third_party_sources() {
    // Phase A JSON without `sources` still parses cleanly.
    let legacy = r#"{"plugins":{"org.refmd.journal":true,"org.refmd.git":false}}"#;
    let parsed = WorkspacePlugins::from_json(Some(legacy));
    assert!(parsed.is_enabled("org.refmd.journal"));
    assert!(!parsed.is_enabled("org.refmd.git"));
    assert!(parsed.sources.is_empty());

    // Third-party plugin source metadata round-trips and cleans up on remove.
    let mut cfg = WorkspacePlugins::default();
    cfg.set_enabled("org.example.kanban", true);
    cfg.set_source(
        "org.example.kanban",
        SharedPluginSource {
            name: "Kanban".into(),
            url: "https://plugins.example.com/kanban.wasm".into(),
            hash: "deadbeef".into(),
        },
    );
    let round = WorkspacePlugins::from_json(Some(&cfg.to_json()));
    assert_eq!(round, cfg);
    assert_eq!(
        round.source("org.example.kanban").unwrap().url,
        "https://plugins.example.com/kanban.wasm"
    );

    let mut removed = round;
    removed.remove("org.example.kanban");
    assert!(!removed.contains("org.example.kanban"));
    assert!(removed.source("org.example.kanban").is_none());
}
