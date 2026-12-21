use super::super::workbench::Workbench;
use super::*;

#[gpui_kit::test]
fn creates_a_workspace_and_writes_a_document(cx: &mut TestAppContext) {
    init(cx);
    cx.update(crate::bind_keys);
    let (backend, engine) = local_backend();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };

    // An account without workspaces is offered to create one, and the
    // connection state is announced.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("sync-status").label(), Some("Connecting"));
        assert!(window.find("empty-action").visible());
        window.click("empty-action", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("name-input", cx);
        window.input("Team notes", cx);
        window.click("create-named", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let workspace = cx.read(|cx| {
        let workbench = workbench.read(cx);
        assert_eq!(workbench.workspaces().len(), 1);
        assert_eq!(
            workbench.workspaces()[0].name.as_deref(),
            Some("Team notes")
        );
        assert!(!workbench.workspaces()[0].pending, "the server stored it");
        workbench.selected_workspace().unwrap()
    });

    // A new document opens with its title focused; Enter moves to the text.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("new-document", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("document-title").focused(), Some(true));
        window.input("Plan", cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("Hello 日本語", cx);
    })
    .unwrap();
    // Edits are saved after a pause in typing.
    let document = cx.read(|cx| workbench.read(cx).editor().unwrap().read(cx).resource());
    assert_eq!(
        engine
            .lock()
            .unwrap()
            .document_text(
                refmd_engine::Id::from(workspace),
                refmd_engine::Id::from(document)
            )
            .unwrap(),
        ""
    );
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    {
        let engine = engine.lock().unwrap();
        assert_eq!(
            engine
                .document_text(
                    refmd_engine::Id::from(workspace),
                    refmd_engine::Id::from(document)
                )
                .unwrap(),
            "Hello 日本語"
        );
        assert_eq!(
            engine.documents(refmd_engine::Id::from(workspace)).unwrap()[0].title,
            "Plan"
        );
        assert!(
            engine.scopes_with_outbox().unwrap().is_empty(),
            "sent to the server"
        );
    }

    // Search finds the document by its text.
    cx.update_window(handle, |_, window, cx| {
        window.click("view-search", cx);
        window.render_frame(cx);
        window.click("search", cx);
        window.input("日本語", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| workbench.read(cx).result_titles()),
        vec!["Plan".to_owned()]
    );
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| workbench.read(cx).result_titles().is_empty()));

    // A change from another device reaches the open editor.
    let changed = engine
        .lock()
        .unwrap()
        .set_document_text(
            refmd_engine::Id::from(workspace),
            refmd_engine::Id::from(document),
            "Intro\nHello 日本語",
            9,
        )
        .unwrap();
    assert!(changed);
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            let mut changes = Changes::default();
            changes.documents.insert((
                refmd_engine::Id::from(workspace),
                refmd_engine::Id::from(document),
            ));
            workbench.apply_changes(&changes, window, cx);
        });
    })
    .unwrap();
    let text = cx.read(|cx| {
        workbench
            .read(cx)
            .editor()
            .unwrap()
            .read(cx)
            .body()
            .read(cx)
            .value()
            .to_string()
    });
    assert_eq!(text, "Intro\nHello 日本語");
}

#[gpui_kit::test]
fn creates_folders_from_the_keyboard(cx: &mut TestAppContext) {
    init(cx);
    cx.update(crate::bind_keys);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("secondary-shift-n", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("Projects", cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("secondary-n", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let documents = cx.read(|cx| workbench.read(cx).documents().to_vec());
    let folder = documents
        .iter()
        .find(|document| document.title == "Projects")
        .expect("folder");
    assert_eq!(folder.kind, refmd_engine::document::KIND_FOLDER);
    let inside = documents
        .iter()
        .find(|document| document.kind == refmd_engine::document::KIND_MARKDOWN)
        .expect("document");
    assert_eq!(
        inside.parent,
        Some(folder.resource),
        "created in the new folder"
    );
    assert_eq!(
        engine.lock().unwrap().documents(workspace).unwrap().len(),
        2
    );
}

/// Engines that share one server held in memory.

#[gpui_kit::test]
fn invites_changes_roles_and_removes_members(cx: &mut TestAppContext) {
    init(cx);
    let shared = Shared::new();
    let alice = shared.engine();
    alice.lock().unwrap().create_account(1).unwrap();
    let bob = shared.engine();
    let b = bob.lock().unwrap().create_account(1).unwrap().account;
    shared.sync(&bob);
    learn(&alice, &bob);
    let workspace = alice.lock().unwrap().create_workspace("Team", 2).unwrap();
    shared.sync(&alice);

    let backend = Rc::new(
        shared
            .backend(&alice)
            .with_directory([("bob@example.com".to_owned(), b)]),
    );
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::open_workspace_page(window, &crate::i18n::tr("members.page"), cx);
    })
    .unwrap();
    cx.run_until_parked();
    // Several addresses are invited at once: Bob's account is added at once,
    // trusted on first use; Carol has no account and is invited by email; a
    // malformed entry is reported and stays in the field.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("invite-email", cx);
        window.input("Bob@example.com, carol@example.com nobody", cx);
        window.click("invite-member", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let panel = cx.read(|cx| workbench.read(cx).members_panel().unwrap().clone());
    assert_eq!(
        cx.read(|cx| panel.read(cx).results()),
        vec![
            "nobody isn't an email address.".to_owned(),
            "Added bob@example.com.".to_owned(),
            "Invitation sent to carol@example.com. They're added when they create their account."
                .to_owned(),
        ]
    );
    let member = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            panel
                .read(cx)
                .members()
                .iter()
                .find(|member| member.account == b.into())
                .cloned()
        })
    };
    assert_eq!(member(cx).unwrap().role_name, "Editor");
    assert!(!member(cx).unwrap().verified);
    // The entry that adds Bob attests the address he was added by, which
    // every member reads (key hierarchy, section 6.9).
    shared.sync(&alice);
    assert_eq!(
        alice
            .lock()
            .unwrap()
            .attested_address(b)
            .map(|attested| attested.address),
        Some("bob@example.com".to_owned())
    );

    // The held invitation is listed with its role, and can be cancelled.
    let pending = cx.read(|cx| panel.read(cx).pending().to_vec());
    assert_eq!(pending.len(), 1);
    assert_eq!(
        (pending[0].email.as_str(), pending[0].role_name.as_str()),
        ("carol@example.com", "Editor")
    );
    assert!(!pending[0].lapsed && !pending[0].accepted);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::reveal(window, ("cancel-invitation", 0usize), cx);
        window.click(("cancel-invitation", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| panel.read(cx).pending().is_empty()));
    assert_eq!(
        alice.lock().unwrap().pending_dismissals().unwrap(),
        vec![(workspace, "carol@example.com".to_owned())]
    );

    // Bob's identity can be verified at any time: the sheet shows the safety
    // number of the two accounts and marks him as verified on this device.
    let index = cx.read(|cx| {
        panel
            .read(cx)
            .members()
            .iter()
            .position(|member| member.account == b.into())
            .unwrap()
    });
    let expected = alice.lock().unwrap().safety_number(b).unwrap();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("member", index), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::reveal(window, "verify-identity", cx);
        window.click("verify-identity", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("safety-number").label(),
            Some(expected.as_str())
        );
        window.click("toggle-verified", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(member(cx).unwrap().verified);
    assert!(alice.lock().unwrap().identity_verified(b));

    // Bob's role changes to Viewer, then he is removed after confirmation.
    let index = cx.read(|cx| {
        panel
            .read(cx)
            .members()
            .iter()
            .position(|member| member.account == b.into())
            .unwrap()
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("member", index), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("member-role-option", 2usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(member(cx).unwrap().role_name, "Viewer");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("remove-member", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(member(cx).is_none());
    assert_eq!(
        alice
            .lock()
            .unwrap()
            .workspace(&workspace)
            .unwrap()
            .current_state()
            .workspace_keys
            .len(),
        2
    );

    // After an account reset, the address belongs to another account: it is
    // added, and the result says that its identity changed.
    let dave = shared.engine();
    let d = dave.lock().unwrap().create_account(1).unwrap().account;
    shared.sync(&dave);
    learn(&alice, &dave);
    backend.set_directory_entry("bob@example.com", d);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.scroll(
            "members-panel",
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(600.))),
            cx,
        );
        window.render_frame(cx);
        window.click("invite-email", cx);
        window.press("ctrl-a", cx);
        window.input("bob@example.com", cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| panel.read(cx).results()),
        vec![
            "Added bob@example.com. This address belonged to another account before, so verify their identity."
                .to_owned()
        ]
    );
    assert!(member_of(&alice, workspace, d));
    assert!(!alice.lock().unwrap().identity_verified(d));
}

#[gpui_kit::test]
fn changes_workspace_settings_within_the_servers_limits(cx: &mut TestAppContext) {
    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::open_workspace_page(window, &crate::i18n::tr("workspace_general.page"), cx);
    })
    .unwrap();
    cx.run_until_parked();
    let panel = cx.read(|cx| workbench.read(cx).general_panel().unwrap().clone());
    // Beyond the server's limit of 365 days of trash.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::reveal(window, "trash-days", cx);
        window.click("trash-days", cx);
        window.press("ctrl-a", cx);
        window.input("400", cx);
        crate::shared::reveal(window, "save-settings", cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| {
        panel
            .read(cx)
            .message()
            .unwrap()
            .starts_with("This server keeps")
    }));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::reveal(window, "trash-days", cx);
        window.click("trash-days", cx);
        window.press("ctrl-a", cx);
        window.input("60", cx);
        crate::shared::reveal(window, "workspace-name", cx);
        window.click("workspace-name", cx);
        window.press("ctrl-a", cx);
        window.input("Team notes", cx);
        crate::shared::reveal(window, "save-settings", cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| panel.read(cx).message().map(str::to_owned)),
        Some("Settings saved.".to_owned())
    );
    let settings = engine
        .lock()
        .unwrap()
        .workspace_settings(workspace)
        .unwrap();
    assert_eq!(
        (settings.name.as_str(), settings.trash_days),
        ("Team notes", 60)
    );

    // The owner can delete the workspace from General settings after typing
    // its name to confirm.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::reveal(window, "delete-workspace", cx);
        window.click("delete-workspace", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::reveal(window, "delete-workspace-confirm", cx);
        window.click("delete-workspace-confirm", cx);
        window.input("Team notes", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::reveal(window, "confirm-delete-workspace", cx);
        window.click("confirm-delete-workspace", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(engine.lock().unwrap().workspace(&workspace).is_none());
    assert!(engine.lock().unwrap().workspaces().unwrap().is_empty());
}

#[gpui_kit::test]
fn enables_builtin_git_sync_feature_and_persists_workspace_config(cx: &mut TestAppContext) {
    use refmd_engine::plugins::DataPlace;
    use refmd_git_sync::config::{Config, Data, credential_name};

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    assert!(
        backend.plugins().plugin("org.refmd.git").is_none(),
        "Git sync is a built-in feature, not a WASM plugin"
    );
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    assert!(!cx.read(|cx| workbench.read(cx).features.git_sync));
    // Enable FeatureId::GitSync and open its built-in Settings -> Features page.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.set_feature(
                crate::shared::features::FeatureId::GitSync,
                true,
                window,
                cx,
            );
            wb.open_feature_settings("feature:git-sync", window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| workbench.read(cx).features.git_sync));

    // Verify the desktop GitSync host reads/writes E2EE workspace data and device secrets.
    let ws_item = crate::shared::model::ItemId::from(workspace);
    let ws_id = ws_item.encode();
    let mut host = backend.git_sync_host(ws_item);
    let config = Config {
        url: "https://git.example.com/team/notes.git".into(),
        branch: "main".into(),
        folder: String::new(),
        username: None,
        host_key_fingerprint: None,
        ..Config::default()
    }
    .validated()
    .unwrap();
    let data = Data {
        config: Some(config),
        state: Default::default(),
    };
    futures::executor::block_on(async {
        host.data_set(&ws_id, &serde_json::to_value(&data).unwrap())
            .await
            .unwrap();
        host.set_credential(&credential_name(&ws_id), Some("token-1"))
            .await
            .unwrap();
    });

    let stored_data = engine
        .lock()
        .unwrap()
        .plugin_data(workspace, DataPlace::Workspace, "org.refmd.git")
        .unwrap()
        .unwrap();
    assert!(
        stored_data.contains("https://git.example.com/team/notes.git"),
        "{stored_data}"
    );
    let secret = engine
        .lock()
        .unwrap()
        .plugin_secret(
            "org.refmd.git",
            &format!(
                "workspace:{}",
                refmd_engine::session::auth::encode_id(&workspace)
            ),
        )
        .unwrap();
    assert_eq!(secret.as_deref(), Some("token-1"));
    // The sync data resource stays out of the document tree.
    assert!(cx.read(|cx| workbench.read(cx).documents().is_empty()));
}

#[gpui_kit::test]
fn adds_an_automation_client_with_limited_access(cx: &mut TestAppContext) {
    use refmd_engine::{Enrolling, Permission};

    init(cx);
    let shared = Shared::new();
    let alice = shared.engine();
    let account = alice.lock().unwrap().create_account(1).unwrap().account;
    shared.sync(&alice);
    let notes = alice.lock().unwrap().create_workspace("Notes", 2).unwrap();
    let ops = alice.lock().unwrap().create_workspace("Ops", 2).unwrap();
    shared.sync(&alice);
    let runbook = {
        let mut engine = alice.lock().unwrap();
        let runbook = engine
            .create_document(
                ops,
                "Runbook",
                refmd_engine::document::KIND_MARKDOWN,
                None,
                2,
            )
            .unwrap();
        engine
            .set_document_text(ops, runbook, "Restart", 2)
            .unwrap();
        runbook
    };
    shared.sync(&alice);
    let bot = shared.engine();
    bot.lock().unwrap().prepare_device(account).unwrap();
    shared.sync(&bot);

    let backend = Rc::new(shared.backend(&alice));
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::open_settings_page(window, &crate::i18n::tr("account.title"), cx);
    })
    .unwrap();
    cx.run_until_parked();
    let panel = cx.read(|cx| workbench.read(cx).account_panel().unwrap().clone());
    let (_, event) = ask_to_join(&shared, &alice, &bot);
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| workbench.on_event(event, window, cx));
    })
    .unwrap();

    // Limited access: one workspace, without changing documents.
    for id in ["access-limited", "enrollment-approve"] {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("enrollment-error").is_some(),
            "needs a workspace"
        );
        window.click(("limited-workspace", 0usize), cx);
        window.render_frame(cx);
        window.click("enrollment-approve", cx);
    })
    .unwrap();
    cx.run_until_parked();
    shared.sync(&alice);
    shared.sync(&bot);
    {
        let mut bot = bot.lock().unwrap();
        assert_eq!(bot.enrollment_progress(3).unwrap(), Enrolling::Enrolled);
        assert!(bot.is_restricted_device().unwrap());
        assert_eq!(bot.scope_workspaces(), Some(vec![notes]));
    }
    shared.sync(&bot);
    let permissions = bot.lock().unwrap().permissions(notes).unwrap();
    assert!(permissions.contains(Permission::Comment));
    assert!(!permissions.contains(Permission::Edit));

    // The account panel lists the device added from the prompt.
    cx.update(|cx| panel.update(cx, |panel, cx| panel.refresh(cx)));
    cx.run_until_parked();

    // Its workspaces change later: Ops is added, then Notes is taken away,
    // and the device deletes Notes.
    let device = bot.lock().unwrap().devices().unwrap()[0].device;
    let click = |cx: &mut TestAppContext, id: gpui_kit::ElementId| {
        cx.update_window(handle, |_, window, cx| {
            crate::shared::reveal(window, id.clone(), cx);
            window.click(id, cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    let sync_bot = |bot: &Arc<Mutex<Engine>>| {
        for _ in 0..3 {
            shared.sync(&alice);
            shared.sync(bot);
            bot.lock()
                .unwrap()
                .receive_scoped_keys(&mut Changes::default())
                .unwrap();
        }
    };
    click(cx, "manage-devices".into());
    click(cx, ("change-device-workspaces", 1usize).into());
    assert_eq!(cx.read(|cx| panel.read(cx).changing()), Some(device.into()));
    click(cx, ("change-workspace", 1usize).into());
    click(cx, "save-workspaces".into());
    assert_eq!(cx.read(|cx| panel.read(cx).changing()), None);
    sync_bot(&bot);
    assert_eq!(bot.lock().unwrap().scope_workspaces(), {
        let mut both = vec![notes, ops];
        both.sort();
        Some(both)
    });
    assert_eq!(
        bot.lock().unwrap().document_text(ops, runbook).unwrap(),
        "Restart"
    );

    click(cx, ("change-device-workspaces", 1usize).into());
    click(cx, ("change-workspace", 0usize).into());
    click(cx, "save-workspaces".into());
    shared.sync(&alice);
    let changes = shared.sync(&bot);
    assert!(changes.removed.contains(&notes), "{changes:?}");
    assert!(bot.lock().unwrap().workspace(&notes).is_none());
    assert_eq!(bot.lock().unwrap().scope_workspaces(), Some(vec![ops]));
}
