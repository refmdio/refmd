use super::super::workbench::Workbench;
use super::super::{Platform, RefmdApp};
use super::*;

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
    use super::super::enroll::{EnrollEvent, EnrollView};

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
