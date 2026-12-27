//! Plugins' host functions keep to the workspaces and documents the user lets
//! them use, and to their own document types.

use std::collections::BTreeSet;

use serde_json::json;

use super::{PluginScope, document_id, workspace_id};
use crate::Engine;
use crate::document::KIND_MARKDOWN;
use crate::testing::{LocalServer, engine, person};

fn synced_engine() -> (Engine, LocalServer) {
    let mut server = LocalServer::default();
    let (engine, _) = person(&mut server);
    (engine, server)
}

#[test]
fn plugins_read_and_change_only_what_the_user_lets_them() {
    let (mut engine, mut server) = synced_engine();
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
        reads: true,
        writes: true,
        personal: false,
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
    let (mut engine, mut server) = synced_engine();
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
        context: BTreeSet::from([journal.clone(), markdown.clone()]),
        ..PluginScope::default()
    };
    let edit = |engine: &mut Engine, document: &str, insert: &str| {
        engine.plugin_host_call(
            &scope,
            "document.edit",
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
    // Nor renamed, moved, or deleted but its own document.
    for (method, params) in [
        (
            "document.rename",
            json!({ "document": markdown, "title": "x" }),
        ),
        ("document.delete", json!({ "document": markdown })),
        (
            "document.move",
            json!({ "document": journal, "parent": null }),
        ),
    ] {
        assert_eq!(
            engine
                .plugin_host_call(&scope, method, &params, 4)
                .unwrap_err()
                .code,
            "denied",
            "{method}"
        );
    }
    engine
        .plugin_host_call(
            &scope,
            "document.rename",
            &json!({ "document": journal, "title": "Diary" }),
            4,
        )
        .unwrap();
    // A Markdown document its preview shows, it changes too.
    let mut preview = scope.clone();
    preview
        .context
        .insert(format!("{}{markdown}", super::EDITABLE));
    engine
        .plugin_host_call(
            &preview,
            "document.edit",
            &json!({ "document": markdown, "text": "# Slides" }),
            4,
        )
        .unwrap();
}

/// Given the workspace shown, a plugin with no grants lists, creates, reads,
/// and edits the documents of its own types there, and opens them, and
/// nothing else: not a Markdown document there, nor its own documents in
/// a workspace not given.
#[test]
fn plugins_use_their_own_documents_in_the_workspace_shown() {
    let (mut engine, mut server) = synced_engine();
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
        context: BTreeSet::from([workspace_id(shown)]),
        ..PluginScope::default()
    };
    let call = |engine: &mut Engine, method: &str, params| {
        engine.plugin_host_call(&scope, method, &params, 4)
    };
    let created = call(
        &mut engine,
        "document.create",
        json!({ "workspace": workspace_id(shown), "title": "Q3", "type": "board" }),
    )
    .unwrap();
    let board = created.value["document"].as_str().unwrap().to_owned();
    let listed = call(&mut engine, "documents.list", json!({}))
        .unwrap()
        .value;
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["document"], board.as_str());
    call(
        &mut engine,
        "document.edit",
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
            place: "new_tab".into(),
            position: serde_json::Value::Null,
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
            "document.create",
            json!({ "workspace": workspace_id(shown), "title": "x", "type": "markdown" }),
        )
        .is_err()
    );
    assert!(
        call(
            &mut engine,
            "documents.list",
            json!({ "workspace": workspace_id(other) }),
        )
        .is_err()
    );
    // Its own document it deletes there, and nothing else.
    assert_eq!(
        call(
            &mut engine,
            "document.delete",
            json!({ "document": markdown })
        )
        .unwrap_err()
        .code,
        "denied"
    );
    call(&mut engine, "document.delete", json!({ "document": board })).unwrap();
    assert!(
        call(&mut engine, "documents.list", json!({}))
            .unwrap()
            .value
            .as_array()
            .unwrap()
            .is_empty()
    );
}

/// The scope of a plugin with both grants in one workspace.
fn granted(workspace: crate::Id) -> PluginScope {
    PluginScope {
        plugin: "org.example.board".into(),
        types: vec!["board".into()],
        workspaces: BTreeSet::from([workspace]),
        reads: true,
        writes: true,
        personal: false,
        context: BTreeSet::new(),
    }
}

/// `documents.query` reads tags, links, headings, front matter, tasks,
/// times, and lengths from the Markdown, and filters by tag, folder, type,
/// and front matter.
#[test]
fn plugins_query_the_metadata_of_documents() {
    let (mut engine, mut server) = synced_engine();
    let workspace = engine.create_workspace("Notes", 2).unwrap();
    server.sync(&mut engine).unwrap();
    let folder = engine
        .create_document(workspace, "Projects", crate::document::KIND_FOLDER, None, 3)
        .unwrap();
    let target = engine
        .create_document(workspace, "Target", KIND_MARKDOWN, None, 3)
        .unwrap();
    let plan = engine
        .create_document(workspace, "Plan", KIND_MARKDOWN, Some(folder), 3)
        .unwrap();
    let link = crate::transfer::item_link(workspace, target);
    let text = format!(
        "---\nstatus: active\naliases: [Q3, roadmap]\n---\n# Plan\n\nSee [the target]({link}) and [[Missing]].\n\n## Tasks\n- [ ] write\n- [x] read\n"
    );
    engine
        .set_document_text(workspace, plan, &text, 4_000)
        .unwrap();
    engine
        .set_document_tags(workspace, plan, &["work".to_owned()], 4_000)
        .unwrap();
    let scope = granted(workspace);
    let query = |engine: &mut Engine, params| {
        engine
            .plugin_host_call(&scope, "documents.query", &params, 5)
            .unwrap()
            .value
    };
    let found = query(
        &mut engine,
        json!({ "fields": ["tags", "links", "headings", "front_matter", "tasks", "length", "modified"],
                "filter": { "tag": "work" } }),
    );
    assert_eq!(found.as_array().unwrap().len(), 1, "{found}");
    let plan_found = &found[0];
    assert_eq!(plan_found["title"], "Plan");
    assert_eq!(plan_found["tags"], json!(["work"]));
    assert_eq!(
        plan_found["links"],
        json!([
            { "document": document_id(workspace, target), "text": "the target" },
            { "document": null, "text": "Missing" },
        ])
    );
    assert_eq!(plan_found["headings"][1]["text"], "Tasks");
    assert_eq!(plan_found["headings"][1]["level"], 2);
    assert_eq!(
        plan_found["front_matter"],
        json!({ "status": "active", "aliases": ["Q3", "roadmap"] })
    );
    assert_eq!(
        plan_found["tasks"][1],
        json!({
            "text": "read", "done": true, "offset": text.find("- [x]").unwrap(), "line": 10,
        })
    );
    assert_eq!(plan_found["length"], text.len());
    assert!(
        plan_found["modified"]
            .as_u64()
            .is_some_and(|time| time >= 4_000)
    );
    // Filters by folder, front matter, and type.
    let by_folder = query(
        &mut engine,
        json!({ "filter": { "folder": document_id(workspace, folder) } }),
    );
    assert_eq!(by_folder.as_array().unwrap().len(), 1);
    let by_front = query(
        &mut engine,
        json!({ "filter": { "front_matter": { "aliases": "Q3" } } }),
    );
    assert_eq!(
        by_front[0]["document"],
        document_id(workspace, plan).as_str()
    );
    let by_type = query(&mut engine, json!({ "filter": { "type": "board" } }));
    assert!(by_type.as_array().unwrap().is_empty());
    assert_eq!(
        engine
            .plugin_host_call(
                &scope,
                "documents.query",
                &json!({ "fields": ["secret"] }),
                5
            )
            .unwrap_err()
            .code,
        "invalid"
    );
    // Without documents:read, only its own types in the workspace given.
    let own = PluginScope {
        reads: false,
        writes: false,
        context: BTreeSet::from([workspace_id(workspace)]),
        ..scope.clone()
    };
    assert!(
        engine
            .plugin_host_call(&own, "documents.query", &json!({}), 5)
            .unwrap()
            .value
            .as_array()
            .unwrap()
            .is_empty()
    );
}

/// `search` finds what the client's search finds in the workspaces the
/// plugin reads, with excerpts; folders and documents are renamed, moved,
/// and deleted with documents:write only.
#[test]
fn plugins_search_and_organize_documents() {
    let (mut engine, mut server) = synced_engine();
    let workspace = engine.create_workspace("Notes", 2).unwrap();
    let other = engine.create_workspace("Other", 2).unwrap();
    server.sync(&mut engine).unwrap();
    let plan = engine
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    engine
        .set_document_text(
            workspace,
            plan,
            "First line\nThe quarterly roadmap is here.\n",
            4,
        )
        .unwrap();
    let hidden = engine
        .create_document(other, "Hidden", KIND_MARKDOWN, None, 3)
        .unwrap();
    engine
        .set_document_text(other, hidden, "quarterly secrets", 4)
        .unwrap();
    let scope = granted(workspace);
    let call = |engine: &mut Engine, scope: &PluginScope, method: &str, params| {
        engine.plugin_host_call(scope, method, &params, 5)
    };
    let hits = call(
        &mut engine,
        &scope,
        "search",
        json!({ "query": "quarterly" }),
    )
    .unwrap()
    .value;
    assert_eq!(hits.as_array().unwrap().len(), 1, "{hits}");
    assert_eq!(hits[0]["document"], document_id(workspace, plan).as_str());
    assert_eq!(hits[0]["excerpt"], "The quarterly roadmap is here.");
    let blind = PluginScope {
        reads: false,
        ..scope.clone()
    };
    assert_eq!(
        call(
            &mut engine,
            &blind,
            "search",
            json!({ "query": "quarterly" })
        )
        .unwrap_err()
        .code,
        "denied"
    );

    // Organizing.
    let folder = call(
        &mut engine,
        &scope,
        "folder.create",
        json!({ "workspace": workspace_id(workspace), "title": "Archive" }),
    )
    .unwrap()
    .value["folder"]
        .as_str()
        .unwrap()
        .to_owned();
    let plan_id = document_id(workspace, plan);
    call(
        &mut engine,
        &scope,
        "document.move",
        json!({ "document": plan_id, "parent": folder }),
    )
    .unwrap();
    call(
        &mut engine,
        &scope,
        "document.rename",
        json!({ "document": plan_id, "title": "Old plan" }),
    )
    .unwrap();
    call(
        &mut engine,
        &scope,
        "folder.rename",
        json!({ "folder": folder, "title": "Past" }),
    )
    .unwrap();
    let listed = call(&mut engine, &scope, "documents.list", json!({}))
        .unwrap()
        .value;
    assert_eq!(listed[0]["path"], "Past/Old plan");
    // A document is not a folder, nor a folder a document.
    assert_eq!(
        call(
            &mut engine,
            &scope,
            "folder.delete",
            json!({ "folder": plan_id })
        )
        .unwrap_err()
        .code,
        "invalid"
    );
    assert_eq!(
        call(
            &mut engine,
            &scope,
            "document.delete",
            json!({ "document": folder })
        )
        .unwrap_err()
        .code,
        "invalid"
    );
    // Without documents:write, nothing moves.
    let reader = PluginScope {
        writes: false,
        ..scope.clone()
    };
    assert_eq!(
        call(
            &mut engine,
            &reader,
            "document.move",
            json!({ "document": plan_id, "parent": null })
        )
        .unwrap_err()
        .code,
        "denied"
    );
    call(
        &mut engine,
        &scope,
        "folder.delete",
        json!({ "folder": folder }),
    )
    .unwrap();
    assert!(
        call(&mut engine, &scope, "documents.list", json!({}))
            .unwrap()
            .value
            .as_array()
            .unwrap()
            .is_empty(),
        "the folder's contents go to the trash with it"
    );
}

/// Attachments: added with Markdown to embed them, listed from the text
/// that refers to them, and read back.
#[test]
fn plugins_attach_and_read_files() {
    let (mut engine, mut server) = synced_engine();
    let workspace = engine.create_workspace("Notes", 2).unwrap();
    server.sync(&mut engine).unwrap();
    let plan = engine
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    server.sync(&mut engine).unwrap();
    let scope = granted(workspace);
    let plan_id = document_id(workspace, plan);
    use base64ct::{Base64, Encoding as _};
    let created = engine
        .plugin_host_call(
            &scope,
            "attachment.create",
            &json!({ "document": plan_id, "name": "chart [1].png", "type": "image/png",
                     "content": Base64::encode_string(b"\x89PNG data") }),
            5,
        )
        .unwrap();
    assert!(created.wrote);
    let link = created.value["link"].as_str().unwrap().to_owned();
    assert!(
        link.starts_with("![chart \\[1\\].png](./attachments/"),
        "{link}"
    );
    let attachment = created.value["attachment"].as_str().unwrap().to_owned();
    // Not listed until the text refers to it.
    let list = |engine: &mut Engine| {
        engine
            .plugin_host_call(
                &scope,
                "attachments.list",
                &json!({ "document": plan_id }),
                6,
            )
            .unwrap()
            .value
    };
    assert_eq!(list(&mut engine), json!([]));
    engine
        .set_document_text(workspace, plan, &format!("A chart: {link}\n"), 6)
        .unwrap();
    let listed = list(&mut engine);
    assert_eq!(listed[0]["attachment"], attachment.as_str());
    assert_eq!(listed[0]["name"], "chart [1].png");
    assert_eq!(listed[0]["type"], "image/png");
    let got = engine
        .plugin_host_call(
            &scope,
            "attachment.get",
            &json!({ "attachment": attachment }),
            6,
        )
        .unwrap()
        .value;
    assert_eq!(got["content"], Base64::encode_string(b"\x89PNG data"));
    // Another plugin without access reads nothing.
    let stranger = PluginScope {
        reads: false,
        writes: false,
        ..scope.clone()
    };
    assert_eq!(
        engine
            .plugin_host_call(
                &stranger,
                "attachment.get",
                &json!({ "attachment": attachment }),
                6
            )
            .unwrap_err()
            .code,
        "denied"
    );
}

/// Documents open at a heading, a line, or an offset, in the places a
/// plugin may name.
#[test]
fn plugins_open_documents_at_positions() {
    let (mut engine, mut server) = synced_engine();
    let workspace = engine.create_workspace("Notes", 2).unwrap();
    server.sync(&mut engine).unwrap();
    let plan = engine
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    let scope = granted(workspace);
    let open =
        |engine: &mut Engine, params| engine.plugin_host_call(&scope, "workspace.open", &params, 5);
    let plan_id = document_id(workspace, plan);
    let opened = open(
        &mut engine,
        json!({ "document": plan_id, "place": "right",
                "position": { "line": 3, "select": { "start": 10, "end": 12 } } }),
    )
    .unwrap();
    assert_eq!(
        opened.opening,
        Some(super::Opening::Document {
            document: plan_id.clone(),
            place: "right".into(),
            position: json!({ "line": 3, "select": { "start": 10, "end": 12 } }),
        })
    );
    for bad in [
        json!({ "document": plan_id, "position": { "line": 1, "offset": 2 } }),
        json!({ "document": plan_id, "position": { "line": "x" } }),
        json!({ "document": plan_id, "place": "sidebar" }),
        json!({ "view": "board", "place": "window" }),
    ] {
        assert_eq!(
            open(&mut engine, bad.clone()).unwrap_err().code,
            "invalid",
            "{bad}"
        );
    }
    assert!(
        open(
            &mut engine,
            json!({ "view": "board", "place": "fullscreen" })
        )
        .is_ok()
    );
}

/// `Permission::PersonalPlugins` gates personal-scope plugin access to a
/// workspace's documents, while workspace-approved plugins (`personal = false`)
/// continue working for every member. `Permission::Export` gates `export_tree`.
#[test]
fn personal_plugins_and_export_permissions_are_enforced_by_role() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let mut bob = engine();
    let mut carol = engine();
    alice.create_account(1).unwrap();
    let b = bob.create_account(1).unwrap().account;
    let c = carol.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut carol).unwrap();

    for record in server.account_records(b) {
        alice.add_account_record(b, &record).unwrap();
    }
    for record in server.account_records(c) {
        alice.add_account_record(c, &record).unwrap();
    }

    let workspace = alice.create_workspace("Confidential", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let doc = alice
        .create_document(workspace, "Secret", KIND_MARKDOWN, None, 3)
        .unwrap();
    let editor_role = alice
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    let viewer_role = alice
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Viewer")
        .unwrap()
        .0;
    alice
        .add_member_by_address(workspace, b, "bob@example.com", editor_role, 4)
        .unwrap();
    alice
        .add_member_by_address(workspace, c, "carol@example.com", viewer_role, 5)
        .unwrap();
    server.sync(&mut alice).unwrap();
    for _ in 0..3 {
        server.sync(&mut bob).unwrap();
        server.sync(&mut carol).unwrap();
    }

    let doc_ref = document_id(workspace, doc);
    let mut personal_scope = granted(workspace);
    personal_scope.personal = true;
    let ws_scope = granted(workspace);

    // Owner (Alice) holds PersonalPlugins: personal plugin can read documents.
    let alice_list = alice
        .plugin_host_call(&personal_scope, "documents.list", &json!({}), 6)
        .unwrap();
    assert_eq!(alice_list.value.as_array().unwrap().len(), 1);

    // Editor (Bob) does NOT hold PersonalPlugins: personal plugin cannot read
    // the workspace's documents, while a workspace-approved plugin still can.
    let bob_personal_list = bob
        .plugin_host_call(&personal_scope, "documents.list", &json!({}), 6)
        .unwrap();
    assert!(bob_personal_list.value.as_array().unwrap().is_empty());
    assert_eq!(
        bob.plugin_host_call(
            &personal_scope,
            "document.get",
            &json!({ "document": doc_ref }),
            6,
        )
        .unwrap_err()
        .code,
        "denied"
    );
    let bob_ws_list = bob
        .plugin_host_call(&ws_scope, "documents.list", &json!({}), 6)
        .unwrap();
    assert_eq!(bob_ws_list.value.as_array().unwrap().len(), 1);

    // Editor (Bob) holds Export by default; Viewer (Carol) does not.
    assert!(bob.export_tree(workspace, None).is_ok());
    assert!(carol.export_tree(workspace, None).is_err());

    // C10: Even if a document or workspace is placed in `scope.context`, a
    // personal plugin in a workspace where Bob lacks `PersonalPlugins` must
    // NOT be able to read that document or write plugin data on it.
    let personal_with_context = PluginScope {
        context: BTreeSet::from([
            workspace_id(workspace),
            doc_ref.clone(),
            format!("{}{doc_ref}", crate::plugin_host::DATA_ONLY),
        ]),
        ..personal_scope.clone()
    };
    assert_eq!(
        bob.plugin_host_call(
            &personal_with_context,
            "document.get",
            &json!({ "document": doc_ref }),
            7,
        )
        .unwrap_err()
        .code,
        "denied"
    );
    assert_eq!(
        bob.plugin_host_call(
            &personal_with_context,
            "data.set",
            &json!({ "place": { "document": doc_ref }, "value": "leak" }),
            7,
        )
        .unwrap_err()
        .code,
        "denied"
    );

    // C10: Passive lifecycle `DATA_ONLY` context allows `data.set`/`data.get`
    // on the document without granting implicit `document.get` plaintext read
    // when `documents:read` is not granted.
    let passive_event_scope = PluginScope {
        plugin: "org.example.tracker".into(),
        types: Vec::new(),
        workspaces: BTreeSet::new(),
        reads: false,
        writes: false,
        personal: false,
        context: BTreeSet::from([
            workspace_id(workspace),
            format!("{}{doc_ref}", crate::plugin_host::DATA_ONLY),
        ]),
    };
    assert!(
        alice
            .plugin_host_call(
                &passive_event_scope,
                "data.set",
                &json!({ "place": { "document": doc_ref }, "value": "opened" }),
                8,
            )
            .is_ok()
    );
    assert_eq!(
        alice
            .plugin_host_call(
                &passive_event_scope,
                "document.get",
                &json!({ "document": doc_ref }),
                8,
            )
            .unwrap_err()
            .code,
        "denied"
    );

    // C10: Even for a plugin's own document type, `document.delete` must be
    // denied when the workspace is outside `scope.workspaces` and `scope.context`
    // (including when stripped by `scope.personal` without `PersonalPlugins`).
    let own_kind = crate::plugin_host::plugin_kind(&personal_with_context.plugin, "board");
    let own_doc = bob
        .create_document(workspace, "Board", &own_kind, None, 9)
        .unwrap();
    let own_doc_ref = document_id(workspace, own_doc);
    let bob_personal_own = PluginScope {
        types: vec!["board".into()],
        ..personal_with_context
    };
    assert_eq!(
        bob.plugin_host_call(
            &bob_personal_own,
            "document.delete",
            &json!({ "document": own_doc_ref }),
            10,
        )
        .unwrap_err()
        .code,
        "denied"
    );
}

#[test]
fn data_patch_merges_concurrent_e2ee_edits_across_devices_and_enforces_scope_limits() {
    use crate::store::{DatabaseKey, Store};

    let mut server = LocalServer::default();
    let mut dev_a =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    let created = dev_a.create_account(1).unwrap();
    server.sync(&mut dev_a).unwrap();
    let workspace = dev_a.create_workspace("Collab", 2).unwrap();
    server.sync(&mut dev_a).unwrap();

    let mut dev_b =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    dev_b.prepare_device(created.account).unwrap();
    server.sync(&mut dev_b).unwrap();
    dev_b
        .restore_with_recovery_key(&created.recovery_key, 3)
        .unwrap();
    server.sync(&mut dev_b).unwrap();
    server.sync(&mut dev_b).unwrap();

    let ws_id = workspace_id(workspace);
    let scope = PluginScope {
        plugin: "org.refmd.canvas".into(),
        types: vec!["canvas".into()],
        workspaces: BTreeSet::from([workspace]),
        reads: false,
        writes: false,
        personal: false,
        context: BTreeSet::from([ws_id.clone()]),
    };
    let board_res = dev_a
        .create_document(workspace, "Roadmap", "org.refmd.canvas/canvas", None, 9)
        .unwrap();
    let board = document_id(workspace, board_res);
    server.sync(&mut dev_a).unwrap();
    server.sync(&mut dev_b).unwrap();

    // Concurrent offline `data.patch` edits on `type_document` without `documents:write`.
    let place = json!({ "type_document": board });
    let ans_a = dev_a
        .plugin_host_call(
            &scope,
            "data.patch",
            &json!({
                "place": place,
                "ops": [
                    { "op": "set", "path": ["cards", "c1"], "value": { "x": 40, "y": 80, "title": "Design" } },
                    { "op": "list_push", "path": ["card_order"], "value": "c1", "unique": true },
                ],
            }),
            10,
        )
        .unwrap();
    assert!(ans_a.wrote);

    let ans_b = dev_b
        .plugin_host_call(
            &scope,
            "data.patch",
            &json!({
                "place": place,
                "ops": [
                    { "op": "set", "path": ["cards", "c2"], "value": { "x": 200, "y": 100, "title": "Ship" } },
                    { "op": "list_push", "path": ["card_order"], "value": "c2", "unique": true },
                ],
            }),
            11,
        )
        .unwrap();
    assert!(ans_b.wrote);

    server.sync(&mut dev_a).unwrap();
    server.sync(&mut dev_b).unwrap();
    server.sync(&mut dev_a).unwrap();

    let merged_a = dev_a
        .plugin_host_call(&scope, "data.get", &json!({ "place": place }), 12)
        .unwrap()
        .value;
    let merged_b = dev_b
        .plugin_host_call(&scope, "data.get", &json!({ "place": place }), 12)
        .unwrap()
        .value;
    assert_eq!(merged_a, merged_b);
    assert_eq!(merged_a["cards"]["c1"]["title"], "Design");
    assert_eq!(merged_a["cards"]["c2"]["title"], "Ship");
    assert_eq!(merged_a["card_order"].as_array().unwrap().len(), 2);

    // Workspace-scoped `data.patch` creates `KIND_PLUGIN_DATA` and enforces 64 KiB vs 8 MiB limits.
    let note = dev_a
        .create_document(workspace, "Note", KIND_MARKDOWN, None, 12)
        .unwrap();
    let note_id = document_id(workspace, note);
    let mut doc_scope = scope.clone();
    doc_scope.context = BTreeSet::from([note_id.clone()]);
    let oversized = "z".repeat(65 * 1024);
    assert_eq!(
        dev_a
            .plugin_host_call(
                &doc_scope,
                "data.patch",
                &json!({
                    "place": { "document": note_id },
                    "ops": [{ "op": "set", "path": ["big"], "value": oversized }],
                }),
                13,
            )
            .unwrap_err()
            .code,
        "limit"
    );
    // Larger payload (> 64 KiB) is permitted in `type_document` and `workspace` places.
    assert!(
        dev_a
            .plugin_host_call(
                &scope,
                "data.patch",
                &json!({
                    "place": { "workspace": ws_id },
                    "ops": [{ "op": "set", "path": ["index"], "value": oversized }],
                }),
                14,
            )
            .is_ok()
    );
}
