//! The screen shown when this device's data was written by an incompatible
//! version of RefMD (storage, section 1): the data cannot be read, so the
//! user removes it from this device, after a protected confirmation, and
//! adds the device to the account again.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;

use crate::i18n::tr;
use crate::shared::theme_parts::{SafeTone, protected_alert, safe_text};

/// What the user decided.
pub enum IncompatibleEvent {
    /// Remove this device's data and start again with signing in.
    Remove,
}

pub struct IncompatibleView {
    focus: FocusHandle,
    focused: bool,
    removing: bool,
}

impl EventEmitter<IncompatibleEvent> for IncompatibleView {}

impl IncompatibleView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle().tab_stop(true),
            focused: false,
            removing: false,
        }
    }

    /// Whether the removal was confirmed and is under way.
    #[cfg(test)]
    pub fn removing(&self) -> bool {
        self.removing
    }

    /// Asks before removing the data, in a protected confirmation (themes
    /// section 8), since it deletes what this device holds.
    pub fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            protected_alert(true, move |alert, _, cx| {
                let this = this.clone();
                alert
                    .title(tr("incompatible.confirm_title"))
                    .description(safe_text(
                        tr("incompatible.confirm_text"),
                        SafeTone::Normal,
                        cx,
                    ))
                    .confirm()
                    .ok_text(tr("incompatible.remove"))
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            this.removing = true;
                            cx.emit(IncompatibleEvent::Remove);
                            cx.notify();
                        })
                        .ok();
                        true
                    })
            }),
        );
    }
}

impl Render for IncompatibleView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Focus starts on the one thing to do (WCAG 2.4.3).
        if !std::mem::replace(&mut self.focused, true) {
            window.focus(&self.focus, cx);
        }
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                v_flex()
                    .w(px(460.))
                    .max_w_full()
                    .p_6()
                    .gap_4()
                    .child(
                        div()
                            .id("incompatible-heading")
                            .role(Role::Heading)
                            .aria_level(1)
                            .aria_label(tr("incompatible.title"))
                            .test_support()
                            .child(
                                Label::new(tr("incompatible.title"))
                                    .text_xl()
                                    .font_weight(FontWeight::SEMIBOLD),
                            ),
                    )
                    .child(Label::new(tr("incompatible.text")))
                    .child(
                        h_flex().justify_end().child(
                            Button::new("remove-local-data")
                                .track_focus(&self.focus)
                                .danger()
                                .label(tr("incompatible.remove"))
                                .loading(self.removing)
                                .disabled(self.removing)
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.confirm(window, cx)),
                                ),
                        ),
                    ),
            )
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, Role, TestAppContext, WindowOptions};

    use super::{IncompatibleEvent, IncompatibleView};

    /// The screen has a heading, puts focus on its button, and removes the
    /// data only after the protected confirmation.
    #[gpui_kit::test]
    fn removal_is_confirmed_first(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        let removed = Rc::new(Cell::new(false));
        let (handle, view) = {
            crate::shared::open_test_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(IncompatibleView::new)
            })
            .expect("open test window")
        };
        let seen = removed.clone();
        cx.update(|cx| {
            cx.subscribe(&view, move |_, event, _| {
                let IncompatibleEvent::Remove = event;
                seen.set(true);
            })
            .detach()
        });
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);
            let heading = window.find("incompatible-heading");
            assert_eq!(heading.role(), Some(Role::Heading));
            assert_eq!(window.find("remove-local-data").focused(), Some(true));
            window.click("remove-local-data", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(!removed.get(), "not before the confirmation");
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("ok", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(removed.get());
        assert!(cx.read(|cx| view.read(cx).removing()));
    }
}
