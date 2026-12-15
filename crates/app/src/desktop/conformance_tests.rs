//! Requirements that the other desktop tests do not cover: the command
//! palette lists the desktop's own commands (F-EDIT-4), the trash is
//! emptied for every member (F-ORG-5), and the official renderers are
//! installed and enabled by default and draw in rendered editing
//! (F-EDIT-6).

use std::rc::Rc;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, TestAppContext};
use refmd_engine::document::{KIND_FOLDER, KIND_MARKDOWN};

use super::backend::Backend;
use super::tests::{init, local_backend, window_options};
use super::workbench::Workbench;
use crate::shared::workbench::Hooks as _;

#[gpui_kit::test]
fn the_palette_lists_and_runs_the_desktops_commands(cx: &mut TestAppContext) {
    init(cx);
    cx.update(crate::bind_keys);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let plan = engine
        .lock()
        .unwrap()
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    backend.changed();
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(plan.into(), window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();
    let titles: Vec<String> = cx.read(|cx| {
        Backend::palette_commands(workbench.read(cx), cx)
            .into_iter()
            .map(|(title, _)| title.to_string())
            .collect()
    });
    for title in [
        "Share…",
        "Members and settings…",
        "Move to trash",
        "Notifications",
        "Plugins…",
    ] {
        let found = titles.iter().any(|found| found.eq_ignore_ascii_case(title));
        assert!(found, "{title}: {titles:?}");
    }

    // Typing a command's title in the palette and pressing Enter runs it.
    let members = cx.read(|cx| {
        Backend::palette_commands(workbench.read(cx), cx)
            .into_iter()
            .find(|(title, _)| title.to_lowercase().starts_with("members"))
            .unwrap()
            .0
    });
    cx.update_window(handle, |_, window, cx| {
        window.press("ctrl-p", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.input(&members, cx))
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.press("enter", cx))
        .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| workbench.read(cx).members_panel().is_some()));
}

#[gpui_kit::test]
fn the_trash_is_emptied_for_every_member(cx: &mut TestAppContext) {
    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let (folder, inside, loose, kept) = {
        let mut engine = engine.lock().unwrap();
        let folder = engine
            .create_document(workspace, "Old", KIND_FOLDER, None, 3)
            .unwrap();
        let inside = engine
            .create_document(workspace, "Inside", KIND_MARKDOWN, Some(folder), 3)
            .unwrap();
        let loose = engine
            .create_document(workspace, "Loose", KIND_MARKDOWN, None, 3)
            .unwrap();
        let kept = engine
            .create_document(workspace, "Kept", KIND_MARKDOWN, None, 3)
            .unwrap();
        (folder, inside, loose, kept)
    };
    backend.changed();
    for resource in [folder, loose] {
        engine
            .lock()
            .unwrap()
            .trash_document(workspace, resource, 4)
            .unwrap();
        backend.changed();
    }
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| workbench.show_trash(window, cx))
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("empty-trash", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let remaining: Vec<_> = engine
        .lock()
        .unwrap()
        .documents(workspace)
        .unwrap()
        .into_iter()
        .map(|document| document.resource)
        .collect();
    assert_eq!(remaining, vec![kept]);
    for gone in [folder, inside, loose] {
        assert!(!remaining.contains(&gone));
    }
}

#[gpui_kit::test]
fn the_official_renderers_are_installed_and_enabled_and_draw_rendered_blocks(
    cx: &mut TestAppContext,
) {
    init(cx);
    let (backend, _) = local_backend();
    let manager = backend.plugins();
    let installed = |id: &str| {
        manager
            .plugins()
            .into_iter()
            .find(|plugin| plugin.manifest.id == id)
    };
    let (Some(mermaid), Some(math)) = (installed("org.refmd.mermaid"), installed("org.refmd.math"))
    else {
        eprintln!("the official plugins aren't built; build plugins/ to run this test");
        return;
    };
    assert!(mermaid.official && mermaid.record.enabled);
    assert!(math.official && math.record.enabled);
    // Journal is installed and enabled by default in workspace shared plugins.
    assert!(installed("org.refmd.journal").is_some_and(|journal| journal.official));
    assert!(crate::shared::plugins::WorkspacePlugins::default().is_enabled("org.refmd.journal"));
    // Git sync is a built-in feature (Settings -> Features), not a plugin.
    assert!(installed("org.refmd.git").is_none());
    assert!(!crate::shared::features::Features::default().git_sync);
    // Rendered editing draws diagrams and formulas with them.
    assert!(Backend::renders_block("```mermaid\ngraph TD; A-->B\n```"));
    assert!(Backend::renders_block("```math\nx^2\n```"));
    assert!(!Backend::renders_block("```rust\nfn main() {}\n```"));
}

/// When the account is removed from a workspace, the device deletes the
/// workspace's data (storage, section 7) and closes its tabs; other
/// workspaces' tabs stay.
#[gpui_kit::test]
fn tabs_of_a_lost_workspace_close(cx: &mut TestAppContext) {
    use crate::shared::BackendEvent;
    use refmd_engine::members::Intent;

    init(cx);
    let shared = super::tests::Shared::new();
    let alice = shared.engine();
    alice.lock().unwrap().create_account(1).unwrap();
    shared.sync(&alice);
    let bob = shared.engine();
    let b = bob.lock().unwrap().create_account(1).unwrap().account;
    shared.sync(&bob);
    let records = bob.lock().unwrap().account_records(b).unwrap();
    for record in records {
        alice
            .lock()
            .unwrap()
            .add_account_record(b, &record)
            .unwrap();
    }
    let mut documents = Vec::new();
    for name in ["Team", "Other"] {
        let workspace = alice.lock().unwrap().create_workspace(name, 2).unwrap();
        shared.sync(&alice);
        let mut engine = alice.lock().unwrap();
        let editor = engine
            .roles(workspace)
            .unwrap()
            .into_iter()
            .find(|(_, role, _)| role == "Editor")
            .unwrap()
            .0;
        let log = engine.account_log(&b).unwrap().clone();
        engine.add_member(workspace, &log, editor, 3).unwrap();
        let document = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        drop(engine);
        shared.sync(&alice);
        documents.push((workspace, document));
    }
    shared.sync(&bob);
    shared.sync(&bob);
    let backend = Rc::new(shared.backend(&bob));
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    for (workspace, document) in &documents {
        let (workspace, document) = (*workspace, *document);
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |workbench, cx| {
                workbench.select_workspace_in(workspace.into(), window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |workbench, cx| {
                workbench.open_in_new_tab(document.into(), window, cx)
            })
        })
        .unwrap();
        cx.run_until_parked();
    }
    let open = |cx: &TestAppContext| -> Vec<crate::shared::ItemId> {
        cx.read(|cx| {
            workbench
                .read(cx)
                .layout()
                .tabs()
                .iter()
                .filter_map(|(_, _, tab)| tab.document().map(|(workspace, _)| workspace))
                .collect()
        })
    };
    let team = documents[0].0;
    let other = documents[1].0;
    // Switching to "Other" closed "Team"'s live tab and saved its layout per workspace.
    assert_eq!(open(cx), vec![crate::shared::ItemId::from(other)]);
    assert!(cx.read(|cx| {
        workbench
            .read(cx)
            .saved_workspace_layout(team.into())
            .is_some()
    }));

    // Switch back to "Team" (restoring its tab), then remove Bob from "Team".
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.select_workspace_in(team.into(), window, cx);
        })
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(open(cx), vec![crate::shared::ItemId::from(team)]);

    alice
        .lock()
        .unwrap()
        .change_members(team, Intent::RemoveMember { account: b }, 4)
        .unwrap();
    shared.sync(&alice);
    let changes = shared.sync(&bob);
    assert!(changes.removed.contains(&team));
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.on_event(
                BackendEvent::Changed {
                    workspaces: changes.workspaces.iter().copied().map(Into::into).collect(),
                    documents: Vec::new(),
                    account: false,
                },
                window,
                cx,
            )
        })
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(open(cx), vec![crate::shared::ItemId::from(other)]);
    assert!(cx.read(|cx| {
        workbench
            .read(cx)
            .saved_workspace_layout(team.into())
            .is_none()
    }));
}
