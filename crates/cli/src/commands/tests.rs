//! Tests of the commands against the engine's in-memory server.

use super::*;
use crate::error::ErrorKind;
use crate::testing::device;

#[test]
fn creates_and_lists_workspaces() {
    let mut local = device();
    let created = workspace_create(&local, "Team/Ops").unwrap();
    let listed = workspace_list(&local).unwrap();
    assert!(listed.text.contains("(not yet stored by the server)"));
    local.sync().unwrap();
    let listed = workspace_list(&local).unwrap();
    let names: Vec<&str> = listed
        .json
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Notes", "Team/Ops"]);
    assert!(listed.text.contains("Team\\/Ops\t@"));
    assert!(
        listed
            .json
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["pending"] == false)
    );
    let id = created.json["id"].as_str().unwrap();
    assert_eq!(ls(&local, None, false, false).unwrap().json, listed.json);
    assert!(
        ls(&local, Some(&format!("@{id}")), false, false)
            .unwrap()
            .text
            .is_empty()
    );
    assert!(workspace_create(&local, " ").is_err());
}

#[test]
fn writes_reads_and_lists_documents_in_folders() {
    let mut local = device();
    let missing = write(&local, "Notes/Projects/Plan", "x", false).unwrap_err();
    assert_eq!(missing.kind, ErrorKind::NotFound);

    write(&local, "Notes/Projects/2026/Plan", "# Plan\n", true).unwrap();
    mkdir(&local, "Notes/Archive", false).unwrap();
    assert!(mkdir(&local, "Notes/Archive", false).is_err());
    assert!(
        mkdir(&local, "Notes/Archive", true).is_ok(),
        "--parents accepts an existing folder"
    );
    write(&local, "Notes/Readme", "hello", false).unwrap();
    local.sync().unwrap();
    assert!(
        local
            .lock()
            .unwrap()
            .scopes_with_outbox()
            .unwrap()
            .is_empty()
    );

    let body = cat(&local, "Notes/Projects/2026/Plan").unwrap();
    assert!(body.raw);
    assert_eq!(body.text, "# Plan\n");
    assert_eq!(body.json["path"], "Notes/Projects/2026/Plan");

    assert_eq!(
        ls(&local, Some("Notes"), false, false).unwrap().text,
        "Archive/\nProjects/\nReadme"
    );
    assert_eq!(
        ls(&local, Some("Notes"), false, true).unwrap().text,
        "Archive/\nProjects/\nProjects/2026/\nProjects/2026/Plan\nReadme"
    );
    assert_eq!(
        ls(&local, Some("Notes/Projects"), false, true)
            .unwrap()
            .text,
        "2026/\n2026/Plan"
    );
    let long = ls(&local, Some("Notes/Readme"), true, false).unwrap();
    assert!(long.text.starts_with("markdown\t@"));

    let updated = write(&local, "Notes/Readme", "hello again", false).unwrap();
    assert_eq!(updated.json["changed"], true);
    let same = write(&local, "Notes/Readme", "hello again", false).unwrap();
    assert_eq!(same.json["changed"], false);
    assert!(
        write(&local, "Notes/Archive", "x", false).is_err(),
        "a folder has no text"
    );
    assert!(cat(&local, "Notes/Archive").is_err());
    assert_eq!(
        cat(&local, "Notes/Nothing").unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        cat(&local, "Other/Readme").unwrap_err().kind,
        ErrorKind::NotFound
    );
}

#[test]
fn names_items_by_identifier_when_titles_repeat() {
    let mut local = device();
    let first = write(&local, "Notes/Plan", "one", false).unwrap();
    // A second item with the same title, created through the engine.
    let workspace =
        path::resolve_workspace(&local.lock().unwrap(), &Segment::Title("Notes".into())).unwrap();
    local
        .lock()
        .unwrap()
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, now())
        .unwrap();
    local.sync().unwrap();
    let ambiguous = cat(&local, "Notes/Plan").unwrap_err();
    assert_eq!(ambiguous.kind, ErrorKind::NotFound);
    assert!(ambiguous.message.contains("several items"));
    let id = first.json["id"].as_str().unwrap();
    assert_eq!(cat(&local, &format!("Notes/@{id}")).unwrap().text, "one");
}

#[test]
fn edits_through_an_editor_and_searches() {
    let mut local = device();
    write(&local, "Notes/Meeting", "会議の議事録", false).unwrap();
    write(&local, "Notes/Todo", "buy milk", false).unwrap();
    let edited = edit(&local, "Notes/Todo", |text| {
        Ok(format!("{text}\nwalk the dog"))
    })
    .unwrap();
    assert_eq!(edited.json["changed"], true);
    let unchanged = edit(&local, "Notes/Todo", |text| Ok(text.to_owned())).unwrap();
    assert_eq!(unchanged.json["changed"], false);
    local.sync().unwrap();
    assert_eq!(
        cat(&local, "Notes/Todo").unwrap().text,
        "buy milk\nwalk the dog"
    );

    assert_eq!(
        search(&local, "議事録", None).unwrap().text,
        "Notes/Meeting"
    );
    assert_eq!(
        search(&local, "the dog", Some("Notes")).unwrap().text,
        "Notes/Todo"
    );
    assert_eq!(search(&local, "Todo", None).unwrap().text, "Notes/Todo");
    assert!(
        search(&local, "nothing here", None)
            .unwrap()
            .text
            .is_empty()
    );
    assert_eq!(
        search(&local, "milk", Some("Other")).unwrap_err().kind,
        ErrorKind::NotFound
    );
}

#[test]
fn imports_and_exports_markdown_trees() {
    let mut local = device();
    let source = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(source.path().join("Projects/2026")).unwrap();
    std::fs::create_dir_all(source.path().join(".settings")).unwrap();
    std::fs::write(source.path().join("Readme.md"), "# Readme\n").unwrap();
    std::fs::write(source.path().join("Projects/2026/Plan.markdown"), "plan").unwrap();
    std::fs::write(source.path().join("Projects/diagram.png"), [0u8, 1, 2]).unwrap();
    std::fs::write(source.path().join(".settings/app.json"), "{}").unwrap();

    let imported = import(&local, source.path(), "Notes", false).unwrap();
    assert_eq!(imported.json["documents"], json!(["Plan", "Readme"]));
    assert_eq!(imported.json["folders"], 2);
    assert_eq!(imported.warnings.len(), 1, "{:?}", imported.warnings);
    let again = import(&local, source.path(), "Notes", false).unwrap();
    assert_eq!(again.json["documents"], json!([]));
    std::fs::write(source.path().join("Readme.md"), "# Readme v2\n").unwrap();
    let overwritten = import(&local, &source.path().join("Readme.md"), "Notes", true).unwrap();
    assert_eq!(overwritten.json["documents"], json!(["Readme"]));
    assert!(import(&local, source.path(), "Notes/Readme", false).is_err());
    local.sync().unwrap();

    let target = tempfile::tempdir().unwrap();
    let exported = export(&local, "Notes", target.path(), false).unwrap();
    assert_eq!(exported.json["written"].as_array().unwrap().len(), 2);
    assert_eq!(
        std::fs::read_to_string(target.path().join("Readme.md")).unwrap(),
        "# Readme v2\n"
    );
    assert_eq!(
        std::fs::read_to_string(target.path().join("Projects/2026/Plan.md")).unwrap(),
        "plan"
    );
    assert!(
        export(&local, "Notes", target.path(), false).is_err(),
        "existing files need --force"
    );
    assert!(export(&local, "Notes", target.path(), true).is_ok());

    let single = tempfile::tempdir().unwrap();
    export(&local, "Notes/Projects/2026/Plan", single.path(), false).unwrap();
    assert_eq!(
        std::fs::read_to_string(single.path().join("Plan.md")).unwrap(),
        "plan"
    );
}

#[test]
fn moves_and_renames_documents_and_folders() {
    let mut local = device();
    write(&local, "Notes/Plan", "plan", false).unwrap();
    mkdir(&local, "Notes/Archive/2025", true).unwrap();
    local.sync().unwrap();

    let moved = mv(&local, "Notes/Plan", Some("Notes/Archive/2025")).unwrap();
    assert_eq!(moved.text, "Moved Notes/Plan to Notes/Archive/2025/Plan");
    assert_eq!(cat(&local, "Notes/Archive/2025/Plan").unwrap().text, "plan");
    mv(&local, "Notes/Archive/2025/Plan", None).unwrap();
    assert_eq!(cat(&local, "Notes/Plan").unwrap().text, "plan");
    mv(&local, "Notes/Plan", Some("Notes")).unwrap();

    assert!(
        mv(&local, "Notes/Archive", Some("Notes/Archive/2025")).is_err(),
        "not beneath itself"
    );
    assert_eq!(
        mv(&local, "Notes/Plan", Some("Notes/Plan"))
            .unwrap_err()
            .kind,
        ErrorKind::Usage
    );
    assert_eq!(
        mv(&local, "Notes", Some("Notes/Archive")).unwrap_err().kind,
        ErrorKind::Usage
    );
    workspace_create(&local, "Other").unwrap();
    local.sync().unwrap();
    assert_eq!(
        mv(&local, "Notes/Plan", Some("Other")).unwrap_err().kind,
        ErrorKind::Usage
    );

    let renamed = rename(&local, "Notes/Plan", "Plan/2026").unwrap();
    assert_eq!(renamed.json["path"], "Notes/Plan\\/2026");
    assert_eq!(cat(&local, "Notes/Plan\\/2026").unwrap().text, "plan");
    rename(&local, "Notes/Archive", "Old").unwrap();
    assert_eq!(
        ls(&local, Some("Notes"), false, true).unwrap().text,
        "Old/\nOld/2025/\nPlan\\/2026"
    );
    assert_eq!(
        rename(&local, "Notes/Old", " ").unwrap_err().kind,
        ErrorKind::Usage
    );

    write(&local, "Notes/Plan 2", "second", false).unwrap();
    let crowded = mv(&local, "Notes/Plan 2", Some("Notes/Old")).unwrap();
    assert!(crowded.warnings.is_empty());
    local.sync().unwrap();
    assert!(
        local
            .lock()
            .unwrap()
            .scopes_with_outbox()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn moves_items_to_the_trash_and_back() {
    let mut local = device();
    write(&local, "Notes/Archive/Plan", "plan", true).unwrap();
    write(&local, "Notes/Readme", "readme", false).unwrap();
    local.sync().unwrap();

    rm(&local, "Notes/Archive").unwrap();
    assert_eq!(
        ls(&local, Some("Notes"), false, true).unwrap().text,
        "Readme"
    );
    assert_eq!(
        cat(&local, "Notes/Archive/Plan").unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert!(search(&local, "plan", None).unwrap().text.is_empty());
    let trash = trash_list(&local, None).unwrap();
    assert!(trash.text.starts_with("Notes/Archive/\t"), "{}", trash.text);
    assert!(trash.text.ends_with(" UTC"));
    assert_eq!(trash.json.as_array().unwrap().len(), 1);
    assert_eq!(trash_list(&local, Some("Notes")).unwrap().json, trash.json);

    assert_eq!(
        trash_restore(&local, "Notes/Archive/Plan")
            .unwrap_err()
            .kind,
        ErrorKind::Usage
    );
    assert_eq!(
        trash_restore(&local, "Notes/Readme").unwrap_err().kind,
        ErrorKind::Usage
    );
    trash_restore(&local, "Notes/Archive").unwrap();
    assert_eq!(cat(&local, "Notes/Archive/Plan").unwrap().text, "plan");
    assert!(trash_list(&local, None).unwrap().text.is_empty());
    local.sync().unwrap();

    rm(&local, "Notes/Readme").unwrap();
    assert_eq!(
        trash_purge(&local, "Notes/Archive").unwrap_err().kind,
        ErrorKind::Usage
    );
    trash_purge(&local, "Notes/Readme").unwrap();
    // The in-memory server takes no requests; they wait for a real one.
    let events: Vec<String> = local
        .lock()
        .unwrap()
        .pending_requests()
        .unwrap()
        .into_iter()
        .map(|request| request.event)
        .collect();
    assert_eq!(events, ["trash", "restore", "trash", "purge"]);
    assert_eq!(rm(&local, "Notes").unwrap_err().kind, ErrorKind::Usage);
}

#[test]
fn formats_times_in_utc() {
    assert_eq!(format_time(0), "1970-01-01 00:00 UTC");
    assert_eq!(format_time(1_700_000_000_000), "2023-11-14 22:13 UTC");
    assert_eq!(format_time(951_782_400_000), "2000-02-29 00:00 UTC");
    assert_eq!(format_time(1_798_675_200_000), "2026-12-31 00:00 UTC");
}

#[cfg(unix)]
#[test]
fn import_skips_symbolic_links_and_loops() {
    use std::os::unix::fs::symlink;

    let local = device();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.md"), "private key").unwrap();
    let notes = tempfile::tempdir().unwrap();
    let root = notes.path();
    std::fs::create_dir(root.join("Notes")).unwrap();
    std::fs::write(root.join("Notes/Plan.md"), "plan").unwrap();
    symlink(outside.path().join("secret.md"), root.join("notes.md")).unwrap();
    symlink(outside.path(), root.join("home")).unwrap();
    symlink("..", root.join("Notes/loop")).unwrap();
    symlink(root.join("missing.md"), root.join("dangling.md")).unwrap();

    let imported = import(&local, root, "Notes", false).unwrap();
    assert_eq!(imported.json["documents"], json!(["Plan"]));
    let skipped: Vec<String> = imported.json["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            format!(
                "{} {}",
                entry[0].as_str().unwrap(),
                entry[1].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(skipped.len(), 4, "{skipped:?}");
    assert!(
        skipped
            .iter()
            .all(|entry| entry.ends_with("a symbolic link")),
        "{skipped:?}"
    );
    assert!(search(&local, "private", None).unwrap().text.is_empty());

    // Deep trees stop at the limit instead of exhausting the stack.
    let deep = tempfile::tempdir().unwrap();
    let mut path = deep.path().to_path_buf();
    for _ in 0..=IMPORT_DEPTH + 1 {
        path.push("d");
    }
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(path.join("Bottom.md"), "x").unwrap();
    let imported = import(&local, deep.path(), "Notes", false).unwrap();
    assert!(
        imported
            .warnings
            .iter()
            .any(|warning| warning.contains("deeper than"))
    );
}

#[cfg(unix)]
#[test]
fn export_refuses_to_write_through_symbolic_links() {
    use std::os::unix::fs::symlink;

    let mut local = device();
    write(&local, "Notes/Plan", "plan", false).unwrap();
    write(&local, "Notes/Archive/Old", "old", true).unwrap();
    local.sync().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let victim = outside.path().join("victim");
    std::fs::write(&victim, "keep").unwrap();

    // A link where a file goes, even a dangling one, and even with --force.
    let target = tempfile::tempdir().unwrap();
    symlink(&victim, target.path().join("Plan.md")).unwrap();
    for force in [false, true] {
        let refused = export(&local, "Notes/Plan", target.path(), force).unwrap_err();
        assert!(
            refused.message.contains("symbolic link"),
            "{}",
            refused.message
        );
    }
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
    let dangling = tempfile::tempdir().unwrap();
    symlink(outside.path().join("new"), dangling.path().join("Plan.md")).unwrap();
    assert!(export(&local, "Notes/Plan", dangling.path(), true).is_err());
    assert!(!outside.path().join("new").exists());

    // A link where a folder goes.
    let folder = tempfile::tempdir().unwrap();
    symlink(outside.path(), folder.path().join("Archive")).unwrap();
    assert!(export(&local, "Notes", folder.path(), true).is_err());
    assert!(!outside.path().join("Old.md").exists());

    // Regular files are kept without --force and replaced with it.
    let plain = tempfile::tempdir().unwrap();
    export(&local, "Notes", plain.path(), false).unwrap();
    assert!(export(&local, "Notes", plain.path(), false).is_err());
    std::fs::write(plain.path().join("Plan.md"), "stale").unwrap();
    export(&local, "Notes", plain.path(), true).unwrap();
    assert_eq!(
        std::fs::read_to_string(plain.path().join("Plan.md")).unwrap(),
        "plan"
    );
}

#[test]
fn tags_comments_history_attachments_links_and_backup_export() {
    let local = device();
    write(&local, "Notes/Plan", "first draft", false).unwrap();
    write(&local, "Notes/Plan", "second draft", false).unwrap();

    // Tags.
    let set = tags_set(&local, "Notes/Plan", &["#alpha".into(), "beta".into()]).unwrap();
    assert_eq!(set.json["tags"], json!(["alpha", "beta"]));
    assert_eq!(
        tags_get(&local, "Notes/Plan").unwrap().json["tags"],
        json!(["alpha", "beta"])
    );
    assert_eq!(
        tags_list(&local, Some("Notes"))
            .unwrap()
            .json
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Comments.
    let posted = comments_post(&local, "Notes/Plan", "Check section 2", None).unwrap();
    let thread_id = posted.json["thread"].as_str().unwrap().to_owned();
    comments_resolve(&local, "Notes/Plan", &thread_id, true).unwrap();
    let listed = comments_list(&local, "Notes/Plan").unwrap();
    assert_eq!(listed.json[0]["resolved"], true);

    // History.
    let hist = history_list(&local, "Notes/Plan", 10).unwrap();
    let versions = hist.json.as_array().unwrap();
    assert!(!versions.is_empty());
    let latest = versions[0]["version"].as_str().unwrap();
    let shown = history_show(&local, "Notes/Plan", latest).unwrap();
    assert_eq!(shown.text, "second draft");
    let oldest = versions.last().unwrap()["version"].as_str().unwrap();
    history_restore(&local, "Notes/Plan", oldest).unwrap();

    // Attachments.
    let attached = attach(&local, "Notes/Plan", "hello.txt", b"hello-bytes").unwrap();
    let rel_path = attached.json["path"].as_str().unwrap().to_owned();
    assert_eq!(
        attachments_list(&local, "Notes/Plan")
            .unwrap()
            .json
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let out_dir = tempfile::tempdir().unwrap();
    let out_file = out_dir.path().join("out.txt");
    attachments_get(&local, "Notes/Plan", &rel_path, &out_file).unwrap();
    assert_eq!(std::fs::read(&out_file).unwrap(), b"hello-bytes");
    attachments_delete(&local, "Notes/Plan", &rel_path).unwrap();
    assert!(
        attachments_list(&local, "Notes/Plan")
            .unwrap()
            .json
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Share links (authorization entries commit on sync).
    let mut local = local;
    let link = links_create(
        &local,
        "Notes/Plan",
        "view",
        Some(24),
        Some(2),
        "https://app.refmd.io",
    )
    .unwrap();
    local.sync().unwrap();
    let link_id = link.json["id"].as_str().unwrap().to_owned();
    assert!(
        link.json["url"]
            .as_str()
            .unwrap()
            .starts_with("https://app.refmd.io/s/")
    );
    assert_eq!(
        links_list(&local, "Notes", "https://app.refmd.io")
            .unwrap()
            .json
            .as_array()
            .unwrap()
            .len(),
        1
    );
    links_revoke(&local, "Notes", &link_id).unwrap();
    local.sync().unwrap();
    assert!(
        links_list(&local, "Notes", "https://app.refmd.io")
            .unwrap()
            .json
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Full backup export includes refmd-backup.json.
    let backup_dir = tempfile::tempdir().unwrap();
    export_with_mode(&local, "Notes", backup_dir.path(), false, true).unwrap();
    assert!(backup_dir.path().join("refmd-backup.json").is_file());
}
