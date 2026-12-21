//! Headless UI tests of the desktop client.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    AppContext as _, Bounds, Entity, TestAppContext, WindowBounds, WindowOptions, px, size,
};
use refmd_engine::keystore::MemoryKeyStorage;
use refmd_engine::session::{Paths, SessionOptions, auth};
use refmd_engine::store::{DatabaseKey, Store};
use refmd_engine::testing::LocalServer;
use refmd_engine::{Changes, Engine};

use super::backend::Backend;
use super::workbench::Workbench;
use super::{Platform, RefmdApp};

/// Initializes GPUI Kit with reduced motion, so that sheets and dialogs are
/// in place in the first frame.
pub(super) fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
}

pub(super) fn window_options() -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Default::default(),
            size(px(1100.), px(760.)),
        ))),
        ..Default::default()
    }
}

#[gpui_kit::test]
fn sign_in_checks_the_server_address(cx: &mut TestAppContext) {
    init(cx);
    let directory = tempfile::tempdir().unwrap();
    let platform = Platform {
        options: Some(SessionOptions {
            paths: Paths::at(directory.path()),
            keys: Arc::new(MemoryKeyStorage::default()),
            client: auth::DESKTOP_CLIENT,
        }),
        default_server: String::new(),
    };
    let (handle, app) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| RefmdApp::new(platform, window, cx))
        })
        .expect("open test window")
    };
    let error = |cx: &mut TestAppContext, app: &Entity<RefmdApp>| {
        cx.read(|cx| {
            app.read(cx)
                .sign_in()
                .and_then(|view| view.read(cx).error().map(|error| error.to_string()))
        })
    };

    // The address field has focus when the screen opens, so the address can
    // be typed at once.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("server-address").visible());
        window.input("x", cx);
    })
    .unwrap();
    let typed = cx.read(|cx| {
        app.read(cx)
            .sign_in()
            .map(|view| view.read(cx).server_text(cx))
    });
    assert_eq!(typed.as_deref(), Some("x"));
    cx.update_window(handle, |_, window, cx| {
        window.press("backspace", cx);
        window.click("sign-in", cx);
    })
    .unwrap();
    assert_eq!(
        error(cx, &app).as_deref(),
        Some("Enter the address of your RefMD server.")
    );

    cx.update_window(handle, |_, window, cx| {
        window.click("server-address", cx);
        window.input("http://refmd.example", cx);
        window.press("enter", cx);
    })
    .unwrap();
    let message = error(cx, &app).unwrap();
    assert!(message.starts_with("Check the server address"), "{message}");
}

/// An account whose engine synchronizes with a server held in memory after
/// every local change.
pub(super) fn local_backend() -> (Rc<Backend>, Arc<Mutex<Engine>>) {
    let mut engine =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    engine.create_account(1).unwrap();
    let server = Rc::new(RefCell::new(LocalServer::default()));
    server.borrow_mut().sync(&mut engine).unwrap();
    let engine = Arc::new(Mutex::new(engine));
    let shared = engine.clone();
    let backend = Backend::local(engine.clone(), "https://refmd.test", move || {
        server
            .borrow_mut()
            .sync(&mut shared.lock().unwrap())
            .unwrap();
    });
    (Rc::new(backend), engine)
}

#[gpui_kit::test]
fn an_invited_account_without_workspaces_is_told_it_will_be_added(cx: &mut TestAppContext) {
    init(cx);
    let (backend, engine) = local_backend();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let hint = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.find("empty-hint").label().map(str::to_owned)
        })
        .unwrap()
    };
    assert_eq!(
        hint(cx).as_deref(),
        Some(crate::i18n::tr("workbench.no_workspaces_hint").as_ref())
    );
    // The server says an invitation waits for this account.
    engine.lock().unwrap().set_waiting_invitations(1).unwrap();
    cx.update(|cx| workbench.update(cx, |workbench, cx| workbench.refresh_lists(cx)));
    cx.run_until_parked();
    assert_eq!(
        hint(cx).as_deref(),
        Some(crate::i18n::tr("workbench.invited_hint").as_ref())
    );
}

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
pub(super) struct Shared {
    server: Rc<RefCell<LocalServer>>,
}

impl Shared {
    pub(super) fn new() -> Self {
        Self {
            server: Rc::new(RefCell::new(LocalServer::default())),
        }
    }

    pub(super) fn engine(&self) -> Arc<Mutex<Engine>> {
        Arc::new(Mutex::new(
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap(),
        ))
    }

    pub(super) fn sync(&self, engine: &Arc<Mutex<Engine>>) -> Changes {
        self.server
            .borrow_mut()
            .sync(&mut engine.lock().unwrap())
            .unwrap()
    }

    /// A backend that sends local changes to the shared server.
    pub(super) fn backend(&self, engine: &Arc<Mutex<Engine>>) -> Backend {
        let server = self.server.clone();
        let shared = engine.clone();
        Backend::local(engine.clone(), "https://refmd.test", move || {
            server
                .borrow_mut()
                .sync(&mut shared.lock().unwrap())
                .unwrap();
        })
    }
}

/// Lets `new` ask to join the account and `full` answer, as their sessions
/// do, and returns the emoji the new device shows and the prompts `full`'s
/// session reports, as the workbench receives them.
fn ask_to_join(
    shared: &Shared,
    full: &Arc<Mutex<refmd_engine::Engine>>,
    new: &Arc<Mutex<refmd_engine::Engine>>,
) -> ([u8; 7], crate::shared::model::BackendEvent) {
    use refmd_engine::Enrolling;
    use refmd_engine::session::SessionEvent;
    // The server stores the request now, as the prompt's time limit counts
    // from then.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    shared.server.borrow_mut().set_clock(now);
    new.lock()
        .unwrap()
        .request_enrollment("Laptop", now)
        .unwrap();
    shared.sync(new);
    shared.sync(full);
    full.lock().unwrap().answer_enrollment_requests(1).unwrap();
    shared.sync(full);
    shared.sync(new);
    let Enrolling::Compare { emoji } = new.lock().unwrap().enrollment_progress(1).unwrap() else {
        panic!("the new device shows the emoji");
    };
    shared.sync(new);
    shared.sync(full);
    let prompts = full.lock().unwrap().enrollment_prompts(1).unwrap();
    let event = super::backend::shared_backend::translate(SessionEvent::EnrollmentPrompts(prompts))
        .expect("an event");
    (emoji, event)
}

/// The names of `emoji`, as the prompt's label reads them.
fn emoji_label(emoji: &[u8; 7]) -> String {
    emoji
        .iter()
        .map(|index| crate::shared::enrollment::emoji_name(*index).to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

#[gpui_kit::test]
fn a_device_that_asks_to_join_is_approved_from_a_prompt(cx: &mut TestAppContext) {
    use refmd_engine::Enrolling;

    init(cx);
    let shared = Shared::new();
    let alice = shared.engine();
    let account = alice.lock().unwrap().create_account(1).unwrap().account;
    shared.sync(&alice);
    let laptop = shared.engine();
    laptop.lock().unwrap().prepare_device(account).unwrap();
    shared.sync(&laptop);

    let backend = Rc::new(shared.backend(&alice));
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // Nothing was done on this device: the prompt opens when the request
    // arrives, with the emoji the new device shows.
    let (emoji, event) = ask_to_join(&shared, &alice, &laptop);
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| workbench.on_event(event, window, cx));
        window.render_frame(cx);
        assert_eq!(
            window.find("enrollment-emoji").label(),
            Some(emoji_label(&emoji).as_str())
        );
        // The seven emoji are one row with aligned tops, as on the new
        // device, whatever their names' lengths.
        let tops: Vec<_> = (0..7usize)
            .map(|position| {
                window
                    .find(("enrollment-emoji-cell", position))
                    .bounds()
                    .origin
                    .y
            })
            .collect();
        assert!(tops.iter().all(|top| *top == tops[0]), "{tops:?}");
        window.click("enrollment-approve", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("enrollment-error").is_none());
    })
    .unwrap();
    shared.sync(&alice);
    shared.sync(&laptop);
    assert_eq!(
        laptop.lock().unwrap().enrollment_progress(3).unwrap(),
        Enrolling::Enrolled
    );
    assert!(cx.read(|cx| workbench.read(cx).enrollment_prompt.is_none()));
}

/// A new device that gives up and asks again, from scratch, leaves its first
/// request open until it expires. The prompt shows the newer request at
/// once, in place of the first, and approving it adds the device that waits;
/// a prompt the user closed without deciding stays closed, and a newer
/// request opens again (sync, section 11.2).
#[gpui_kit::test]
fn a_new_request_after_one_given_up_prompts_at_once(cx: &mut TestAppContext) {
    use refmd_engine::Enrolling;

    init(cx);
    let shared = Shared::new();
    let alice = shared.engine();
    let account = alice.lock().unwrap().create_account(1).unwrap().account;
    shared.sync(&alice);
    let new_device = |shared: &Shared| {
        let device = shared.engine();
        device.lock().unwrap().prepare_device(account).unwrap();
        shared.sync(&device);
        device
    };
    let backend = Rc::new(shared.backend(&alice));
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let shown = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window
                .try_find("enrollment-emoji")
                .and_then(|emoji| emoji.label().map(str::to_owned))
        })
        .unwrap()
    };
    // Delivers an event and runs what it started. The test executor
    // advances no timer by itself, so a prompt shown afterwards was shown
    // on the event itself, without waiting.
    let deliver = |cx: &mut TestAppContext, event| {
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |workbench, cx| workbench.on_event(event, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
    };

    let first = new_device(&shared);
    let (first_emoji, event) = ask_to_join(&shared, &alice, &first);
    deliver(cx, event);
    assert_eq!(shown(cx), Some(emoji_label(&first_emoji)));
    // The emoji take focus, with what to do with them, and each is a node
    // of its own, so that a screen reader reads them.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let row = window.find("enrollment-emoji");
        assert_eq!(row.focused(), Some(true));
        assert_eq!(
            row.description(),
            Some(&*crate::i18n::tr("enrollment.check_emoji"))
        );
        for (position, index) in first_emoji.iter().enumerate() {
            let cell = window.find(("enrollment-emoji-cell", position));
            assert_eq!(
                cell.label(),
                Some(&*crate::shared::enrollment::emoji_name(*index))
            );
        }
    })
    .unwrap();

    // The first device gives up; another asks. Its prompt replaces the
    // first one at once.
    drop(first);
    let second = new_device(&shared);
    let (second_emoji, event) = ask_to_join(&shared, &alice, &second);
    deliver(cx, event);
    assert_eq!(shown(cx), Some(emoji_label(&second_emoji)));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("enrollment-approve", cx);
    })
    .unwrap();
    cx.run_until_parked();
    shared.sync(&alice);
    shared.sync(&second);
    assert_eq!(
        second.lock().unwrap().enrollment_progress(3).unwrap(),
        Enrolling::Enrolled
    );

    // A third device asks; the user closes its prompt without deciding.
    let third = new_device(&shared);
    let (third_emoji, event) = ask_to_join(&shared, &alice, &third);
    deliver(cx, event.clone());
    assert_eq!(shown(cx), Some(emoji_label(&third_emoji)));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(shown(cx), None);
    deliver(cx, event);
    assert_eq!(shown(cx), None, "a closed prompt stays closed");
    // A fourth request opens again.
    let fourth = new_device(&shared);
    let (fourth_emoji, event) = ask_to_join(&shared, &alice, &fourth);
    deliver(cx, event);
    assert_eq!(shown(cx), Some(emoji_label(&fourth_emoji)));
}

#[gpui_kit::test]
fn emoji_that_do_not_match_deny_the_request(cx: &mut TestAppContext) {
    use refmd_engine::Enrolling;

    init(cx);
    let shared = Shared::new();
    let alice = shared.engine();
    let account = alice.lock().unwrap().create_account(1).unwrap().account;
    shared.sync(&alice);
    let laptop = shared.engine();
    laptop.lock().unwrap().prepare_device(account).unwrap();
    shared.sync(&laptop);
    let backend = Rc::new(shared.backend(&alice));
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    let (_, event) = ask_to_join(&shared, &alice, &laptop);
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| workbench.on_event(event, window, cx));
        window.render_frame(cx);
        window.click("enrollment-deny", cx);
    })
    .unwrap();
    cx.run_until_parked();
    // Signing out every device is offered where it is possible, not forced.
    let can_sign_out = crate::shared::manage::Manage::can_sign_out_everywhere(&*backend);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.try_find("enrollment-sign-out-all").is_some(),
            can_sign_out
        );
        window.click("enrollment-close", cx);
    })
    .unwrap();
    cx.run_until_parked();
    shared.sync(&alice);
    shared.sync(&laptop);
    assert_eq!(
        laptop.lock().unwrap().enrollment_progress(3).unwrap(),
        Enrolling::Declined
    );
    assert!(
        alice
            .lock()
            .unwrap()
            .enrollment_prompts(3)
            .unwrap()
            .is_empty()
    );
}

#[gpui_kit::test]
fn a_new_device_restores_the_account_with_the_recovery_key(cx: &mut TestAppContext) {
    use refmd_engine::Enrolling;
    use refmd_engine::session::{SessionEvent, tokio_mpsc};

    init(cx);
    let shared = Shared::new();
    let alice = shared.engine();
    let created = alice.lock().unwrap().create_account(1).unwrap();
    shared.sync(&alice);
    let phone = shared.engine();
    phone
        .lock()
        .unwrap()
        .prepare_device(created.account)
        .unwrap();
    shared.sync(&phone);
    let (events, receiver) = tokio_mpsc::unbounded_channel();
    let backend = Rc::new(shared.backend(&phone).with_events(receiver));

    let platform = Platform {
        options: None,
        default_server: String::new(),
    };
    let (handle, app) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| RefmdApp::new(platform, window, cx))
        })
        .expect("open test window")
    };
    cx.update_window(handle, |_, window, cx| {
        app.update(cx, |app, cx| app.show_enroll(backend.clone(), window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("use-recovery-key", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("0000-0000", cx);
        window.click("restore-account", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("enroll-error").visible());
        window.click("recovery-key-input", cx);
        window.press("ctrl-a", cx);
        window.input(&created.recovery_key, cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(backend.is_full_device());
    // The session reports the device as added, and the workbench opens.
    events
        .send(SessionEvent::Enrollment(Enrolling::Enrolled))
        .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| app.read(cx).workbench().is_some()));
}

#[gpui_kit::test]
fn a_new_device_offers_to_start_over_only_after_the_user_confirms(cx: &mut TestAppContext) {
    use super::enroll::{EnrollEvent, EnrollView};

    init(cx);
    let shared = Shared::new();
    let alice = shared.engine();
    let created = alice.lock().unwrap().create_account(1).unwrap();
    shared.sync(&alice);
    let phone = shared.engine();
    phone
        .lock()
        .unwrap()
        .prepare_device(created.account)
        .unwrap();
    let backend = Rc::new(shared.backend(&phone));
    let resets = Rc::new(std::cell::RefCell::new(Vec::new()));
    let (handle, _view) = {
        let resets = resets.clone();
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            let view = cx.new(|cx| EnrollView::new(backend, window, cx));
            cx.subscribe(&view, move |_, event, _| {
                if let EnrollEvent::Reset(name) = event {
                    resets.borrow_mut().push(name.clone());
                }
            })
            .detach();
            view
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("use-recovery-key", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("lost-everything", cx);
    })
    .unwrap();
    cx.run_until_parked();
    // The warning says what is lost; nothing happens until the word is typed.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("reset-account").visible());
        window.click("reset-start", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(resets.borrow().is_empty());
    // Typing the confirmation word alone is not enough without a display name.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("reset-confirm", cx);
        window.input("reset", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("reset-start", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(resets.borrow().is_empty());
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("reset-display-name", cx);
        window.input("Alice", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("reset-start", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(resets.borrow().as_slice(), &["Alice".to_owned()]);
    // Going back leaves the device waiting to be added.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("reset-cancel", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("reset-account").is_none());
        assert!(window.find("restore-account").visible());
    })
    .unwrap();
}

/// Teaches one engine another's account log, as an account lookup does.
fn learn(engine: &Arc<Mutex<Engine>>, other: &Arc<Mutex<Engine>>) {
    let other = other.lock().unwrap();
    let account = other.account().unwrap().unwrap();
    let mut engine = engine.lock().unwrap();
    for record in other.account_records(account).unwrap() {
        engine.add_account_record(account, &record).unwrap();
    }
}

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

pub(super) fn member_of(
    engine: &Arc<Mutex<Engine>>,
    workspace: refmd_engine::Id,
    account: refmd_engine::Id,
) -> bool {
    engine
        .lock()
        .unwrap()
        .workspace(&workspace)
        .unwrap()
        .current_state()
        .members
        .contains_key(&account)
}

#[gpui_kit::test]
fn moves_trashes_restores_and_purges_documents(cx: &mut TestAppContext) {
    use refmd_engine::document::{KIND_FOLDER, KIND_MARKDOWN};

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let (folder, plan) = {
        let mut engine = engine.lock().unwrap();
        let folder = engine
            .create_document(workspace, "Projects", KIND_FOLDER, None, 3)
            .unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        (folder, plan)
    };
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    let parent = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            workbench
                .read(cx)
                .documents()
                .iter()
                .find(|document| document.resource == crate::shared::ItemId::from(plan))
                .and_then(|document| document.parent)
        })
    };

    // Move the open document into the folder.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(crate::shared::ItemId::from(plan), window, cx)
        });
        window.render_frame(cx);
        crate::shared::choose_menu_item(
            window,
            "document-menu",
            &crate::i18n::tr("tree.move_menu"),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find(("move-target", 1usize)).label(),
            Some("Projects")
        );
        window.click(("move-target", 1usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(parent(cx), Some(crate::shared::ItemId::from(folder)));

    // Rename the folder from its view.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(crate::shared::ItemId::from(folder), window, cx)
        });
        window.render_frame(cx);
        window.click("folder-name", cx);
        window.press("ctrl-a", cx);
        window.input("Archive", cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| {
        workbench
            .read(cx)
            .documents()
            .iter()
            .any(|document| document.title == "Archive")
    }));

    // Trash the folder: the document beneath it goes with it.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("trash-document", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| workbench.read(cx).documents().is_empty()));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::open_workspace_page(window, &crate::i18n::tr("tree.trash"), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("restore-document", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(parent(cx), Some(crate::shared::ItemId::from(folder)));

    // Trash the document and delete it permanently after confirmation.
    cx.update_window(handle, |_, window, cx| {
        gpui_kit::component::WindowExt::close_dialog(window, cx);
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(crate::shared::ItemId::from(plan), window, cx)
        });
        window.render_frame(cx);
        crate::shared::choose_menu_item(
            window,
            "document-menu",
            &crate::i18n::tr("tree.move_to_trash"),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    // Its tab closes with it.
    assert!(cx.read(|cx| {
        workbench
            .read(cx)
            .editing
            .layout
            .tabs()
            .iter()
            .all(|(_, _, tab)| {
                tab.document().map(|(_, resource)| resource)
                    != Some(crate::shared::ItemId::from(plan))
            })
    }));
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| workbench.show_trash(window, cx));
        window.render_frame(cx);
        window.click(("purge-document", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let events: Vec<String> = engine
        .lock()
        .unwrap()
        .pending_requests()
        .unwrap()
        .into_iter()
        .map(|request| request.event)
        .collect();
    assert_eq!(events.last().map(String::as_str), Some("purge"));
}

/// After a dialog opened from a menu closes, the focus it had nowhere to
/// return to comes back to the workbench, so that shortcuts keep working.
#[gpui_kit::test]
fn shortcuts_work_after_a_dialog_from_a_menu_closes(cx: &mut TestAppContext) {
    use gpui_kit::component::WindowExt as _;
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    cx.update(crate::bind_keys);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let document = engine
        .lock()
        .unwrap()
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(crate::shared::ItemId::from(document), window, cx)
        });
        window.render_frame(cx);
        crate::shared::choose_menu_item(
            window,
            "document-menu",
            &crate::i18n::tr("tree.move_menu"),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.has_active_dialog(cx));
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
        window.press("ctrl-p", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        assert!(window.has_active_dialog(cx), "the palette did not open");
    })
    .unwrap();
}

#[gpui_kit::test]
fn previews_documents_with_rendered_math(cx: &mut TestAppContext) {
    use refmd_engine::document::KIND_MARKDOWN;

    use super::preview::Renderers;

    if super::preview::module("refmd_plugin_math").is_none() {
        return;
    }

    init(cx);
    cx.update(crate::bind_keys);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let source = "x^2 + y^2 = z^2";
    let document = {
        let mut engine = engine.lock().unwrap();
        let document = engine
            .create_document(workspace, "Formulas", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(
                workspace,
                document,
                &format!("# Pythagoras\n\n```math\n{source}\n```\n"),
                3,
            )
            .unwrap();
        document
    };
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(crate::shared::ItemId::from(document), window, cx)
        });
        window.render_frame(cx);
        window.click(("toggle-reading", 1u64), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    assert!(cx.read(|cx| workbench.read(cx).preview().is_some()));

    // The plugin renders on its own thread.
    let renderers = cx.update(Renderers::global);
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let outcome = loop {
        if let Some(outcome) = renderers
            .rendered("math", &format!("{source}\n"), false)
            .or_else(|| renderers.rendered("math", source, false))
        {
            break outcome;
        }
        assert!(std::time::Instant::now() < deadline, "no rendering");
        std::thread::sleep(Duration::from_millis(50));
    };
    let built = super::preview::module("refmd_plugin_math").is_some();
    match outcome {
        Ok((width, height)) => assert!(width > 10. && height > 5., "{width}×{height}"),
        Err(error) if !built => assert!(error.contains("build the official plugins"), "{error}"),
        Err(error) => panic!("rendering failed: {error}"),
    }

    // The keyboard returns to the text.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("ctrl-e", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| workbench.read(cx).preview().is_none()));
}

#[gpui_kit::test]
fn shares_a_document_by_link_and_revokes_it(cx: &mut TestAppContext) {
    use refmd_engine::document::KIND_MARKDOWN;
    use refmd_protocol::keys::ShareLinkUrl;

    init(cx);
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
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(crate::shared::ItemId::from(plan), window, cx)
        });
        window.render_frame(cx);
        window.click("share-document", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        // Publishing needs the server, which this test has none of.
        assert!(window.try_find("publish-document").is_none());
        window.click(("share-level-option", 2usize), cx);
        window.click("create-link", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let panel = cx.read(|cx| workbench.read(cx).share_panel().unwrap().clone());
    let links = cx.read(|cx| panel.read(cx).links().to_vec());
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].level, crate::shared::manage::ShareLevel::Edit);
    // The link is on the clipboard, with its secret in the fragment.
    let copied = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap();
    let parsed = ShareLinkUrl::parse(&copied).unwrap();
    assert_eq!(parsed.host, "refmd.test");
    assert_eq!(parsed.link, refmd_engine::Id::from(links[0].link));

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("revoke-link", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    // Revoking asks first.
    assert_eq!(cx.read(|cx| panel.read(cx).links().len()), 1);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| panel.read(cx).links().is_empty()));
    assert!(
        engine
            .lock()
            .unwrap()
            .share_links(workspace)
            .unwrap()
            .is_empty()
    );
}

#[gpui_kit::test]
fn removes_a_full_device_with_the_recovery_key(cx: &mut TestAppContext) {
    init(cx);
    let shared = Shared::new();
    let desktop = shared.engine();
    let created = desktop.lock().unwrap().create_account(1).unwrap();
    shared.sync(&desktop);
    let lost = shared.engine();
    lost.lock()
        .unwrap()
        .prepare_device(created.account)
        .unwrap();
    shared.sync(&lost);
    lost.lock()
        .unwrap()
        .restore_with_recovery_key(&created.recovery_key, 2)
        .unwrap();
    shared.sync(&lost);
    shared.sync(&desktop);
    let lost_id = lost.lock().unwrap().devices().unwrap()[0].device;

    let backend = Rc::new(shared.backend(&desktop));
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
    let index = cx.read(|cx| {
        panel
            .read(cx)
            .devices()
            .iter()
            .position(|device| device.device == lost_id.into())
            .unwrap()
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("manage-devices", cx);
        window.render_frame(cx);
        window.click(("remove-device", index), cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| panel.read(cx).removing()),
        Some(lost_id.into())
    );
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("revoke-recovery-key", cx);
        window.input(&created.recovery_key, cx);
        window.click("confirm-remove-device", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| panel.read(cx).removing()), None);
    let revoked = cx.read(|cx| {
        panel
            .read(cx)
            .devices()
            .iter()
            .find(|device| device.device == lost_id.into())
            .unwrap()
            .revoked
    });
    assert!(revoked);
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

/// Clicks the item `label` of the menu a button opens.
fn choose_from_menu(
    window: &mut gpui_kit::Window,
    trigger: gpui_kit::ElementId,
    label: &str,
    cx: &mut gpui_kit::App,
) {
    use gpui_kit::test::{TestEventExt as _, TestQueryExt as _};
    window.render_frame(cx);
    window.click(trigger, cx);
    window.render_frame(cx);
    let item = window
        .find_all_by_label(label)
        .into_iter()
        .find(|item| item.role() == Some(gpui_kit::Role::MenuItem))
        .expect("the menu item")
        .bounds()
        .center();
    window.pointer_down(item, gpui_kit::MouseButton::Left, cx);
    window.pointer_up(item, gpui_kit::MouseButton::Left, cx);
}

/// A thread is started on the selected text from the comments in the right
/// sidebar, which marks the text, shows it when the thread is picked, and
/// takes a reply, an edit of one's own comment, resolving, reopening, and a
/// deletion.
#[gpui_kit::test]
fn comments_on_selected_text_from_the_sidebar(cx: &mut TestAppContext) {
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let plan = {
        let mut engine = engine.lock().unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(workspace, plan, "First line\nShip the client", 3)
            .unwrap();
        plan
    };
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(crate::shared::ItemId::from(plan), window, cx)
        });
        window.render_frame(cx);
        window.click("toggle-comments", cx);
    })
    .unwrap();
    cx.run_until_parked();
    // "Ship" selected, a thread is started on it from the sidebar.
    let editor = cx.read(|cx| workbench.read(cx).editor().unwrap().clone());
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |editor, cx| editor.reveal(11..15, window, cx));
        window.render_frame(cx);
        window.click("add-comment", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("Which release?", cx);
        window.press("ctrl-enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let view = cx.read(|cx| workbench.read(cx).comments_view().unwrap().clone());
    let threads = cx.read(|cx| view.read(cx).threads().to_vec());
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].comments[0].text, "Which release?");
    assert_eq!(threads[0].range, Some(11..15));
    assert!(threads[0].comments[0].mine);
    // The text is marked.
    cx.read(|cx| assert_eq!(editor.read(cx).comment_ranges(cx), vec![11..15_usize]));

    // Picked elsewhere, the text shows selected again.
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |editor, cx| editor.reveal(0..5, window, cx));
        window.render_frame(cx);
        window.click(("show-thread", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(editor.read(cx).selected_chars(cx), Some(11..15));
        assert_eq!(view.read(cx).active(), Some(threads[0].thread));
    });

    // A reply, then an edit of the first comment.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("reply-to", 0usize), cx);
        window.render_frame(cx);
        window.input("1.0", cx);
        window.press("ctrl-enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        choose_from_menu(
            window,
            ("comment-actions", 0usize).into(),
            &crate::i18n::tr("comments.edit"),
            cx,
        );
        window.render_frame(cx);
        window.press("ctrl-a", cx);
        window.input("Which release, 1.0?", cx);
        window.press("ctrl-enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let threads = engine.lock().unwrap().comments(workspace, plan).unwrap();
    assert_eq!(threads[0].comments[1].text, "1.0");
    assert_eq!(threads[0].comments[0].text, "Which release, 1.0?");
    assert!(threads[0].comments[0].edited.is_some());

    // Resolved, the thread folds away and its text is no longer marked.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("resolve", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(engine.lock().unwrap().comments(workspace, plan).unwrap()[0].resolved);
    cx.read(|cx| assert!(editor.read(cx).comment_ranges(cx).is_empty()));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("toggle-resolved", cx);
        window.render_frame(cx);
        window.click(("resolve", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(!engine.lock().unwrap().comments(workspace, plan).unwrap()[0].resolved);

    // Deleting one's own comment asks first.
    cx.update_window(handle, |_, window, cx| {
        choose_from_menu(
            window,
            ("comment-actions", 1usize).into(),
            &crate::i18n::tr("common.delete"),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    let deleted = |engine: &Arc<Mutex<Engine>>| {
        engine.lock().unwrap().comments(workspace, plan).unwrap()[0].comments[1].deleted
    };
    assert!(!deleted(&engine));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(deleted(&engine));
}

#[gpui_kit::test]
fn attaches_an_image_and_shows_it_in_the_preview(cx: &mut TestAppContext) {
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let plan = engine
        .lock()
        .unwrap()
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    backend.changed();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("logo.svg");
    std::fs::write(
        &path,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20"/><script>alert(1)</script></svg>"#,
    )
    .unwrap();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(crate::shared::ItemId::from(plan), window, cx);
            workbench.attach_path(&path, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let text = engine
        .lock()
        .unwrap()
        .document_text(workspace, plan)
        .unwrap();
    // An image is inserted as a paragraph of its own.
    assert_eq!(text, "![logo.svg](./attachments/logo.svg)\n");
    let attachments = engine
        .lock()
        .unwrap()
        .document_attachments(workspace, plan)
        .unwrap();
    let attachment = *attachments.get("attachments/logo.svg").unwrap();
    assert!(
        engine
            .lock()
            .unwrap()
            .attachment_data(workspace, attachment)
            .unwrap()
            .is_some()
    );
    assert_eq!(engine.lock().unwrap().pending_chunks().unwrap().len(), 1);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("toggle-reading", 1u64), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    let preview = cx.read(|cx| workbench.read(cx).preview().unwrap().clone());
    assert!(cx.read(|cx| preview.read(cx).image_ready(attachment.into(), cx)));
}

/// An attached image among other text of a paragraph is drawn below the
/// text before it, not only an image alone in its paragraph.
#[gpui_kit::test]
fn shows_an_image_among_the_text_of_a_paragraph(cx: &mut TestAppContext) {
    use gpui_kit::test::TestQueryExt as _;
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let plan = engine
        .lock()
        .unwrap()
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    backend.changed();
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20"/></svg>"#;
    let (attachment, path) = engine
        .lock()
        .unwrap()
        .add_named_attachment(workspace, plan, "logo.svg", svg, 4)
        .unwrap();
    let link = crate::shared::preview::attachment_link("logo.svg", &path);
    engine
        .lock()
        .unwrap()
        .set_document_text(workspace, plan, &format!("See {link} and **this**.\n"), 5)
        .unwrap();
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(crate::shared::ItemId::from(plan), window, cx)
        });
        window.render_frame(cx);
        window.click(("toggle-reading", 1u64), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let image = window.find_by_label("logo.svg");
        assert_eq!(image.role(), Some(gpui_kit::Role::Image));
        assert!(image.visible());
    })
    .unwrap();
    let preview = cx.read(|cx| workbench.read(cx).preview().unwrap().clone());
    assert!(cx.read(|cx| preview.read(cx).image_ready(attachment.into(), cx)));
}

/// In rendered editing, a block the preview draws, such as an attached
/// image, lines up with the text blocks around it rather than taking the
/// preview page's padding again.
#[gpui_kit::test]
fn rendered_attachments_line_up_with_the_text(cx: &mut TestAppContext) {
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let plan = engine
        .lock()
        .unwrap()
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    let link = crate::shared::preview::attachment_link("logo.svg", "./attachments/logo.svg");
    engine
        .lock()
        .unwrap()
        .set_document_text(workspace, plan, &format!("Intro\n\n{link}\n"), 4)
        .unwrap();
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(crate::shared::ItemId::from(plan), window, cx);
            workbench.set_mode(crate::shared::layout::Mode::Rendered, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let block = window.find(("rendered-block", 1usize)).bounds();
        let content = window.find("preview-content").bounds();
        // The block's own inset only, its 2-pixel edge and 8-pixel padding,
        // and none of the preview page's: 24 pixels at the sides, and 16
        // above and below the one line the missing image leaves.
        assert_eq!(content.origin.x - block.origin.x, gpui_kit::px(10.));
        assert!(content.size.height < gpui_kit::px(32.), "{content:?}");
    })
    .unwrap();
}

#[gpui_kit::test]
fn shows_and_restores_a_past_version(cx: &mut TestAppContext) {
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let shared = Shared::new();
    let desktop = shared.engine();
    let created = desktop.lock().unwrap().create_account(1).unwrap();
    shared.sync(&desktop);
    let workspace = desktop
        .lock()
        .unwrap()
        .create_workspace("Notes", 2)
        .unwrap();
    shared.sync(&desktop);
    let plan = {
        let mut engine = desktop.lock().unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(workspace, plan, "First draft", 3)
            .unwrap();
        plan
    };
    shared.sync(&desktop);
    let first = desktop
        .lock()
        .unwrap()
        .document_versions(workspace, plan)
        .unwrap()[0];
    // A later edit from another device of the account: a version of its own.
    let laptop = shared.engine();
    laptop
        .lock()
        .unwrap()
        .prepare_device(created.account)
        .unwrap();
    shared.sync(&laptop);
    laptop
        .lock()
        .unwrap()
        .restore_with_recovery_key(&created.recovery_key, 4)
        .unwrap();
    shared.sync(&laptop);
    shared.sync(&laptop);
    laptop
        .lock()
        .unwrap()
        .set_document_text(workspace, plan, "Rewritten", 5)
        .unwrap();
    shared.sync(&laptop);
    shared.sync(&desktop);
    let engine = desktop.clone();
    let backend = Rc::new(shared.backend(&desktop));
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(crate::shared::ItemId::from(plan), window, cx)
        });
        window.render_frame(cx);
        crate::shared::choose_menu_item(
            window,
            "document-menu",
            &crate::i18n::tr("history.menu"),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    let panel = cx.read(|cx| workbench.read(cx).history_panel().unwrap().clone());
    let index = cx.read(|cx| {
        panel
            .read(cx)
            .versions()
            .iter()
            .position(|version| (version.peer, version.counter) == (first.peer, first.counter))
            .unwrap()
    });
    // Clicking the latest version immediately shows the diff against the previous version.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("version", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let panel = panel.read(cx);
        assert_eq!(
            panel.view_mode(),
            crate::shared::history::HistoryViewMode::Changes
        );
        assert_eq!(panel.shown_text(), Some("Rewritten"));
        let diff = panel
            .shown_diff()
            .expect("diff computed against predecessor");
        assert_eq!(diff.removed, 1);
        assert_eq!(diff.added, 1);
    });
    // Clicking the earliest version shows its initial lines as additions, and
    // switching to compare against current computes the diff from latest.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("version", index), cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| panel.read(cx).shown_text().map(str::to_owned))
            .as_deref(),
        Some("First draft")
    );
    cx.read(|cx| {
        let diff = panel
            .read(cx)
            .shown_diff()
            .expect("initial version diff computed");
        assert_eq!(diff.removed, 0);
        assert_eq!(diff.added, 1);
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("history-mode-current", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let panel = panel.read(cx);
        assert_eq!(
            panel.view_mode(),
            crate::shared::history::HistoryViewMode::VsCurrent
        );
        let diff = panel.shown_diff().expect("diff against current computed");
        assert_eq!(diff.removed, 1);
        assert_eq!(diff.added, 1);
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("history-mode-full", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let panel = panel.read(cx);
        assert_eq!(
            panel.view_mode(),
            crate::shared::history::HistoryViewMode::Full
        );
        assert!(panel.shown_diff().is_none());
        assert_eq!(panel.shown_text(), Some("First draft"));
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("restore-version", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        engine
            .lock()
            .unwrap()
            .document_text(workspace, plan)
            .unwrap(),
        "First draft"
    );
    let shown = cx.read(|cx| {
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
    assert_eq!(shown, "First draft");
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

#[gpui_kit::test]
fn shows_a_mention_and_opens_its_document(cx: &mut TestAppContext) {
    use refmd_engine::NotificationKind;
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let shared = Shared::new();
    let alice = shared.engine();
    alice.lock().unwrap().create_account(1).unwrap();
    shared.sync(&alice);
    let bob = shared.engine();
    let b = bob.lock().unwrap().create_account(1).unwrap().account;
    shared.sync(&bob);
    learn(&alice, &bob);
    let workspace = {
        let mut engine = alice.lock().unwrap();
        engine.remember_member_email(b, "bob@example.com").unwrap();
        engine.create_workspace("Team", 2).unwrap()
    };
    shared.sync(&alice);
    let plan = {
        let mut engine = alice.lock().unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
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
        plan
    };
    shared.sync(&alice);
    alice
        .lock()
        .unwrap()
        .post_comment(
            workspace,
            plan,
            None,
            None,
            "@bob@example.com please review",
            4,
        )
        .unwrap();
    shared.sync(&alice);
    shared.sync(&bob);
    shared.sync(&bob);

    let backend = Rc::new(shared.backend(&bob));
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| workbench.read(cx).unread_notifications()), 1);
    let panel = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            workbench.update(cx, |workbench, cx| workbench.open_notifications(window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    let (index, text) = cx.read(|cx| {
        let panel = panel.read(cx);
        let index = panel
            .items()
            .iter()
            .position(|item| item.kind == "mention")
            .unwrap();
        (index, panel.describe(&panel.items()[index]))
    });
    assert!(text.ends_with("mentioned you in Plan"), "{text}");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("open-notification", index), cx);
    })
    .unwrap();
    cx.run_until_parked();
    let opened = cx.read(|cx| {
        workbench
            .read(cx)
            .editor()
            .map(|editor| editor.read(cx).resource())
    });
    assert_eq!(opened, Some(crate::shared::ItemId::from(plan)));
    assert!(cx.read(|cx| workbench.read(cx).comments_shown()));
    assert!(
        bob.lock()
            .unwrap()
            .notifications()
            .unwrap()
            .iter()
            .any(|item| item.kind == NotificationKind::Mention && item.read)
    );
}

/// A module that holds only a plugin manifest.
fn manifest_module(manifest: &str) -> Vec<u8> {
    fn leb(mut value: usize, out: &mut Vec<u8>) {
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                out.push(byte);
                return;
            }
            out.push(byte | 0x80);
        }
    }
    let mut section = Vec::new();
    leb("refmd-plugin".len(), &mut section);
    section.extend_from_slice(b"refmd-plugin");
    section.extend_from_slice(manifest.as_bytes());
    let mut module = b"\0asm\x01\0\0\0".to_vec();
    module.push(0);
    leb(section.len(), &mut module);
    module.extend_from_slice(&section);
    module
}

/// Serves each module once, in order, over plain HTTP on the loopback
/// interface.
fn serve_modules(modules: Vec<Vec<u8>>) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for module in modules {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            let _ = socket.read(&mut request);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/wasm\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                module.len()
            );
            socket.write_all(head.as_bytes()).unwrap();
            socket.write_all(&module).unwrap();
        }
    });
    format!("http://{address}/board.wasm")
}

#[gpui_kit::test]
fn installs_a_plugin_from_an_address_and_updates_it(cx: &mut TestAppContext) {
    use refmd_plugins::capability::Capability;

    init(cx);
    let (backend, _) = local_backend();
    let first = r#"{"id":"org.example.board","name":"Board","version":"1.0.0","publisher":"Example","format":1,"capabilities":["documents:read"]}"#;
    let second = r#"{"id":"org.example.board","name":"Board","version":"1.1.0","publisher":"Example","format":1,"capabilities":["documents:read","notifications"]}"#;
    let address = serve_modules(vec![manifest_module(first), manifest_module(second)]);
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::open_settings_page(window, &crate::i18n::tr("plugins.personal_title"), cx);
    })
    .unwrap();
    cx.run_until_parked();
    let panel = cx.read(|cx| workbench.read(cx).plugins_panel().unwrap().clone());
    // Install, then From address…, opens a field for the address.
    cx.update_window(handle, |_, window, cx| {
        crate::shared::reveal(window, "install-plugin", cx);
        crate::shared::choose_menu_item(
            window,
            "install-plugin",
            &crate::i18n::tr("install.from_address"),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("not an address", cx);
        crate::shared::reveal(window, "plugin-address-install", cx);
        window.click("plugin-address-install", cx);
        window.render_frame(cx);
        assert!(window.try_find("plugin-address-error").is_some());
        window.click("plugin-address-input", cx);
        window.press("ctrl-a", cx);
        window.input(&address, cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let manager = backend.plugins();
    let installed = manager.plugin("org.example.board").unwrap();
    assert_eq!(installed.manifest.version, "1.0.0");
    assert_eq!(installed.record.source.as_deref(), Some(address.as_str()));
    manager
        .set_grant("org.example.board", Capability::ReadDocuments, true)
        .unwrap();

    // The update asks for more, which is not granted with it. (Check for
    // Update downloads from the recorded address.)
    cx.update_window(handle, |_, window, cx| {
        panel.update(cx, |panel, cx| panel.download(&address, window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let updated = manager.plugin("org.example.board").unwrap();
    assert_eq!(updated.manifest.version, "1.1.0");
    assert!(updated.record.grants.allows(&Capability::ReadDocuments));
    assert!(!updated.record.grants.allows(&Capability::Notifications));
}

#[gpui_kit::test]
fn recommends_a_plugin_and_installs_it_only_with_its_hash(cx: &mut TestAppContext) {
    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let board = manifest_module(
        r#"{"id":"org.example.board","name":"Board","version":"1.0.0","publisher":"Example","format":1}"#,
    );
    let other = manifest_module(
        r#"{"id":"org.example.other","name":"Other","version":"1.0.0","publisher":"Example","format":1}"#,
    );
    let board_hash = crate::shared::plugins::manager::hash_hex(&board);
    let address = serve_modules(vec![board.clone(), board, other]);
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // A member shares a third-party plugin in the workspace with its URL and SHA-384 hash.
    cx.update_window(handle, |_, _, cx| {
        workbench.update(cx, |wb, cx| {
            let mut cfg = wb.shared_plugins_for(workspace.into());
            cfg.set_enabled("org.example.board", true);
            cfg.set_source(
                "org.example.board",
                crate::shared::plugins::SharedPluginSource {
                    name: "Board".into(),
                    url: address.clone(),
                    hash: board_hash.clone(),
                },
            );
            wb.save_workspace_plugins(workspace.into(), cfg, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| {
        workbench
            .read(cx)
            .missing_shared_plugins()
            .iter()
            .any(|(id, _)| id == "org.example.board")
    }));

    // Members can install it from the shared-plugins flow, verified against its SHA-384 hash.
    let workbench_backend = backend.clone();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.install_shared_plugin(address.clone(), board_hash.clone(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(
        workbench_backend
            .plugins()
            .plugin("org.example.board")
            .is_some()
    );
    assert!(!cx.read(|cx| {
        workbench
            .read(cx)
            .missing_shared_plugins()
            .iter()
            .any(|(id, _)| id == "org.example.board")
    }));

    // A module that differs from the expected hash is refused.
    let panel = cx.read(|cx| workbench.read(cx).plugins_panel().unwrap().clone());
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.install_shared_plugin(address.clone(), "01".repeat(48), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    assert!(
        cx.read(|cx| panel.read(cx).message().map(str::to_owned))
            .unwrap()
            .contains("isn't the one the workspace recommends")
    );
    assert!(
        workbench_backend
            .plugins()
            .plugin("org.example.other")
            .is_none()
    );
}

/// Opening a workspace whose enabled plugins lack device grants shows a
/// subtle top banner, and opening a typed document shows an inline permission
/// bar that grants in place and reloads immediately.
#[gpui_kit::test]
fn pending_workspace_plugin_grants_prompt_in_banner_and_document(cx: &mut TestAppContext) {
    use crate::shared::backend::Backend as _;

    init(cx);
    let (backend, engine) = local_backend();
    let (workspace, base_doc) = {
        let mut engine = engine.lock().unwrap();
        let workspace = engine.create_workspace("Team", 1).unwrap();
        let base_doc = engine
            .create_document(workspace, "Project Base", "org.example.bases/base", None, 2)
            .unwrap();
        engine
            .set_document_text(
                workspace,
                base_doc,
                "views:\n  - type: table\n    name: All\n",
                3,
            )
            .unwrap();
        (workspace, base_doc)
    };
    let bases_mod = manifest_module(
        r#"{"id":"org.example.bases","name":"Bases","version":"1.0.0","publisher":"Example","format":1,"scope":"workspace","capabilities":["documents:read","documents:write"],"contributes":{"document_types":[{"id":"base","title":"Base","icon":"table"}]}}"#,
    );
    let canvas_mod = manifest_module(
        r#"{"id":"org.example.canvas","name":"Canvas","version":"1.0.0","publisher":"Example","format":1,"scope":"workspace","capabilities":["documents:read","documents:write"],"contributes":{"document_types":[{"id":"canvas","title":"Canvas","icon":"layout-grid"}]}}"#,
    );
    for raw in [bases_mod, canvas_mod] {
        let cand = backend.plugins().inspect(raw).unwrap();
        backend.plugins().install_for(cand, false).unwrap();
    }
    let _ = futures::executor::block_on(backend.set_workspace_plugins(
        workspace.into(),
        r#"{"plugins":{"org.example.bases":true,"org.example.canvas":true}}"#.to_owned(),
    ))
    .unwrap();
    backend.changed();
    let ws_id = refmd_engine::session::auth::encode_id(&workspace);

    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // Workspace plugins (Bases, Canvas) are enabled but ungranted on this
    // device, so the top banner lists them.
    let pending: Vec<String> = cx.read(|cx| {
        workbench
            .read(cx)
            .pending_workspace_plugin_grants()
            .into_iter()
            .map(|info| info.id)
            .collect()
    });
    assert!(pending.iter().any(|id| id == "org.example.bases"));
    assert!(pending.iter().any(|id| id == "org.example.canvas"));

    // Opening the Bases document shows the inline client-owned permission bar.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_document(base_doc.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("grant-plugin-inline-org.example.bases", cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Clicking the inline allow button grants Bases' capabilities for this
    // workspace immediately without navigating to Settings.
    let bases_grants = backend
        .plugins()
        .plugin("org.example.bases")
        .unwrap()
        .workspace_grants(&ws_id);
    assert!(bases_grants.allows(&refmd_plugins::capability::Capability::ReadDocuments));
    assert!(bases_grants.allows(&refmd_plugins::capability::Capability::WriteDocuments));
    assert!(!cx.read(|cx| {
        workbench
            .read(cx)
            .pending_workspace_plugin_grants()
            .iter()
            .any(|info| info.id == "org.example.bases")
    }));

    // Clicking the top banner's Review button opens the protected confirmation
    // dialog for the remaining workspace plugins (Canvas), and confirming
    // grants them and clears the banner.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("banner-review-plugin-grants", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let canvas_grants = backend
        .plugins()
        .plugin("org.example.canvas")
        .unwrap()
        .workspace_grants(&ws_id);
    assert!(canvas_grants.allows(&refmd_plugins::capability::Capability::ReadDocuments));
    assert!(cx.read(|cx| {
        workbench
            .read(cx)
            .pending_workspace_plugin_grants()
            .is_empty()
    }));
}

/// Personal plugins with missing or partially missing capabilities (such as
/// `credentials` and `network:user`) receive the same top-banner and inline
/// permission / server-origin grant UX directly inside their settings page.
#[gpui_kit::test]
fn personal_plugin_settings_shows_inline_permission_and_server_bars(cx: &mut TestAppContext) {
    use refmd_plugins::capability::Capability;

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine
        .lock()
        .unwrap()
        .create_workspace("Personal", 1)
        .unwrap();
    let ws_id = refmd_engine::session::auth::encode_id(&workspace);
    backend.changed();

    let outline = manifest_module(
        r#"{"id":"org.example.outline","name":"Outline Sync","version":"1.0.0","publisher":"Example","format":1,"scope":"personal","capabilities":["documents:read","credentials","network:user"],"contributes":{"settings":true}}"#,
    );
    let candidate = backend.plugins().inspect(outline).unwrap();
    backend.plugins().install(candidate).unwrap();
    backend.plugins().set_enabled("org.example.outline", true);
    // Grant only documents:read in this workspace (partial grant): credentials
    // and network:user are still missing.
    backend
        .plugins()
        .set_grant("org.example.outline", Capability::ReadDocuments, true)
        .unwrap();
    backend
        .plugins()
        .set_workspace("org.example.outline", &ws_id, true);

    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // Partially granted personal plugin still prompts in the top banner and inline.
    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert!(
            wb.pending_workspace_plugin_grants()
                .iter()
                .any(|info| info.id == "org.example.outline")
        );
        let (_, missing) = wb
            .pending_grants_for("org.example.outline")
            .expect("missing credentials should be reported");
        assert_eq!(missing, vec![Capability::Credentials]);
        assert!(
            wb.pending_server_origin_for("org.example.outline")
                .is_some()
        );
    });

    // Opening the plugin's settings page renders both client-owned bars in place.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_settings(Some("plugin:org.example.outline"), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .try_find("plugin-permission-bar-org.example.outline")
                .is_some()
        );
        assert!(
            window
                .try_find("plugin-server-bar-org.example.outline")
                .is_some()
        );
        window.click("grant-plugin-inline-org.example.outline", cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Credentials are granted in place without leaving the plugin settings page.
    let grants = backend
        .plugins()
        .plugin("org.example.outline")
        .unwrap()
        .record
        .grants;
    assert!(grants.allows(&Capability::Credentials));
    assert!(cx.read(|cx| {
        workbench
            .read(cx)
            .pending_grants_for("org.example.outline")
            .is_none()
    }));

    // Granting a server origin when documents:read is granted prompts N13 confirmation,
    // then stores the origin and clears the server bar.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            assert!(
                wb.grant_plugin_server_origin(
                    "org.example.outline",
                    "http://bad.example",
                    window,
                    cx
                )
                .is_err()
            );
            wb.grant_plugin_server_origin(
                "org.example.outline",
                "https://memo.forse.tokyo",
                window,
                cx,
            )
            .expect("valid HTTPS origin should open N13 confirmation");
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let grants_after = backend
        .plugins()
        .plugin("org.example.outline")
        .unwrap()
        .record
        .grants;
    assert!(grants_after.allows(&Capability::user_origin("https://memo.forse.tokyo").unwrap()));
    assert!(cx.read(|cx| {
        workbench
            .read(cx)
            .pending_server_origin_for("org.example.outline")
            .is_none()
    }));
}

/// Opening a workspace-scoped plugin's settings page from the workspace dialog
/// supplies that workspace's encoded identifier to the mounted `PluginView`.
#[gpui_kit::test]
fn workspace_plugin_settings_passes_workspace_id_to_plugin_view(cx: &mut TestAppContext) {
    use crate::shared::backend::Backend as _;

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine
        .lock()
        .unwrap()
        .create_workspace("Engineering", 1)
        .unwrap();
    let ws_id = refmd_engine::session::auth::encode_id(&workspace);
    let outline = manifest_module(
        r#"{"id":"org.example.ws-outline","name":"Outline Sync","version":"1.0.0","publisher":"Example","format":1,"scope":"workspace","capabilities":["documents:read","credentials","network:user"],"contributes":{"settings":true}}"#,
    );
    let candidate = backend.plugins().inspect(outline).unwrap();
    backend.plugins().install_for(candidate, false).unwrap();
    let _ = futures::executor::block_on(backend.set_workspace_plugins(
        workspace.into(),
        r#"{"plugins":{"org.example.ws-outline":true}}"#.to_owned(),
    ))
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
        workbench.update(cx, |wb, cx| {
            wb.open_workspace_dialog(Some("plugin:org.example.ws-outline"), window, cx)
                .expect("workspace dialog should open");
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.read(|cx| {
        let wb = workbench.read(cx);
        let view = wb
            .all_plugin_views()
            .into_iter()
            .find(|v| v.read(cx).plugin() == "org.example.ws-outline")
            .expect("workspace plugin settings view should be mounted");
        assert_eq!(view.read(cx).workspace(), Some(ws_id.as_str()));
    });
}

/// A device whose data was written by an incompatible version shows so,
/// rather than an unclear error, and removes the data after a protected
/// confirmation, returning to signing in.
#[gpui_kit::test]
fn an_incompatible_store_is_removed_after_confirming(cx: &mut TestAppContext) {
    use refmd_engine::Id;
    use refmd_engine::session::{Profile, Server};

    init(cx);
    let directory = tempfile::tempdir().unwrap();
    let keys = Arc::new(MemoryKeyStorage::default());
    let options = SessionOptions {
        paths: Paths::at(directory.path()),
        keys: keys.clone(),
        client: auth::DESKTOP_CLIENT,
    };
    let server = Server::parse("https://refmd.test").unwrap();
    let account = Id([3; 16]);
    let path = options.paths.database(&server, &account);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let key =
        refmd_engine::keystore::load_or_create(keys.as_ref(), &Paths::key_name(&server, &account))
            .unwrap();
    {
        // A store of another version.
        let store = Store::open(&path, &key).unwrap();
        store
            .connection()
            .pragma_update(
                None,
                "user_version",
                refmd_engine::store::SCHEMA_VERSION + 1,
            )
            .unwrap();
    }
    let profile = Profile {
        server: server.origin(),
        account,
    };
    options.paths.remember(&profile).unwrap();
    let platform = Platform {
        options: Some(options.clone()),
        default_server: String::new(),
    };
    let (handle, _app) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| RefmdApp::new(platform, window, cx))
        })
        .expect("open test window")
    };
    for _ in 0..20 {
        cx.run_until_parked();
        let shown = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.try_find("remove-local-data").is_some()
            })
            .unwrap();
        if shown {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("remove-local-data", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(path.exists(), "nothing is removed before the confirmation");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(!path.exists());
    assert!(options.paths.profiles().is_empty());
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("server-address").is_some(), "signing in");
    })
    .unwrap();
}

/// Signing in to an account whose data on this device, without a profile,
/// was written by an incompatible version shows the same screen as opening
/// it, and removes the data after the confirmation.
#[gpui_kit::test]
fn signing_in_to_an_incompatible_store_offers_its_removal(cx: &mut TestAppContext) {
    use refmd_engine::session::{Profile, Server, SessionError};
    use refmd_engine::store::StoreError;
    use refmd_engine::{Error, Id};

    init(cx);
    let directory = tempfile::tempdir().unwrap();
    let keys = Arc::new(MemoryKeyStorage::default());
    let options = SessionOptions {
        paths: Paths::at(directory.path()),
        keys: keys.clone(),
        client: auth::DESKTOP_CLIENT,
    };
    let server = Server::parse("https://refmd.test").unwrap();
    let account = Id([4; 16]);
    let path = options.paths.database(&server, &account);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let key =
        refmd_engine::keystore::load_or_create(keys.as_ref(), &Paths::key_name(&server, &account))
            .unwrap();
    drop(Store::open(&path, &key).unwrap());
    let platform = Platform {
        options: Some(options.clone()),
        default_server: String::new(),
    };
    let (handle, app) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| RefmdApp::new(platform, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    // No profile: the sign-in screen. Signing in finds the account's data
    // unreadable.
    let sign_in = cx.read(|cx| app.read(cx).sign_in().cloned()).unwrap();
    cx.update(|cx| {
        sign_in.update(cx, |view, cx| {
            view.open_failed(
                SessionError::Engine(Error::Store(StoreError::Incompatible)),
                Some(Profile {
                    server: server.origin(),
                    account,
                }),
                cx,
            )
        })
    });
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("remove-local-data", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(!path.exists());
    assert!(cx.read(|cx| app.read(cx).sign_in().is_some()));
}

/// The Account sheet says when objects from the server could not be read
/// by this version, and how many.
#[gpui_kit::test]
fn the_account_sheet_tells_of_skipped_objects(cx: &mut TestAppContext) {
    init(cx);
    let (backend, engine) = local_backend();
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let open = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            gpui_kit::component::WindowExt::close_dialog(window, cx);
            workbench.update(cx, |workbench, cx| workbench.open_account(window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window
                .try_find("skipped-objects")
                .and_then(|notice| notice.label().map(str::to_owned))
        })
        .unwrap()
    };
    assert_eq!(open(cx), None, "nothing skipped, nothing said");
    engine
        .lock()
        .unwrap()
        .set_device_setting("skipped-objects", Some(&3u64.to_be_bytes()))
        .unwrap();
    assert_eq!(engine.lock().unwrap().skipped_objects().unwrap(), 3);
    let notice = open(cx).expect("a notice");
    assert!(notice.contains("3 items"), "{notice}");
}

/// The settings raise the theme's colors only while a protected page, such
/// as the account's, is shown, so that the appearance page shows a theme as
/// it is.
#[gpui_kit::test]
fn only_protected_settings_pages_raise_the_theme(cx: &mut TestAppContext) {
    use crate::shared::theme_parts::ProtectedShown;

    init(cx);
    let (backend, _engine) = local_backend();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let settings = cx
        .update_window(handle, |_, window, cx| {
            workbench.update(cx, |workbench, cx| {
                workbench.open_settings(Some("appearance"), window, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert!(!cx.read(ProtectedShown::active), "the appearance page");
    cx.update(|cx| settings.update(cx, |settings, cx| settings.select("account", cx)));
    cx.run_until_parked();
    assert!(cx.read(ProtectedShown::active), "the account page");
    // The account page is protected as a whole: its pane, beside the list of
    // pages and as tall as it, holds the heading, so that no box of other
    // colors shows within the page.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let pane = window.find("protected-page").bounds();
        let list = window.find("settings-pages").bounds();
        assert_eq!(pane.left(), list.right());
        assert_eq!((pane.top(), pane.bottom()), (list.top(), list.bottom()));
        let heading = window.find("settings-heading");
        assert!(
            heading
                .path()
                .contains(&gpui_kit::ElementId::from("protected-page"))
        );
    })
    .unwrap();
    cx.update(|cx| settings.update(cx, |settings, cx| settings.select("appearance", cx)));
    cx.run_until_parked();
    assert!(
        !cx.read(ProtectedShown::active),
        "back on the appearance page"
    );
}

/// The ribbon shows at the window's left edge with the left sidebar's
/// toggle at its top; hidden in the appearance settings, the toggle returns
/// to the sidebar's header.
#[gpui_kit::test]
fn the_ribbon_holds_the_sidebar_toggle_until_hidden(cx: &mut TestAppContext) {
    use crate::shared::appearance::Appearance;

    init(cx);
    let (backend, _engine) = local_backend();
    let (handle, _workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let in_ribbon = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.try_find("ribbon").map(|_| {
                window
                    .find("toggle-left-sidebar")
                    .path()
                    .iter()
                    .any(|id| *id == gpui_kit::ElementId::from("ribbon"))
            })
        })
        .unwrap()
    };
    assert_eq!(in_ribbon(cx), Some(true), "shown, holding the toggle");
    cx.update(|cx| Appearance::set_show_ribbon(false, cx));
    cx.run_until_parked();
    assert_eq!(in_ribbon(cx), None, "hidden");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("toggle-left-sidebar").visible());
    })
    .unwrap();
}

/// A document is renamed in place from its row's menu in the tree: Escape
/// keeps the old name and Enter the new one, which its tab shows; the menu
/// also moves it to the trash.
#[gpui_kit::test]
fn renames_and_trashes_from_the_trees_menu(cx: &mut TestAppContext) {
    use gpui_kit::test::{TestEventExt as _, TestQueryExt as _};
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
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
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(plan.into(), window, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();
    // Chooses `label` from the menu of the tree's row titled `row`.
    let choose = |cx: &mut TestAppContext, row: &str, label: &str| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let center = window
                .find_all_by_role(gpui_kit::Role::TreeItem)
                .into_iter()
                .find(|item| item.label() == Some(row))
                .expect("the row")
                .bounds()
                .center();
            window.pointer_down(center, gpui_kit::MouseButton::Right, cx);
            window.pointer_up(center, gpui_kit::MouseButton::Right, cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let item = window
                .find_all_by_label(label)
                .into_iter()
                .find(|item| item.role() == Some(gpui_kit::Role::MenuItem))
                .expect("the menu item")
                .bounds()
                .center();
            window.pointer_down(item, gpui_kit::MouseButton::Left, cx);
            window.pointer_up(item, gpui_kit::MouseButton::Left, cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    let title = || {
        engine
            .lock()
            .unwrap()
            .documents(workspace)
            .unwrap()
            .into_iter()
            .find(|document| document.resource == plan)
            .map(|document| document.title)
    };
    let rename = crate::i18n::tr("tree.rename_menu");

    choose(cx, "Plan", &rename);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("Roadmap", cx);
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(title().as_deref(), Some("Plan"), "Escape keeps the name");

    choose(cx, "Plan", &rename);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("Roadmap", cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(title().as_deref(), Some("Roadmap"));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .find_all_by_role(gpui_kit::Role::Tab)
                .iter()
                .any(|tab| tab.label() == Some("Roadmap"))
        );
    })
    .unwrap();

    // From the keyboard: the row the tree's cursor is on, with Shift+F10.
    cx.update_window(handle, |_, window, cx| {
        let focus = workbench.read(cx).document_tree.read(cx).focus.clone();
        window.focus(&focus, cx);
        window.render_frame(cx);
        window.press("shift-f10", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .find_all_by_label(&rename)
                .iter()
                .any(|item| item.role() == Some(gpui_kit::Role::MenuItem)),
            "Shift+F10 opens the row's menu"
        );
        window.press("escape", cx);
    })
    .unwrap();

    choose(cx, "Roadmap", &crate::i18n::tr("tree.move_to_trash"));
    assert!(cx.read(|cx| workbench.read(cx).documents().is_empty()));
}

/// A document dragged onto a folder of the tree moves into it, and one
/// dragged onto a pane opens there.
#[gpui_kit::test]
fn documents_dragged_in_the_tree_move_and_open(cx: &mut TestAppContext) {
    use gpui_kit::test::{TestEventExt as _, TestQueryExt as _};
    use refmd_engine::document::{KIND_FOLDER, KIND_MARKDOWN};

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let (folder, plan) = {
        let mut engine = engine.lock().unwrap();
        let folder = engine
            .create_document(workspace, "Projects", KIND_FOLDER, None, 3)
            .unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        (folder, plan)
    };
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let row = |window: &mut gpui_kit::Window, title: &str| {
        window
            .find_all_by_role(gpui_kit::Role::TreeItem)
            .into_iter()
            .find(|item| item.label() == Some(title))
            .expect("the row")
            .bounds()
            .center()
    };
    let drag = |window: &mut gpui_kit::Window,
                from: gpui_kit::Point<gpui_kit::Pixels>,
                to: gpui_kit::Point<gpui_kit::Pixels>,
                cx: &mut gpui_kit::App| {
        let left = gpui_kit::MouseButton::Left;
        window.pointer_down(from, left, cx);
        window.pointer_move(
            from + gpui_kit::point(gpui_kit::px(8.), gpui_kit::px(2.)),
            Some(left),
            cx,
        );
        window.pointer_move(to, Some(left), cx);
        window.pointer_move(to, Some(left), cx);
        window.pointer_up(to, left, cx);
    };

    // Into the pane: the document opens there.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let from = row(window, "Plan");
        let body = window
            .find(gpui_kit::ElementId::NamedInteger("pane-drop".into(), 1))
            .bounds()
            .center();
        drag(window, from, body, cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| workbench
            .read(cx)
            .editor()
            .map(|editor| editor.read(cx).resource())),
        Some(crate::shared::ItemId::from(plan))
    );

    // Onto the folder: it moves into it.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let (from, to) = (row(window, "Plan"), row(window, "Projects"));
        drag(window, from, to, cx);
    })
    .unwrap();
    cx.run_until_parked();
    let parent = engine
        .lock()
        .unwrap()
        .documents(workspace)
        .unwrap()
        .into_iter()
        .find(|document| document.resource == plan)
        .and_then(|document| document.parent);
    assert_eq!(parent, Some(folder));
}

/// Files dropped from the system on a folder of the tree are imported into
/// it, and on the text of the open document attached where they land.
#[gpui_kit::test]
fn files_dropped_from_the_system_are_imported_and_attached(cx: &mut TestAppContext) {
    use gpui_kit::test::TestQueryExt as _;
    use gpui_kit::{ExternalPaths, FileDropEvent, PlatformInput};
    use refmd_engine::document::{KIND_FOLDER, KIND_MARKDOWN};

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let (folder, plan) = {
        let mut engine = engine.lock().unwrap();
        let folder = engine
            .create_document(workspace, "Projects", KIND_FOLDER, None, 3)
            .unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(workspace, plan, "Ship it.", 3)
            .unwrap();
        (folder, plan)
    };
    backend.changed();
    let files = tempfile::tempdir().unwrap();
    let notes = files.path().join("Ideas.md");
    std::fs::write(&notes, "# Ideas\n").unwrap();
    let picture = files.path().join("sketch.txt");
    std::fs::write(&picture, "a sketch").unwrap();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(plan.into(), window, cx);
            workbench.set_mode(crate::shared::layout::Mode::Source, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    // Drops `path` at `point`, as the system does.
    let drop_file =
        |cx: &mut TestAppContext,
         path: &std::path::Path,
         point: &dyn Fn(&mut gpui_kit::Window) -> gpui_kit::Point<gpui_kit::Pixels>| {
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                let position = point(window);
                let paths = ExternalPaths(vec![path.to_path_buf()].into());
                for event in [
                    FileDropEvent::Entered { position, paths },
                    FileDropEvent::Pending { position },
                    FileDropEvent::Pending { position },
                    FileDropEvent::Submit { position },
                ] {
                    window.dispatch_event(PlatformInput::FileDrop(event), cx);
                    window.render_frame(cx);
                }
            })
            .unwrap();
            cx.run_until_parked();
        };

    drop_file(cx, &notes, &|window| {
        window
            .find_all_by_role(gpui_kit::Role::TreeItem)
            .into_iter()
            .find(|item| item.label() == Some("Projects"))
            .expect("the folder")
            .bounds()
            .center()
    });
    let imported = engine
        .lock()
        .unwrap()
        .documents(workspace)
        .unwrap()
        .into_iter()
        .find(|document| document.title == "Ideas")
        .map(|document| document.parent);
    assert_eq!(imported, Some(Some(folder)));

    drop_file(cx, &picture, &|window| {
        let text = window
            .find_by_label(&crate::i18n::tr("editor.text"))
            .bounds();
        gpui_kit::point(text.center().x, text.top() + gpui_kit::px(8.))
    });
    let text = engine
        .lock()
        .unwrap()
        .document_text(workspace, plan)
        .unwrap();
    assert!(text.contains("sketch.txt"), "{text}");
}

/// Files dropped from the system onto a journal view are encrypted and
/// attached into the journal composer rather than the hidden Markdown editor.
#[gpui_kit::test]
fn files_dropped_on_journal_attach_to_composer(cx: &mut TestAppContext) {
    use gpui_kit::test::TestQueryExt as _;
    use gpui_kit::{ExternalPaths, FileDropEvent, PlatformInput};

    init(cx);
    let (backend, engine) = local_backend();
    if !backend
        .plugins()
        .plugins()
        .iter()
        .any(|plugin| plugin.manifest.id == "org.refmd.journal")
    {
        eprintln!("the Journal plugin isn't built; build plugins/ to run this test");
        return;
    }
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let journal = engine
        .lock()
        .unwrap()
        .create_document(workspace, "Daily", "org.refmd.journal/journal", None, 3)
        .unwrap();
    backend.changed();

    let files = tempfile::tempdir().unwrap();
    let photo = files.path().join("photo.txt");
    std::fs::write(&photo, "journal attachment").unwrap();

    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(journal.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    // Wait for the journal plugin view (running on its own thread) to render.
    let mut composer_center = None;
    for _ in 0..500 {
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            composer_center = window
                .try_find_by_label("New entry")
                .map(|node| node.bounds().center());
        })
        .unwrap();
        if composer_center.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
        cx.executor().advance_clock(Duration::from_millis(20));
    }
    let position = composer_center.expect("journal composer rendered");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let paths = ExternalPaths(vec![photo.clone()].into());
        for event in [
            FileDropEvent::Entered { position, paths },
            FileDropEvent::Pending { position },
            FileDropEvent::Pending { position },
            FileDropEvent::Submit { position },
        ] {
            window.dispatch_event(PlatformInput::FileDrop(event), cx);
            window.render_frame(cx);
        }
    })
    .unwrap();
    cx.run_until_parked();

    // The attachment link goes to the composer draft, not directly into the
    // backing journal document before saving.
    let before_save = engine
        .lock()
        .unwrap()
        .document_text(workspace, journal)
        .unwrap();
    assert!(
        !before_save.contains("photo.txt"),
        "expected attachment in composer draft before saving, got: {before_save}"
    );

    // Wait for the async attachment upload and plugin re-render, then save.
    let mut draft_has_link = false;
    for _ in 0..500 {
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            if let Some(node) = window.try_find_by_label("New entry")
                && node.value().is_some_and(|v| v.contains("photo.txt"))
            {
                draft_has_link = true;
            }
        })
        .unwrap();
        if draft_has_link {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
        cx.executor().advance_clock(Duration::from_millis(20));
    }
    assert!(
        draft_has_link,
        "journal composer draft did not receive photo.txt link"
    );

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("plugin-add", cx);
    })
    .unwrap();

    let mut saved = String::new();
    for _ in 0..500 {
        cx.run_until_parked();
        saved = engine
            .lock()
            .unwrap()
            .document_text(workspace, journal)
            .unwrap();
        if saved.contains("photo.txt") {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
        cx.executor().advance_clock(Duration::from_millis(20));
    }
    assert!(
        saved.contains("photo.txt"),
        "saved journal missing attachment: {saved}"
    );
}

/// In a split view, the view shows the plain Markdown as it is typed,
/// before it is saved.
#[gpui_kit::test]
fn a_split_view_shows_the_text_as_it_is_typed(cx: &mut TestAppContext) {
    use crate::shared::layout::OpenMode;
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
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
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.set_open_mode(OpenMode::Split, cx);
            workbench.open_document(plan.into(), window, cx);
        });
        window.render_frame(cx);
        let body = workbench.read(cx).editor().unwrap().read(cx).body().clone();
        body.update(cx, |body, cx| body.set_value("# Typed", window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    let text = cx.read(|cx| {
        let workbench = workbench.read(cx);
        let view = workbench.layout().panes()[1].id;
        let preview = workbench.editing.open[&(view, workspace.into(), plan.into())]
            .rendered
            .clone()
            .unwrap();
        preview.read(cx).text().to_owned()
    });
    assert_eq!(text, "# Typed");
}

/// In a split view, scrolling the plain Markdown scrolls the view as far
/// through the page, and scrolling the view scrolls the plain Markdown.
#[gpui_kit::test]
fn a_split_view_scrolls_in_step(cx: &mut TestAppContext) {
    use crate::shared::layout::OpenMode;
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let text: String = (1..=120)
        .map(|line| format!("Line {line} of a long document.\n\n"))
        .collect();
    let plan = {
        let mut engine = engine.lock().unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine.set_document_text(workspace, plan, &text, 3).unwrap();
        plan
    };
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.set_open_mode(OpenMode::Split, cx);
            workbench.open_document(plan.into(), window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    let parts = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            let workbench = workbench.read(cx);
            let panes = workbench.layout().panes();
            let (plain, view) = (panes[0].id, panes[1].id);
            let document = (workspace.into(), plan.into());
            let source = workbench.editing.open[&(plain, document.0, document.1)]
                .rendered
                .clone()
                .unwrap();
            let preview = workbench.editing.open[&(view, document.0, document.1)]
                .rendered
                .clone()
                .unwrap();
            (source, preview)
        })
    };
    let (source, preview) = parts(cx);
    let fractions = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.read(|cx| {
            (
                source.read(cx).scroll_fraction().unwrap(),
                preview.read(cx).scroll_fraction().unwrap(),
            )
        })
    };

    // Halfway down the Source pane.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        source.update(cx, |source, cx| {
            source.set_scroll_fraction(0.5, cx);
            cx.emit(crate::shared::rendered::Scrolled);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    let (plain, view) = fractions(cx);
    assert!((plain - 0.5).abs() < 0.02, "{plain}");
    assert!((view - plain).abs() < 0.02, "{plain} {view}");

    // The view, back near the top.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        preview.update(cx, |preview, cx| {
            preview.set_scroll_fraction(0.0, cx);
            cx.emit(crate::shared::rendered::Scrolled);
        });
        window.render_frame(cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    let (plain, view) = fractions(cx);
    assert!(view < 0.02, "{view}");
    assert!(plain < 0.02, "{plain}");
}

/// A fenced code block that names its language takes no more room than
/// one that does not, with no label over it, and code is highlighted.
#[gpui_kit::test]
fn code_blocks_are_highlighted_without_a_label_above(cx: &mut TestAppContext) {
    use crate::shared::layout::OpenMode;
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    cx.read(|cx| {
        assert!(gpui_kit::base::TextViewDefaults::global(cx).has_code_block_highlighter())
    });
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let [named, plain] = ["```bash\necho hi\n```\n", "```\necho hi\n```\n"].map(|text| {
        let mut engine = engine.lock().unwrap();
        let document = engine
            .create_document(workspace, "Code", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(workspace, document, text, 3)
            .unwrap();
        document
    });
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let height = |cx: &mut TestAppContext, document| {
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |workbench, cx| {
                workbench.set_open_mode(OpenMode::View, cx);
                workbench.open_document(document, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.find("preview-content").bounds().size.height
        })
        .unwrap()
    };
    let (named, plain) = (height(cx, named.into()), height(cx, plain.into()));
    assert!(plain > gpui_kit::px(20.), "{plain:?}");
    assert_eq!(named, plain);
}

/// The shortcut and the editor's context menu start a thread on the
/// selection; the view of a split view marks the commented text too.
#[gpui_kit::test]
fn comments_start_from_the_keyboard_and_mark_the_view(cx: &mut TestAppContext) {
    use crate::shared::layout::OpenMode;
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    cx.update(crate::bind_keys);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let plan = {
        let mut engine = engine.lock().unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(workspace, plan, "Goals: ship the client", 3)
            .unwrap();
        engine
            .post_comment(workspace, plan, None, Some(7..11), "Which release?", 4)
            .unwrap();
        plan
    };
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.set_open_mode(OpenMode::Split, cx);
            workbench.open_document(crate::shared::ItemId::from(plan), window, cx);
            workbench.show_comments(window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    // The view beside the plain Markdown marks "ship".
    let marks = cx.read(|cx| {
        let workbench = workbench.read(cx);
        let view = workbench.layout().panes()[1].id;
        let preview = workbench.editing.open[&(view, workspace.into(), plan.into())]
            .rendered
            .clone()
            .unwrap();
        preview.read(cx).marks().to_vec()
    });
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].range, 7..11);

    // The shortcut starts a thread on the selection.
    let editor = cx.read(|cx| workbench.read(cx).editor().unwrap().clone());
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |editor, cx| {
            editor.reveal(15..21, window, cx);
            editor.body().update(cx, |body, cx| body.focus(window, cx));
        });
        window.render_frame(cx);
        window.press("ctrl-alt-m", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("comment-composer").is_some());
        window.input("Desktop or web?", cx);
        window.press("ctrl-enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let threads = engine.lock().unwrap().comments(workspace, plan).unwrap();
    assert_eq!(threads.len(), 2);
    assert_eq!(threads[1].range, Some(15..21));

    // Pressing the sidebar's button keeps the text selected in the view,
    // which the thread is then on.
    cx.update_window(handle, |_, window, cx| {
        let view = workbench.read(cx).layout().panes()[1].id;
        let preview = workbench.read(cx).editing.open[&(view, workspace.into(), plan.into())]
            .rendered
            .clone()
            .unwrap();
        workbench.update(cx, |workbench, cx| workbench.focus_pane(view, window, cx));
        preview.update(cx, |preview, cx| {
            preview.select_all(window, cx);
        });
        window.render_frame(cx);
        window.click("add-comment", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let comments = cx.read(|cx| workbench.read(cx).comments_view().unwrap().clone());
    cx.read(|cx| assert_eq!(comments.read(cx).composing(), Some(Some(0..22))));

    // So does the context menu's item, by its action.
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |editor, cx| {
            editor.reveal(0..5, window, cx);
            editor.body().update(cx, |body, cx| body.focus(window, cx));
        });
        window.dispatch_action(Box::new(crate::shared::comments_host::AddComment), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("comment-composer").is_some());
    })
    .unwrap();
}

/// Typing `@` in a comment suggests the members by name and address; the
/// chosen one's mention goes in.
#[gpui_kit::test]
fn a_comment_suggests_members_to_mention(cx: &mut TestAppContext) {
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let shared = Shared::new();
    let alice = shared.engine();
    alice.lock().unwrap().create_account(1).unwrap();
    shared.sync(&alice);
    let bob = shared.engine();
    let b = bob.lock().unwrap().create_account(1).unwrap().account;
    shared.sync(&bob);
    learn(&alice, &bob);
    let workspace = {
        let mut engine = alice.lock().unwrap();
        engine.remember_member_email(b, "bob@example.com").unwrap();
        engine.create_workspace("Team", 2).unwrap()
    };
    shared.sync(&alice);
    let plan = {
        let mut engine = alice.lock().unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(workspace, plan, "Ship the client", 3)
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
        plan
    };
    shared.sync(&alice);

    let backend = Rc::new(shared.backend(&alice));
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.select_workspace(workspace.into(), cx);
            workbench.open_document(plan.into(), window, cx);
            workbench.add_comment(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("Can @bo", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("check?", cx);
        window.press("ctrl-enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let threads = alice.lock().unwrap().comments(workspace, plan).unwrap();
    // Escape closes the suggestions, then the box.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| workbench.add_comment(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("@", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let comments = cx.read(|cx| workbench.read(cx).comments_view().unwrap().clone());
    for open in [true, false] {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("escape", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.read(|cx| assert_eq!(comments.read(cx).composing().is_some(), open));
    }

    // The address after `@`, which tells them (engine notifications tests;
    // the test server's clock would refuse a notice of this clock's time).
    assert_eq!(threads[0].comments[0].text, "Can @bob@example.com check?");
}

/// In rendered editing, the text a comment is on is marked, and a thread is
/// started on the text selected in the block being edited.
#[gpui_kit::test]
fn comments_work_in_rendered_editing(cx: &mut TestAppContext) {
    use crate::shared::layout::Mode;
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let plan = {
        let mut engine = engine.lock().unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(workspace, plan, "Goals\n\nShip the client", 3)
            .unwrap();
        engine
            .post_comment(workspace, plan, None, Some(7..11), "Which release?", 4)
            .unwrap();
        plan
    };
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    // The comments are read in plain Markdown; switched to rendered editing,
    // the tab marks them there too.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(plan.into(), window, cx);
            workbench.show_comments(window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.set_mode(Mode::Rendered, window, cx)
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    let rendered = cx.read(|cx| {
        workbench
            .read(cx)
            .active_tab()
            .unwrap()
            .rendered
            .clone()
            .unwrap()
    });
    cx.read(|cx| {
        let marks = rendered.read(cx).marks();
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].range, 7..11);
    });
    // "client" selected in the second block, edited.
    cx.update_window(handle, |_, window, cx| {
        rendered.update(cx, |rendered, cx| rendered.edit_unit(2, true, window, cx));
        let input = rendered.read(cx).input().clone();
        input.update(cx, |input, cx| input.set_selected_range(9..15, cx));
        workbench.update(cx, |workbench, cx| workbench.add_comment(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("Desktop or web?", cx);
        window.press("ctrl-enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let threads = engine.lock().unwrap().comments(workspace, plan).unwrap();
    assert_eq!(threads.len(), 2);
    assert_eq!(threads[1].range, Some(16..22));
}

/// Enter in a field of the settings acts on the field and leaves the
/// dialog open: a theme address that cannot be used is refused there.
#[gpui_kit::test]
fn enter_in_a_settings_field_keeps_the_dialog_open(cx: &mut TestAppContext) {
    init(cx);
    let (backend, _) = local_backend();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_settings(Some("appearance"), window, cx);
        });
        window.render_frame(cx);
        crate::shared::choose_menu_item(
            window,
            "theme-install",
            &crate::i18n::tr("install.from_address"),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("ftp://example.com/theme", cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(gpui_kit::component::WindowExt::has_active_dialog(
            window, cx
        ));
        assert!(window.try_find("theme-address-error").is_some());
    })
    .unwrap();
}

/// The pane's header says which folders the document is in; its title is
/// the tab's alone.
#[gpui_kit::test]
fn the_title_is_in_the_tab_and_the_folders_in_the_header(cx: &mut TestAppContext) {
    use refmd_engine::document::{KIND_FOLDER, KIND_MARKDOWN};

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let plan = {
        let mut engine = engine.lock().unwrap();
        let folder = engine
            .create_document(workspace, "Projects", KIND_FOLDER, None, 3)
            .unwrap();
        engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, Some(folder), 3)
            .unwrap()
    };
    backend.changed();
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(plan.into(), window, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        use gpui_kit::test::TestQueryExt as _;
        window.render_frame(cx);
        let pane = workbench.read(cx).layout().panes()[0].id;
        let location = window.find(gpui_kit::ElementId::NamedInteger(
            "location".into(),
            u64::from(pane.0),
        ));
        assert_eq!(location.label(), Some("Projects"));
        // "Plan" is named by its tab, and by the document's title field.
        let named: Vec<_> = window
            .find_all_by_label("Plan")
            .into_iter()
            .filter(|element| element.role() == Some(gpui_kit::Role::Tab))
            .collect();
        assert_eq!(named.len(), 1);
    })
    .unwrap();
}

/// Switching workspaces closes the previous workspace's open documents,
/// overlays, and sidebar details so nothing leaks across workspaces, while
/// remembering each workspace's tab layout when switching back.
#[gpui_kit::test]
fn switching_workspace_isolates_open_state_and_restores_per_workspace_tabs(
    cx: &mut TestAppContext,
) {
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let (backend, engine) = local_backend();
    let (ws_a, doc_a, ws_b, doc_b) = {
        let mut eng = engine.lock().unwrap();
        let ws_a = eng.create_workspace("Alpha", 2).unwrap();
        let doc_a = eng
            .create_document(ws_a, "Alpha Note", KIND_MARKDOWN, None, 3)
            .unwrap();
        let ws_b = eng.create_workspace("Beta", 4).unwrap();
        let doc_b = eng
            .create_document(ws_b, "Beta Note", KIND_MARKDOWN, None, 5)
            .unwrap();
        (ws_a, doc_a, ws_b, doc_b)
    };
    backend.changed();

    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // Open Alpha's document, right sidebar details/comments, and share popover.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.select_workspace_in(ws_a.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_document(doc_a.into(), window, cx);
            wb.show_comments(window, cx);
            wb.open_share((ws_a.into(), doc_a.into()), cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();

    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert!(wb.editor().is_some());
        assert!(wb.shell.share_open);
        assert!(wb.comments_view().is_some());
    });

    // Switch to Beta: nothing from Alpha remains open; Beta starts clean.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.select_workspace_in(ws_b.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();

    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(wb.selected_workspace(), Some(ws_b.into()));
        assert!(wb.editor().is_none(), "Alpha's editor must be closed");
        assert!(
            wb.layout().is_empty(),
            "Beta has no remembered tabs yet and should show a clean empty tab"
        );
        assert!(!wb.shell.share_open, "Alpha's share popover must close");
        assert!(wb.shell.sharing.is_none());
        assert!(wb.shell.details.is_none());
        assert!(wb.comments_view().is_none());
        assert!(wb.saved_workspace_layout(ws_a.into()).is_some());
    });

    // Open Beta's document, then switch back to Alpha: Alpha's tab returns,
    // and Beta's document is no longer open.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_document(doc_b.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.select_workspace_in(ws_a.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();

    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(wb.selected_workspace(), Some(ws_a.into()));
        assert_eq!(
            wb.layout().active_tab().and_then(|t| t.document()),
            Some((ws_a.into(), doc_a.into()))
        );
        assert!(wb.editor().is_some());
        assert!(wb.saved_workspace_layout(ws_b.into()).is_some());
    });
}

/// Opening documents from the sidebar file tree or search results opens a new
/// tab (or focuses the document's existing tab without duplicating), while
/// following an in-document link navigates within the active tab.
#[gpui_kit::test]
fn opening_from_sidebar_uses_new_tab_and_focuses_existing_tab(cx: &mut TestAppContext) {
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let (backend, engine) = local_backend();
    let (ws, doc_a, doc_b, doc_c) = {
        let mut eng = engine.lock().unwrap();
        let ws = eng.create_workspace("Notes", 2).unwrap();
        let doc_a = eng
            .create_document(ws, "Alpha", KIND_MARKDOWN, None, 3)
            .unwrap();
        let doc_b = eng
            .create_document(ws, "Beta", KIND_MARKDOWN, None, 4)
            .unwrap();
        let doc_c = eng
            .create_document(ws, "Gamma", KIND_MARKDOWN, None, 5)
            .unwrap();
        (ws, doc_a, doc_b, doc_c)
    };
    backend.changed();

    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // Clicking Alpha from the sidebar reuses the initial blank tab.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_item_from_tree(doc_a.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let wb = workbench.read(cx);
        let tabs: Vec<_> = wb
            .layout()
            .tabs()
            .into_iter()
            .filter_map(|(_, _, t)| t.document())
            .collect();
        assert_eq!(tabs, vec![(ws.into(), doc_a.into())]);
    });

    // Clicking Beta from the sidebar opens a second tab instead of replacing Alpha.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_item_from_tree(doc_b.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let wb = workbench.read(cx);
        let tabs: Vec<_> = wb
            .layout()
            .tabs()
            .into_iter()
            .filter_map(|(_, _, t)| t.document())
            .collect();
        assert_eq!(
            tabs,
            vec![(ws.into(), doc_a.into()), (ws.into(), doc_b.into())]
        );
        assert_eq!(
            wb.layout().active_tab().and_then(|t| t.document()),
            Some((ws.into(), doc_b.into()))
        );
    });

    // Clicking Alpha again focuses Alpha's existing tab without duplicating.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_item_from_tree(doc_a.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let wb = workbench.read(cx);
        let tabs: Vec<_> = wb
            .layout()
            .tabs()
            .into_iter()
            .filter_map(|(_, _, t)| t.document())
            .collect();
        assert_eq!(
            tabs,
            vec![(ws.into(), doc_a.into()), (ws.into(), doc_b.into())]
        );
        assert_eq!(
            wb.layout().active_tab().and_then(|t| t.document()),
            Some((ws.into(), doc_a.into()))
        );
    });

    // Following an in-document link navigates within the active tab (still 2 tabs).
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_item(ws.into(), doc_c.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let wb = workbench.read(cx);
        let tabs: Vec<_> = wb
            .layout()
            .tabs()
            .into_iter()
            .filter_map(|(_, _, t)| t.document())
            .collect();
        assert_eq!(
            tabs,
            vec![(ws.into(), doc_c.into()), (ws.into(), doc_b.into())]
        );
        assert_eq!(
            wb.layout().active_tab().and_then(|t| t.document()),
            Some((ws.into(), doc_c.into()))
        );
    });
}

/// Temporary notes live strictly in device-local storage without creating
/// workspace documents, carry across workspace switches, prompt before closing
/// when non-empty, promote cleanly into workspace documents, and expire by TTL.
#[gpui_kit::test]
fn temporary_notes_stay_local_carry_across_workspaces_expire_and_promote_to_workspace(
    cx: &mut TestAppContext,
) {
    use crate::shared::scratch::{SCRATCH_WORKSPACE, ScratchTtl};
    use gpui_kit::component::WindowExt as _;
    use refmd_engine::document::KIND_MARKDOWN;

    init(cx);
    let (backend, engine) = local_backend();
    let (ws_a, doc_a, ws_b) = {
        let mut eng = engine.lock().unwrap();
        let ws_a = eng.create_workspace("Alpha", 2).unwrap();
        let doc_a = eng
            .create_document(ws_a, "Alpha Note", KIND_MARKDOWN, None, 3)
            .unwrap();
        let ws_b = eng.create_workspace("Beta", 4).unwrap();
        (ws_a, doc_a, ws_b)
    };
    backend.changed();

    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // Open Alpha's document, then open a temporary note beside it.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.select_workspace_in(ws_a.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_document(doc_a.into(), window, cx);
            wb.open_temporary_note(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let scratch_id = cx.read(|cx| {
        let wb = workbench.read(cx);
        let (ws, id) = wb
            .layout()
            .active_tab()
            .and_then(|t| t.document())
            .expect("temporary note tab active");
        assert_eq!(ws, SCRATCH_WORKSPACE);
        assert!(wb.editor().unwrap().read(cx).is_scratch());
        id
    });

    // No new workspace document was created in Alpha.
    assert_eq!(engine.lock().unwrap().documents(ws_a).unwrap().len(), 1);

    // Edit title & body of the temporary note.
    cx.update_window(handle, |_, window, cx| {
        let editor = workbench.read(cx).editor().unwrap().clone();
        editor.update(cx, |ed, cx| {
            ed.title_input()
                .update(cx, |input, cx| input.set_value("Scratch Idea", window, cx));
            ed.body().update(cx, |body, cx| {
                body.set_value("# Idea\n\nTemporary body", window, cx)
            });
            ed.save_now(cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.read(|cx| {
        let note = workbench
            .read(cx)
            .scratch_note(scratch_id)
            .expect("scratch note stored locally");
        assert_eq!(note.title, "Scratch Idea");
        assert_eq!(note.body, "# Idea\n\nTemporary body");
    });

    // Switch to Beta: Alpha's document closes, while the temporary note carries over!
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.select_workspace_in(ws_b.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert_eq!(wb.selected_workspace(), Some(ws_b.into()));
        let docs: Vec<_> = wb
            .layout()
            .tabs()
            .into_iter()
            .filter_map(|(_, _, t)| t.document())
            .collect();
        assert_eq!(docs, vec![(SCRATCH_WORKSPACE, scratch_id)]);
        assert_eq!(
            wb.editor().unwrap().read(cx).body().read(cx).value(),
            "# Idea\n\nTemporary body"
        );
    });

    // Requesting close on a non-empty temporary note prompts before discarding.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            let pane = wb.layout().focused;
            let active = wb.layout().focused_pane().active;
            wb.request_close_tab(pane, active, window, cx);
        });
        assert!(window.has_active_dialog(cx));
        window.close_all_dialogs(cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Promote the temporary note to Beta via Ctrl/Cmd+S (`save_active_or_scratch`).
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.save_active_or_scratch(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let promoted_id = cx.read(|cx| {
        let wb = workbench.read(cx);
        assert!(wb.scratch_note(scratch_id).is_none());
        let (ws, res) = wb
            .layout()
            .active_tab()
            .and_then(|t| t.document())
            .expect("promoted tab active");
        assert_eq!(ws, ws_b.into());
        assert!(!wb.editor().unwrap().read(cx).is_scratch());
        res
    });
    {
        let eng = engine.lock().unwrap();
        let beta_docs = eng.documents(ws_b).unwrap();
        assert_eq!(beta_docs.len(), 1);
        assert_eq!(beta_docs[0].title, "Scratch Idea");
        assert_eq!(
            eng.document_text(ws_b, promoted_id.into()).unwrap(),
            "# Idea\n\nTemporary body"
        );
    }

    // Empty temporary note closes without prompting; timed temporary note expires cleanly.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_temporary_note(window, cx);
            let pane = wb.layout().focused;
            let active = wb.layout().focused_pane().active;
            wb.request_close_tab(pane, active, window, cx);
        });
        assert!(!window.has_active_dialog(cx));
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_temporary_note(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let expiring_id = cx.read(|cx| {
        workbench
            .read(cx)
            .layout()
            .active_tab()
            .and_then(|t| t.document())
            .unwrap()
            .1
    });
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.set_scratch_ttl(expiring_id, ScratchTtl::OneHour, cx);
            let future = wb.scratch_note(expiring_id).unwrap().updated_at_ms + 2 * 60 * 60 * 1_000;
            wb.prune_expired_scratch_at(future, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert!(wb.scratch_note(expiring_id).is_none());
        assert!(
            wb.layout()
                .tabs()
                .iter()
                .all(|(_, _, t)| t.document() != Some((SCRATCH_WORKSPACE, expiring_id)))
        );
    });
}
