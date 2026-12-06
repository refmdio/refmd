//! Installing themes and plugins, the same way on both of their pages: one
//! Install button whose menu installs from a file, through the system's
//! file dialog, or from an address, typed in a field that opens under the
//! button and closes once the download starts, with Escape, or with
//! Cancel. The pages keep what they install and how; this module draws the
//! controls.

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Escape, Input, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;

/// The Install button, with its menu of installing from a file or from an
/// address; busy while an installation is under way.
pub fn install_button(
    id: &'static str,
    busy: bool,
    from_file: impl Fn(&mut Window, &mut App) + 'static,
    from_address: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let from_file = std::rc::Rc::new(from_file);
    let from_address = std::rc::Rc::new(from_address);
    Button::new(id)
        .small()
        .outline()
        .label(tr("install.button"))
        .dropdown_caret(true)
        .loading(busy)
        .disabled(busy)
        .dropdown_menu(move |menu, _, _| {
            let (file, address) = (from_file.clone(), from_address.clone());
            menu.item(
                PopupMenuItem::new(tr("install.from_file"))
                    .on_click(move |_, window, cx| file(window, cx)),
            )
            .item(
                PopupMenuItem::new(tr("install.from_address"))
                    .on_click(move |_, window, cx| address(window, cx)),
            )
        })
}

/// The field an address is typed in, under the Install button: named by
/// what it installs, with an example, Cancel and Install beside it, and
/// what is wrong with the address under it.
#[allow(clippy::too_many_arguments)]
pub fn address_field<V: 'static>(
    id: &'static str,
    input: &Entity<InputState>,
    label: SharedString,
    error: Option<SharedString>,
    busy: bool,
    install: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    cancel: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    let cancel = std::rc::Rc::new(cancel);
    let on_escape = cancel.clone();
    v_flex()
        .id(id)
        .test_support()
        .gap_1()
        .child(
            h_flex()
                .gap_2()
                .items_center()
                // Escape closes the field, as Cancel does.
                .capture_action(cx.listener(move |this, _: &Escape, window, cx| {
                    cx.stop_propagation();
                    on_escape(this, window, cx);
                }))
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(input)
                            .small()
                            .id(SharedString::from(format!("{id}-input")))
                            .aria_label(label),
                    ),
                )
                .child(
                    Button::new(SharedString::from(format!("{id}-cancel")))
                        .small()
                        .ghost()
                        .label(tr("common.cancel"))
                        .on_click(cx.listener(move |this, _, window, cx| cancel(this, window, cx))),
                )
                .child(
                    Button::new(SharedString::from(format!("{id}-install")))
                        .small()
                        .primary()
                        .label(tr("install.install"))
                        .loading(busy)
                        .disabled(busy)
                        .on_click(
                            cx.listener(move |this, _, window, cx| install(this, window, cx)),
                        ),
                ),
        )
        .when_some(error, |this, error| {
            this.child(
                div()
                    .id(SharedString::from(format!("{id}-error")))
                    .role(Role::Alert)
                    .aria_label(error.clone())
                    .test_support()
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(error),
            )
        })
        .into_any_element()
}

/// What an installation did, or why it failed, on a line of its own.
pub fn status_line(id: &'static str, message: SharedString, error: bool, cx: &App) -> AnyElement {
    div()
        .id(id)
        .role(if error { Role::Alert } else { Role::Status })
        .aria_label(message.clone())
        .test_support()
        .text_sm()
        .text_color(if error {
            cx.theme().danger
        } else {
            cx.theme().muted_foreground
        })
        .child(message)
        .into_any_element()
}
