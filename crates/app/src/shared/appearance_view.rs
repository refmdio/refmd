//! The appearance section of the preferences, shared by both clients:
//! light, dark, or the system's appearance (requirement F-APP-1), the theme
//! in use, installing themes from a file or an address, and an installed
//! theme's details, updates, and removal (F-APP-4, themes section 9).

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::appearance::{Appearance, InstallError, Installed, Mode, ThemeChoice, Update};
use super::contrast::ContrastReport;
use super::theme_package::NAMES_VERSION;
use super::theme_store::{InstalledTheme, Source, theme_address};
use super::theme_style::Issue;
use super::workbench::section_heading;
use crate::i18n::{tr, tr_with};

fn mode_label(mode: Mode) -> SharedString {
    match mode {
        Mode::System => tr("appearance.system"),
        Mode::Light => tr("appearance.light"),
        Mode::Dark => tr("appearance.dark"),
    }
}

fn mode_id(mode: Mode) -> &'static str {
    match mode {
        Mode::System => "appearance-system",
        Mode::Light => "appearance-light",
        Mode::Dark => "appearance-dark",
    }
}

/// The most issues of a stylesheet the details list.
const MAX_ISSUES_SHOWN: usize = 12;

/// An issue of the stylesheet, for people.
fn issue_text(line: u32, issue: &Issue) -> SharedString {
    let line = line.to_string();
    let (key, text) = match issue {
        Issue::Selector(text) => ("theme.issue.selector", text),
        Issue::Property(text) => ("theme.issue.property", text),
        Issue::Value(text) => ("theme.issue.value", text),
        Issue::Clamped(text) => ("theme.issue.clamped", text),
        Issue::AtRule(text) => ("theme.issue.at_rule", text),
    };
    tr_with(key, &[("line", &line), ("text", text)])
}

/// What the panel reports about the last action.
#[derive(Clone)]
enum Status {
    None,
    Working,
    Done(SharedString),
    Failed(SharedString),
}

/// The appearance section.
pub struct AppearancePanel {
    status: Status,
    /// An update found for the installed theme in use.
    update: Option<(String, Update)>,
    /// The address field, while the user enters an address.
    address: Option<Entity<InputState>>,
    _subscriptions: Vec<Subscription>,
}

impl AppearancePanel {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            status: Status::None,
            update: None,
            address: None,
            _subscriptions: Vec::new(),
        }
    }

    fn report(&mut self, result: Result<Installed, InstallError>, cx: &mut Context<Self>) {
        self.status = match result {
            Ok(Installed::New(name)) => {
                Status::Done(tr_with("theme.installed", &[("name", &name)]))
            }
            Ok(Installed::Changed(name)) => {
                Status::Done(tr_with("theme.changed", &[("name", &name)]))
            }
            Ok(Installed::Unchanged(name)) => {
                Status::Done(tr_with("theme.unchanged", &[("name", &name)]))
            }
            Err(InstallError::Package(error)) => {
                let (key, value) = error.message_key();
                Status::Failed(tr_with(key, &[("path", value)]))
            }
            Err(InstallError::Replaces(name)) => {
                Status::Failed(tr_with("theme.replaces", &[("name", &name)]))
            }
            Err(InstallError::Failed(error)) => {
                Status::Failed(tr_with("theme.install_failed", &[("error", &error)]))
            }
        };
        cx.notify();
    }

    /// Installs a package, asking first when it would replace an installed
    /// theme from another source.
    fn install(
        &mut self,
        bytes: Vec<u8>,
        source: Source,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.status = Status::Working;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = Appearance::install(bytes.clone(), source.clone(), false, cx).await;
            match result {
                Err(InstallError::Replaces(name)) => {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.confirm_replace(name, bytes, source, window, cx)
                    });
                }
                result => {
                    let _ = this.update(cx, |this, cx| this.report(result, cx));
                }
            }
        })
        .detach();
    }

    fn confirm_replace(
        &mut self,
        name: String,
        bytes: Vec<u8>,
        source: Source,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.status = Status::None;
        cx.notify();
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            let bytes = bytes.clone();
            let source = source.clone();
            alert
                .title(tr_with("theme.replace_title", &[("name", &name)]))
                .description(tr("theme.replace_text"))
                .confirm()
                .ok_text(tr("theme.replace_ok"))
                .cancel_text(tr("common.cancel"))
                .on_ok(move |_, window, cx| {
                    let bytes = bytes.clone();
                    let source = source.clone();
                    this.update(cx, |this, cx| {
                        this.status = Status::Working;
                        cx.notify();
                        cx.spawn_in(window, async move |this, cx| {
                            let result = Appearance::install(bytes, source, true, cx).await;
                            let _ = this.update(cx, |this, cx| this.report(result, cx));
                        })
                        .detach();
                    })
                    .ok();
                    true
                })
        });
    }

    fn install_from_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pick = Appearance::host(cx).pick_package(cx);
        cx.spawn_in(window, async move |this, cx| match pick.await {
            Ok(Some(bytes)) => {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.install(bytes, Source::File, window, cx)
                });
            }
            Ok(None) => {}
            Err(error) => {
                let _ = this.update(cx, |this, cx| {
                    this.report(Err(InstallError::Failed(error)), cx)
                });
            }
        })
        .detach();
    }

    fn show_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.address.is_none() {
            let input = cx
                .new(|cx| InputState::new(window, cx).placeholder(tr("theme.address_placeholder")));
            let subscription = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.install_from_address(window, cx);
                }
            });
            self._subscriptions.push(subscription);
            input.update(cx, |input, cx| input.focus(window, cx));
            self.address = Some(input);
        }
        cx.notify();
    }

    fn install_from_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = &self.address else {
            return;
        };
        let text = input.read(cx).value().to_string();
        let Some(address) = theme_address(&text) else {
            self.status = Status::Failed(tr("theme.address_invalid"));
            cx.notify();
            return;
        };
        self.status = Status::Working;
        cx.notify();
        let download = Appearance::host(cx).download(&address, cx);
        cx.spawn_in(window, async move |this, cx| match download.await {
            Ok(bytes) => {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.address = None;
                    this.install(bytes, Source::Address(address), window, cx)
                });
            }
            Err(error) => {
                let _ = this.update(cx, |this, cx| {
                    this.report(Err(InstallError::Failed(error)), cx)
                });
            }
        })
        .detach();
    }

    fn check_for_update(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.status = Status::Working;
        self.update = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = Appearance::check_update(id.clone(), cx).await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(Some(update)) => {
                    this.status = Status::None;
                    this.update = Some((id, update));
                    cx.notify();
                }
                Ok(None) => {
                    this.status = Status::Done(tr("theme.up_to_date"));
                    cx.notify();
                }
                Err(error) => this.report(Err(error), cx),
            });
        })
        .detach();
    }

    fn apply_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, update)) = self.update.take() else {
            return;
        };
        self.install(update.bytes, update.source, window, cx);
    }

    fn confirm_uninstall(
        &mut self,
        theme: InstalledTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            let id = theme.id.clone();
            alert
                .title(tr_with("theme.uninstall_title", &[("name", &theme.name)]))
                .description(tr("theme.uninstall_text"))
                .confirm()
                .ok_text(tr("theme.uninstall_ok"))
                .cancel_text(tr("common.cancel"))
                .on_ok(move |_, _, cx| {
                    Appearance::uninstall(&id, cx);
                    this.update(cx, |this, cx| {
                        this.status = Status::None;
                        cx.notify();
                    })
                    .ok();
                    true
                })
        });
    }

    fn render_details(&self, theme: &InstalledTheme, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let package = Appearance::loaded(cx).filter(|package| package.manifest.id == theme.id);
        let adjustments = ContrastReport::adjustments(cx).to_vec();
        let report = Appearance::stylesheet(cx).map(|stylesheet| stylesheet.report().clone());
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
        v_flex()
            .id("theme-details")
            .gap_2()
            .child(Label::new(theme.name.clone()).font_weight(FontWeight::SEMIBOLD))
            .child(Label::new(byline).text_sm().text_color(muted))
            .child(Label::new(source).text_sm().text_color(muted))
            .when_some(package, |this, package| {
                this.children(package.manifest.fonts.iter().map(|font| {
                    Label::new(tr_with(
                        "theme.font_license",
                        &[("family", &font.family), ("license", &font.license)],
                    ))
                    .text_sm()
                    .text_color(muted)
                }))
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
            .when(!adjustments.is_empty(), |this| {
                this.child(Label::new(tr("theme.adjusted")).text_sm())
                    .children(adjustments.iter().map(|adjustment| {
                        Label::new(tr_with(
                            "theme.adjustment",
                            &[
                                ("token", adjustment.token()),
                                ("ratio", &format!("{:.1}", adjustment.ratio())),
                            ],
                        ))
                        .text_sm()
                        .text_color(muted)
                    }))
            })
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

impl Render for AppearancePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = Appearance::mode(cx);
        let theme = Appearance::theme(cx);
        let safe = Appearance::safe(cx);
        let installed = Appearance::installed(cx);
        let adjusted = !ContrastReport::adjustments(cx).is_empty();
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let mut options: Vec<(ThemeChoice, SharedString, SharedString)> = vec![
            (
                ThemeChoice::Default,
                tr("theme.default"),
                "theme-default".into(),
            ),
            (
                ThemeChoice::HighContrast,
                tr("theme.high_contrast"),
                "theme-high-contrast".into(),
            ),
        ];
        options.extend(installed.iter().map(|installed| {
            (
                ThemeChoice::Installed(installed.id.clone()),
                SharedString::from(installed.name.clone()),
                SharedString::from(format!("theme-{}", installed.id)),
            )
        }));
        let selected_installed = match &theme {
            ThemeChoice::Installed(id) => installed
                .iter()
                .find(|installed| &installed.id == id)
                .cloned(),
            _ => None,
        };
        v_flex()
            .id("appearance-section")
            .test_support()
            .gap_3()
            .child(section_heading("heading-appearance", tr("appearance.label")).text_sm())
            .child(h_flex().id("appearance-mode").gap_1().flex_wrap().children(
                Mode::ALL.into_iter().map(|option| {
                    Button::new(mode_id(option))
                        .small()
                        .label(mode_label(option))
                        .selected(mode == option)
                        .on_click(move |_, window, cx| {
                            Appearance::choose_mode(option, Some(window), cx)
                        })
                }),
            ))
            .child(section_heading("heading-theme", tr("theme.label")).text_sm())
            .child(h_flex().id("theme-choice").gap_1().flex_wrap().children(
                options.into_iter().map(|(option, label, id)| {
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
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        Button::new("theme-install-file")
                            .small()
                            .ghost()
                            .label(tr("theme.install_file"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.install_from_file(window, cx)
                            })),
                    )
                    .child(
                        Button::new("theme-install-address")
                            .small()
                            .ghost()
                            .label(tr("theme.install_address"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.show_address(window, cx)),
                            ),
                    ),
            )
            .when_some(self.address.clone(), |this, input| {
                this.child(
                    h_flex()
                        .gap_1()
                        .child(Input::new(&input).small().id("theme-address"))
                        .child(
                            Button::new("theme-address-install")
                                .small()
                                .primary()
                                .label(tr("theme.install"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.install_from_address(window, cx)
                                })),
                        ),
                )
            })
            .map(|this| match &self.status {
                Status::None => this,
                Status::Working => {
                    this.child(Label::new(tr("theme.working")).text_sm().text_color(muted))
                }
                Status::Done(text) => this.child(Label::new(text.clone()).text_sm()),
                Status::Failed(text) => this.child(
                    div()
                        .id("theme-status")
                        .role(Role::Alert)
                        .child(Label::new(text.clone()).text_sm().text_color(danger)),
                ),
            })
            .when(safe, |this| {
                this.child(
                    Label::new(tr("theme.default_in_use"))
                        .text_sm()
                        .text_color(muted),
                )
            })
            .when_some(selected_installed.filter(|_| !safe), |this, installed| {
                this.child(self.render_details(&installed, cx))
            })
            .when(
                adjusted && !safe && !matches!(theme, ThemeChoice::Installed(_)),
                |this| this.child(Label::new(tr("theme.adjusted")).text_sm().text_color(muted)),
            )
    }
}
