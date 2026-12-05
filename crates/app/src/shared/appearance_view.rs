//! The appearance section of the preferences: light, dark, or the system's,
//! and the theme (requirement F-APP-1). Shared by both clients.

use gpui_kit::component::button::Button;
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::appearance::{Appearance, Mode, ThemeChoice};
use super::contrast::ContrastReport;
use super::workbench::section_heading;
use crate::i18n::tr;

fn mode_label(mode: Mode) -> SharedString {
    match mode {
        Mode::System => tr("appearance.system"),
        Mode::Light => tr("appearance.light"),
        Mode::Dark => tr("appearance.dark"),
    }
}

/// The built-in themes, in the order they are offered.
fn built_in() -> [(ThemeChoice, SharedString); 2] {
    [
        (ThemeChoice::Default, tr("theme.default")),
        (ThemeChoice::HighContrast, tr("theme.high_contrast")),
    ]
}

/// The appearance section.
pub fn appearance_section(cx: &App) -> AnyElement {
    let mode = Appearance::mode(cx);
    let theme = Appearance::theme(cx);
    let safe = Appearance::safe(cx);
    let adjusted = !ContrastReport::adjustments(cx).is_empty();
    let muted = cx.theme().muted_foreground;
    v_flex()
        .id("appearance-section")
        .gap_3()
        .child(section_heading("heading-appearance", tr("appearance.label")).text_sm())
        .child(h_flex().id("appearance-mode").gap_1().flex_wrap().children(
            Mode::ALL.into_iter().map(|option| {
                Button::new(SharedString::from(
                    format!("appearance-{option:?}").to_lowercase(),
                ))
                .small()
                .label(mode_label(option))
                .selected(mode == option)
                .on_click(move |_, window, cx| Appearance::choose_mode(option, Some(window), cx))
            }),
        ))
        .child(section_heading("heading-theme", tr("theme.label")).text_sm())
        .child(h_flex().id("theme-choice").gap_1().flex_wrap().children(
            built_in().into_iter().map(|(option, label)| {
                let id = SharedString::from(format!("theme-{}", option_id(&option)));
                let selected = theme == option;
                Button::new(id)
                    .small()
                    .label(label)
                    .selected(selected)
                    .on_click(move |_, window, cx| {
                        Appearance::choose_theme(option.clone(), Some(window), cx)
                    })
            }),
        ))
        .when(safe, |this| {
            this.child(
                Label::new(tr("theme.default_in_use"))
                    .text_sm()
                    .text_color(muted),
            )
        })
        .when(adjusted && !safe, |this| {
            this.child(Label::new(tr("theme.adjusted")).text_sm().text_color(muted))
        })
        .into_any_element()
}

fn option_id(option: &ThemeChoice) -> &str {
    match option {
        ThemeChoice::Default => "default",
        ThemeChoice::HighContrast => "high-contrast",
        ThemeChoice::Installed(id) => id,
    }
}
