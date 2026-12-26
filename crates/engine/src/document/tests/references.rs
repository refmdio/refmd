//! Tests of tags and links between documents.

use crate::Engine;
use crate::document::KIND_MARKDOWN;
use crate::testing::{LocalServer, person};
use crate::transfer::item_link;

fn titles(hits: Vec<crate::queries::SearchHit>) -> Vec<String> {
    hits.into_iter().map(|hit| hit.title).collect()
}

#[test]
fn tags_are_searched_and_counted() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    let notes = alice
        .create_document(workspace, "Notes", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_tags(workspace, plan, &["#q3".into(), "roadmap".into()], 4)
        .unwrap();
    alice
        .set_document_tags(workspace, notes, &["roadmap".into(), "1".into()], 4)
        .unwrap();
    assert_eq!(
        alice.document_tags(workspace, plan).unwrap(),
        ["q3", "roadmap"]
    );
    assert_eq!(alice.document_tags(workspace, notes).unwrap(), ["roadmap"]);

    // `#tag` finds tags exactly, even short ones; other searches cover tags
    // with the text.
    assert_eq!(titles(alice.search("#Q3").unwrap()), ["Plan"]);
    assert_eq!(titles(alice.search("#roadmap").unwrap()), ["Notes", "Plan"]);
    assert_eq!(titles(alice.search("roadm").unwrap()).len(), 2);
    assert_eq!(
        alice.workspace_tags(workspace).unwrap(),
        [("q3".to_owned(), 1), ("roadmap".to_owned(), 2)]
    );

    alice
        .set_document_tags(workspace, plan, &["roadmap".into()], 5)
        .unwrap();
    assert!(alice.search("#q3").unwrap().is_empty());
    alice.trash_document(workspace, notes, 6).unwrap();
    assert_eq!(titles(alice.search("#roadmap").unwrap()), ["Plan"]);
}

#[test]
fn documents_list_the_documents_that_link_to_them() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    let notes = alice
        .create_document(workspace, "Notes", KIND_MARKDOWN, None, 3)
        .unwrap();
    let ideas = alice
        .create_document(workspace, "Ideas", KIND_MARKDOWN, None, 3)
        .unwrap();
    let link = item_link(workspace, plan);
    alice
        .set_document_text(
            workspace,
            notes,
            &format!("See [the plan]({link}#Goals) and [it again]({link})."),
            4,
        )
        .unwrap();
    alice
        .set_document_text(workspace, ideas, &format!("`[code]({link})` only"), 4)
        .unwrap();
    let linking = |engine: &Engine| -> Vec<String> {
        engine
            .backlinks(workspace, plan)
            .unwrap()
            .into_iter()
            .map(|document| document.title)
            .collect()
    };
    assert_eq!(linking(&alice), ["Notes"]);

    // Links in code do not count; edits and the trash change the list.
    alice
        .set_document_text(workspace, ideas, &format!("[plan]({link})"), 5)
        .unwrap();
    assert_eq!(linking(&alice), ["Ideas", "Notes"]);
    alice
        .set_document_text(workspace, notes, "No link now.", 6)
        .unwrap();
    alice.trash_document(workspace, ideas, 7).unwrap();
    assert!(linking(&alice).is_empty());
}

#[test]
fn tags_added_on_two_devices_at_once_are_both_kept() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let (mut bob, b) = person(&mut server);
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    for record in &server.account_records(b) {
        alice.add_account_record(b, record).unwrap();
    }
    let editor = alice
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    let bob_log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &bob_log, editor, 3).unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 4)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();

    // Neither has tagged the document before.
    alice
        .set_document_tags(workspace, plan, &["alpha".into()], 5)
        .unwrap();
    bob.set_document_tags(workspace, plan, &["beta".into()], 5)
        .unwrap();
    for _ in 0..2 {
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
    }
    assert_eq!(
        alice.document_tags(workspace, plan).unwrap(),
        ["alpha", "beta"]
    );
    assert_eq!(
        bob.document_tags(workspace, plan).unwrap(),
        ["alpha", "beta"]
    );
}

#[test]
fn inline_and_frontmatter_tags_are_indexed_and_nested_tags_match_parents() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let doc = alice
        .create_document(workspace, "Notes", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(
            workspace,
            doc,
            "---\ntags: [planning]\n---\nBody with #work/q4, タグ：#Tutorial, #RefMD/Docs and　#メモ and `#ignored` and #123.\n",
            4,
        )
        .unwrap();

    assert_eq!(titles(alice.search("#planning").unwrap()), ["Notes"]);
    assert_eq!(titles(alice.search("#PLANNING").unwrap()), ["Notes"]);
    assert_eq!(titles(alice.search("#work/q4").unwrap()), ["Notes"]);
    assert_eq!(titles(alice.search("#Work").unwrap()), ["Notes"]);
    assert_eq!(titles(alice.search("#Tutorial").unwrap()), ["Notes"]);
    assert_eq!(titles(alice.search("#tutorial").unwrap()), ["Notes"]);
    assert_eq!(titles(alice.search("#RefMD/Docs").unwrap()), ["Notes"]);
    assert_eq!(titles(alice.search("#RefMD").unwrap()), ["Notes"]);
    assert_eq!(titles(alice.search("#refmd").unwrap()), ["Notes"]);
    assert_eq!(titles(alice.search("#メモ").unwrap()), ["Notes"]);
    assert!(alice.search("#ignored").unwrap().is_empty());
    assert!(alice.search("#123").unwrap().is_empty());

    let ws_tags = alice.workspace_tags(workspace).unwrap();
    assert!(ws_tags.iter().any(|(t, c)| t == "work/q4" && *c == 1));
    assert!(ws_tags.iter().any(|(t, c)| t == "tutorial" && *c == 1));
    assert!(ws_tags.iter().any(|(t, c)| t == "refmd/docs" && *c == 1));
    assert!(ws_tags.iter().any(|(t, c)| t == "planning" && *c == 1));
    assert!(ws_tags.iter().any(|(t, c)| t == "メモ" && *c == 1));
}

#[test]
fn structured_search_filters_snippets_and_short_queries() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();

    let projects = alice
        .create_document(workspace, "Projects", crate::document::KIND_FOLDER, None, 3)
        .unwrap();
    let doc_a = alice
        .create_document(workspace, "Alpha Spec", KIND_MARKDOWN, Some(projects), 4)
        .unwrap();
    alice
        .set_document_text(
            workspace,
            doc_a,
            "---\nstatus: active\ndate: 2026-04-10\n---\nIntro line\nWe ship exact phrase match and Go code.\nTicket REF-4209 tracked.\n",
            5,
        )
        .unwrap();

    let doc_b = alice
        .create_document(workspace, "2025-11-01 Archive", KIND_MARKDOWN, None, 6)
        .unwrap();
    alice
        .set_document_text(
            workspace,
            doc_b,
            "---\nstatus: archived\n---\nOld notes without match.\n",
            7,
        )
        .unwrap();

    // Folder filter + phrase + snippet + 1-based line number.
    let hits = alice.search("folder:Projects \"exact phrase\"").unwrap();
    assert_eq!(titles(hits.clone()), ["Alpha Spec"]);
    assert_eq!(hits[0].line, Some(6));
    assert!(
        hits[0]
            .snippet
            .as_deref()
            .unwrap_or("")
            .contains("exact phrase")
    );

    // Property filter & date filters.
    assert_eq!(
        titles(alice.search("prop:status:active").unwrap()),
        ["Alpha Spec"]
    );
    assert_eq!(
        titles(alice.search("prop:status:archived").unwrap()),
        ["2025-11-01 Archive"]
    );
    assert_eq!(
        titles(alice.search("after:2026-01-01").unwrap()),
        ["Alpha Spec"]
    );
    assert_eq!(
        titles(alice.search("before:2025-12-31").unwrap()),
        ["2025-11-01 Archive"]
    );

    // Regex search.
    let regex_hits = alice.search("/REF-[0-9]{4}/").unwrap();
    assert_eq!(titles(regex_hits.clone()), ["Alpha Spec"]);
    assert_eq!(regex_hits[0].line, Some(7));

    // Type filter.
    assert_eq!(
        titles(alice.search("type:markdown status").unwrap()).len(),
        2
    );

    // Short (<3 char) body query works via bounded LIKE scan.
    let short_hits = alice.search("Go").unwrap();
    assert_eq!(titles(short_hits), ["Alpha Spec"]);

    // Multi-byte UTF-8 date filters and invalid regex never panic and yield empty results.
    assert!(alice.search("before:2026年1月1日").unwrap().is_empty());
    assert!(alice.search("after:2026年1月1日").unwrap().is_empty());
    assert!(alice.search("/[invalid/").unwrap().is_empty());
}

#[test]
fn workspace_graph_collects_nodes_edges_and_tags() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();

    let a = alice
        .create_document(workspace, "A", KIND_MARKDOWN, None, 3)
        .unwrap();
    let b = alice
        .create_document(workspace, "B", KIND_MARKDOWN, None, 3)
        .unwrap();
    let link_b = item_link(workspace, b);
    alice
        .set_document_text(workspace, a, &format!("Links to [B]({link_b}) #shared"), 4)
        .unwrap();
    alice
        .set_document_text(workspace, b, "Also #shared", 4)
        .unwrap();

    let graph = alice.workspace_graph(workspace).unwrap();
    assert_eq!(graph.nodes.len(), 2);
    assert!(graph.edges.contains(&(a, b)));
    let node_a = graph.nodes.iter().find(|n| n.resource == a).unwrap();
    assert_eq!(node_a.tags, ["shared"]);
}

mod fuzz {
    use proptest::prelude::*;
    use refmd_protocol::wire::Id;

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

        /// Fuzzes `references::linked_documents` against multiline Unicode and
        /// malformed `refmd://items/...` link strings.
        #[test]
        fn fuzz_references_linked_documents(
            workspace_bytes in prop::array::uniform16(any::<u8>()),
            text in "(?s).{0,256}",
            seg_a in "[A-Za-z0-9_=-]{0,40}",
            seg_b in "[A-Za-z0-9_=-]{0,40}",
        ) {
            let workspace = Id(workspace_bytes);
            let _ = crate::references::linked_documents(workspace, &text);

            let ws_enc = crate::encode_id(&workspace);
            let synthetic = format!(
                "[a](refmd://items/{ws_enc}/{seg_a})\n[b](refmd://items/{seg_a}/{seg_b})\n{text}"
            );
            let _ = crate::references::linked_documents(workspace, &synthetic);
        }
    }
}
