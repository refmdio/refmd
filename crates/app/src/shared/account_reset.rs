//! Starting over with a new account, for a user who lost every device and the
//! recovery key (key hierarchy, section 2.7). It is offered on the screen of
//! a device waiting to be added, and asks the user to type a word to confirm,
//! after saying what is lost.

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, h_flex, v_flex};
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::theme_parts::{SafeButton, SafeTone, protected_surface, safe_button, safe_text};

pub enum ResetEvent {
    /// The user confirmed starting over, with their display name for the new
    /// account.
    Confirm(String),
    /// The user went back.
    Cancel,
}

/// The warning and confirmation before starting over with a new account.
pub struct ResetForm {
    display_name: Entity<InputState>,
    confirm: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ResetEvent> for ResetForm {}

impl ResetForm {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let display_name = cx.new(|cx| InputState::new(window, cx));
        let confirm = cx.new(|cx| InputState::new(window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&display_name, window, |this, _, event, _, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } if this.confirmed(cx) => {
                    cx.emit(ResetEvent::Confirm(this.display_name(cx)));
                }
                _ => {}
            }),
            cx.subscribe_in(&confirm, window, |this, _, event, _, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } if this.confirmed(cx) => {
                    cx.emit(ResetEvent::Confirm(this.display_name(cx)));
                }
                _ => {}
            }),
        ];
        display_name.update(cx, |input, cx| input.focus(window, cx));
        Self {
            display_name,
            confirm,
            _subscriptions: subscriptions,
        }
    }

    /// The trimmed display name typed for the new account.
    pub fn display_name(&self, cx: &App) -> String {
        self.display_name.read(cx).value().trim().to_owned()
    }

    /// Whether the user entered a display name and typed the confirmation word.
    pub fn confirmed(&self, cx: &App) -> bool {
        !self.display_name(cx).is_empty() && is_confirmation(&self.confirm.read(cx).value())
    }
}

/// Whether `typed` is the confirmation word of the interface's language, or
/// the English one.
pub fn is_confirmation(typed: &str) -> bool {
    let typed = typed.trim().to_lowercase();
    !typed.is_empty() && (typed == tr("reset.word").to_lowercase() || typed == "reset")
}

impl Render for ResetForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let confirmed = self.confirmed(cx);
        // What is lost, and what others see: a protected part (themes,
        // section 8), which a theme cannot hide or restyle.
        protected_surface(true, cx)
            .id("reset-account")
            .test_support()
            .p_3()
            .rounded(cx.theme().radius)
            .border_1()
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        safe_text(tr("reset.title"), SafeTone::Normal, cx)
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(safe_text(tr("reset.lost"), SafeTone::Danger, cx).text_sm())
                    .child(safe_text(tr("reset.others"), SafeTone::Normal, cx).text_sm())
                    .child(
                        v_flex()
                            .gap_1()
                            .child(Label::new(tr("account.your_name")).text_sm())
                            .child(
                                Input::new(&self.display_name)
                                    .id("reset-display-name")
                                    .aria_label(tr("account.your_name")),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                Label::new(tr_with(
                                    "reset.type_word",
                                    &[("word", &tr("reset.word"))],
                                ))
                                .text_sm(),
                            )
                            .child(Input::new(&self.confirm).id("reset-confirm").aria_label(
                                tr_with("reset.type_word", &[("word", &tr("reset.word"))]),
                            )),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .justify_end()
                            .flex_wrap()
                            .child(
                                safe_button(Button::new("reset-cancel"), SafeButton::Secondary, cx)
                                    .label(tr("common.back"))
                                    .on_click(
                                        cx.listener(|_, _, _, cx| cx.emit(ResetEvent::Cancel)),
                                    ),
                            )
                            .child(
                                safe_button(Button::new("reset-start"), SafeButton::Danger, cx)
                                    .label(tr("reset.start"))
                                    .disabled(!confirmed)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if this.confirmed(cx) {
                                            cx.emit(ResetEvent::Confirm(this.display_name(cx)));
                                        }
                                    })),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::is_confirmation;
    use crate::i18n::tr;

    #[test]
    fn the_word_is_typed_in_the_language_or_in_english() {
        assert!(is_confirmation(" Reset "));
        assert!(is_confirmation(&tr("reset.word")));
        assert!(!is_confirmation(""));
        assert!(!is_confirmation("reset now"));
    }
}
