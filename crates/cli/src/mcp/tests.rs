//! Drives the MCP server with JSON-RPC lines, as a client does over standard
//! input and output, against documents in the engine's in-memory server.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::access::Access;
use super::*;
use crate::commands::{self, workspace_create, write};
use crate::path;
use crate::remote::Remote;
use crate::testing::{Local, device};

/// Sends `messages`, one per line, and returns the replies.
fn exchange(server: &mut Server<'_>, messages: &[Value]) -> Vec<Value> {
    let input: String = messages
        .iter()
        .map(|message| format!("{message}\n"))
        .collect();
    let mut output = Vec::new();
    server.serve(input.as_bytes(), &mut output).unwrap();
    let text = String::from_utf8(output).unwrap();
    assert!(text.is_empty() || text.ends_with('\n'));
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn one(server: &mut Server<'_>, message: Value) -> Value {
    let mut replies = exchange(server, &[message]);
    assert_eq!(replies.len(), 1, "{replies:?}");
    replies.remove(0)
}

/// A request of revision 2026-07-28.
fn modern(id: u64, method: &str, mut params: Value) -> Value {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "1" },
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

fn call(id: u64, tool: &str, arguments: Value) -> Value {
    modern(
        id,
        "tools/call",
        json!({ "name": tool, "arguments": arguments }),
    )
}

/// The structured result of a successful tool call, whose first text
/// content carries the same data as JSON.
fn ok(reply: &Value) -> &Value {
    let result = &reply["result"];
    assert_eq!(result["isError"], false, "{reply}");
    assert_eq!(result["resultType"], "complete");
    let structured = &result["structuredContent"];
    let first: Value =
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    // read_document adds the text as a second content block.
    let expected = if structured.get("text").is_some() && structured.get("document").is_some() {
        &structured["document"]
    } else {
        structured
    };
    assert_eq!(&first, expected);
    structured
}

/// The message of a tool execution error.
fn failed(reply: &Value) -> String {
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn names(reply: &Value) -> Vec<String> {
    reply["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn negotiates_versions_and_rejects_malformed_messages() {
    let mut local = device();
    let mut server = Server::new(&mut local, Access::default());
    let discovered = one(&mut server, modern(1, "server/discover", json!({})));
    let result = &discovered["result"];
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["supportedVersions"][0], "2026-07-28");
    assert!(
        result["supportedVersions"]
            .as_array()
            .unwrap()
            .contains(&json!("2025-11-25"))
    );
    assert_eq!(
        result["capabilities"],
        json!({
            "tools": {},
            "resources": { "subscribe": true },
            "prompts": {}
        })
    );
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "refmd"
    );
    assert!(result["ttlMs"].as_u64().unwrap() > 0);
    assert!(
        result["instructions"]
            .as_str()
            .unwrap()
            .contains("edit_document")
    );

    let mut old = modern(2, "tools/list", json!({}));
    old["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("1900-01-01");
    let refused = one(&mut server, old);
    assert_eq!(refused["error"]["code"], -32022);
    assert_eq!(refused["error"]["data"]["requested"], "1900-01-01");

    let mut incomplete = modern(3, "tools/list", json!({}));
    incomplete["params"]["_meta"]
        .as_object_mut()
        .unwrap()
        .remove("io.modelcontextprotocol/clientCapabilities");
    assert_eq!(one(&mut server, incomplete)["error"]["code"], -32602);
    let bare = json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/list" });
    assert_eq!(one(&mut server, bare)["error"]["code"], -32602);

    let replies = exchange(
        &mut server,
        &[
            json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 1 } }),
            modern(5, "no/such", json!({})),
            json!([1, 2]),
            json!({ "jsonrpc": "1.0", "id": 6, "method": "ping" }),
        ],
    );
    let codes: Vec<i64> = replies
        .iter()
        .map(|reply| reply["error"]["code"].as_i64().unwrap())
        .collect();
    assert_eq!(
        codes,
        [-32601, -32600, -32600],
        "notifications get no reply"
    );
    let mut output = Vec::new();
    server
        .serve("{not json\n\n".as_bytes(), &mut output)
        .unwrap();
    let parsed: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(parsed["error"]["code"], -32700);
    assert_eq!(parsed["id"], Value::Null);
}

#[test]
fn serves_earlier_revisions_after_initialize() {
    let mut local = device();
    let mut server = Server::new(&mut local, Access::default());
    let replies = exchange(
        &mut server,
        &[
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "legacy", "version": "1" } } }),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
            json!({ "jsonrpc": "2.0", "id": "three", "method": "tools/call", "params": {
                "name": "list_workspaces", "arguments": {} } }),
            json!({ "jsonrpc": "2.0", "id": 4, "method": "ping" }),
        ],
    );
    assert_eq!(replies.len(), 4);
    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], "refmd");
    assert!(
        replies[1]["result"].get("resultType").is_none(),
        "earlier revisions have no result types"
    );
    assert!(replies[1]["result"].get("ttlMs").is_none());
    assert_eq!(names(&replies[1]).len(), tools::TOOLS.len());
    assert_eq!(replies[2]["id"], "three");
    assert_eq!(
        replies[2]["result"]["structuredContent"]["workspaces"][0]["name"],
        "Notes"
    );
    assert_eq!(replies[3]["result"], json!({}));

    let mut fresh = device();
    let mut server = Server::new(&mut fresh, Access::default());
    let reply = one(
        &mut server,
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2099-01-01" } }),
    );
    assert_eq!(reply["result"]["protocolVersion"], "2025-11-25");
}

#[test]
fn reads_writes_and_organizes_documents() {
    let mut local = device();
    let mut server = Server::new(&mut local, Access::default());
    let tools = one(&mut server, modern(1, "tools/list", json!({})));
    assert_eq!(names(&tools)[..2], ["list_workspaces", "list_documents"]);
    for tool in tools["result"]["tools"].as_array().unwrap() {
        assert_eq!(tool["inputSchema"]["type"], "object");
        assert!(tool["description"].as_str().unwrap().len() > 20);
    }

    let created = one(
        &mut server,
        call(
            2,
            "create_document",
            json!({
        "path": "Notes/Projects/Plan", "text": "# Plan\n\n- ship\n- test\n", "create_folders": true }),
        ),
    );
    let created = ok(&created).clone();
    assert_eq!(created["path"], "Notes/Projects/Plan");
    let uri = created["uri"].as_str().unwrap().to_owned();
    assert!(uri.starts_with("refmd://items/"));
    let exists = one(
        &mut server,
        call(
            3,
            "create_document",
            json!({ "path": "Notes/Projects/Plan" }),
        ),
    );
    assert!(failed(&exists).contains("already exists"));
    let missing = one(
        &mut server,
        call(4, "create_document", json!({ "path": "Notes/None/Plan" })),
    );
    assert!(failed(&missing).contains("does not exist"));

    let listed = one(
        &mut server,
        call(5, "list_documents", json!({ "workspace": "Notes" })),
    );
    let paths: Vec<&str> = ok(&listed)["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["Notes/Projects", "Notes/Projects/Plan"]);
    let limited = one(
        &mut server,
        call(6, "list_documents", json!({ "limit": 1 })),
    );
    assert_eq!(ok(&limited)["truncated"], true);

    let read = one(
        &mut server,
        call(7, "read_document", json!({ "document": uri })),
    );
    assert_eq!(
        read["result"]["content"][1]["text"],
        "# Plan\n\n- ship\n- test\n"
    );
    assert_eq!(ok(&read)["document"]["title"], "Plan");
    let by_path = one(
        &mut server,
        call(
            8,
            "read_document",
            json!({ "document": "Notes/Projects/Plan" }),
        ),
    );
    assert_eq!(
        by_path["result"]["structuredContent"]["text"],
        read["result"]["structuredContent"]["text"]
    );
    assert!(
        failed(&one(
            &mut server,
            call(9, "read_document", json!({ "document": "Notes/Projects" }))
        ))
        .contains("folder")
    );
    assert!(
        failed(&one(&mut server, call(10, "read_document", json!({}))))
            .contains("`document` is required")
    );

    let edited = one(
        &mut server,
        call(
            11,
            "edit_document",
            json!({ "document": uri, "edits": [
        { "old_text": "- ship", "new_text": "- ship it" },
        { "old_text": "- test\n", "new_text": "- test\n- release\n" } ] }),
        ),
    );
    assert_eq!(ok(&edited)["edits"], 2);
    let ambiguous = one(
        &mut server,
        call(
            12,
            "edit_document",
            json!({ "document": uri, "edits": [
        { "old_text": "ship it", "new_text": "x" }, { "old_text": "- ", "new_text": "* " } ] }),
        ),
    );
    assert!(failed(&ambiguous).contains("edit 2: `old_text` occurs 3 times"));
    let absent = one(
        &mut server,
        call(
            13,
            "edit_document",
            json!({ "document": uri, "edits": [{ "old_text": "nope", "new_text": "" }] }),
        ),
    );
    assert!(failed(&absent).contains("does not occur"));
    assert_eq!(
        commands::cat(&*server.remote, "Notes/Projects/Plan")
            .unwrap()
            .text,
        "# Plan\n\n- ship it\n- test\n- release\n",
        "failed edits change nothing"
    );

    let found = one(
        &mut server,
        call(14, "search_documents", json!({ "query": "RELEASE" })),
    );
    let results = ok(&found)["results"].as_array().unwrap().clone();
    assert_eq!(results.len(), 1);
    assert!(results[0]["excerpt"].as_str().unwrap().contains("release"));

    // Without a client that can ask the user, the model confirms with the
    // `confirm` argument after asking.
    let unconfirmed = one(
        &mut server,
        call(
            15,
            "replace_document",
            json!({ "document": "Notes/Projects/Plan", "text": "short" }),
        ),
    );
    assert!(failed(&unconfirmed).contains("Replace the whole text of Notes/Projects/Plan?"));
    let replaced = one(
        &mut server,
        call(
            15,
            "replace_document",
            json!({ "document": "Notes/Projects/Plan", "text": "short", "confirm": true }),
        ),
    );
    assert_eq!(ok(&replaced)["changed"], true);
    one(
        &mut server,
        call(16, "create_folder", json!({ "path": "Notes/Archive" })),
    );
    let moved = one(
        &mut server,
        call(
            17,
            "move_item",
            json!({ "item": uri, "destination": "Notes/Archive" }),
        ),
    );
    assert_eq!(ok(&moved)["path"], "Notes/Archive/Plan");
    let renamed = one(
        &mut server,
        call(
            18,
            "rename_item",
            json!({ "item": uri, "title": "Plan/2026" }),
        ),
    );
    assert_eq!(ok(&renamed)["path"], "Notes/Archive/Plan\\/2026");
    let top = one(&mut server, call(19, "move_item", json!({ "item": uri })));
    assert_eq!(ok(&top)["path"], "Notes/Plan\\/2026");
    let trashed = one(
        &mut server,
        call(
            20,
            "trash_item",
            json!({ "item": "Notes/Archive", "confirm": true }),
        ),
    );
    assert_eq!(ok(&trashed)["trashed"], true);
    assert!(
        failed(&one(
            &mut server,
            call(21, "read_document", json!({ "document": "Notes/Archive" }))
        ))
        .contains("does not exist")
    );

    drop(server);
    assert!(
        local
            .lock()
            .unwrap()
            .scopes_with_outbox()
            .unwrap()
            .is_empty(),
        "every change was sent"
    );
}

#[test]
fn limits_tools_to_reading_and_workspaces_to_the_scope() {
    let mut local: Local = device();
    workspace_create(&local, "Private").unwrap();
    local.sync().unwrap();
    write(&local, "Private/Secret", "hidden", false).unwrap();
    write(&local, "Notes/Plan", "visible", false).unwrap();
    local.sync().unwrap();
    let (notes, private_uri) = {
        let engine = local.lock().unwrap();
        let notes =
            path::resolve_workspace(&engine, &path::Segment::Title("Notes".into())).unwrap();
        let private =
            path::resolve_workspace(&engine, &path::Segment::Title("Private".into())).unwrap();
        let secret = engine.documents(private).unwrap()[0].resource;
        (notes, items::uri(private, secret))
    };

    let access = Access::new(Some(BTreeSet::from([notes])), true);
    let mut server = Server::new(&mut local, access);
    let tools = one(&mut server, modern(1, "tools/list", json!({})));
    let listed = names(&tools);
    assert!(listed.contains(&"list_workspaces".to_owned()));
    assert!(listed.contains(&"read_document".to_owned()));
    assert!(listed.contains(&"get_tags".to_owned()));
    assert!(listed.contains(&"list_comments".to_owned()));
    assert!(listed.contains(&"get_workspace_graph".to_owned()));
    assert!(!listed.contains(&"create_document".to_owned()));
    assert!(!listed.contains(&"post_comment".to_owned()));
    for tool in tools["result"]["tools"].as_array().unwrap() {
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
    }
    let refused = one(
        &mut server,
        call(2, "create_document", json!({ "path": "Notes/New" })),
    );
    assert_eq!(refused["error"]["code"], -32602);

    let workspaces = one(&mut server, call(3, "list_workspaces", json!({})));
    assert_eq!(ok(&workspaces)["workspaces"].as_array().unwrap().len(), 1);
    let all = one(&mut server, call(4, "list_documents", json!({})));
    assert_eq!(ok(&all)["items"].as_array().unwrap().len(), 1);
    assert!(
        failed(&one(
            &mut server,
            call(5, "read_document", json!({ "document": "Private/Secret" }))
        ))
        .contains("Private/Secret does not exist")
    );
    assert!(
        failed(&one(
            &mut server,
            call(6, "read_document", json!({ "document": private_uri }))
        ))
        .ends_with("does not exist")
    );
    // A hidden workspace reads like one that does not exist.
    let hidden = failed(&one(
        &mut server,
        call(70, "read_document", json!({ "document": "Private/Secret" })),
    ));
    let missing = failed(&one(
        &mut server,
        call(71, "read_document", json!({ "document": "Nothing/Secret" })),
    ));
    assert_eq!(hidden.replace("Private", "Nothing"), missing);
    let searched = one(
        &mut server,
        call(7, "search_documents", json!({ "query": "hidden" })),
    );
    assert!(ok(&searched)["results"].as_array().unwrap().is_empty());

    let resources = one(&mut server, modern(8, "resources/list", json!({})));
    let listed = resources["result"]["resources"].as_array().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["name"], "Notes/Plan");
    assert_eq!(resources["result"]["cacheScope"], "private");
    let hidden = one(
        &mut server,
        modern(9, "resources/read", json!({ "uri": private_uri })),
    );
    assert_eq!(hidden["error"]["code"], -32602);
    assert_eq!(hidden["error"]["data"]["uri"], private_uri);
}

#[test]
fn serves_documents_as_resources() {
    let mut local = device();
    write(&local, "Notes/Folder/Plan", "# Plan", true).unwrap();
    local.sync().unwrap();
    let mut server = Server::new(&mut local, Access::default());
    let listed = one(&mut server, modern(1, "resources/list", json!({})));
    let resources = listed["result"]["resources"].as_array().unwrap().clone();
    assert_eq!(resources.len(), 1, "folders are not resources");
    assert_eq!(resources[0]["mimeType"], "text/markdown");
    assert!(listed["result"].get("nextCursor").is_none());
    let uri = resources[0]["uri"].as_str().unwrap();
    let read = one(
        &mut server,
        modern(2, "resources/read", json!({ "uri": uri })),
    );
    assert_eq!(read["result"]["contents"][0]["text"], "# Plan");
    assert_eq!(read["result"]["contents"][0]["uri"], uri);
    let templates = one(
        &mut server,
        modern(3, "resources/templates/list", json!({})),
    );
    assert_eq!(
        templates["result"]["resourceTemplates"][0]["uriTemplate"],
        "refmd://items/{workspace}/{item}"
    );
    let missing = one(
        &mut server,
        modern(
            4,
            "resources/read",
            json!({ "uri": "refmd://items/AAAAAAAAAAAAAAAAAAAAAA/AAAAAAAAAAAAAAAAAAAAAA" }),
        ),
    );
    assert_eq!(missing["error"]["message"], "Resource not found");
    let foreign = one(
        &mut server,
        modern(5, "resources/read", json!({ "uri": "file:///etc/passwd" })),
    );
    assert_eq!(foreign["error"]["code"], -32602);
}

#[test]
fn runs_as_a_restricted_device_within_its_certificate() {
    use refmd_protocol::account::ScopeEntry;
    use refmd_protocol::authorization::{Permission, Permissions};

    let mut full = device();
    workspace_create(&full, "Private").unwrap();
    full.sync().unwrap();
    write(&full, "Notes/Plan", "goals", false).unwrap();
    write(&full, "Private/Diary", "secret", false).unwrap();
    full.sync().unwrap();
    let notes = {
        let engine = full.lock().unwrap();
        path::resolve_workspace(&engine, &path::Segment::Title("Notes".into())).unwrap()
    };
    let scope = |permissions: &[Permission]| {
        vec![ScopeEntry {
            workspace: notes,
            resource: None,
            permissions: Permissions::of(permissions),
        }]
    };

    // Read and comment only: the server offers the reading tools.
    let mut reader = crate::testing::restricted_device(&mut full, scope(&[Permission::Comment]));
    let (description, _) = commands::device_access(&reader.lock().unwrap());
    assert_eq!(description, "restricted device: Notes (comment)");
    let access = Access::for_device(&reader.lock().unwrap(), None, false);
    assert!(access.is_restricted());
    let mut server = Server::new(&mut reader, access);
    let tools = one(&mut server, modern(1, "tools/list", json!({})));
    let comment_tools = names(&tools);
    assert!(comment_tools.contains(&"read_document".to_owned()));
    assert!(comment_tools.contains(&"post_comment".to_owned()));
    assert!(!comment_tools.contains(&"edit_document".to_owned()));
    assert!(!comment_tools.contains(&"trash_item".to_owned()));
    let workspaces = one(&mut server, call(2, "list_workspaces", json!({})));
    let listed = ok(&workspaces)["workspaces"].as_array().unwrap().clone();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["name"], "Notes");
    let read = one(
        &mut server,
        call(3, "read_document", json!({ "document": "Notes/Plan" })),
    );
    assert_eq!(read["result"]["content"][1]["text"], "goals");
    let hidden = one(
        &mut server,
        call(4, "read_document", json!({ "document": "Private/Diary" })),
    );
    assert!(failed(&hidden).contains("does not exist"));

    // Changing documents too: the editing tools, but not the trash.
    let mut editor = crate::testing::restricted_device(
        &mut full,
        scope(&[Permission::Comment, Permission::Edit]),
    );
    let access = Access::for_device(&editor.lock().unwrap(), None, false);
    let mut server = Server::new(&mut editor, access);
    let tools = names(&one(&mut server, modern(5, "tools/list", json!({}))));
    assert!(tools.contains(&"edit_document".to_owned()));
    assert!(
        !tools.contains(&"trash_item".to_owned()),
        "moving to the trash needs `delete`"
    );
    let edited = one(
        &mut server,
        call(
            6,
            "edit_document",
            json!({
        "document": "Notes/Plan", "edits": [{ "old_text": "goals", "new_text": "goals: ship" }] }),
        ),
    );
    ok(&edited);
    let created = one(
        &mut server,
        call(7, "create_document", json!({ "path": "Private/Note" })),
    );
    assert!(failed(&created).contains("does not exist"));
    drop(server);
    assert!(
        editor
            .lock()
            .unwrap()
            .scopes_with_outbox()
            .unwrap()
            .is_empty(),
        "the server accepted it"
    );
    full.sync().unwrap();
    assert_eq!(
        commands::cat(&full, "Notes/Plan").unwrap().text,
        "goals: ship"
    );

    // --read-only still applies to a device that may edit.
    let access = Access::for_device(&editor.lock().unwrap(), None, true);
    let mut server = Server::new(&mut editor, access);
    let read_only_count = tools::TOOLS
        .iter()
        .filter(|tool| tool.action == access::Action::Read)
        .count();
    assert_eq!(
        names(&one(&mut server, modern(8, "tools/list", json!({})))).len(),
        read_only_count
    );
}

/// A request of revision 2026-07-28 from a client that can ask the user.
fn eliciting(id: u64, tool: &str, arguments: Value) -> Value {
    let mut request = call(id, tool, arguments);
    request["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"] =
        json!({ "elicitation": { "form": {} } });
    request
}

/// The retry of `request` with the user's answer.
fn answered(mut request: Value, id: u64, state: &Value, action: &str, confirm: bool) -> Value {
    request["id"] = json!(id);
    request["params"]["requestState"] = state.clone();
    request["params"]["inputResponses"] =
        json!({ "confirm": { "action": action, "content": { "confirm": confirm } } });
    request
}

#[test]
fn asks_the_user_through_clients_that_can() {
    let mut local = device();
    write(&local, "Notes/Plan", "keep", false).unwrap();
    local.sync().unwrap();
    let mut server = Server::new(&mut local, Access::default());
    let arguments = json!({ "document": "Notes/Plan", "text": "replaced", "confirm": true });

    // The client is asked to obtain the user's answer; `confirm` is ignored.
    let first = eliciting(1, "replace_document", arguments.clone());
    let asked = one(&mut server, first.clone());
    let result = &asked["result"];
    assert_eq!(result["resultType"], "input_required");
    let request = &result["inputRequests"]["confirm"];
    assert_eq!(request["method"], "elicitation/create");
    assert_eq!(request["params"]["mode"], "form");
    assert!(
        request["params"]["message"]
            .as_str()
            .unwrap()
            .contains("Notes/Plan")
    );
    assert_eq!(
        request["params"]["requestedSchema"]["properties"]["confirm"]["type"],
        "boolean"
    );
    let state = result["requestState"].clone();
    assert!(state.is_string());
    assert_eq!(
        commands::cat(&*server.remote, "Notes/Plan").unwrap().text,
        "keep"
    );

    // Declining changes nothing, and uses up the state.
    let declined = one(
        &mut server,
        answered(first.clone(), 2, &state, "decline", false),
    );
    assert!(failed(&declined).contains("did not confirm"));
    let replayed = one(
        &mut server,
        answered(first.clone(), 3, &state, "accept", true),
    );
    assert_eq!(
        replayed["result"]["resultType"], "input_required",
        "states are used once"
    );

    // A state presented with other arguments, or made up, is not accepted.
    let state = replayed["result"]["requestState"].clone();
    let other = eliciting(
        4,
        "replace_document",
        json!({ "document": "Notes/Plan", "text": "other" }),
    );
    let mismatched = one(&mut server, answered(other, 4, &state, "accept", true));
    assert_eq!(mismatched["result"]["resultType"], "input_required");
    let forged = one(
        &mut server,
        answered(first.clone(), 5, &json!("forged"), "accept", true),
    );
    assert_eq!(forged["result"]["resultType"], "input_required");

    // Accepting applies the change.
    let state = forged["result"]["requestState"].clone();
    let done = one(&mut server, answered(first, 6, &state, "accept", true));
    assert_eq!(ok(&done)["changed"], true);
    assert_eq!(
        commands::cat(&*server.remote, "Notes/Plan").unwrap().text,
        "replaced"
    );

    // A call that would fail anyway fails without asking.
    let missing = one(
        &mut server,
        eliciting(7, "trash_item", json!({ "item": "Notes/None" })),
    );
    assert!(failed(&missing).contains("does not exist"));
}

#[test]
fn asks_the_user_through_earlier_revisions_with_elicitation() {
    let mut local = device();
    write(&local, "Notes/Plan", "keep", false).unwrap();
    write(&local, "Notes/Other", "keep", false).unwrap();
    local.sync().unwrap();
    let mut server = Server::new(&mut local, Access::default());
    let replies = exchange(
        &mut server,
        &[
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-06-18", "capabilities": { "elicitation": {} },
                "clientInfo": { "name": "legacy", "version": "1" } } }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
                "name": "trash_item", "arguments": { "item": "Notes/Plan" } } }),
            // A request that arrives while the server waits is answered after.
            json!({ "jsonrpc": "2.0", "id": 3, "method": "ping" }),
            json!({ "jsonrpc": "2.0", "id": "refmd-1", "result": {
                "action": "accept", "content": { "confirm": true } } }),
            json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {
                "name": "replace_document", "arguments": { "document": "Notes/Other", "text": "x" } } }),
            // A late response needs no reply.
            json!({ "jsonrpc": "2.0", "id": "refmd-9", "result": {} }),
            json!({ "jsonrpc": "2.0", "id": "refmd-2", "result": { "action": "cancel" } }),
        ],
    );
    let kinds: Vec<String> = replies
        .iter()
        .map(|reply| match reply.get("method") {
            Some(method) => method.as_str().unwrap().to_owned(),
            None => reply["id"].to_string(),
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "1",
            "elicitation/create",
            "2",
            "3",
            "elicitation/create",
            "4"
        ]
    );
    assert_eq!(replies[1]["id"], "refmd-1");
    assert!(
        replies[1]["params"]["message"]
            .as_str()
            .unwrap()
            .contains("to the trash")
    );
    assert_eq!(replies[2]["result"]["structuredContent"]["trashed"], true);
    assert!(
        replies[5]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("did not confirm")
    );
}

#[test]
fn refuses_to_expose_content_through_share_links() {
    use refmd_engine::ShareLevel;

    let mut local = device();
    write(&local, "Notes/Public/Readme", "public", true).unwrap();
    write(&local, "Notes/Private", "private", false).unwrap();
    local.sync().unwrap();
    {
        let mut engine = local.lock().unwrap();
        let notes =
            path::resolve_workspace(&engine, &path::Segment::Title("Notes".into())).unwrap();
        let public = engine
            .documents(notes)
            .unwrap()
            .into_iter()
            .find(|item| item.title == "Public")
            .unwrap()
            .resource;
        engine
            .create_share_link(notes, public, ShareLevel::View, None, commands::now())
            .unwrap();
    }
    local.sync().unwrap();

    let mut server = Server::new(&mut local, Access::default());
    let listed = one(
        &mut server,
        call(1, "list_documents", json!({ "workspace": "Notes" })),
    );
    let shared: Vec<(String, Value)> = ok(&listed)["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["path"].as_str().unwrap().to_owned(),
                item["share_link"].clone(),
            )
        })
        .collect();
    assert_eq!(
        shared,
        [
            ("Notes/Public".to_owned(), json!("view")),
            ("Notes/Public/Readme".to_owned(), json!("view")),
            ("Notes/Private".to_owned(), Value::Null),
        ]
    );

    let refusals = [
        call(
            2,
            "create_document",
            json!({ "path": "Notes/Public/Leak", "text": "private" }),
        ),
        call(
            3,
            "create_document",
            json!({ "path": "Notes/Public/New/Leak", "create_folders": true }),
        ),
        call(
            4,
            "move_item",
            json!({ "item": "Notes/Private", "destination": "Notes/Public" }),
        ),
        call(
            5,
            "edit_document",
            json!({ "document": "Notes/Public/Readme",
            "edits": [{ "old_text": "public", "new_text": "private" }] }),
        ),
        call(
            6,
            "replace_document",
            json!({ "document": "Notes/Public/Readme", "text": "x", "confirm": true }),
        ),
        call(
            7,
            "rename_item",
            json!({ "item": "Notes/Public/Readme", "title": "private" }),
        ),
        call(8, "create_folder", json!({ "path": "Notes/Public/Sub" })),
    ];
    for request in refusals {
        let reply = one(&mut server, request);
        assert!(failed(&reply).contains("shared by a link"), "{reply}");
    }
    assert_eq!(
        commands::cat(&*server.remote, "Notes/Public/Readme")
            .unwrap()
            .text,
        "public"
    );
    assert!(commands::cat(&*server.remote, "Notes/Public/Leak").is_err());
    assert!(
        commands::cat(&*server.remote, "Notes/Public/New").is_err(),
        "no folder was created"
    );

    // Elsewhere, changes need no permission; with --allow-shared, shared
    // places take changes too, and results say they are shared.
    ok(&one(
        &mut server,
        call(9, "create_document", json!({ "path": "Notes/Elsewhere" })),
    ));
    drop(server);
    let mut server = Server::new(&mut local, Access::default().allowing_shared(true));
    let created = one(
        &mut server,
        call(
            10,
            "create_document",
            json!({ "path": "Notes/Public/Agreed" }),
        ),
    );
    assert_eq!(ok(&created)["share_link"], "view");
}

fn setup_plan_workspace(local: &mut Local) -> (String, String) {
    let mut server = Server::new(local, Access::default());
    let created_base = one(
        &mut server,
        call(
            1,
            "create_document",
            json!({
                "path": "Notes/Tracker",
                "type": "org.refmd.bases/base",
                "text": "{\"version\":1}"
            }),
        ),
    );
    assert_eq!(ok(&created_base)["kind"], "org.refmd.bases/base");

    let created_plan = one(
        &mut server,
        call(
            2,
            "create_document",
            json!({ "path": "Notes/Plan", "text": "v1 body" }),
        ),
    );
    let plan_uri = ok(&created_plan)["uri"].as_str().unwrap().to_owned();
    let tracker_uri = ok(&created_base)["uri"].as_str().unwrap().to_owned();
    (plan_uri, tracker_uri)
}

#[test]
fn mcp_resource_subscriptions_emit_update_notifications() {
    let mut local = device();
    let (plan_uri, _) = setup_plan_workspace(&mut local);
    let mut server = Server::new(&mut local, Access::default());

    let sub = one(
        &mut server,
        modern(3, "resources/subscribe", json!({ "uri": plan_uri })),
    );
    assert!(sub.get("error").is_none(), "{sub}");

    let edit_msgs = exchange(
        &mut server,
        &[call(
            4,
            "edit_document",
            json!({
                "document": "Notes/Plan",
                "edits": [{ "old_text": "v1 body", "new_text": "v2 body" }]
            }),
        )],
    );
    assert!(
        edit_msgs
            .iter()
            .any(|m| m.get("method").and_then(Value::as_str)
                == Some("notifications/resources/updated")),
        "expected resource update notification: {edit_msgs:?}"
    );
    let unsub = one(
        &mut server,
        modern(5, "resources/unsubscribe", json!({ "uri": plan_uri })),
    );
    assert!(unsub.get("error").is_none(), "{unsub}");

    let post_unsub_msgs = exchange(
        &mut server,
        &[call(
            6,
            "edit_document",
            json!({
                "document": "Notes/Plan",
                "edits": [{ "old_text": "v2 body", "new_text": "v3 body" }]
            }),
        )],
    );
    assert!(
        !post_unsub_msgs
            .iter()
            .any(|m| m.get("method").and_then(Value::as_str)
                == Some("notifications/resources/updated")),
        "expected no resource update notification after unsubscribe: {post_unsub_msgs:?}"
    );
}

#[test]
fn mcp_tags_and_workspace_tag_listing() {
    let mut local = device();
    let _ = setup_plan_workspace(&mut local);
    let mut server = Server::new(&mut local, Access::default());

    let set_tags = one(
        &mut server,
        call(
            6,
            "set_tags",
            json!({ "document": "Notes/Plan", "tags": ["#roadmap", "q4"] }),
        ),
    );
    assert_eq!(ok(&set_tags)["tags"], json!(["q4", "roadmap"]));
    let ws_tags = one(
        &mut server,
        call(7, "list_workspace_tags", json!({ "workspace": "Notes" })),
    );
    assert_eq!(ok(&ws_tags)["tags"].as_array().unwrap().len(), 2);
}

#[test]
fn mcp_comments_and_thread_resolution() {
    let mut local = device();
    let _ = setup_plan_workspace(&mut local);
    let mut server = Server::new(&mut local, Access::default());

    let posted = one(
        &mut server,
        call(
            8,
            "post_comment",
            json!({ "document": "Notes/Plan", "text": "Looks good" }),
        ),
    );
    let thread_id = ok(&posted)["thread_id"].as_str().unwrap().to_owned();
    let resolved = one(
        &mut server,
        call(
            9,
            "resolve_comment_thread",
            json!({ "document": "Notes/Plan", "thread": thread_id, "resolved": true }),
        ),
    );
    assert_eq!(ok(&resolved)["resolved"], true);
}

#[test]
fn mcp_attachments_add_get_and_delete() {
    let mut local = device();
    let _ = setup_plan_workspace(&mut local);
    let mut server = Server::new(&mut local, Access::default());

    let added = one(
        &mut server,
        call(
            10,
            "add_attachment",
            json!({
                "document": "Notes/Plan",
                "name": "note.txt",
                "content_base64": "aGVsbG8="
            }),
        ),
    );
    let att_path = ok(&added)["attachment_path"].as_str().unwrap().to_owned();
    let got = one(
        &mut server,
        call(
            11,
            "get_attachment",
            json!({ "document": "Notes/Plan", "attachment": att_path }),
        ),
    );
    assert_eq!(ok(&got)["content_base64"], "aGVsbG8=");
    let del = one(
        &mut server,
        call(
            12,
            "delete_attachment",
            json!({ "document": "Notes/Plan", "attachment": att_path, "confirm": true }),
        ),
    );
    assert_eq!(ok(&del)["deleted"], true);
}

#[test]
fn mcp_history_versions_and_snapshots() {
    let mut local = device();
    let _ = setup_plan_workspace(&mut local);
    let mut server = Server::new(&mut local, Access::default());

    let versions = one(
        &mut server,
        call(13, "list_versions", json!({ "document": "Notes/Plan" })),
    );
    let v_list = ok(&versions)["versions"].as_array().unwrap();
    assert!(!v_list.is_empty());
    let oldest = v_list.last().unwrap()["version"]
        .as_str()
        .unwrap()
        .to_owned();
    let snap = one(
        &mut server,
        call(
            14,
            "get_version_text",
            json!({ "document": "Notes/Plan", "version": oldest }),
        ),
    );
    assert!(ok(&snap)["text"].as_str().is_some());
}

#[test]
fn mcp_workspace_graph_and_trash_restore() {
    let mut local = device();
    let _ = setup_plan_workspace(&mut local);
    let mut server = Server::new(&mut local, Access::default());

    let graph = one(
        &mut server,
        call(15, "get_workspace_graph", json!({ "workspace": "Notes" })),
    );
    assert_eq!(ok(&graph)["nodes"].as_array().unwrap().len(), 2);

    let _ = one(
        &mut server,
        call(
            16,
            "trash_item",
            json!({ "item": "Notes/Tracker", "confirm": true }),
        ),
    );
    let trash = one(
        &mut server,
        call(17, "list_trash", json!({ "workspace": "Notes" })),
    );
    let trashed_uri = ok(&trash)["items"][0]["uri"].as_str().unwrap().to_owned();
    let restored = one(
        &mut server,
        call(18, "restore_from_trash", json!({ "item": trashed_uri })),
    );
    assert_eq!(ok(&restored)["restored"], true);
}

#[test]
fn mcp_prompts_list_and_get() {
    let mut local = device();
    let _ = setup_plan_workspace(&mut local);
    let mut server = Server::new(&mut local, Access::default());
    let _ = one(
        &mut server,
        call(
            4,
            "edit_document",
            json!({
                "document": "Notes/Plan",
                "edits": [{ "old_text": "v1 body", "new_text": "v2 body" }]
            }),
        ),
    );

    let prompts = one(&mut server, modern(19, "prompts/list", json!({})));
    assert_eq!(prompts["result"]["prompts"].as_array().unwrap().len(), 3);
    let prompt = one(
        &mut server,
        modern(
            20,
            "prompts/get",
            json!({
                "name": "summarize-document",
                "arguments": { "document": "Notes/Plan" }
            }),
        ),
    );
    assert!(
        prompt["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("v2 body")
    );
}

#[test]
fn mcp_mutating_tools_return_is_error_when_remote_sync_fails() {
    struct FailingRemote {
        inner: Local,
        kind: crate::error::ErrorKind,
        message: &'static str,
    }

    impl Remote for FailingRemote {
        fn engine(&self) -> &std::sync::Arc<std::sync::Mutex<refmd_engine::Engine>> {
            self.inner.engine()
        }

        fn sync(&mut self) -> Result<Vec<String>, crate::error::CliError> {
            Err(crate::error::CliError::new(self.kind, self.message))
        }
    }

    for (kind, message) in [
        (
            crate::error::ErrorKind::Failure,
            "the server refused a change: permission denied",
        ),
        (
            crate::error::ErrorKind::SignedOut,
            "the sign-in has expired; run `refmd login`",
        ),
        (
            crate::error::ErrorKind::Offline,
            "the server could not be reached",
        ),
    ] {
        let mut local = device();
        let _ = setup_plan_workspace(&mut local);
        let mut remote = FailingRemote {
            inner: local,
            kind,
            message,
        };
        let mut server = Server::new(&mut remote, Access::default());

        let reply = one(
            &mut server,
            call(
                100,
                "edit_document",
                json!({
                    "document": "Notes/Plan",
                    "edits": [{ "old_text": "v1 body", "new_text": "v2 body" }]
                }),
            ),
        );
        assert_eq!(
            reply["result"]["isError"], true,
            "sync error ({kind:?}) must return isError: true, got: {reply}"
        );
        let text = reply["result"]["content"][0]["text"].as_str().unwrap_or("");
        assert!(
            text.contains(message),
            "expected error message `{message}` in `{text}`"
        );
    }
}
