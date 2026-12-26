use std::collections::HashMap;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_kit::component::label::Label;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState, SliderValue};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::*;

use super::AppearancePanel;
use crate::i18n::tr;
use crate::shared::appearance::{Appearance, ThemeChoice};
use crate::shared::theme_settings::{SettingKind, SettingValue};
use crate::shared::theme_values::{css_hex, parse_color};
use crate::shared::workbench::section_heading;

/// The controls of a theme's settings that keep state of their own.
pub(super) struct SettingsForm {
    /// The theme and package the controls were made for.
    key: (String, String),
    colors: HashMap<String, Entity<ColorPickerState>>,
    numbers: HashMap<String, Entity<SliderState>>,
    _subscriptions: Vec<Subscription>,
}

impl AppearancePanel {
    /// Makes the stateful controls of the settings of the theme in use, when
    /// the theme or its package changed.
    pub(super) fn ensure_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
    pub(super) fn render_settings(&self, id: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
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
}
