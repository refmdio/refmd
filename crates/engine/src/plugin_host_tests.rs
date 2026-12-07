//! Plugins' host functions keep to the workspaces and documents the user lets
//! them use, and to their own document types.

use std::collections::BTreeSet;

use serde_json::json;

use super::{PluginScope, document_id, workspace_id};
use crate::Engine;
use crate::document::KIND_MARKDOWN;
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;

fn engine() -> (Engine, LocalServer) {
    let mut server = LocalServer::default();
    let mut engine =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    engine.create_account(1).unwrap();
    server.sync(&mut engine).unwrap();
    (engine, server)
}

#[test]
fn plugins_read_and_change_only_what_the_user_lets_them() {
    let (mut engine, mut server) = engine();
    let granted = engine.create_workspace("Granted", 2).unwrap();
    let other = engine.create_workspace("Other", 2).unwrap();
    server.sync(&mut engine).unwrap();
    let elsewhere = engine
        .create_document(other, "Elsewhere", KIND_MARKDOWN, None, 3)
        .unwrap();
    let mut scope = PluginScope {
        plugin: "org.example.board".into(),
        types: vec!["board".into()],
        workspaces: BTreeSet::from([granted]),
        context: BTreeSet::new(),
    };
    let call = |engine: &mut Engine, scope: &PluginScope, method: &str, params| {
        engine.plugin_host_call(scope, method, &params, 4)
    };

    // Folders and documents in the chosen workspace, with their paths.
    let folder = call(
        &mut engine,
        &scope,
        "folder.create",
        json!({ "workspace": workspace_id(granted), "title": "Plans" }),
    )
    .unwrap();
    assert!(folder.wrote);
    let folder = folder.value["folder"].as_str().unwrap().to_owned();
    let created = call(
        &mut engine,
        &scope,
        "document.create",
        json!({ "workspace": workspace_id(granted), "parent": folder, "title": "Q3", "text": "ab" }),
    )
    .unwrap();
    let document = created.value["document"].as_str().unwrap().to_owned();
    let listed = call(&mut engine, &scope, "documents.list", json!({})).unwrap();
    assert_eq!(listed.value[0]["path"], "Plans/Q3");
    assert_eq!(
        call(&mut engine, &scope, "folders.list", json!({}))
            .unwrap()
            .value[0]["folder"],
        folder.as_str()
    );

    // Another workspace is out of reach, and so is a folder there.
    let away = document_id(other, elsewhere);
    for (method, params) in [
        (
            "documents.list",
            json!({ "workspace": workspace_id(other) }),
        ),
        ("document.get", json!({ "document": away })),
        ("document.edit", json!({ "document": away, "text": "x" })),
        (
            "data.set",
            json!({ "place": { "workspace": workspace_id(other) }, "value": 1 }),
        ),
    ] {
        assert_eq!(
            call(&mut engine, &scope, method, params).unwrap_err().code,
            "denied",
            "{method}"
        );
    }
    assert_eq!(
        call(
            &mut engine,
            &scope,
            "document.create",
            json!({ "workspace": workspace_id(granted), "parent": away }),
        )
        .unwrap_err()
        .code,
        "invalid"
    );

    // A document given in the request can be read and keep data, but not
    // changed.
    scope.context = BTreeSet::from([away.clone()]);
    assert!(
        call(
            &mut engine,
            &scope,
            "document.get",
            json!({ "document": away })
        )
        .is_ok()
    );
    call(
        &mut engine,
        &scope,
        "data.set",
        json!({ "place": { "document": away }, "value": "noted" }),
    )
    .unwrap();
    assert_eq!(
        call(
            &mut engine,
            &scope,
            "data.get",
            json!({ "place": { "document": away } })
        )
        .unwrap()
        .value,
        "noted"
    );

    // Edits at a range record an insertion only in a document given in the
    // request.
    let edited = call(
        &mut engine,
        &scope,
        "document.edit",
        json!({ "document": document, "start": 1, "end": 1, "insert": "é" }),
    )
    .unwrap();
    assert_eq!(edited.insertion, None);
    scope.context.insert(document.clone());
    let edited = call(
        &mut engine,
        &scope,
        "document.edit",
        json!({ "document": document, "start": 0, "end": 0, "insert": "x" }),
    )
    .unwrap();
    assert_eq!(edited.insertion, Some((document.clone(), 1)));
    assert_eq!(
        call(
            &mut engine,
            &scope,
            "document.get",
            json!({ "document": document })
        )
        .unwrap()
        .value["text"],
        "xaéb"
    );
    assert_eq!(
        call(
            &mut engine,
            &scope,
            "document.edit",
            json!({ "document": document, "start": 3, "end": 3, "insert": "y" }),
        )
        .unwrap_err()
        .code,
        "invalid",
        "inside a character"
    );

    // Its own types only, and secrets of its own.
    assert!(
        call(
            &mut engine,
            &scope,
            "document.create",
            json!({ "workspace": workspace_id(granted), "type": "board" }),
        )
        .is_ok()
    );
    for kind in ["folder", "org.other/board", "list"] {
        assert_eq!(
            call(
                &mut engine,
                &scope,
                "document.create",
                json!({ "workspace": workspace_id(granted), "type": kind }),
            )
            .unwrap_err()
            .code,
            "invalid",
            "{kind}"
        );
    }
    call(
        &mut engine,
        &scope,
        "credentials.set",
        json!({ "name": "token", "value": "s3cret" }),
    )
    .unwrap();
    assert_eq!(
        call(
            &mut engine,
            &scope,
            "credentials.get",
            json!({ "name": "token" })
        )
        .unwrap()
        .value,
        "s3cret"
    );
    let other_plugin = PluginScope {
        plugin: "org.other".into(),
        ..scope.clone()
    };
    assert!(
        call(
            &mut engine,
            &other_plugin,
            "credentials.get",
            json!({ "name": "token" })
        )
        .unwrap()
        .value
        .is_null()
    );
}

/// A plugin edits the text of a document of its own type given in the
/// request without `documents:write`, as a view of the document does, and
/// no other document: not one of its type it was not given, nor a Markdown
/// document it was given.
#[test]
fn plugins_edit_their_own_documents_given_to_them() {
    let (mut engine, mut server) = engine();
    let workspace = engine.create_workspace("Notes", 2).unwrap();
    server.sync(&mut engine).unwrap();
    let journal = engine
        .create_document(workspace, "Journal", "org.example.journal/journal", None, 3)
        .unwrap();
    let other = engine
        .create_document(workspace, "Other", "org.example.journal/journal", None, 3)
        .unwrap();
    let markdown = engine
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    let (journal, other, markdown) = (
        document_id(workspace, journal),
        document_id(workspace, other),
        document_id(workspace, markdown),
    );
    // No workspace chosen: no documents:read or documents:write.
    let scope = PluginScope {
        plugin: "org.example.journal".into(),
        types: vec!["journal".into()],
        workspaces: BTreeSet::new(),
        context: BTreeSet::from([journal.clone(), markdown.clone()]),
    };
    let edit = |engine: &mut Engine, document: &str, insert: &str| {
        engine.plugin_host_call(
            &scope,
            "document.edit_own",
            &json!({ "document": document, "start": 0, "end": 0, "insert": insert }),
            4,
        )
    };
    let answer = edit(&mut engine, &journal, "- 10:30 Hello\n").unwrap();
    assert!(answer.wrote);
    let text = engine
        .plugin_host_call(&scope, "document.get", &json!({ "document": journal }), 4)
        .unwrap()
        .value["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(text, "- 10:30 Hello\n");
    for document in [&other, &markdown] {
        assert_eq!(edit(&mut engine, document, "x").unwrap_err().code, "denied");
    }
    // Nor through the edit that needs documents:write.
    assert_eq!(
        engine
            .plugin_host_call(
                &scope,
                "document.edit",
                &json!({ "document": journal, "text": "x" }),
                4
            )
            .unwrap_err()
            .code,
        "denied"
    );
}

/// Given the workspace shown, a plugin with no grants lists, creates, reads,
/// and edits the documents of its own types there, and opens them, and
/// nothing else: not a Markdown document there, nor its own documents in
/// a workspace not given.
#[test]
fn plugins_use_their_own_documents_in_the_workspace_shown() {
    let (mut engine, mut server) = engine();
    let shown = engine.create_workspace("Shown", 2).unwrap();
    let other = engine.create_workspace("Other", 2).unwrap();
    server.sync(&mut engine).unwrap();
    let markdown = engine
        .create_document(shown, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    let elsewhere = engine
        .create_document(other, "Board", "org.example.board/board", None, 3)
        .unwrap();
    let scope = PluginScope {
        plugin: "org.example.board".into(),
        types: vec!["board".into()],
        workspaces: BTreeSet::new(),
        context: BTreeSet::from([workspace_id(shown)]),
    };
    let call = |engine: &mut Engine, method: &str, params| {
        engine.plugin_host_call(&scope, method, &params, 4)
    };
    let created = call(
        &mut engine,
        "document.create_own",
        json!({ "workspace": workspace_id(shown), "title": "Q3", "type": "board" }),
    )
    .unwrap();
    let board = created.value["document"].as_str().unwrap().to_owned();
    let listed = call(&mut engine, "documents.list_own", json!({}))
        .unwrap()
        .value;
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["document"], board.as_str());
    call(
        &mut engine,
        "document.edit_own",
        json!({ "document": board, "text": "lanes" }),
    )
    .unwrap();
    let got = call(&mut engine, "document.get", json!({ "document": board })).unwrap();
    assert_eq!(got.value["text"], "lanes");
    let opened = call(
        &mut engine,
        "workspace.open",
        json!({ "document": board, "place": "new_tab" }),
    )
    .unwrap();
    assert_eq!(
        opened.opening,
        Some(super::Opening::Document {
            document: board.clone(),
            place: "new_tab".into()
        })
    );
    // Not a Markdown document of the workspace shown, nor its own type in
    // another workspace, nor a Markdown document made there.
    let markdown = document_id(shown, markdown);
    let elsewhere = document_id(other, elsewhere);
    for document in [&markdown, &elsewhere] {
        assert_eq!(
            call(&mut engine, "document.get", json!({ "document": document }))
                .unwrap_err()
                .code,
            "denied"
        );
        assert!(
            call(
                &mut engine,
                "workspace.open",
                json!({ "document": document, "place": "tab" })
            )
            .is_err()
        );
    }
    assert!(
        call(
            &mut engine,
            "document.create_own",
            json!({ "workspace": workspace_id(shown), "title": "x", "type": "markdown" }),
        )
        .is_err()
    );
    assert!(
        call(
            &mut engine,
            "documents.list_own",
            json!({ "workspace": workspace_id(other) }),
        )
        .is_err()
    );
}
