//! Accessibility checks of the desktop's screens (requirement 2.5): every
//! control that assistive technology reaches has a name.

use std::rc::Rc;

use gpui_kit::test::{TestQueryExt, TestWindowExt};
use gpui_kit::{AppContext as _, Role, TestAppContext, Window};
use refmd_engine::document::{KIND_FOLDER, KIND_MARKDOWN};

use super::super::workbench::Workbench;
use super::{init, local_backend, window_options};

/// The roles of controls a person operates, which need a name.
fn is_control(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::CheckBox
            | Role::Switch
            | Role::RadioButton
            | Role::TextInput
            | Role::MultilineTextInput
            | Role::SearchInput
            | Role::ComboBox
            | Role::Tab
            | Role::Link
            | Role::MenuItem
            | Role::ListBoxOption
            | Role::TreeItem
            | Role::Slider
    )
}

/// The visible controls without an accessible name.
fn unnamed(window: &Window) -> Vec<String> {
    window
        .elements()
        .into_iter()
        .filter(|element| element.visible() && element.role().is_some_and(is_control))
        .filter(|element| element.label().is_none_or(|label| label.trim().is_empty()))
        .map(|element| format!("{:?} at {:?}", element.role().unwrap(), element.path()))
        .collect()
}

#[gpui_kit::test]
fn every_control_on_the_desktop_screens_has_a_name(cx: &mut TestAppContext) {
    init(cx);
    cx.update(crate::bind_keys);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let (plan, folder) = {
        let mut engine = engine.lock().unwrap();
        let folder = engine
            .create_document(workspace, "Projects", KIND_FOLDER, None, 3)
            .unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, Some(folder), 3)
            .unwrap();
        engine
            .set_document_text(workspace, plan, "# Plan\n\nShip it.", 3)
            .unwrap();
        (plan, folder)
    };
    backend.changed();
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    let mut problems: Vec<String> = Vec::new();
    let mut check =
        |cx: &mut TestAppContext,
         screen: &str,
         open: &dyn Fn(&mut Workbench, &mut Window, &mut gpui_kit::Context<Workbench>)| {
            cx.update_window(handle, |_, window, cx| {
                gpui_kit::component::WindowExt::close_dialog(window, cx);
                workbench.update(cx, |workbench, cx| open(workbench, window, cx));
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                for problem in unnamed(window) {
                    problems.push(format!("{screen}: {problem}"));
                }
            })
            .unwrap();
        };
    let (plan, folder) = (plan.into(), folder.into());
    check(cx, "workbench", &|_, _, _| {});
    check(cx, "document", &|workbench, window, cx| {
        workbench.open_document(plan, window, cx)
    });
    check(cx, "comments", &|workbench, window, cx| {
        workbench.toggle_comments(window, cx)
    });
    check(cx, "history", &|workbench, window, cx| {
        workbench.open_history(window, cx)
    });
    check(cx, "share", &|workbench, window, cx| {
        workbench.share_target(window, cx)
    });
    check(cx, "palette", &|workbench, window, cx| {
        workbench.show_palette(window, cx)
    });
    check(cx, "shortcuts", &|workbench, window, cx| {
        workbench.show_shortcuts(window, cx)
    });
    check(cx, "folder", &|workbench, window, cx| {
        workbench.show_folder(folder, window, cx)
    });
    check(cx, "trash", &|workbench, window, cx| {
        workbench.show_trash(window, cx)
    });
    check(cx, "members", &|workbench, window, cx| {
        workbench.open_members(window, cx)
    });
    check(cx, "account", &|workbench, window, cx| {
        workbench.open_account(window, cx)
    });
    check(cx, "notifications", &|workbench, window, cx| {
        workbench.open_notifications(window, cx);
    });
    check(cx, "plugins", &|workbench, window, cx| {
        workbench.open_plugins(window, cx)
    });
    check(cx, "preferences", &|workbench, window, cx| {
        workbench.open_preferences(window, cx);
    });
    assert!(
        problems.is_empty(),
        "controls without a name:\n{}",
        problems.join("\n")
    );
}

/// The focused control, by its role, name, and identifier.
fn focused(window: &Window) -> Option<String> {
    window
        .elements()
        .into_iter()
        .find(|element| element.focused() == Some(true))
        .map(|element| {
            format!(
                "{:?} {:?} {:?}",
                element.role(),
                element.label(),
                element.path().last()
            )
        })
}

#[gpui_kit::test]
fn documents_workspaces_and_dialogs_work_from_the_keyboard(cx: &mut TestAppContext) {
    init(cx);
    cx.update(crate::bind_keys);
    let (backend, engine) = local_backend();
    let notes = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    let team = engine.lock().unwrap().create_workspace("Team", 2).unwrap();
    backend.changed();
    let plan = engine
        .lock()
        .unwrap()
        .create_document(notes, "Quarterly plan", KIND_MARKDOWN, None, 3)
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
    let keys = |cx: &mut TestAppContext, keys: &[&str]| {
        for key in keys {
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.press(key, cx);
            })
            .unwrap();
            cx.run_until_parked();
        }
    };
    let type_text = |cx: &mut TestAppContext, text: &str| {
        cx.update_window(handle, |_, window, cx| window.input(text, cx))
            .unwrap();
        cx.run_until_parked();
    };
    let select = |cx: &mut TestAppContext, workspace| {
        cx.update(|cx| {
            workbench.update(cx, |workbench, cx| {
                workbench.select_workspace(workspace, cx)
            })
        });
        cx.run_until_parked();
    };
    select(cx, team.into());

    // Another workspace, chosen by typing its name.
    keys(cx, &["ctrl-shift-o"]);
    type_text(cx, "Notes");
    keys(cx, &["enter"]);
    assert_eq!(
        cx.read(|cx| workbench.read(cx).selected_workspace()),
        Some(notes.into())
    );

    // A document, opened by typing part of its name.
    keys(cx, &["ctrl-o"]);
    type_text(cx, "quart");
    keys(cx, &["enter"]);
    let opened = cx.read(|cx| {
        workbench
            .read(cx)
            .editor()
            .map(|editor| editor.read(cx).resource())
    });
    assert_eq!(opened, Some(plan.into()));

    // In the source, Tab indents in the text; Escape leaves it for the
    // controls before it.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.set_mode(crate::shared::layout::Mode::Source, window, cx)
        });
        window.render_frame(cx);
    })
    .unwrap();
    keys(cx, &["tab", "escape"]);
    let now = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            focused(window)
        })
        .unwrap();
    assert!(
        now.as_deref()
            .is_some_and(|now| !now.contains("Document text")),
        "{now:?}"
    );

    // A dialog returns focus to where it was opened from.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| workbench.focus_search(window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    let before = cx
        .update_window(handle, |_, window, _| focused(window))
        .unwrap();
    assert!(before.is_some(), "search should have focus before dialog");
    keys(cx, &["ctrl-p", "escape"]);
    let after = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            focused(window)
        })
        .unwrap();
    assert_eq!(after, before);

    // Panes are resized by commands as by dragging their divider.
    let width = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let focused = workbench.read(cx).editing.layout.focused;
            window
                .find(gpui_kit::ElementId::NamedInteger(
                    "pane".into(),
                    u64::from(focused.0),
                ))
                .bounds()
                .size
                .width
        })
        .unwrap()
    };
    let run = |cx: &mut TestAppContext, command| {
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |workbench, cx| {
                workbench.run_command(command, window, cx)
            })
        })
        .unwrap();
        cx.run_until_parked();
    };
    run(cx, crate::shared::commands::Command::SplitRight);
    let before = width(cx);
    run(cx, crate::shared::commands::Command::GrowPane);
    let wider = width(cx);
    assert!(wider > before, "{wider:?} > {before:?}");
    run(cx, crate::shared::commands::Command::ShrinkPane);
    run(cx, crate::shared::commands::Command::ShrinkPane);
    assert!(width(cx) < wider);
}

/// The relative luminance of a color (WCAG 2.2), composited over `under`.
fn luminance(color: gpui_kit::Hsla, under: gpui_kit::Hsla) -> f32 {
    let (top, bottom) = (gpui_kit::Rgba::from(color), gpui_kit::Rgba::from(under));
    let blend = |a: f32, b: f32| a * top.a + b * (1. - top.a);
    let channel = |value: f32| {
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(blend(top.r, bottom.r))
        + 0.7152 * channel(blend(top.g, bottom.g))
        + 0.0722 * channel(blend(top.b, bottom.b))
}

/// The contrast ratio of a color on a background.
fn contrast(foreground: gpui_kit::Hsla, background: gpui_kit::Hsla) -> f32 {
    let base = gpui_kit::Rgba::from(background);
    let opaque = gpui_kit::Hsla::from(gpui_kit::Rgba { a: 1., ..base });
    let (a, b) = (luminance(foreground, opaque), luminance(opaque, opaque));
    let (light, dark) = if a > b { (a, b) } else { (b, a) };
    (light + 0.05) / (dark + 0.05)
}

/// The pairs of colors the interface draws text and controls with, and the
/// contrast each needs: 4.5:1 for text, 3:1 for the edges of controls and
/// focus indicators (WCAG 2.2, 1.4.3 and 1.4.11).
fn contrast_failures(cx: &gpui_kit::App) -> Vec<String> {
    use gpui_kit::component::ActiveTheme as _;
    let theme = cx.theme();
    let pairs = [
        (
            "foreground on background",
            theme.foreground,
            theme.background,
            4.5,
        ),
        (
            "muted text on background",
            theme.muted_foreground,
            theme.background,
            4.5,
        ),
        (
            "muted text on secondary",
            theme.muted_foreground,
            theme.secondary,
            4.5,
        ),
        (
            "muted text on sidebar",
            theme.muted_foreground,
            theme.sidebar,
            4.5,
        ),
        (
            "danger text on background",
            theme.danger,
            theme.background,
            4.5,
        ),
        (
            "warning text on background",
            theme.warning,
            theme.background,
            4.5,
        ),
        (
            "primary button text",
            theme.primary_foreground,
            theme.primary,
            4.5,
        ),
        (
            "danger button text",
            theme.danger_foreground,
            theme.danger,
            4.5,
        ),
        ("sidebar text", theme.sidebar_foreground, theme.sidebar, 4.5),
        (
            "active sidebar item text",
            theme.sidebar_accent_foreground,
            theme.sidebar_accent,
            4.5,
        ),
        ("popover text", theme.popover_foreground, theme.popover, 4.5),
        ("link on background", theme.link, theme.background, 4.5),
        (
            "input border on background",
            theme.input,
            theme.background,
            3.,
        ),
        ("focus ring on background", theme.ring, theme.background, 3.),
    ];
    let mut failures: Vec<String> = pairs
        .into_iter()
        .filter_map(|(name, foreground, background, needed)| {
            let ratio = contrast(foreground, background);
            (ratio < needed).then(|| format!("{name}: {ratio:.2} < {needed}"))
        })
        .collect();
    // Highlighted code, in code blocks and in plain Markdown, by design
    // rather than raised.
    for kind in crate::shared::code_colors::KINDS {
        let Some(color) = theme
            .highlight_theme
            .style(kind)
            .and_then(|style| style.color)
        else {
            continue;
        };
        for (place, background) in [("code block", theme.muted), ("page", theme.background)] {
            let ratio = contrast(color, background);
            if ratio < 4.5 {
                failures.push(format!("{kind} on {place}: {ratio:.2} < 4.5"));
            }
        }
    }
    for adjustment in crate::shared::contrast::ContrastReport::adjustments(cx) {
        if adjustment.token().starts_with("syntax.") {
            failures.push(format!("{} raised", adjustment.token()));
        }
    }
    failures
}

#[gpui_kit::test]
fn text_and_controls_have_enough_contrast_in_both_themes(cx: &mut TestAppContext) {
    init(cx);
    use crate::shared::appearance::{Appearance, Mode, ThemeChoice};
    let mut failures = Vec::new();
    for theme in [ThemeChoice::Default, ThemeChoice::HighContrast] {
        for (name, mode) in [("light", Mode::Light), ("dark", Mode::Dark)] {
            cx.update(|cx| {
                Appearance::choose_theme(theme.clone(), None, cx);
                Appearance::choose_mode(mode, None, cx);
                for failure in contrast_failures(cx) {
                    failures.push(format!("{theme:?} {name}: {failure}"));
                }
            });
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Controls a pointer reaches are at least 24 by 24 pixels (WCAG 2.5.8);
/// at 320 pixels wide, at 640, and with text at twice its size, every
/// control stays inside the window without scrolling sideways (1.4.10,
/// 1.4.4), and the sidebar takes turns with the document.
#[gpui_kit::test]
fn targets_are_large_enough_and_the_layout_reflows(cx: &mut TestAppContext) {
    init(cx);
    cx.update(crate::bind_keys);
    for (width, zoomed) in [
        (1180., false),
        (800., false),
        (640., false),
        (320., false),
        (1180., true),
        (1280., true),
    ] {
        let (backend, engine) = local_backend();
        let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
        backend.changed();
        let plan = engine
            .lock()
            .unwrap()
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        backend.changed();
        let options = gpui_kit::WindowOptions {
            window_bounds: Some(gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds {
                origin: gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(0.)),
                size: gpui_kit::size(gpui_kit::px(width), gpui_kit::px(700.)),
            })),
            ..window_options()
        };
        let (handle, workbench) = {
            let backend = Rc::clone(&backend);
            crate::shared::open_test_window(options, cx, |window, cx| {
                cx.new(|cx| Workbench::new(backend, window, cx))
            })
            .expect("open test window")
        };
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |workbench, cx| {
                workbench.open_document(plan.into(), window, cx);
                workbench.zoom(None, cx);
                if zoomed {
                    for _ in 0..8 {
                        workbench.zoom(Some(2.), cx);
                    }
                }
            });
        })
        .unwrap();
        cx.run_until_parked();
        let check = |cx: &mut TestAppContext, what: &str| {
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                let size = window.bounds().size;
                for element in window.elements() {
                    let Some(role) = element.role().filter(|role| is_control(*role)) else {
                        continue;
                    };
                    if !element.visible() {
                        continue;
                    }
                    let bounds = element.bounds();
                    let label = element.label().unwrap_or_default().to_owned();
                    assert!(
                        bounds.origin.x >= gpui_kit::px(-1.)
                            && bounds.origin.x + bounds.size.width <= size.width + gpui_kit::px(1.),
                        "{what}, {width} wide: {role:?} {label:?} at {:?} is outside the window",
                        bounds.origin.x
                    );
                    // A text field's target is its box, around the text the
                    // node covers.
                    let field = matches!(role, Role::TextInput | Role::MultilineTextInput);
                    if !zoomed && !field {
                        assert!(
                            bounds.size.width >= gpui_kit::px(24.)
                                && bounds.size.height >= gpui_kit::px(24.),
                            "{what}: {role:?} {label:?} is {:?} by {:?}",
                            bounds.size.width,
                            bounds.size.height
                        );
                    }
                }
            })
            .unwrap();
        };
        check(cx, "the document");
        let narrow = cx
            .update_window(handle, |_, window, _| {
                window.try_find("toggle-sidebar").is_some()
            })
            .unwrap();
        // Below 48 rem: 768 pixels, or 1536 with text at 200%.
        assert_eq!(
            narrow,
            width < 768. || zoomed,
            "{width} wide, zoomed {zoomed}"
        );
        // The bar above a narrow window's document holds the right sidebar's
        // toggle, which the pane's header then leaves out.
        let toggles = cx
            .update_window(handle, |_, window, _| {
                gpui_kit::test::TestQueryExt::find_all_by_label(
                    window,
                    &crate::i18n::tr("shell.open_right"),
                )
                .len()
            })
            .unwrap();
        assert_eq!(toggles, 1, "{width} wide, zoomed {zoomed}");
        if narrow {
            // The sidebar, in turn, fits as well.
            cx.update_window(handle, |_, window, cx| window.click("toggle-sidebar", cx))
                .unwrap();
            cx.run_until_parked();
            check(cx, "the sidebar");
        }
        cx.update(|cx| {
            workbench.update(cx, |workbench, cx| workbench.zoom(None, cx));
        });
    }
}

/// The comments beside a document need room for both: in a narrow window
/// they take the document's place, and the document comes back beside them
/// when the window is wide again (WCAG 1.4.10).
#[gpui_kit::test]
fn the_comments_take_the_document_s_place_in_a_narrow_window(cx: &mut TestAppContext) {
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
        });
        window.render_frame(cx);
        window.click("toggle-comments", cx);
    })
    .unwrap();
    cx.run_until_parked();
    // Both drawn: the frame that measures the pane, and the one after.
    let shown = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);
            let visible = |id: &'static str| {
                window.try_find(id).is_some_and(|element| {
                    element.visible() && element.bounds().size.width > gpui_kit::px(0.)
                })
            };
            (visible("comments"), visible("document-title"))
        })
        .unwrap()
    };
    assert_eq!(shown(cx), (true, true), "beside each other");
    // 560 pixels: below 48 rem the sidebar takes turns with the pane, which
    // then has the window's width, less than the 40 rem both need.
    cx.simulate_window_resize(
        handle,
        gpui_kit::size(gpui_kit::px(560.), gpui_kit::px(700.)),
    );
    cx.run_until_parked();
    assert_eq!(
        shown(cx),
        (true, false),
        "the comments in the document's place"
    );
    cx.simulate_window_resize(
        handle,
        gpui_kit::size(gpui_kit::px(1180.), gpui_kit::px(700.)),
    );
    cx.run_until_parked();
    assert_eq!(shown(cx), (true, true), "beside each other again");
}

/// What a screen reader found missing on the sign-in screens (Orca on
/// Linux): the title is a heading, the address field is named by its label
/// rather than its placeholder, each step is announced as it appears, and
/// the recovery key is read out, not only shown.
#[gpui_kit::test]
fn the_sign_in_screens_are_announced_and_read(cx: &mut TestAppContext) {
    use super::super::Platform;
    use super::super::sign_in::SignInView;
    use crate::i18n::tr;

    init(cx);
    let platform = Platform {
        options: None,
        default_server: "https://refmd.example".into(),
    };
    let (handle, _) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| SignInView::new(platform, None, None, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let headings = window.find_all_by_role(Role::Heading);
        assert!(
            headings
                .iter()
                .any(|heading| heading.label() == Some(&*tr("sign_in.title"))),
            "{:?}",
            headings
                .iter()
                .map(|h| h.label().map(str::to_owned))
                .collect::<Vec<_>>()
        );
        let field = window.find("server-address");
        assert_eq!(field.label(), Some(&*tr("sign_in.server")));
    })
    .unwrap();

    // The recovery key, as shown once after the account is created.
    struct Key(gpui_kit::FocusHandle);
    impl gpui_kit::Render for Key {
        fn render(
            &mut self,
            _: &mut Window,
            cx: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            super::super::sign_in::recovery_key("ABCD-EFGH-JKMN", &self.0, cx)
        }
    }
    let (handle, _) = {
        crate::shared::open_test_window(window_options(), cx, |_, cx| {
            cx.new(|cx| Key(cx.focus_handle().tab_stop(true)))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let key = window.find("recovery-key");
        assert_eq!(key.label(), Some("ABCD-EFGH-JKMN"));
        assert_eq!(key.value(), Some("ABCD-EFGH-JKMN"));
        assert_eq!(key.role(), Some(Role::Label));
        window.press("tab", cx);
        window.render_frame(cx);
        assert_eq!(window.find("recovery-key").focused(), Some(true));
    })
    .unwrap();
}

/// The view switch says which view is on: editing or reading.
#[gpui_kit::test]
fn view_modes_say_which_is_on(cx: &mut TestAppContext) {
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
        });
    })
    .unwrap();
    cx.run_until_parked();
    // The view switch says which view is on, and switches to the other.
    let label = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window
                .find(("toggle-reading", 1u64))
                .label()
                .map(str::to_owned)
        })
        .unwrap()
    };
    assert_eq!(
        label(cx).as_deref(),
        Some(&*crate::i18n::tr("tabs.current_editing"))
    );
    cx.update_window(handle, |_, window, cx| {
        window.click(("toggle-reading", 1u64), cx)
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        label(cx).as_deref(),
        Some(&*crate::i18n::tr("tabs.current_reading"))
    );
}

/// The window names the open document by its title, also after the title
/// is changed (WCAG 2.4.2): Orca read the old name before.
#[gpui_kit::test]
fn the_window_title_follows_a_renamed_document(cx: &mut TestAppContext) {
    init(cx);
    cx.update(crate::bind_keys);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let plan = engine
        .lock()
        .unwrap()
        .create_document(workspace, "Draft", KIND_MARKDOWN, None, 3)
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
        });
    })
    .unwrap();
    cx.run_until_parked();
    let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert_eq!(visual.window_title().as_deref(), Some("Draft — RefMD"));
    cx.update_window(handle, |_, window, cx| {
        let title = workbench
            .read(cx)
            .editor()
            .unwrap()
            .read(cx)
            .title_input()
            .clone();
        title.update(cx, |title, cx| title.focus(window, cx));
        window.render_frame(cx);
        window.press("ctrl-a", cx);
        window.input("Plan", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("tab", cx);
    })
    .unwrap();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    cx.run_until_parked();
    let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert_eq!(visual.window_title().as_deref(), Some("Plan — RefMD"));
}

/// The sidebar's trees are named and work from the keyboard: arrows move,
/// Right and Left open and close a folder, Enter opens the row (WCAG 2.1.1,
/// 4.1.2). Focus lands on a control when the workbench opens and after a
/// dialog closes, rather than on the window (2.4.3).
#[gpui_kit::test]
fn the_sidebar_trees_work_from_the_keyboard_and_focus_lands(cx: &mut TestAppContext) {
    init(cx);
    cx.update(crate::bind_keys);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let (plan, other) = {
        let mut engine = engine.lock().unwrap();
        let folder = engine
            .create_document(workspace, "Projects", KIND_FOLDER, None, 3)
            .unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, Some(folder), 3)
            .unwrap();
        let other = engine
            .create_document(workspace, "Other", KIND_MARKDOWN, None, 3)
            .unwrap();
        (plan, other)
    };
    backend.changed();
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let keys = |cx: &mut TestAppContext, keys: &[&str]| {
        for key in keys {
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.press(key, cx);
            })
            .unwrap();
            cx.run_until_parked();
        }
    };
    let now_focused = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);
            focused(window)
        })
        .unwrap()
        .unwrap_or_default()
    };
    let rows = |cx: &mut TestAppContext| -> Vec<String> {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window
                .find_all_by_role(Role::TreeItem)
                .iter()
                .filter_map(|row| row.label().map(str::to_owned))
                .collect()
        })
        .unwrap()
    };

    // The tree is named, and focus landed on the documents.
    let trees: Vec<String> = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window
                .find_all_by_role(Role::Tree)
                .iter()
                .filter_map(|tree| tree.label().map(str::to_owned))
                .collect()
        })
        .unwrap();
    assert_eq!(trees, [crate::i18n::tr("workbench.documents").to_string()]);
    assert!(
        now_focused(cx).contains("documents-tree"),
        "{}",
        now_focused(cx)
    );

    // Projects, closed at first, then Other; Right opens Projects, Left
    // closes it again.
    assert_eq!(rows(cx), ["Projects", "Other"]);
    keys(cx, &["home", "right"]);
    assert_eq!(rows(cx), ["Projects", "Plan", "Other"], "open");
    keys(cx, &["left"]);
    assert_eq!(rows(cx), ["Projects", "Other"], "closed");
    keys(cx, &["right", "right", "enter"]);
    let opened = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            workbench
                .read(cx)
                .editor()
                .map(|editor| editor.read(cx).resource())
        })
    };
    assert_eq!(opened(cx), Some(plan.into()));

    // Back in the tree, End and Enter open the last document.
    cx.update_window(handle, |_, window, cx| {
        let focus = workbench.read(cx).document_tree.read(cx).focus.clone();
        window.focus(&focus, cx);
    })
    .unwrap();
    keys(cx, &["end", "enter"]);
    assert_eq!(opened(cx), Some(other.into()));

    // A new workspace from its dialog: focus lands on the workspaces.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| workbench.new_workspace(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("Team", cx);
    })
    .unwrap();
    keys(cx, &["enter"]);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        let root = workbench.read(cx).focus.clone();
        assert!(window.focused(cx).is_some(), "something has focus");
        assert!(!root.is_focused(window), "focus is not left on the window");
    })
    .unwrap();
}

/// A dialog, such as the notifications, is named by its title and takes
/// focus when it opens;
/// closing it returns focus (WCAG 4.1.2, 2.4.3). Orca said only the
/// window's name when one opened.
#[gpui_kit::test]
fn dialogs_are_named_and_take_focus(cx: &mut TestAppContext) {
    init(cx);
    cx.update(crate::bind_keys);
    let (backend, _engine) = local_backend();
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
            workbench.open_notifications(window, cx);
        })
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let title = crate::i18n::tr("notifications.title");
        let dialogs = window.find_all_by_role(Role::Dialog);
        let dialog = dialogs
            .iter()
            .find(|dialog| dialog.label() == Some(&*title))
            .expect("a dialog named Notifications");
        let focused = window.focused(cx).expect("something has focus");
        assert!(
            focused.contains_focused(window, cx) || dialog.focused() == Some(true),
            "focus is in the dialog"
        );
    })
    .unwrap();
}

/// Each step of signing in puts focus on its main control, rather than
/// leaving it on the window (WCAG 2.4.3): Orca said only "RefMD frame".
#[gpui_kit::test]
fn each_step_of_signing_in_takes_focus(cx: &mut TestAppContext) {
    use super::super::Platform;
    use super::super::sign_in::SignInView;
    use refmd_engine::keystore::MemoryKeyStorage;
    use refmd_engine::session::{Paths, SessionOptions, auth};

    init(cx);
    let directory = tempfile::tempdir().unwrap();
    let platform = Platform {
        options: Some(SessionOptions {
            paths: Paths::at(directory.path()),
            keys: std::sync::Arc::new(MemoryKeyStorage::default()),
            client: auth::DESKTOP_CLIENT,
        }),
        default_server: "http://127.0.0.1:9".into(),
    };
    let (handle, _) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| SignInView::new(platform, None, None, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("sign-in", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        assert_eq!(window.find("open-browser").focused(), Some(true));
    })
    .unwrap();
}

/// A new device's screen has a level-one heading, and focus is on its main
/// control as its request progresses: the recovery key while it waits, the
/// emoji to compare, then asking again (WCAG 1.3.1, 2.4.3).
#[gpui_kit::test]
fn the_new_device_screen_has_a_heading_and_focus_follows_the_request(cx: &mut TestAppContext) {
    use super::super::backend::Backend;
    use super::super::enroll::EnrollView;
    use refmd_engine::Enrolling;
    use refmd_engine::session::SessionEvent;
    use refmd_engine::store::{DatabaseKey, Store};

    init(cx);
    let mut engine = refmd_engine::Engine::open(
        Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap(),
    )
    .unwrap();
    engine.prepare_device(refmd_engine::Id([7; 16])).unwrap();
    let backend = Rc::new(Backend::local(
        std::sync::Arc::new(std::sync::Mutex::new(engine)),
        "https://refmd.test",
        || {},
    ));
    let (handle, view) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| EnrollView::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let focused_on = |cx: &mut TestAppContext, progress: Enrolling, id: &'static str| {
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.on_session_event(SessionEvent::Enrollment(progress), cx)
            });
            window.render_frame(cx);
            window.render_frame(cx);
            assert_eq!(window.find(id).focused(), Some(true), "{id}");
        })
        .unwrap();
    };
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let heading = window.find("enroll-heading");
        assert_eq!(heading.role(), Some(Role::Heading));
        assert_eq!(heading.label(), Some(&*crate::i18n::tr("enroll.title")));
    })
    .unwrap();
    focused_on(cx, Enrolling::Waiting, "use-recovery-key");
    focused_on(
        cx,
        Enrolling::Compare {
            emoji: [1, 2, 3, 4, 5, 6, 7],
        },
        "enrollment-emoji",
    );
    focused_on(cx, Enrolling::Declined, "ask-again");
}

/// Mobile shell in narrow viewports: single 48px top bar (no duplicate pane
/// header), 6-button floating pill bottom navigation bar (Back, Forward,
/// Search, New note, Tabs `[N]`, Menu), 2-column Tab Switcher overlay, Ribbon
/// bottom sheet, and slide-over drawers with bottom view-switcher pills.
#[gpui_kit::test]
fn mobile_shell_navigation_tabs_ribbon_and_drawers(cx: &mut TestAppContext) {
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
    let diary = engine
        .lock()
        .unwrap()
        .create_document(workspace, "Diary", KIND_MARKDOWN, None, 4)
        .unwrap();
    backend.changed();

    let options = gpui_kit::WindowOptions {
        window_bounds: Some(gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds {
            origin: gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(0.)),
            size: gpui_kit::size(gpui_kit::px(390.), gpui_kit::px(844.)),
        })),
        ..window_options()
    };
    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(options, cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open mobile test window")
    };
    cx.run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_document(plan.into(), window, cx);
        });
        window.render_frame(cx);
        // Single top bar only — no duplicate desktop view-header in narrow mode.
        assert!(window.try_find("mobile-bottom-bar").is_some());
        assert!(window.try_find("mobile-nav-back").is_some());
        assert!(window.try_find("mobile-nav-forward").is_some());
        assert!(window.try_find("mobile-nav-search").is_some());
        assert!(window.try_find("mobile-nav-new").is_some());
        assert!(window.try_find("mobile-nav-tabs").is_some());
        assert!(window.try_find("mobile-nav-ribbon").is_some());
        assert!(
            window
                .try_find(gpui_kit::ElementId::NamedInteger("view-header".into(), 1))
                .is_none(),
            "duplicate desktop view-header should not render on mobile"
        );
    })
    .unwrap();

    // Open a second tab via the full-screen Tab Switcher overlay.
    cx.update_window(handle, |_, window, cx| {
        window.click("mobile-nav-tabs", cx);
        window.render_frame(cx);
        assert!(window.try_find("mobile-tab-switcher-overlay").is_some());
        assert!(window.try_find("mobile-tabs-count").is_some());
        assert!(window.try_find("mobile-tabs-done").is_some());
        window.click("mobile-tabs-new", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| wb.open_document(diary.into(), window, cx));
        window.render_frame(cx);
        // Re-open Tab Switcher and switch back to the first tab ("Plan").
        window.click("mobile-nav-tabs", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find(gpui_kit::ElementId::NamedInteger(
                    "mobile-tab-card".into(),
                    0
                ))
                .is_some()
        );
        assert!(
            window
                .try_find(gpui_kit::ElementId::NamedInteger(
                    "mobile-tab-card".into(),
                    1
                ))
                .is_some()
        );
        window.click(
            gpui_kit::ElementId::NamedInteger("mobile-tab-open".into(), 0),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("mobile-tab-switcher-overlay").is_none());
        assert_eq!(
            workbench
                .read(cx)
                .editor()
                .map(|editor| editor.read(cx).resource()),
            Some(plan.into())
        );
    })
    .unwrap();

    // Open and close the Ribbon bottom sheet via swipe-down on its handle.
    cx.update_window(handle, |_, window, cx| {
        window.click("mobile-nav-ribbon", cx);
        window.render_frame(cx);
        assert!(window.try_find("mobile-ribbon-overlay").is_some());
        assert!(window.try_find("mobile-ribbon-settings").is_some());
        let handle_bounds = window
            .try_find("mobile-ribbon-handle")
            .expect("ribbon drag handle")
            .bounds();
        let start = handle_bounds.center();
        let end = gpui_kit::point(start.x, start.y + gpui_kit::px(80.));
        let _ = window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(gpui_kit::MouseDownEvent {
                button: gpui_kit::MouseButton::Left,
                position: start,
                modifiers: gpui_kit::Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        let _ = window.dispatch_event(
            gpui_kit::PlatformInput::MouseUp(gpui_kit::MouseUpEvent {
                button: gpui_kit::MouseButton::Left,
                position: end,
                modifiers: gpui_kit::Modifiers::default(),
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);
        assert!(
            window.try_find("mobile-ribbon-overlay").is_none(),
            "swiping down on the ribbon sheet should dismiss it"
        );
    })
    .unwrap();

    // Open left slide-over drawer (keeping main document mounted underneath), then close.
    cx.update_window(handle, |_, window, cx| {
        window.click("toggle-sidebar", cx);
        window.render_frame(cx);
        assert!(window.try_find("left-sidebar").is_some());
        assert!(window.try_find("mobile-left-view-pill").is_some());
        assert!(window.try_find("mobile-drawer-counts").is_some());
        assert!(
            window.try_find("document-title").is_some(),
            "slide-over drawer should not unmount the active document underneath"
        );
        window.click("toggle-sidebar", cx);
        window.render_frame(cx);
        assert!(window.try_find("left-sidebar").is_none());
    })
    .unwrap();

    // Vertical pull-down gesture from the top of the stage shows the indicator
    // and opens the Command Palette on release.
    cx.update_window(handle, |_, window, cx| {
        let start = gpui_kit::point(gpui_kit::px(195.), gpui_kit::px(80.));
        let pulled = gpui_kit::point(gpui_kit::px(195.), gpui_kit::px(175.));
        let _ = window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(gpui_kit::MouseDownEvent {
                button: gpui_kit::MouseButton::Left,
                position: start,
                modifiers: gpui_kit::Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        let _ = window.dispatch_event(
            gpui_kit::PlatformInput::MouseMove(gpui_kit::MouseMoveEvent {
                position: pulled,
                pressed_button: Some(gpui_kit::MouseButton::Left),
                modifiers: gpui_kit::Modifiers::default(),
            }),
            cx,
        );
        window.render_frame(cx);
        assert!(
            window.try_find("mobile-pull-down-action").is_some(),
            "pulling down should display the quick-action indicator"
        );
        let _ = window.dispatch_event(
            gpui_kit::PlatformInput::MouseUp(gpui_kit::MouseUpEvent {
                button: gpui_kit::MouseButton::Left,
                position: pulled,
                modifiers: gpui_kit::Modifiers::default(),
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);
        assert!(window.try_find("mobile-pull-down-action").is_none());
        window.press("escape", cx);
        window.render_frame(cx);
    })
    .unwrap();

    // Open right slide-over drawer (with top document header and bottom view-switcher bar), then close.
    cx.update_window(handle, |_, window, cx| {
        window.click("toggle-right-sidebar", cx);
        window.render_frame(cx);
        assert!(window.try_find("right-sidebar").is_some());
        assert!(window.try_find("mobile-right-header").is_some());
        assert!(window.try_find("mobile-right-view-pill").is_some());
        window.click("toggle-right-sidebar", cx);
        window.render_frame(cx);
        assert!(window.try_find("right-sidebar").is_none());
    })
    .unwrap();

    // Horizontal swipe right from mid-screen live-peeks and opens the left drawer,
    // and horizontal swipe left closes it.
    cx.update_window(handle, |_, window, cx| {
        let start = gpui_kit::point(gpui_kit::px(60.), gpui_kit::px(400.));
        let mid = gpui_kit::point(gpui_kit::px(180.), gpui_kit::px(404.));
        let _ = window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(gpui_kit::MouseDownEvent {
                button: gpui_kit::MouseButton::Left,
                position: start,
                modifiers: gpui_kit::Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        let _ = window.dispatch_event(
            gpui_kit::PlatformInput::MouseMove(gpui_kit::MouseMoveEvent {
                position: mid,
                pressed_button: Some(gpui_kit::MouseButton::Left),
                modifiers: gpui_kit::Modifiers::default(),
            }),
            cx,
        );
        window.render_frame(cx);
        assert!(
            window.try_find("left-sidebar").is_some(),
            "horizontal drag right should live-peek the left drawer"
        );
        let _ = window.dispatch_event(
            gpui_kit::PlatformInput::MouseUp(gpui_kit::MouseUpEvent {
                button: gpui_kit::MouseButton::Left,
                position: mid,
                modifiers: gpui_kit::Modifiers::default(),
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);
        assert!(window.try_find("left-sidebar").is_some());
        assert!(window.try_find("mobile-drawer-header").is_some());
        // Close left drawer by swiping left.
        let close_start = gpui_kit::point(gpui_kit::px(220.), gpui_kit::px(400.));
        let close_end = gpui_kit::point(gpui_kit::px(90.), gpui_kit::px(402.));
        let _ = window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(gpui_kit::MouseDownEvent {
                button: gpui_kit::MouseButton::Left,
                position: close_start,
                modifiers: gpui_kit::Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        let _ = window.dispatch_event(
            gpui_kit::PlatformInput::MouseMove(gpui_kit::MouseMoveEvent {
                position: close_end,
                pressed_button: Some(gpui_kit::MouseButton::Left),
                modifiers: gpui_kit::Modifiers::default(),
            }),
            cx,
        );
        let _ = window.dispatch_event(
            gpui_kit::PlatformInput::MouseUp(gpui_kit::MouseUpEvent {
                button: gpui_kit::MouseButton::Left,
                position: close_end,
                modifiers: gpui_kit::Modifiers::default(),
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);
        assert!(
            window.try_find("left-sidebar").is_none(),
            "swiping left should dismiss the left drawer"
        );
    })
    .unwrap();

    // Tapping Search in the bottom pill opens the Quick Switcher, and `+` opens a new tab.
    cx.update_window(handle, |_, window, cx| {
        window.click("mobile-nav-search", cx);
        window.render_frame(cx);
        window.press("escape", cx);
        window.render_frame(cx);
        let before = workbench.read(cx).editing.layout.focused_pane().tabs.len();
        window.click("mobile-nav-new", cx);
        window.render_frame(cx);
        let after = workbench.read(cx).editing.layout.focused_pane().tabs.len();
        assert_eq!(after, before + 1);
    })
    .unwrap();
}
