use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::AppearancePanel;
use crate::i18n::{tr, tr_with};
use crate::shared::appearance::Appearance;
use crate::shared::contrast::ContrastReport;
use crate::shared::theme_builtin::Published;
use crate::shared::theme_package::NAMES_VERSION;
use crate::shared::theme_store::{InstalledTheme, Source};
use crate::shared::theme_style::Issue;

/// The most issues of a stylesheet the details list.
const MAX_ISSUES_SHOWN: usize = 12;

/// An issue of the stylesheet, for people.
fn issue_text(line: u32, issue: &Issue) -> SharedString {
    let line = line.to_string();
    let (key, text) = match issue {
        Issue::Selector(text) => ("theme.issue.selector", text),
        Issue::Property(text) => ("theme.issue.property", text),
        Issue::Value(text) => ("theme.issue.value", text),
        Issue::AtRule(text) => ("theme.issue.at_rule", text),
    };
    tr_with(key, &[("line", &line), ("text", text)])
}

impl AppearancePanel {
    /// How the colors of the theme in use fall short of the minimum
    /// contrast, if they do (themes section 8): one line saying how many and
    /// whether they are raised, with the colors listed on request.
    fn render_contrast(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let adjustments = ContrastReport::adjustments(cx).to_vec();
        let rule_shortfalls = crate::shared::theme_parts::adjustments(cx);
        let count = adjustments.len() + rule_shortfalls.len();
        if count == 0 {
            return None;
        }
        let raised = adjustments.iter().any(|adjustment| adjustment.applied())
            || rule_shortfalls.iter().any(|shortfall| shortfall.applied);
        let muted = cx.theme().muted_foreground;
        let open = self.contrast_open;
        let summary = if raised {
            crate::i18n::count("theme.contrast_raised", count)
        } else {
            crate::i18n::count("theme.contrast_below", count)
        };
        Some(
            v_flex()
                .id("contrast-summary")
                .test_support()
                .gap_1()
                .child(Label::new(summary).text_sm().text_color(muted))
                .child(
                    h_flex().child(
                        Button::new("contrast-colors")
                            .xsmall()
                            .ghost()
                            .label(if open {
                                tr("theme.contrast_hide")
                            } else {
                                tr("theme.contrast_show")
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.contrast_open = !this.contrast_open;
                                cx.notify();
                            })),
                    ),
                )
                .when(open, |this| {
                    this.children(adjustments.iter().map(|adjustment| {
                        let ratio = format!("{:.1}", adjustment.ratio());
                        let key = if adjustment.applied() {
                            "theme.adjustment"
                        } else {
                            "theme.shortfall"
                        };
                        Label::new(tr_with(
                            key,
                            &[("token", adjustment.token()), ("ratio", &ratio)],
                        ))
                        .text_xs()
                        .text_color(muted)
                    }))
                    .children(rule_shortfalls.iter().map(|shortfall| {
                        let ratio = format!("{:.1}", shortfall.ratio);
                        let key = if shortfall.applied {
                            "theme.rule_adjustment"
                        } else {
                            "theme.rule_shortfall"
                        };
                        Label::new(tr_with(key, &[("part", shortfall.part), ("ratio", &ratio)]))
                            .text_xs()
                            .text_color(muted)
                    }))
                })
                .into_any_element(),
        )
    }

    /// A published theme's name, author, and source, and how its colors fall
    /// short of the minimum contrast.
    pub(super) fn render_published(&self, theme: &Published, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        // A card, as an installed plugin's is.
        v_flex()
            .id("theme-details")
            .test_support()
            .gap_2()
            .p_3()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .child(Label::new(theme.name.clone()).font_weight(FontWeight::SEMIBOLD))
            .children(theme.author.as_ref().map(|author| {
                Label::new(tr_with("theme.by", &[("author", author)]))
                    .text_sm()
                    .text_color(muted)
            }))
            .children(
                theme
                    .url
                    .clone()
                    .map(|url| Label::new(url).text_sm().text_color(muted)),
            )
            .children(self.render_contrast(cx))
            .into_any_element()
    }

    pub(super) fn render_details(
        &self,
        theme: &InstalledTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let package = Appearance::loaded(cx).filter(|package| package.manifest.id == theme.id);
        let report = Appearance::stylesheet(cx).map(|stylesheet| stylesheet.report().clone());
        let not_applied: Vec<&str> = Appearance::stylesheet(cx)
            .map(|stylesheet| {
                crate::shared::theme_parts::NOT_APPLIED_YET
                    .into_iter()
                    .filter(|name| stylesheet.styles(name))
                    .collect()
            })
            .unwrap_or_default();
        let newer = package
            .as_ref()
            .is_some_and(|package| package.manifest.names > NAMES_VERSION);
        let source = match &theme.source {
            Source::File => tr("theme.source_file"),
            Source::Address(address) => SharedString::from(address.clone()),
        };
        let byline = match &theme.author {
            Some(author) => tr_with(
                "theme.byline",
                &[("version", &theme.version), ("author", author)],
            ),
            None => tr_with("theme.version", &[("version", &theme.version)]),
        };
        let id = theme.id.clone();
        let theme_for_removal = theme.clone();
        let settings = self.render_settings(&theme.id, cx);
        let font_failures = Appearance::font_failures(cx);
        // A card, as an installed plugin's is.
        v_flex()
            .id("theme-details")
            .gap_2()
            .p_3()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .child(Label::new(theme.name.clone()).font_weight(FontWeight::SEMIBOLD))
            .child(Label::new(byline).text_sm().text_color(muted))
            .child(Label::new(source).text_sm().text_color(muted))
            .when_some(package, |this, package| {
                this.children(package.manifest.fonts.iter().filter_map(|font| {
                    let license = font.license.as_ref()?;
                    let family = font.family.as_ref().unwrap_or(&font.file);
                    Some(
                        Label::new(tr_with(
                            "theme.font_license",
                            &[("family", family), ("license", license)],
                        ))
                        .text_sm()
                        .text_color(muted),
                    )
                }))
            })
            .children(settings)
            .children(font_failures.iter().map(|file| {
                Label::new(tr_with("theme.font_failed", &[("file", file)]))
                    .text_sm()
                    .text_color(muted)
            }))
            .when(!not_applied.is_empty(), |this| {
                this.child(
                    Label::new(tr_with(
                        "theme.not_applied_yet",
                        &[("names", &not_applied.join(", "))],
                    ))
                    .text_sm()
                    .text_color(muted),
                )
            })
            .when(newer, |this| {
                this.child(
                    Label::new(tr("theme.newer_names"))
                        .text_sm()
                        .text_color(muted),
                )
            })
            .when_some(
                report.filter(|report| !report.is_empty()),
                |this, report| {
                    let names: Vec<&str> =
                        report.unknown_names.iter().map(String::as_str).collect();
                    this.child(Label::new(tr("theme.style_issues")).text_sm())
                        .when(!names.is_empty(), |this| {
                            this.child(
                                Label::new(tr_with(
                                    "theme.unknown_names",
                                    &[("names", &names.join(", "))],
                                ))
                                .text_sm()
                                .text_color(muted),
                            )
                        })
                        .children(report.issues.iter().take(MAX_ISSUES_SHOWN).map(
                            |(line, issue)| {
                                Label::new(issue_text(*line, issue))
                                    .text_sm()
                                    .text_color(muted)
                            },
                        ))
                        .when(report.issues.len() > MAX_ISSUES_SHOWN, |this| {
                            let more = (report.issues.len() - MAX_ISSUES_SHOWN).to_string();
                            this.child(
                                Label::new(tr_with("theme.issue.more", &[("count", &more)]))
                                    .text_sm()
                                    .text_color(muted),
                            )
                        })
                },
            )
            .children(self.render_contrast(cx))
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .when_some(
                        self.update
                            .as_ref()
                            .filter(|(update_id, _)| *update_id == theme.id)
                            .map(|(_, update)| update.version.clone()),
                        |this, version| {
                            this.child(
                                Button::new("theme-apply-update")
                                    .small()
                                    .primary()
                                    .label(tr_with("theme.update_to", &[("version", &version)]))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.apply_update(window, cx)
                                    })),
                            )
                        },
                    )
                    .when(matches!(theme.source, Source::Address(_)), |this| {
                        let id = id.clone();
                        this.child(
                            Button::new("theme-check-update")
                                .small()
                                .label(tr("theme.check_update"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.check_for_update(id.clone(), window, cx)
                                })),
                        )
                    })
                    .child(
                        Button::new("theme-uninstall")
                            .small()
                            .danger()
                            .label(tr("theme.uninstall"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.confirm_uninstall(theme_for_removal.clone(), window, cx)
                            })),
                    ),
            )
            .into_any_element()
    }
}
