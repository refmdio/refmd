//! This device's preferences: the interface's language, and whether a font
//! for Japanese text is installed (requirement 2.6).

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Platform, choose_language, chosen_language};
use crate::i18n::{Language, tr};

/// The platform, for preferences recorded in the data directory.
#[derive(Clone)]
pub struct PlatformGlobal(pub Platform);

impl Global for PlatformGlobal {}

/// Families that cover Japanese on the platforms the desktop client runs
/// on: those macOS and Windows install, and common ones on Linux.
const JAPANESE_FAMILIES: [&str; 14] = [
    "Hiragino",
    "Yu Gothic",
    "YuGothic",
    "Meiryo",
    "MS Gothic",
    "Noto Sans CJK",
    "Noto Sans JP",
    "Noto Serif CJK",
    "Source Han",
    "IPAexGothic",
    "IPAGothic",
    "Takao",
    "VL Gothic",
    "Sarasa",
];

/// Whether an installed font covers Japanese text.
pub fn japanese_font_available(cx: &App) -> bool {
    has_japanese_family(&cx.text_system().all_font_names())
}

fn has_japanese_family(names: &[String]) -> bool {
    names
        .iter()
        .any(|name| JAPANESE_FAMILIES.iter().any(|family| name.contains(family)))
}

/// Shows once, when the interface is in Japanese, that no font covers it.
pub fn warn_missing_japanese_font(window: &mut Window, cx: &mut App) {
    if crate::i18n::current() == Language::Japanese && !japanese_font_available(cx) {
        crate::shared::workbench::notify(window, tr("fonts.missing_japanese"), cx);
    }
}

pub struct PreferencesPanel {
    choice: Option<Language>,
    japanese_font: bool,
}

impl PreferencesPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let choice = cx
            .try_global::<PlatformGlobal>()
            .and_then(|platform| chosen_language(&platform.0));
        Self {
            choice,
            japanese_font: japanese_font_available(cx),
        }
    }

    pub fn choice(&self) -> Option<Language> {
        self.choice
    }

    /// Changes the interface's language, or follows the system's with
    /// `None`, and draws every window again.
    pub fn choose(&mut self, choice: Option<Language>, cx: &mut Context<Self>) {
        self.choice = choice;
        match cx.try_global::<PlatformGlobal>().cloned() {
            Some(platform) => choose_language(&platform.0, choice),
            None => {
                crate::i18n::apply(choice, crate::i18n::system_language().as_deref());
            }
        }
        cx.refresh_windows();
        cx.notify();
    }
}

impl Render for PreferencesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let options: Vec<(Option<Language>, SharedString)> =
            std::iter::once((None, tr("language.system")))
                .chain(
                    Language::ALL
                        .into_iter()
                        .map(|language| (Some(language), SharedString::from(language.name()))),
                )
                .collect();
        v_flex()
            .id("preferences-panel")
            .test_support()
            .w_full()
            .gap_3()
            .child(
                crate::shared::workbench::section_heading(
                    "heading-language-label",
                    tr("language.label"),
                )
                .text_sm(),
            )
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .children(
                        options
                            .into_iter()
                            .enumerate()
                            .map(|(index, (choice, label))| {
                                Button::new(("language-option", index))
                                    .small()
                                    .label(label)
                                    .selected(self.choice == choice)
                                    .on_click(
                                        cx.listener(move |this, _, _, cx| this.choose(choice, cx)),
                                    )
                            }),
                    ),
            )
            .when(!self.japanese_font, |this| {
                this.child(
                    Label::new(tr("fonts.missing_japanese"))
                        .text_sm()
                        .text_color(muted),
                )
            })
            .child(crate::shared::appearance_view::appearance_section(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::has_japanese_family;

    #[test]
    fn recognizes_fonts_for_japanese() {
        let names = |names: &[&str]| {
            names
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>()
        };
        assert!(has_japanese_family(&names(&[
            "DejaVu Sans",
            "Noto Sans CJK JP"
        ])));
        assert!(has_japanese_family(&names(&["Hiragino Sans"])));
        assert!(!has_japanese_family(&names(&[
            "DejaVu Sans",
            "Liberation Serif"
        ])));
    }
}
