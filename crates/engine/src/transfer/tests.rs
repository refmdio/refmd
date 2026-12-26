//! Tests of importing and exporting trees of Markdown files.

use super::{MemoryTree, TreeFile, item_link};
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;
use crate::{Engine, Id};

fn engine_with_workspace() -> (Engine, Id) {
    let mut server = LocalServer::default();
    let mut engine =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    engine.create_account(1).unwrap();
    server.sync(&mut engine).unwrap();
    let workspace = engine.create_workspace("Notes", 2).unwrap();
    server.sync(&mut engine).unwrap();
    (engine, workspace)
}

fn file(path: &str, text: &[u8]) -> TreeFile {
    TreeFile {
        path: path.split('/').map(str::to_owned).collect(),
        bytes: text.to_vec(),
    }
}

fn find(engine: &Engine, workspace: Id, title: &str) -> Id {
    engine
        .documents(workspace)
        .unwrap()
        .into_iter()
        .find(|item| item.title == title)
        .unwrap()
        .resource
}

const PNG: &[u8] = b"\x89PNG diagram";

fn notes() -> MemoryTree {
    MemoryTree {
        files: vec![
            file(
                "Notes/Plan.md",
                b"---\ntitle: Plan\ntags: [work, q3]\n---\n# Plan #idea\n\
                  See [[Ideas|the ideas]], [[Ideas#Later]], and [the readme](../Readme.md).\n\
                  ![[diagram.png|300]]\n```\n[[Ideas]] stays\n```\n[[Nowhere]] and [site](https://example.com)\n",
            ),
            file("Notes/Ideas.md", b"Ideas\n"),
            file("Notes/diagram.png", PNG),
            file("Readme.md", b"Start at [the plan](Notes/Plan.md).\n"),
            file("unused.pdf", b"%PDF"),
            file(".settings/app.json", b"{}"),
        ],
    }
}

#[test]
fn imports_a_folder_of_notes_with_links_embeds_and_tags() {
    let (mut engine, workspace) = engine_with_workspace();
    let summary = engine
        .import_tree(workspace, None, &mut notes(), false, 3)
        .unwrap();
    assert_eq!(summary.documents, ["Ideas", "Plan", "Readme"]);
    assert_eq!(summary.folders, 1);
    assert_eq!(summary.attachments, 1);
    assert_eq!(
        summary.skipped,
        [("unused.pdf".to_owned(), "not a Markdown file".to_owned())]
    );

    let (plan, ideas, readme) = (
        find(&engine, workspace, "Plan"),
        find(&engine, workspace, "Ideas"),
        find(&engine, workspace, "Readme"),
    );
    let text = engine.document_text(workspace, plan).unwrap();
    let ideas_url = item_link(workspace, ideas);
    assert!(
        text.starts_with("---\ntitle: Plan\n---\n# Plan #idea\n"),
        "{text}"
    );
    assert!(
        text.contains(&format!("[the ideas]({ideas_url})")),
        "{text}"
    );
    assert!(
        text.contains(&format!("[Ideas#Later]({ideas_url}#Later)")),
        "{text}"
    );
    assert!(
        text.contains(&format!("[the readme]({})", item_link(workspace, readme))),
        "{text}"
    );
    assert!(
        text.contains("```\n[[Ideas]] stays\n```"),
        "code is kept: {text}"
    );
    assert!(text.contains("[[Nowhere]] and [site](https://example.com)"));
    let embed = text
        .split("![diagram.png](")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .unwrap();
    assert_eq!(embed, "./attachments/diagram.png");
    let attachments = engine.document_attachments(workspace, plan).unwrap();
    let attachment = *attachments.get("attachments/diagram.png").unwrap();
    assert_eq!(
        engine
            .attachment_data(workspace, attachment)
            .unwrap()
            .unwrap()
            .as_slice(),
        PNG
    );
    assert_eq!(
        engine.document_tags(workspace, plan).unwrap(),
        ["idea", "q3", "work"]
    );

    // Importing again leaves existing documents unless asked to replace
    // them.
    let again = engine
        .import_tree(workspace, None, &mut notes(), false, 4)
        .unwrap();
    assert!(again.documents.is_empty());
    let replaced = engine
        .import_tree(workspace, None, &mut notes(), true, 5)
        .unwrap();
    assert_eq!(replaced.documents.len(), 3);
    assert_eq!(engine.documents(workspace).unwrap().len(), 4);
}

#[test]
fn exports_links_as_relative_paths_and_attachments_as_files() {
    let (mut engine, workspace) = engine_with_workspace();
    engine
        .import_tree(workspace, None, &mut notes(), false, 3)
        .unwrap();
    let export = engine.export_tree(workspace, None).unwrap();
    let paths: Vec<String> = export
        .files
        .iter()
        .map(|file| file.path.join("/"))
        .collect();
    assert_eq!(
        paths,
        [
            "Notes/Ideas.md",
            "Notes/Plan.md",
            "Readme.md",
            "Notes/attachments/diagram.png"
        ]
    );
    assert_eq!(export.files[3].bytes, PNG);
    let plan = String::from_utf8(export.files[1].bytes.clone()).unwrap();
    assert!(plan.contains("[the ideas](Ideas.md)"), "{plan}");
    assert!(plan.contains("[Ideas#Later](Ideas.md#Later)"), "{plan}");
    assert!(plan.contains("[the readme](../Readme.md)"), "{plan}");
    assert!(
        plan.contains("![diagram.png](./attachments/diagram.png)"),
        "{plan}"
    );
    let readme = String::from_utf8(export.files[2].bytes.clone()).unwrap();
    assert_eq!(readme, "Start at [the plan](Notes/Plan.md).\n");

    // A single document: links to documents outside the export keep their
    // text, and attachment paths stay `./attachments/...` beside the file.
    let plan_id = find(&engine, workspace, "Plan");
    let single = engine.export_tree(workspace, Some(plan_id)).unwrap();
    let text = String::from_utf8(single.files[0].bytes.clone()).unwrap();
    assert_eq!(single.files[0].path, ["Plan.md"]);
    assert_eq!(single.files[1].path, ["attachments", "diagram.png"]);
    assert!(
        text.contains("See the ideas, Ideas#Later, and the readme."),
        "{text}"
    );
    assert!(
        text.contains("![diagram.png](./attachments/diagram.png)"),
        "{text}"
    );

    // What was exported imports again with its links.
    let (mut other, second) = engine_with_workspace();
    let summary = other
        .import_tree(
            second,
            None,
            &mut MemoryTree {
                files: export.files.clone(),
            },
            false,
            6,
        )
        .unwrap();
    assert_eq!(summary.attachments, 1);
    let ideas = find(&other, second, "Ideas");
    let plan = other
        .document_text(second, find(&other, second, "Plan"))
        .unwrap();
    assert!(
        plan.contains(&format!("[the ideas]({})", item_link(second, ideas))),
        "{plan}"
    );
}

#[test]
fn makes_portable_file_names() {
    use super::{file_name, is_hidden, is_markdown, unique, unique_file};
    use std::collections::BTreeSet;
    assert_eq!(file_name("Plan: Q3/Q4?"), "Plan_ Q3_Q4_");
    assert_eq!(file_name("notes. "), "notes");
    assert_eq!(file_name("  "), "Untitled");
    assert_eq!(file_name("con"), "con_");
    assert_eq!(file_name("Aux.notes"), "Aux_.notes");
    assert_eq!(file_name("Console"), "Console");
    assert_eq!(file_name("会議メモ"), "会議メモ");
    let mut used = BTreeSet::new();
    assert_eq!(unique("Plan".into(), &mut used), "Plan");
    assert_eq!(unique("plan".into(), &mut used), "plan (2)");
    assert_eq!(unique_file("Plan".into(), "md", &mut used), "Plan.md");
    assert_eq!(unique_file("plan".into(), "md", &mut used), "plan (2).md");
    assert!(is_markdown("Plan.MD") && is_markdown("x.markdown") && !is_markdown("a.png"));
    assert!(is_hidden(".settings") && !is_hidden("notes"));
}

#[test]
fn preserves_note_embeds_dotted_titles_aliases_self_headings_and_reports_unresolved() {
    let (mut engine, workspace) = engine_with_workspace();
    // Pre-existing note in the workspace for incremental import linking.
    let existing_id = engine
        .create_document(
            workspace,
            "Existing",
            crate::document::KIND_MARKDOWN,
            None,
            2,
        )
        .unwrap();

    let mut tree = MemoryTree {
        files: vec![
            file(
                "v2.0 Spec.md",
                b"---\naliases:\n  - SpecV2\n  - \"Second Alias\"\n---\n# Overview\nSee [[#Overview]] and ![[#Overview|Embed Self]].\n",
            ),
            file(
                "Index.md",
                b"Link [[v2.0 Spec]], embed ![[v2.0 Spec#Overview]], alias [[SpecV2]], \
                  incremental [[Existing]], broken [[Missing Note]].\n",
            ),
        ],
    };

    let summary = engine
        .import_tree(workspace, None, &mut tree, false, 3)
        .unwrap();
    assert_eq!(summary.documents, ["Index", "v2.0 Spec"]);
    assert_eq!(
        summary.unresolved_links,
        [("Index.md".to_owned(), "Missing Note".to_owned())]
    );

    let spec = find(&engine, workspace, "v2.0 Spec");
    let index_doc = find(&engine, workspace, "Index");
    let spec_url = item_link(workspace, spec);
    let existing_url = item_link(workspace, existing_id);

    let spec_text = engine.document_text(workspace, spec).unwrap();
    assert!(
        spec_text.contains(&format!("[Overview]({spec_url}#Overview)")),
        "{spec_text}"
    );
    assert!(
        spec_text.contains(&format!("![Embed Self]({spec_url}#Overview)")),
        "{spec_text}"
    );
    assert!(
        spec_text.contains("aliases:"),
        "front matter kept: {spec_text}"
    );

    let index_text = engine.document_text(workspace, index_doc).unwrap();
    assert!(
        index_text.contains(&format!("[v2.0 Spec]({spec_url})")),
        "{index_text}"
    );
    assert!(
        index_text.contains(&format!("![v2.0 Spec#Overview]({spec_url}#Overview)")),
        "{index_text}"
    );
    assert!(
        index_text.contains(&format!("[SpecV2]({spec_url})")),
        "{index_text}"
    );
    assert!(
        index_text.contains(&format!("[Existing]({existing_url})")),
        "{index_text}"
    );
    assert!(index_text.contains("[[Missing Note]]"), "{index_text}");
}

#[test]
fn imports_zip_archive_with_links_and_blocks_zip_slip() {
    use super::zip::{ZipSource, build_test_zip};

    let archive = build_test_zip(&[
        (
            "Vault/Home.md",
            b"Go to [[Sub/Note]] and ![[pic.png]].\n",
            true,
        ),
        ("Vault/Sub/Note.md", b"Back to [Home](../Home.md).\n", false),
        ("Vault/pic.png", PNG, true),
        (".hidden/app.json", b"{}", false),
        ("__MACOSX/Vault/._Home.md", b"junk", false),
        ("../evil.md", b"escape", false),
    ]);

    let (mut engine, workspace) = engine_with_workspace();
    let mut source = ZipSource::from_bytes(archive).unwrap();
    let summary = engine
        .import_tree(workspace, None, &mut source, false, 3)
        .unwrap();

    assert_eq!(summary.documents, ["Home", "Note"]);
    assert_eq!(summary.folders, 2); // Vault, Sub
    assert_eq!(summary.attachments, 1);
    assert!(summary.unresolved_links.is_empty());
    assert!(
        summary
            .skipped
            .iter()
            .any(|(path, reason)| path == "../evil.md" && reason.contains("unsafe")),
        "{:?}",
        summary.skipped
    );

    let home = find(&engine, workspace, "Home");
    let note = find(&engine, workspace, "Note");
    let home_text = engine.document_text(workspace, home).unwrap();
    assert!(
        home_text.contains(&format!("[Sub/Note]({})", item_link(workspace, note))),
        "{home_text}"
    );
    assert!(
        home_text.contains("![pic.png](./attachments/pic.png)"),
        "{home_text}"
    );
    let note_text = engine.document_text(workspace, note).unwrap();
    assert!(
        note_text.contains(&format!("[Home]({})", item_link(workspace, home))),
        "{note_text}"
    );
}

#[test]
fn full_backup_round_trips_plugin_docs_tags_comments_and_plugin_data() {
    let (mut engine, workspace) = engine_with_workspace();
    let note = engine
        .create_document(workspace, "Spec", crate::document::KIND_MARKDOWN, None, 3)
        .unwrap();
    engine
        .set_document_text(workspace, note, "Hello world\n", 4)
        .unwrap();
    engine
        .set_document_tags(workspace, note, &["alpha".into(), "beta".into()], 5)
        .unwrap();
    let thread = engine
        .post_comment(workspace, note, None, Some(0..5), "Check greeting", 6)
        .unwrap();
    engine
        .post_comment(workspace, note, Some(thread), None, "Looks good", 7)
        .unwrap();
    engine
        .resolve_thread(workspace, note, thread, true, 8)
        .unwrap();
    engine
        .set_plugin_data(
            workspace,
            crate::plugins::DataPlace::Document(note),
            "org.example.meta",
            Some(r#"{"pinned":true}"#),
            9,
        )
        .unwrap();

    let board = engine
        .create_document(workspace, "Roadmap", "org.refmd.canvas.board", None, 10)
        .unwrap();
    engine
        .set_plugin_data(
            workspace,
            crate::plugins::DataPlace::Document(board),
            "org.refmd.canvas",
            Some(r#"{"nodes":[{"id":"n1"}]}"#),
            11,
        )
        .unwrap();

    let backup = engine.export_backup(workspace, None).unwrap();
    assert!(backup.skipped.is_empty(), "skipped: {:?}", backup.skipped);
    assert!(
        backup
            .files
            .iter()
            .any(|f| f.path == vec!["refmd-backup.json"])
    );
    assert!(
        backup
            .files
            .iter()
            .any(|f| f.path == vec!["Roadmap.board.json"])
    );

    let (mut restored, ws2) = engine_with_workspace();
    let summary = restored
        .import_tree(
            ws2,
            None,
            &mut MemoryTree {
                files: backup.files,
            },
            false,
            20,
        )
        .unwrap();
    assert!(summary.skipped.is_empty(), "skipped: {:?}", summary.skipped);

    let restored_spec = find(&restored, ws2, "Spec");
    assert_eq!(
        restored.document_tags(ws2, restored_spec).unwrap(),
        vec!["alpha", "beta"]
    );
    let threads = restored.comments(ws2, restored_spec).unwrap();
    assert_eq!(threads.len(), 1);
    assert!(threads[0].resolved);
    assert_eq!(threads[0].comments.len(), 2);
    assert_eq!(threads[0].comments[0].text, "Check greeting");
    assert_eq!(threads[0].comments[1].text, "Looks good");
    assert_eq!(
        restored
            .plugin_data(
                ws2,
                crate::plugins::DataPlace::Document(restored_spec),
                "org.example.meta"
            )
            .unwrap()
            .as_deref(),
        Some(r#"{"pinned":true}"#)
    );

    let restored_board = find(&restored, ws2, "Roadmap");
    let board_summary = restored
        .documents(ws2)
        .unwrap()
        .into_iter()
        .find(|d| d.resource == restored_board)
        .unwrap();
    assert_eq!(board_summary.kind, "org.refmd.canvas.board");
    assert_eq!(
        restored
            .plugin_data(
                ws2,
                crate::plugins::DataPlace::Document(restored_board),
                "org.refmd.canvas"
            )
            .unwrap()
            .as_deref(),
        Some(r#"{"nodes":[{"id":"n1"}]}"#)
    );
}

mod fuzz {
    use proptest::prelude::*;

    use crate::testing::mutate_blob;
    use crate::transfer::TreeSource as _;
    use crate::transfer::markdown::{
        Link, front_matter_aliases, inline_tags, normalize_tag, percent_decode,
        percent_encode_path, rewrite_links, split_front_matter, take_front_matter_tags,
    };
    use crate::transfer::zip::{ZipSource, build_test_zip};

    fn zip_prefixed_bytes() -> impl Strategy<Value = Vec<u8>> {
        prop_oneof![
            prop::collection::vec(any::<u8>(), 0..512),
            (
                prop::sample::select(vec![
                    b"PK\x03\x04".to_vec(),
                    b"PK\x01\x02".to_vec(),
                    b"PK\x05\x06\x00\x00\x00\x00\x01\x00\x01\x00".to_vec(),
                ]),
                prop::collection::vec(any::<u8>(), 0..512),
            )
                .prop_map(|(mut prefix, rest)| {
                    prefix.extend_from_slice(&rest);
                    prefix
                }),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

        /// Fuzzes `transfer::zip::ZipSource::from_bytes` and `TreeSource` reads on
        /// arbitrary bytes, ZIP-header-prefixed bytes, and mutated valid archives.
        #[test]
        fn fuzz_zip_source_never_panics_or_traverses(
            raw in zip_prefixed_bytes(),
            op in any::<u8>(),
            pos in any::<usize>(),
            extra in prop::collection::vec(any::<u8>(), 0..24),
            entry_name in "(?s)[a-zA-Z0-9._/\\\\\\n-]{0,48}",
            entry_body in prop::collection::vec(any::<u8>(), 0..128),
            deflate in any::<bool>(),
        ) {
            if let Ok(mut zip) = ZipSource::from_bytes(raw) {
                for path in zip.paths() {
                    prop_assert!(!path.is_empty());
                    for seg in &path {
                        prop_assert!(!seg.is_empty());
                        prop_assert_ne!(seg.as_str(), "..");
                        prop_assert!(!seg.contains('/'));
                        prop_assert!(!seg.contains('\\'));
                    }
                    let _ = zip.read(&path);
                }
            }

            let valid_zip = build_test_zip(&[
                ("notes/hello.md", b"# Hello\n", false),
                (&entry_name, &entry_body, deflate),
            ]);
            let mutated = mutate_blob(&valid_zip, op, pos, &extra);
            if let Ok(mut zip) = ZipSource::from_bytes(mutated) {
                for path in zip.paths() {
                    prop_assert!(!path.is_empty());
                    for seg in &path {
                        prop_assert!(!seg.is_empty());
                        prop_assert_ne!(seg.as_str(), "..");
                        prop_assert!(!seg.contains('/'));
                        prop_assert!(!seg.contains('\\'));
                    }
                    let _ = zip.read(&path);
                }
            }
        }

        /// Fuzzes all `transfer::markdown::*` parsers against multiline Unicode.
        #[test]
        fn fuzz_transfer_markdown_parsers(
            text in "(?s).{0,256}",
            word in "(?s).{0,64}",
        ) {
            let identity = rewrite_links(&text, |_| None);
            prop_assert_eq!(identity, text.as_str());

            let _ = rewrite_links(&text, |link| {
                let target = match link {
                    Link::Wiki { target, .. } => target,
                    Link::Markdown { url, .. } => url,
                };
                Some(format!("[x]({target})"))
            });

            let (front, body) = split_front_matter(&text);
            prop_assert!(text.ends_with(body));
            if let Some(front) = front {
                let _ = take_front_matter_tags(front);
                let _ = front_matter_aliases(front);
            }
            let _ = take_front_matter_tags(&text);
            let _ = front_matter_aliases(&text);

            if let Some(tag) = normalize_tag(&word) {
                prop_assert!(!tag.is_empty());
                prop_assert_eq!(normalize_tag(&tag), Some(tag));
            }

            for tag in inline_tags(&text) {
                prop_assert!(!tag.is_empty());
            }

            let _ = percent_decode(&text);
            let encoded = percent_encode_path(&text);
            prop_assert_eq!(percent_decode(&encoded), text);
        }
    }
}
