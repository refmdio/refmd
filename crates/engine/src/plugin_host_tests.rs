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
