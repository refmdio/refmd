//! The fork banner over the desktop's engine (threat model, C4).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use gpui_kit::test::TestWindowExt;
use gpui_kit::{AppContext as _, TestAppContext};
use refmd_engine::store::{DatabaseKey, Store};
use refmd_engine::testing::LocalServer;
use refmd_engine::{Engine, Intent, Scope, outbox};
use refmd_protocol::authorization::KeyReplacementReason::Manual;
use refmd_protocol::sync::{ObjectBatch, StoredObject};

use super::backend::Backend;
use super::tests::{init, window_options};
use super::workbench::Workbench;

/// An engine that detected a fork of its workspace: the server served a
/// second entry at a sequence number the engine had accepted.
fn forked() -> (Arc<Mutex<Engine>>, Rc<RefCell<LocalServer>>, Scope) {
    let mut engine =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    engine.create_account(1).unwrap();
    let mut server = LocalServer::default();
    server.sync(&mut engine).unwrap();
    let workspace = engine.create_workspace("Notes", 2).unwrap();
    server.sync(&mut engine).unwrap();
    let scope = Scope::Workspace(workspace);
    let replace = Intent::ReplaceKeys { reason: Manual };
    let mut entries = Vec::new();
    for created in [10, 11] {
        engine.change_members(workspace, replace, created).unwrap();
        let queued = outbox::pending(engine.store().connection(), scope)
            .unwrap()
            .remove(0);
        outbox::remove(engine.store().connection(), queued.id).unwrap();
        entries.push(queued.submission);
    }
    assert!(server.submit(scope, &entries[0]));
    server.sync(&mut engine).unwrap();
    let changes = engine
        .ingest(
            scope,
            &ObjectBatch {
                objects: vec![StoredObject {
                    position: 90,
                    stored: 20,
                    object: entries[1].objects[0].clone(),
                }],
                caught_up: true,
            },
        )
        .unwrap();
    assert!(changes.forks.contains(&scope));
    (
        Arc::new(Mutex::new(engine)),
        Rc::new(RefCell::new(server)),
        scope,
    )
}

#[gpui_kit::test]
fn shows_a_fork_and_dismisses_it_only_after_confirmation(cx: &mut TestAppContext) {
    init(cx);
    let (engine, server, scope) = forked();
    let shared = engine.clone();
    let backend = Rc::new(Backend::local(
        engine.clone(),
        "https://refmd.test",
        move || {
            server
                .borrow_mut()
                .sync(&mut shared.lock().unwrap())
                .unwrap();
        },
    ));
    let (handle, _workbench) = cx.update(|cx| {
        gpui_kit::open_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    });
    cx.run_until_parked();

    // The banner explains, and the details name the workspace.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("fork-review").is_some(), "banner shown");
        window.click("fork-review", cx);
        window.render_frame(cx);
        window.click("fork-dismiss-0", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    // Asking is not dismissing.
    assert!(engine.lock().unwrap().is_forked(scope).unwrap());

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(!engine.lock().unwrap().is_forked(scope).unwrap());
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("fork-review").is_none(), "banner gone");
    })
    .unwrap();
}
