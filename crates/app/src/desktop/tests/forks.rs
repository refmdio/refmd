//! The fork banner over the desktop's engine (threat model, C4).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use gpui_kit::test::TestWindowExt;
use gpui_kit::{AppContext as _, TestAppContext};
use refmd_engine::store::{DatabaseKey, Store};
use refmd_engine::testing::LocalServer;
use refmd_engine::{Engine, Scope, outbox};
use refmd_protocol::sync::{ObjectBatch, StoredObject};

use super::super::backend::Backend;
use super::super::workbench::Workbench;
use super::{init, window_options};

/// An engine that detected a fork of its account log: the server served a
/// second record at a sequence number the engine had accepted.
fn forked() -> (Arc<Mutex<Engine>>, Rc<RefCell<LocalServer>>, Scope) {
    let mut engine =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    let created = engine.create_account(1).unwrap();
    let account = created.account;
    let mut server = LocalServer::default();
    server.sync(&mut engine).unwrap();
    engine.create_workspace("Notes", 2).unwrap();
    server.sync(&mut engine).unwrap();
    let scope = Scope::Account(account);

    // Two devices restore on the same account sequence number, producing two
    // distinct valid records at the same sequence number.
    let mut submissions = Vec::new();
    for ts in [3, 4] {
        let mut dev =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        dev.prepare_device(account).unwrap();
        server.sync(&mut dev).unwrap();
        dev.restore_with_recovery_key(&created.recovery_key, ts)
            .unwrap();
        let queued = outbox::pending(dev.store().connection(), scope)
            .unwrap()
            .remove(0);
        submissions.push(queued.submission);
    }
    assert!(server.submit(scope, &submissions[0]));
    server.sync(&mut engine).unwrap();
    let changes = engine
        .ingest(
            scope,
            &ObjectBatch {
                objects: vec![StoredObject {
                    position: 90,
                    stored: 20,
                    object: submissions[1].objects[0].clone(),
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
    let (handle, _workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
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
