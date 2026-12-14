//! This device's preferences: the interface's language, and whether a font
//! for its script is installed (requirement 2.6).

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Platform, choose_language, chosen_language};
use crate::i18n::{Language, tr, tr_with};

/// The platform, for preferences recorded in the data directory.
#[derive(Clone)]
pub struct PlatformGlobal(pub Platform);

impl Global for PlatformGlobal {}

/// A script that the systems the desktop client runs on may lack a font
/// for: the languages written in it, the families that cover it (those
/// macOS and Windows install, and common ones on Linux), and one to suggest.
struct ScriptFonts {
    /// Catalog tags or their language subtags, such as `ja` or `zh-TW`.
    languages: &'static [&'static str],
    families: &'static [&'static str],
    suggestion: &'static str,
}

/// The scripts whose fonts may be missing. A language not listed is written
/// in a script every system has a font for.
const SCRIPTS: &[ScriptFonts] = &[
    ScriptFonts {
        languages: &["ja"],
        families: &[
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
        ],
        suggestion: "Noto Sans CJK JP",
    },
    ScriptFonts {
        languages: &["zh-TW", "zh-HK", "zh-MO"],
        families: &[
            "PingFang",
            "Microsoft JhengHei",
            "Noto Sans CJK",
            "Noto Sans TC",
            "Source Han",
            "Sarasa",
        ],
        suggestion: "Noto Sans CJK TC",
    },
    ScriptFonts {
        languages: &["zh"],
        families: &[
            "PingFang",
            "Microsoft YaHei",
            "Noto Sans CJK",
            "Noto Sans SC",
            "Source Han",
            "WenQuanYi",
            "Sarasa",
        ],
        suggestion: "Noto Sans CJK SC",
    },
    ScriptFonts {
        languages: &["ko"],
        families: &[
            "Apple SD Gothic",
            "Malgun Gothic",
            "Noto Sans CJK",
            "Noto Sans KR",
            "Nanum",
            "Source Han",
        ],
        suggestion: "Noto Sans CJK KR",
    },
];

/// The script of a language, if a font for it may be missing: the entry
/// that names its tag, or else its language subtag.
fn script_of(tag: &str) -> Option<&'static ScriptFonts> {
    let language = tag.split('-').next().unwrap_or(tag);
    SCRIPTS
        .iter()
        .find(|script| script.languages.contains(&tag))
        .or_else(|| {
            SCRIPTS
                .iter()
                .find(|script| script.languages.contains(&language))
        })
}

/// The font to suggest when no installed font covers a language's script,
/// or `None` when one does or none is needed.
fn missing_font(tag: &str, installed: &[String]) -> Option<&'static str> {
    let script = script_of(tag)?;
    let covered = installed
        .iter()
        .any(|name| script.families.iter().any(|family| name.contains(family)));
    (!covered).then_some(script.suggestion)
}

/// The font to suggest for the interface's language, if it lacks one.
pub fn missing_font_for_language(cx: &App) -> Option<&'static str> {
    missing_font(
        crate::i18n::current().tag(),
        &cx.text_system().all_font_names(),
    )
}

/// Shows once that no installed font covers the interface's language.
pub fn warn_missing_font(window: &mut Window, cx: &mut App) {
    if let Some(font) = missing_font_for_language(cx) {
        crate::shared::workbench::notify(window, tr_with("fonts.missing", &[("font", font)]), cx);
    }
}

pub struct PreferencesPanel {
    choice: Option<Language>,
    /// The font to suggest, when none covers the language's script.
    missing_font: Option<&'static str>,
    appearance: Entity<crate::shared::appearance_view::AppearancePanel>,
    show_agent_skill: bool,
}

impl PreferencesPanel {
    /// The preferences before sign-in: the language, and light, dark, or the
    /// system's appearance; themes are chosen in the preferences.
    pub fn for_sign_in(cx: &mut Context<Self>) -> Self {
        Self {
            appearance: cx.new(crate::shared::appearance_view::AppearancePanel::compact),
            show_agent_skill: false,
            ..Self::new(cx)
        }
    }

    pub fn new(cx: &mut Context<Self>) -> Self {
        let choice = cx
            .try_global::<PlatformGlobal>()
            .and_then(|platform| chosen_language(&platform.0));
        Self {
            choice,
            missing_font: missing_font_for_language(cx),
            appearance: cx.new(crate::shared::appearance_view::AppearancePanel::new),
            show_agent_skill: true,
        }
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
        self.missing_font = missing_font_for_language(cx);
        crate::shared::appearance::LanguageSync::notify(choice, cx);
        cx.refresh_windows();
        cx.notify();
    }
}

impl Render for PreferencesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let this = cx.entity().downgrade();
        let menu = crate::shared::workbench::language_menu(self.choice, move |choice, _, cx| {
            this.update(cx, |this, cx| this.choose(choice, cx)).ok();
        });
        v_flex()
            .id("preferences-panel")
            .test_support()
            .w_full()
            .gap_3()
            .child(crate::shared::settings_view::setting_row(
                tr("language.label"),
                Some(tr("settings.language_hint")),
                menu,
                cx,
            ))
            .when_some(self.missing_font, |this, font| {
                this.child(
                    Label::new(tr_with("fonts.missing", &[("font", font)]))
                        .text_sm()
                        .text_color(muted),
                )
            })
            .child(self.appearance.clone())
            .when(self.show_agent_skill, |this| {
                this.child(crate::shared::settings_view::setting_row(
                    tr("settings.agent_skill_label"),
                    Some(tr("settings.agent_skill_hint")),
                    {
                        use gpui_kit::component::Sizable as _;
                        gpui_kit::component::button::Button::new("install-agent-skill")
                            .small()
                            .outline()
                            .label(tr("settings.agent_skill_install"))
                            .on_click(|_, window, cx| match install_agent_skill() {
                                Ok(path) => crate::shared::workbench::notify(
                                    window,
                                    tr_with(
                                        "settings.agent_skill_installed",
                                        &[("path", &path.display().to_string())],
                                    ),
                                    cx,
                                ),
                                Err(error) => crate::shared::workbench::notify(
                                    window,
                                    tr_with("settings.agent_skill_failed", &[("error", &error)]),
                                    cx,
                                ),
                            })
                    },
                    cx,
                ))
            })
    }
}

const AGENT_SKILL_MD: &str = include_str!("../../../cli/assets/SKILL.md");

fn install_agent_skill() -> Result<std::path::PathBuf, String> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
        .ok_or_else(|| "home directory not found".to_owned())?;
    let dir = home.join(".agents").join("skills").join("refmd");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join("SKILL.md");
    std::fs::write(&path, AGENT_SKILL_MD).map_err(|e| e.to_string())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::missing_font;

    #[test]
    fn suggests_a_font_for_scripts_without_one() {
        let names = |names: &[&str]| {
            names
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>()
        };
        let latin = names(&["DejaVu Sans", "Liberation Serif"]);
        assert_eq!(missing_font("ja", &latin), Some("Noto Sans CJK JP"));
        assert_eq!(missing_font("zh-TW", &latin), Some("Noto Sans CJK TC"));
        assert_eq!(missing_font("zh-CN", &latin), Some("Noto Sans CJK SC"));
        assert_eq!(missing_font("ko", &latin), Some("Noto Sans CJK KR"));
        // Scripts every system covers need nothing.
        assert_eq!(missing_font("en", &latin), None);
        assert_eq!(missing_font("de", &latin), None);
        assert_eq!(missing_font("ja", &names(&["Hiragino Sans"])), None);
        assert_eq!(missing_font("ja", &names(&["Noto Sans CJK JP"])), None);
    }
}
