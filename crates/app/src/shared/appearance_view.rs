//! The appearance section of the preferences, shared by both clients:
//! light, dark, or the system's appearance (requirement F-APP-1), the theme
//! in use, installing themes from a file or an address, and an installed
//! theme's details, updates, and removal (F-APP-4, themes section 9).

use crate::shared::theme_parts::{SafeTone, dialog_part, protected_alert, safe_text};
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState, SliderValue};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::appearance::{Appearance, InstallError, Installed, Mode, ThemeChoice, Update};
use super::contrast::ContrastReport;
use super::theme_package::NAMES_VERSION;
use super::theme_settings::{SettingKind, SettingValue};
use super::theme_store::{InstalledTheme, Source, theme_address};
use super::theme_style::Issue;
use super::theme_values::{css_hex, parse_color};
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

/// The choice of light, dark, or the system's appearance.
fn mode_choice(mode: Mode, cx: &App) -> impl IntoElement {
    h_flex().child(
        crate::shared::workbench::segmented("appearance-mode", tr("appearance.label"), cx)
            .children(Mode::ALL.into_iter().map(|option| {
                crate::shared::workbench::segment(
                    mode_id(option),
                    mode_label(option),
                    mode == option,
                    cx,
                )
                .on_click(move |_, window, cx| Appearance::choose_mode(option, Some(window), cx))
            })),
    )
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
/// The controls of a theme's settings that keep state of their own.
struct SettingsForm {
    /// The theme and package the controls were made for.
    key: (String, String),
    colors: HashMap<String, Entity<ColorPickerState>>,
    numbers: HashMap<String, Entity<SliderState>>,
    _subscriptions: Vec<Subscription>,
}

pub struct AppearancePanel {
    /// Only light, dark, or the system's appearance, as before sign-in;
    /// themes are chosen and installed in the preferences.
    compact: bool,
    status: Status,
    form: Option<SettingsForm>,
    /// An update found for the installed theme in use.
    update: Option<(String, Update)>,
    /// The address field, made when the panel is first drawn, whether it
    /// shows, and what is wrong with the address typed.
    address: Option<Entity<InputState>>,
    address_open: bool,
    address_error: Option<SharedString>,
    /// Whether the colors below the minimum contrast are listed.
    contrast_open: bool,
    _subscriptions: Vec<Subscription>,
}

impl AppearancePanel {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            compact: false,
            status: Status::None,
            form: None,
            update: None,
            address: None,
            address_open: false,
            address_error: None,
            contrast_open: false,
            _subscriptions: Vec::new(),
        }
    }

    /// The section with only the choice of light, dark, or the system's
    /// appearance.
    #[cfg(any(not(target_arch = "wasm32"), test))]
    pub fn compact(cx: &mut Context<Self>) -> Self {
        Self {
            compact: true,
            ..Self::new(cx)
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
        window.open_alert_dialog(
            cx,
            protected_alert(true, move |alert, _, cx| {
                let this = this.clone();
                let bytes = bytes.clone();
                let source = source.clone();
                alert
                    .title(tr_with("theme.replace_title", &[("name", &name)]))
                    .description(safe_text(tr("theme.replace_text"), SafeTone::Muted, cx))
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
            }),
        );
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

    /// The address field, made the first time it is needed, which installs
    /// from the address typed on Enter.
    fn address_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some(input) = &self.address {
            return input.clone();
        }
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("theme.address_placeholder")));
        let subscription = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.install_from_address(window, cx);
            }
        });
        self._subscriptions.push(subscription);
        self.address = Some(input.clone());
        input
    }

    fn show_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.address_open = true;
        self.address_error = None;
        // After the menu that asked for it gives focus back to its button.
        let input = self.address_input(window, cx);
        window.defer(cx, move |window, cx| {
            input.update(cx, |input, cx| input.focus(window, cx));
        });
        cx.notify();
    }

    fn close_address(&mut self, cx: &mut Context<Self>) {
        self.address_open = false;
        self.address_error = None;
        cx.notify();
    }

    fn install_from_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.address.clone().filter(|_| self.address_open) else {
            return;
        };
        let text = input.read(cx).value().to_string();
        let Some(address) = theme_address(&text) else {
            self.address_error = Some(tr("theme.address_invalid"));
            cx.notify();
            return;
        };
        // The field closes as the download starts, and is empty when it
        // opens again; what follows is told beside the theme.
        self.address_open = false;
        self.address_error = None;
        input.update(cx, |input, cx| input.set_value("", window, cx));
        self.status = Status::Working;
        cx.notify();
        let download = Appearance::host(cx).download(&address, cx);
        cx.spawn_in(window, async move |this, cx| match download.await {
            Ok(bytes) => {
                let _ = this.update_in(cx, |this, window, cx| {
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
        window.open_alert_dialog(
            cx,
            protected_alert(true, move |alert, _, cx| {
                let this = this.clone();
                let id = theme.id.clone();
                alert
                    .title(tr_with("theme.uninstall_title", &[("name", &theme.name)]))
                    .description(safe_text(tr("theme.uninstall_text"), SafeTone::Muted, cx))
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
            }),
        );
    }

    /// Makes the stateful controls of the settings of the theme in use, when
    /// the theme or its package changed.
    fn ensure_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = match (Appearance::theme(cx), Appearance::loaded(cx)) {
            (ThemeChoice::Installed(id), Some(package)) if package.manifest.id == id => {
                (id, package.hash.clone())
            }
            _ => {
                self.form = None;
                return;
            }
        };
        if self.form.as_ref().is_some_and(|form| form.key == key) {
            return;
        }
        let id = key.0.clone();
        let mut form = SettingsForm {
            key,
            colors: HashMap::new(),
            numbers: HashMap::new(),
            _subscriptions: Vec::new(),
        };
        for (setting, value) in Appearance::settings(cx) {
            match (&setting.kind, &value) {
                (SettingKind::Color, SettingValue::Color(text)) => {
                    let color = parse_color(text);
                    let state = cx.new(|cx| {
                        let state = ColorPickerState::new(window, cx);
                        match color {
                            Some(color) => state.default_value(color),
                            None => state,
                        }
                    });
                    let theme = id.clone();
                    let setting_id = setting.id.clone();
                    form._subscriptions
                        .push(cx.subscribe(&state, move |_, _, event, cx| {
                            let ColorPickerEvent::Change(color) = event;
                            let value = color.map(|color| SettingValue::Color(css_hex(color)));
                            Appearance::set_setting(&theme, &setting_id, value, cx);
                            cx.notify();
                        }));
                    form.colors.insert(setting.id.clone(), state);
                }
                (SettingKind::Number { min, max, step, .. }, SettingValue::Number(number)) => {
                    let mut slider = SliderState::new()
                        .min(*min as f32)
                        .max(*max as f32)
                        .default_value(*number as f32);
                    if *step > 0. {
                        slider = slider.step(*step as f32);
                    }
                    let state = cx.new(|_| slider);
                    let theme = id.clone();
                    let setting_id = setting.id.clone();
                    form._subscriptions
                        .push(cx.subscribe(&state, move |_, _, event, cx| {
                            if let SliderEvent::Release(SliderValue::Single(number)) = event {
                                let value = SettingValue::Number(f64::from(*number));
                                Appearance::set_setting(&theme, &setting_id, Some(value), cx);
                                cx.notify();
                            }
                        }));
                    form.numbers.insert(setting.id.clone(), state);
                }
                _ => {}
            }
        }
        self.form = Some(form);
    }

    fn reset_settings(&mut self, id: String, cx: &mut Context<Self>) {
        Appearance::reset_settings(&id, cx);
        // The controls are made again with the defaults.
        self.form = None;
        cx.notify();
    }

    /// The controls of the settings of the theme in use.
    fn render_settings(&self, id: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let settings = Appearance::settings(cx);
        if settings.is_empty() {
            return None;
        }
        let form = self.form.as_ref()?;
        let language = crate::i18n::current().tag().to_owned();
        let muted = cx.theme().muted_foreground;
        let rows = settings
            .into_iter()
            .enumerate()
            .map(|(index, (setting, value))| {
                let label = SharedString::from(setting.label(&language).to_owned());
                let control: AnyElement = match (&setting.kind, &value) {
                    (SettingKind::Color, _) => match form.colors.get(&setting.id) {
                        Some(state) => ColorPicker::new(state)
                            .accessibility_label(label.clone())
                            .into_any_element(),
                        None => div().into_any_element(),
                    },
                    (SettingKind::Number { .. }, SettingValue::Number(number)) => {
                        let text = setting.css(&SettingValue::Number(*number));
                        match form.numbers.get(&setting.id) {
                            Some(state) => {
                                h_flex()
                                    .gap_2()
                                    .flex_1()
                                    .child(div().flex_1().min_w(px(96.)).child(
                                        Slider::new(state).accessibility_label(label.clone()),
                                    ))
                                    .child(Label::new(text).text_sm().text_color(muted))
                                    .into_any_element()
                            }
                            None => div().into_any_element(),
                        }
                    }
                    (SettingKind::Choice { options }, SettingValue::Choice(chosen)) => h_flex()
                        .gap_1()
                        .flex_wrap()
                        .children(options.iter().enumerate().map(|(option_index, (name, _))| {
                            let theme = id.to_owned();
                            let setting_id = setting.id.clone();
                            let option = name.clone();
                            Button::new(("theme-setting-option", index * 64 + option_index))
                                .small()
                                .label(name.clone())
                                .selected(chosen == name)
                                .toggled(chosen == name)
                                .on_click(move |_, _, cx| {
                                    let value = SettingValue::Choice(option.clone());
                                    Appearance::set_setting(&theme, &setting_id, Some(value), cx);
                                })
                        }))
                        .into_any_element(),
                    (SettingKind::Toggle { .. }, SettingValue::Toggle(on)) => {
                        let theme = id.to_owned();
                        let setting_id = setting.id.clone();
                        Switch::new(("theme-setting-toggle", index))
                            .checked(*on)
                            .accessibility_label(label.clone())
                            .on_click(move |checked, _, cx| {
                                let value = SettingValue::Toggle(*checked);
                                Appearance::set_setting(&theme, &setting_id, Some(value), cx);
                            })
                            .into_any_element()
                    }
                    _ => div().into_any_element(),
                };
                h_flex()
                    .id(("theme-setting", index))
                    .gap_3()
                    .items_center()
                    .flex_wrap()
                    .child(div().w(px(140.)).child(Label::new(label).text_sm()))
                    .child(div().flex_1().min_w(px(120.)).child(control))
            });
        let theme = id.to_owned();
        Some(
            v_flex()
                .id("theme-settings")
                .gap_2()
                .child(section_heading(
                    "heading-theme-settings",
                    tr("theme.settings"),
                ))
                .children(rows)
                .child(
                    h_flex().child(
                        Button::new("theme-reset-settings")
                            .small()
                            .ghost()
                            .label(tr("theme.reset_settings"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.reset_settings(theme.clone(), cx)
                            })),
                    ),
                )
                .into_any_element(),
        )
    }

    /// How the colors of the theme in use fall short of the minimum
    /// contrast, if they do (themes section 8): one line saying how many and
    /// whether they are raised, with the colors listed on request.
    fn render_contrast(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let adjustments = ContrastReport::adjustments(cx).to_vec();
        let rule_shortfalls = super::theme_parts::adjustments(cx);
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
    fn render_published(
        &self,
        theme: &super::theme_builtin::Published,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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

    fn render_details(&self, theme: &InstalledTheme, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let package = Appearance::loaded(cx).filter(|package| package.manifest.id == theme.id);
        let report = Appearance::stylesheet(cx).map(|stylesheet| stylesheet.report().clone());
        let not_applied: Vec<&str> = Appearance::stylesheet(cx)
            .map(|stylesheet| {
                super::theme_parts::NOT_APPLIED_YET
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

/// The menu of themes: the default and high-contrast themes, the themes
/// GPUI Kit publishes, and the installed ones, the one in use checked.
fn theme_menu(theme: &ThemeChoice, installed: &[InstalledTheme], cx: &App) -> impl IntoElement {
    let current = theme.clone();
    let installed: Vec<(ThemeChoice, SharedString)> = installed
        .iter()
        .map(|installed| {
            (
                ThemeChoice::Installed(installed.id.clone()),
                SharedString::from(installed.name.clone()),
            )
        })
        .collect();
    Button::new("theme-choice")
        .small()
        .outline()
        .label(theme.name(cx))
        .dropdown_caret(true)
        .accessibility_label(tr_with("theme.choice", &[("name", &theme.name(cx))]))
        .dropdown_menu(move |menu, _, _| {
            let item = |choice: ThemeChoice, label: SharedString| {
                PopupMenuItem::new(label)
                    .checked(choice == current)
                    .on_click(move |_, window, cx| {
                        Appearance::choose_theme(choice.clone(), Some(window), cx)
                    })
            };
            let mut menu = menu
                .scrollable(true)
                .max_h(px(420.))
                .item(item(ThemeChoice::Default, tr("theme.default")))
                .item(item(ThemeChoice::HighContrast, tr("theme.high_contrast")))
                .separator();
            for published in super::theme_builtin::published() {
                menu = menu.item(item(
                    ThemeChoice::Published(published.slug.clone()),
                    SharedString::from(published.name.clone()),
                ));
            }
            if !installed.is_empty() {
                menu = menu.separator();
            }
            for (choice, label) in &installed {
                menu = menu.item(item(choice.clone(), label.clone()));
            }
            menu
        })
}

impl Render for AppearancePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.compact {
            return v_flex()
                .id("appearance-section")
                .test_support()
                .gap_3()
                .child(section_heading("heading-appearance", tr("appearance.label")).text_sm())
                .child(mode_choice(Appearance::mode(cx), cx));
        }
        self.ensure_form(window, cx);
        // The field is made before it is first asked for, outside the menu
        // that asks for it.
        self.address_input(window, cx);
        let mode = Appearance::mode(cx);
        let theme = Appearance::theme(cx);
        let safe = Appearance::safe(cx);
        let installed = Appearance::installed(cx);
        let muted = cx.theme().muted_foreground;
        let selected_installed = match &theme {
            ThemeChoice::Installed(id) => installed
                .iter()
                .find(|installed| &installed.id == id)
                .cloned(),
            _ => None,
        };
        // Base appearance controls at the top, followed by a dedicated Theme
        // section with a card-grid browser dialog and installer.
        v_flex()
            .id("appearance-section")
            .test_support()
            .gap_5()
            .child(
                v_flex()
                    .gap_3()
                    .child(super::settings_view::setting_row(
                        tr("appearance.mode"),
                        None,
                        mode_choice(mode, cx),
                        cx,
                    ))
                    .child(super::settings_view::setting_row(
                        tr("appearance.show_ribbon"),
                        Some(tr("appearance.show_ribbon_hint")),
                        Switch::new("show-ribbon")
                            .checked(Appearance::show_ribbon(cx))
                            .accessibility_label(tr("appearance.show_ribbon"))
                            .on_click(|checked, _, cx| Appearance::set_show_ribbon(*checked, cx)),
                        cx,
                    ))
                    .child(super::settings_view::setting_row(
                        tr("theme.enforce_contrast"),
                        Some(tr("theme.enforce_contrast_hint")),
                        Switch::new("theme-enforce-contrast")
                            .checked(Appearance::enforce_contrast(cx))
                            .accessibility_label(tr("theme.enforce_contrast"))
                            .on_click(|checked, window, cx| {
                                Appearance::set_enforce_contrast(*checked, Some(window), cx)
                            }),
                        cx,
                    )),
            )
            // The theme in use, browsing the card grid, and installing one from
            // a file or an address.
            .child(
                v_flex()
                    .pt_4()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted)
                            .child(tr("theme.label")),
                    )
                    .child(super::settings_view::setting_row(
                        tr("theme.label"),
                        Some(tr("theme.label_hint")),
                        h_flex()
                            .gap_2()
                            .child(theme_menu(&theme, &installed, cx))
                            .child(
                                Button::new("theme-manage")
                                    .small()
                                    .primary()
                                    .label(tr("theme.manage"))
                                    .on_click(|_, window, cx| {
                                        open_theme_browser_dialog(window, cx)
                                    }),
                            )
                            .child({
                                let (file, address) =
                                    (cx.entity().downgrade(), cx.entity().downgrade());
                                super::install_ui::install_button(
                                    "theme-install",
                                    matches!(self.status, Status::Working),
                                    move |window, cx| {
                                        file.update(cx, |this, cx| {
                                            this.install_from_file(window, cx)
                                        })
                                        .ok();
                                    },
                                    move |window, cx| {
                                        address
                                            .update(cx, |this, cx| this.show_address(window, cx))
                                            .ok();
                                    },
                                )
                            }),
                        cx,
                    ))
                    .when_some(
                        self.address.clone().filter(|_| self.address_open),
                        |this, input| {
                            this.child(super::install_ui::address_field(
                                "theme-address",
                                &input,
                                tr("theme.address_label"),
                                self.address_error.clone(),
                                matches!(self.status, Status::Working),
                                |this: &mut Self, window, cx| this.install_from_address(window, cx),
                                |this: &mut Self, _, cx| this.close_address(cx),
                                cx,
                            ))
                        },
                    )
                    .map(|this| match &self.status {
                        Status::None => this,
                        Status::Working => this.child(super::install_ui::status_line(
                            "theme-status",
                            tr("theme.working"),
                            false,
                            cx,
                        )),
                        Status::Done(text) => this.child(super::install_ui::status_line(
                            "theme-status",
                            text.clone(),
                            false,
                            cx,
                        )),
                        Status::Failed(text) => this.child(super::install_ui::status_line(
                            "theme-status",
                            text.clone(),
                            true,
                            cx,
                        )),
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
                    .when_some(
                        match &theme {
                            ThemeChoice::Published(slug) if !safe => {
                                super::theme_builtin::find(slug)
                            }
                            _ => None,
                        },
                        |this, published| this.child(self.render_published(published, cx)),
                    ),
            )
    }
}

#[derive(Clone, Copy)]
struct PreviewPalette {
    bg: Hsla,
    sidebar: Hsla,
    border: Hsla,
    fg: Hsla,
    muted: Hsla,
    primary: Hsla,
    tab_bar: Hsla,
}

impl PreviewPalette {
    fn from_config(config: &gpui_kit::component::ThemeConfig) -> Self {
        let mut theme = gpui_kit::component::Theme::default();
        theme.apply_config(&Rc::new(config.clone()));
        Self {
            bg: theme.colors.background,
            sidebar: theme.colors.sidebar,
            border: theme.colors.border,
            fg: theme.colors.foreground,
            muted: theme.colors.muted_foreground,
            primary: theme.colors.primary,
            tab_bar: theme.colors.tab_bar,
        }
    }

    fn default_palette(dark: bool) -> Self {
        let colors = if dark {
            gpui_kit::component::ThemeColor::dark()
        } else {
            gpui_kit::component::ThemeColor::light()
        };
        Self {
            bg: colors.background,
            sidebar: colors.sidebar,
            border: colors.border,
            fg: colors.foreground,
            muted: colors.muted_foreground,
            primary: colors.primary,
            tab_bar: colors.tab_bar,
        }
    }
}

#[derive(Clone)]
struct ThemeCardEntry {
    choice: ThemeChoice,
    name: SharedString,
    author: SharedString,
    installed: bool,
    palette: PreviewPalette,
}

fn build_theme_cards(dark: bool, cx: &App) -> Vec<ThemeCardEntry> {
    let mut cards = Vec::new();
    let built_in = tr("theme.built_in");
    cards.push(ThemeCardEntry {
        choice: ThemeChoice::Default,
        name: tr("theme.default"),
        author: built_in.clone(),
        installed: false,
        palette: PreviewPalette::default_palette(dark),
    });
    let hc = super::theme_builtin::high_contrast();
    let hc_cfg = hc
        .themes
        .iter()
        .find(|t| t.mode.is_dark() == dark)
        .or_else(|| hc.themes.first());
    if let Some(cfg) = hc_cfg {
        cards.push(ThemeCardEntry {
            choice: ThemeChoice::HighContrast,
            name: tr("theme.high_contrast"),
            author: built_in.clone(),
            installed: false,
            palette: PreviewPalette::from_config(cfg),
        });
    }
    let fallback = PreviewPalette::default_palette(dark);
    for item in Appearance::installed(cx) {
        let palette = if Appearance::theme(cx) == ThemeChoice::Installed(item.id.clone()) {
            let colors = &cx.theme().colors;
            PreviewPalette {
                bg: colors.background,
                sidebar: colors.sidebar,
                border: colors.border,
                fg: colors.foreground,
                muted: colors.muted_foreground,
                primary: colors.primary,
                tab_bar: colors.tab_bar,
            }
        } else {
            fallback
        };
        cards.push(ThemeCardEntry {
            choice: ThemeChoice::Installed(item.id),
            name: item.name.into(),
            author: item
                .author
                .map(SharedString::from)
                .unwrap_or_else(|| item.version.into()),
            installed: true,
            palette,
        });
    }
    for published in super::theme_builtin::published() {
        let cfg = if dark {
            &published.dark
        } else {
            &published.light
        };
        cards.push(ThemeCardEntry {
            choice: ThemeChoice::Published(published.slug.clone()),
            name: published.name.clone().into(),
            author: published
                .author
                .clone()
                .map(SharedString::from)
                .unwrap_or_else(|| built_in.clone()),
            installed: false,
            palette: PreviewPalette::from_config(cfg),
        });
    }
    cards
}

/// Renders a live miniature editor preview using a theme's resolved palette.
fn render_mini_preview(p: PreviewPalette) -> impl IntoElement {
    h_flex()
        .w_full()
        .h(px(108.))
        .overflow_hidden()
        .bg(p.bg)
        .border_b_1()
        .border_color(p.border)
        .child(
            v_flex()
                .w(px(52.))
                .h_full()
                .flex_none()
                .bg(p.sidebar)
                .border_r_1()
                .border_color(p.border)
                .p_2()
                .gap_1p5()
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(div().size(px(5.)).rounded_full().bg(p.muted.opacity(0.5)))
                        .child(
                            div()
                                .w(px(22.))
                                .h(px(4.))
                                .rounded_xs()
                                .bg(p.muted.opacity(0.4)),
                        ),
                )
                .child(
                    h_flex()
                        .mt_1()
                        .px_1()
                        .py_0p5()
                        .rounded_xs()
                        .bg(p.primary.opacity(0.22))
                        .child(div().w(px(26.)).h(px(4.)).rounded_xs().bg(p.primary)),
                )
                .child(
                    div()
                        .w(px(30.))
                        .h(px(3.5))
                        .rounded_xs()
                        .bg(p.muted.opacity(0.35)),
                )
                .child(
                    div()
                        .w(px(24.))
                        .h(px(3.5))
                        .rounded_xs()
                        .bg(p.muted.opacity(0.35)),
                )
                .child(
                    div()
                        .w(px(28.))
                        .h(px(3.5))
                        .rounded_xs()
                        .bg(p.muted.opacity(0.35)),
                ),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(
                    h_flex()
                        .w_full()
                        .h(px(18.))
                        .px_1p5()
                        .gap_1()
                        .items_center()
                        .bg(p.tab_bar)
                        .border_b_1()
                        .border_color(p.border)
                        .child(
                            div().px_1p5().py_0p5().rounded_xs().bg(p.bg).child(
                                div()
                                    .w(px(22.))
                                    .h(px(3.5))
                                    .rounded_xs()
                                    .bg(p.fg.opacity(0.75)),
                            ),
                        )
                        .child(
                            div()
                                .w(px(18.))
                                .h(px(3.5))
                                .rounded_xs()
                                .bg(p.muted.opacity(0.4)),
                        ),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .p_2p5()
                        .gap_1p5()
                        .child(
                            div()
                                .w(px(58.))
                                .h(px(6.))
                                .rounded_xs()
                                .bg(p.fg.opacity(0.85)),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(3.5))
                                .rounded_xs()
                                .bg(p.muted.opacity(0.45)),
                        )
                        .child(
                            div()
                                .w(px(82.))
                                .h(px(3.5))
                                .rounded_xs()
                                .bg(p.muted.opacity(0.45)),
                        )
                        .child(
                            div()
                                .w(px(66.))
                                .h(px(3.5))
                                .rounded_xs()
                                .bg(p.muted.opacity(0.35)),
                        )
                        .child(
                            h_flex()
                                .mt_1()
                                .gap_1p5()
                                .child(div().w(px(26.)).h(px(7.)).rounded_full().bg(p.primary))
                                .child(div().w(px(20.)).h(px(7.)).rounded_full().bg(p.border)),
                        ),
                ),
        )
}

struct ThemeBrowserDialog {
    search: Entity<InputState>,
    only_installed: bool,
    dark: bool,
    cards: Vec<ThemeCardEntry>,
    _sub: Subscription,
}

impl ThemeBrowserDialog {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("theme.search_placeholder")));
        let _sub = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let dark = cx.theme().is_dark();
        let cards = build_theme_cards(dark, cx);
        Self {
            search,
            only_installed: false,
            dark,
            cards,
            _sub,
        }
    }
}

impl Render for ThemeBrowserDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = cx.theme().is_dark();
        if dark != self.dark {
            self.dark = dark;
            self.cards = build_theme_cards(dark, cx);
        }
        let active = Appearance::theme(cx);
        let query = self.search.read(cx).value().trim().to_lowercase();
        let filtered: Vec<ThemeCardEntry> = self
            .cards
            .iter()
            .filter(|card| !self.only_installed || card.installed)
            .filter(|card| {
                query.is_empty()
                    || card.name.to_lowercase().contains(&query)
                    || card.author.to_lowercase().contains(&query)
            })
            .cloned()
            .collect();

        let border = cx.theme().border;
        let primary = cx.theme().primary;
        let muted = cx.theme().muted_foreground;
        let radius = cx.theme().radius;

        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.search)
                                .small()
                                .aria_label(tr("theme.search_placeholder")),
                        ),
                    )
                    .child(
                        Button::new("theme-filter-all")
                            .small()
                            .selected(!self.only_installed)
                            .aria_selected(!self.only_installed)
                            .label(tr("theme.filter_all"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.only_installed = false;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("theme-filter-installed")
                            .small()
                            .selected(self.only_installed)
                            .aria_selected(self.only_installed)
                            .label(tr("theme.filter_installed"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.only_installed = true;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id("theme-browser-grid")
                    .max_h(px(440.))
                    .overflow_y_scroll()
                    .pr_1()
                    .when(filtered.is_empty(), |this| {
                        this.child(
                            div()
                                .py_8()
                                .text_center()
                                .text_sm()
                                .text_color(muted)
                                .child(tr("theme.no_matches")),
                        )
                    })
                    .when(!filtered.is_empty(), |this| {
                        this.child(div().grid().grid_cols(3).gap_3().children(
                            filtered.into_iter().enumerate().map(|(i, card)| {
                                let is_active = card.choice == active;
                                let choice = card.choice.clone();
                                v_flex()
                                    .id(ElementId::NamedInteger("theme-card".into(), i as u64))
                                    .rounded(radius)
                                    .overflow_hidden()
                                    .border_1()
                                    .border_color(if is_active { primary } else { border })
                                    .bg(cx.theme().background)
                                    .cursor_pointer()
                                    .on_click(move |_, window, cx| {
                                        Appearance::choose_theme(choice.clone(), Some(window), cx);
                                    })
                                    .child(render_mini_preview(card.palette))
                                    .child(
                                        v_flex()
                                            .p_2p5()
                                            .gap_1()
                                            .child(
                                                h_flex()
                                                    .gap_1p5()
                                                    .items_center()
                                                    .justify_between()
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .text_sm()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .truncate()
                                                            .child(card.name),
                                                    )
                                                    .when(is_active, |row| {
                                                        row.child(
                                                            div()
                                                                .flex_none()
                                                                .px_1p5()
                                                                .py_0p5()
                                                                .rounded_full()
                                                                .bg(primary.opacity(0.15))
                                                                .text_color(primary)
                                                                .text_xs()
                                                                .child(tr("theme.in_use")),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .truncate()
                                                    .child(card.author),
                                            ),
                                    )
                            }),
                        ))
                    }),
            )
            .child(
                h_flex().pt_1().justify_end().child(
                    Button::new("theme-browser-close")
                        .small()
                        .label(tr("common.close"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
    }
}

fn open_theme_browser_dialog(window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| ThemeBrowserDialog::new(window, cx));
    let width = cx.theme().font_size * 52.;
    window.open_dialog(
        cx,
        dialog_part(move |dialog, window, _| {
            let width = width.min(window.viewport_size().width - px(48.));
            dialog
                .title(tr("theme.browser_title"))
                .w(width)
                .centered()
                .on_ok(|_, _, _| false)
                .child(view.clone())
        }),
    );
}

#[cfg(test)]
mod tests {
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
}
