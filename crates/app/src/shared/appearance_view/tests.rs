use std::rc::Rc;

use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{AppContext as _, TestAppContext, WindowOptions};

use super::AppearancePanel;
use crate::shared::appearance::{Appearance, NoStorage, ThemeChoice};

/// Install, then From address…, opens a field for a theme's address,
/// which says what is wrong with one it cannot use, and which Escape
/// closes.
#[gpui_kit::test]
fn a_theme_address_is_typed_in_a_field_that_opens_and_closes(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        Appearance::init(Rc::new(NoStorage), false, cx);
    });
    let (handle, _) = {
        crate::shared::open_test_window(WindowOptions::default(), cx, |_, cx| {
            cx.new(AppearancePanel::new)
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("theme-address").is_none());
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
        assert!(window.try_find("theme-address-error").is_some());
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("theme-address").is_none());
    })
    .unwrap();
}

/// Before sign-in, only light, dark, or the system's appearance is
/// offered; themes are chosen and installed in the preferences.
#[gpui_kit::test]
fn before_sign_in_only_the_appearance_is_offered(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        Appearance::init(Rc::new(NoStorage), false, cx);
    });
    for (compact, themes) in [(true, false), (false, true)] {
        let (handle, _) = {
            crate::shared::open_test_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|cx| {
                    if compact {
                        AppearancePanel::compact(cx)
                    } else {
                        AppearancePanel::new(cx)
                    }
                })
            })
            .expect("open test window")
        };
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let label = |key: &str| crate::i18n::tr(key).to_string();
            assert!(
                window
                    .try_find_by_label(&label("appearance.dark"))
                    .is_some()
            );
            assert_eq!(window.try_find("theme-choice").is_some(), themes);
            assert_eq!(window.try_find("theme-install").is_some(), themes);
            // The default theme brings no note about adjusted colors.
            assert!(window.try_find("contrast-summary").is_none());
        })
        .unwrap();
    }
}

/// The menu of themes lists GPUI Kit's themes, and choosing one applies
/// it and shows who made it.
#[gpui_kit::test]
fn a_published_theme_is_chosen_from_the_menu(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        Appearance::init(Rc::new(NoStorage), false, cx);
    });
    let (handle, _) = {
        crate::shared::open_test_window(WindowOptions::default(), cx, |_, cx| {
            cx.new(AppearancePanel::new)
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::choose_menu_item(window, "theme-choice", "Catppuccin Mocha", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(
            Appearance::theme(cx),
            ThemeChoice::Published("catppuccin-mocha".into())
        );
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("theme-choice").label(),
            Some(&*crate::i18n::tr_with(
                "theme.choice",
                &[("name", "Catppuccin Mocha")]
            ))
        );
        assert!(window.find("theme-details").visible());
    })
    .unwrap();
}
