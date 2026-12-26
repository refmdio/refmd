//! Offline use on the desktop (requirement 2.4): documents open, change,
//! and are created without a connection, and merge with others' changes
//! when it returns; membership, roles, share links, and devices wait for it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use futures::FutureExt as _;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, TestAppContext};
use refmd_engine::document::KIND_MARKDOWN;
use refmd_engine::session::{SessionEvent, SyncStatus, tokio_mpsc};
use refmd_engine::store::{DatabaseKey, Store};
use refmd_engine::testing::LocalServer;
use refmd_engine::{Engine, Id};

use super::super::backend::Backend;
use super::super::workbench::Workbench;
use super::{init, window_options};
use crate::shared::manage::{Manage, ShareLevel};

fn engine() -> Arc<Mutex<Engine>> {
    Arc::new(Mutex::new(
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap(),
    ))
}

#[gpui_kit::test]
fn documents_work_offline_and_merge_while_membership_waits_for_a_connection(
    cx: &mut TestAppContext,
) {
    init(cx);
    let server = Rc::new(RefCell::new(LocalServer::default()));
    let sync = |engine: &Arc<Mutex<Engine>>| {
        server
            .borrow_mut()
            .sync(&mut engine.lock().unwrap())
            .unwrap()
    };
    let (alice, bob) = (engine(), engine());
    alice.lock().unwrap().create_account(1).unwrap();
    let b = bob.lock().unwrap().create_account(1).unwrap().account;
    sync(&alice);
    sync(&bob);
    {
        let records = bob.lock().unwrap().account_records(b).unwrap();
        let mut alice = alice.lock().unwrap();
        for record in records {
            alice.add_account_record(b, &record).unwrap();
        }
    }
    let workspace = alice.lock().unwrap().create_workspace("Team", 2).unwrap();
    sync(&alice);
    let (plan, editor) = {
        let mut engine = alice.lock().unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(workspace, plan, "Intro\n", 3)
            .unwrap();
        let editor = engine
            .roles(workspace)
            .unwrap()
            .into_iter()
            .find(|(_, name, _)| name == "Editor")
            .unwrap()
            .0;
        let log = engine.account_log(&b).unwrap().clone();
        engine.add_member(workspace, &log, editor, 3).unwrap();
        (plan, editor)
    };
    sync(&alice);
    sync(&bob);
    sync(&bob);
    assert_eq!(
        bob.lock().unwrap().document_text(workspace, plan).unwrap(),
        "Intro\n"
    );

    // Alice's desktop sends changes only while the network is there.
    let network = Rc::new(Cell::new(true));
    let (events, receiver) = tokio_mpsc::unbounded_channel();
    let backend = {
        let (server, shared, network) = (server.clone(), alice.clone(), network.clone());
        Rc::new(
            Backend::local(alice.clone(), "https://refmd.test", move || {
                if network.get() {
                    server
                        .borrow_mut()
                        .sync(&mut shared.lock().unwrap())
                        .unwrap();
                }
            })
            .with_events(receiver),
        )
    };
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // The connection goes.
    network.set(false);
    events
        .send(SessionEvent::Status(SyncStatus::Offline(
            "no network".into(),
        )))
        .unwrap();
    cx.run_until_parked();

    // Documents open, change, and are created offline.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(plan.into(), window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();
    let document = cx.read(|cx| workbench.read(cx).editor().unwrap().clone());
    cx.update_window(handle, |_, window, cx| {
        document.update(cx, |editor, cx| {
            editor.replace_text("Intro\nAlice\n".into(), window, cx);
            editor.save_now(cx);
        })
    })
    .unwrap();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| workbench.new_document(window, cx))
    })
    .unwrap();
    cx.run_until_parked();
    let created: Vec<Id> = alice
        .lock()
        .unwrap()
        .documents(workspace)
        .unwrap()
        .into_iter()
        .map(|document| document.resource)
        .filter(|resource| *resource != plan)
        .collect();
    assert_eq!(created.len(), 1, "a document is created offline");
    assert_eq!(
        alice
            .lock()
            .unwrap()
            .document_text(workspace, plan)
            .unwrap(),
        "Intro\nAlice\n"
    );

    // Meanwhile Bob changes the same document.
    bob.lock()
        .unwrap()
        .set_document_text(workspace, plan, "Bob\nIntro\n", 4)
        .unwrap();
    sync(&bob);

    // Changes to membership, roles, share links, and devices are refused
    // with a message saying they need a connection, and the panels say so.
    let needs = crate::i18n::tr("offline.needs_connection").to_string();
    let refused = [
        backend
            .invite(workspace.into(), "carol@example.com".into(), editor.into())
            .now_or_never()
            .unwrap()
            .map(|_| ()),
        backend
            .change_member_role(workspace.into(), b.into(), editor.into())
            .now_or_never()
            .unwrap(),
        backend
            .remove_member(workspace.into(), b.into())
            .now_or_never()
            .unwrap(),
        backend
            .create_share_link_with(
                workspace.into(),
                plan.into(),
                ShareLevel::View,
                Default::default(),
            )
            .now_or_never()
            .unwrap()
            .map(|_| ()),
        backend
            .deny_enrollment("AAAA".into())
            .now_or_never()
            .unwrap(),
        backend
            .remove_device(Id([9; 16]).into(), None)
            .now_or_never()
            .unwrap(),
    ];
    for result in refused {
        assert_eq!(result, Err(needs.clone()));
    }
    assert!(super::member_of(&alice, workspace, b));
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| workbench.open_members(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("offline-notice").visible());
    })
    .unwrap();

    // The connection returns: the session sends what was saved offline,
    // and receives Bob's change, which merges with Alice's.
    network.set(true);
    events
        .send(SessionEvent::Status(SyncStatus::Online))
        .unwrap();
    let changes = sync(&alice);
    assert!(changes.documents.contains(&(workspace, plan)));
    events.send(SessionEvent::Changed(changes)).unwrap();
    sync(&bob);
    cx.run_until_parked();
    for engine in [&alice, &bob] {
        assert_eq!(
            engine
                .lock()
                .unwrap()
                .document_text(workspace, plan)
                .unwrap(),
            "Bob\nIntro\nAlice\n"
        );
    }
    assert!(
        bob.lock()
            .unwrap()
            .documents(workspace)
            .unwrap()
            .iter()
            .any(|document| document.resource == created[0]),
        "the document created offline reaches Bob"
    );
    let shown = cx.read(|cx| document.read(cx).body().read(cx).value().to_string());
    assert_eq!(shown, "Bob\nIntro\nAlice\n");

    // Online, the panels no longer warn, and a share link can be made.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("offline-notice").is_none());
    })
    .unwrap();
    assert!(
        backend
            .create_share_link_with(
                workspace.into(),
                plan.into(),
                ShareLevel::View,
                Default::default(),
            )
            .now_or_never()
            .unwrap()
            .is_ok()
    );
}
