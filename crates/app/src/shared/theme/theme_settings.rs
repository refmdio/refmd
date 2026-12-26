//! A theme's settings (themes section 6): values users adjust, such as an
//! accent color, each bound to the custom property `--{id}` of the theme's
//! stylesheet. Settings are declared in the manifest, checked when the
//! package is read, and their values are kept per device and per theme.

use serde_json::{Value, json};

use crate::shared::theme_values::{Property, parse_value};

/// The most settings of a theme.
const MAX_SETTINGS: usize = 32;
/// The most options of a choice.
const MAX_OPTIONS: usize = 16;
/// The longest label, and the longest value in CSS text.
const MAX_LABEL: usize = 100;
const MAX_VALUE: usize = 256;
/// The units a number may have.
const UNITS: &[&str] = &["", "px", "rem", "%", "deg"];

/// What kind of value a setting takes.
#[derive(Clone, Debug, PartialEq)]
pub enum SettingKind {
    /// A color, as CSS text.
    Color,
    /// A number from `min` to `max` in steps of `step`, with a unit.
    Number {
        min: f64,
        max: f64,
        step: f64,
        unit: String,
    },
    /// One of named options, each with its value in CSS text.
    Choice { options: Vec<(String, String)> },
    /// Off or on, each with its value in CSS text.
    Toggle { off: String, on: String },
}

/// A setting's value.
#[derive(Clone, Debug, PartialEq)]
pub enum SettingValue {
    Color(String),
    Number(f64),
    /// The name of an option.
    Choice(String),
    Toggle(bool),
}

/// A setting a theme declares.
#[derive(Clone, Debug, PartialEq)]
pub struct Setting {
    /// Lowercase letters, digits, and hyphens, starting with a letter.
    pub id: String,
    /// Labels by language tag; English is required and is the fallback.
    labels: Vec<(String, String)>,
    pub kind: SettingKind,
    pub default: SettingValue,
}

impl Setting {
    /// The label in `language`, by its tag, such as `ja` or `pt-BR`: the
    /// exact tag, then its primary language, then English.
    pub fn label(&self, language: &str) -> &str {
        let primary = language.split(['-', '_']).next().unwrap_or_default();
        self.labels
            .iter()
            .find(|(tag, _)| tag.eq_ignore_ascii_case(language))
            .or_else(|| {
                self.labels
                    .iter()
                    .find(|(tag, _)| tag.eq_ignore_ascii_case(primary))
            })
            .or_else(|| self.labels.iter().find(|(tag, _)| tag == "en"))
            .map(|(_, label)| label.as_str())
            .unwrap_or(&self.id)
    }

    /// The variable the setting sets.
    pub fn variable(&self) -> String {
        format!("--{}", self.id)
    }

    /// The value in CSS text.
    pub fn css(&self, value: &SettingValue) -> String {
        match (&self.kind, value) {
            (SettingKind::Color, SettingValue::Color(color)) => color.clone(),
            (SettingKind::Number { unit, .. }, SettingValue::Number(number)) => {
                format!("{}{unit}", trim_number(*number))
            }
            (SettingKind::Choice { options }, SettingValue::Choice(name)) => options
                .iter()
                .find(|(option, _)| option == name)
                .map(|(_, css)| css.clone())
                .unwrap_or_default(),
            (SettingKind::Toggle { off, on }, SettingValue::Toggle(value)) => {
                if *value {
                    on.clone()
                } else {
                    off.clone()
                }
            }
            _ => self.css(&self.default),
        }
    }

    /// A stored value, if it is one the setting takes; numbers are clamped
    /// and rounded to the step.
    pub fn value_from_json(&self, value: &Value) -> Option<SettingValue> {
        match &self.kind {
            SettingKind::Color => value
                .as_str()
                .filter(|text| valid_color(text))
                .map(|text| SettingValue::Color(text.to_owned())),
            SettingKind::Number { min, max, step, .. } => value
                .as_f64()
                .filter(|number| number.is_finite())
                .map(|number| SettingValue::Number(snap(number, *min, *max, *step))),
            SettingKind::Choice { options } => value
                .as_str()
                .filter(|name| options.iter().any(|(option, _)| option == name))
                .map(|name| SettingValue::Choice(name.to_owned())),
            SettingKind::Toggle { .. } => value.as_bool().map(SettingValue::Toggle),
        }
    }

    /// A value as it is stored.
    pub fn value_to_json(value: &SettingValue) -> Value {
        match value {
            SettingValue::Color(color) => json!(color),
            SettingValue::Number(number) => json!(number),
            SettingValue::Choice(name) => json!(name),
            SettingValue::Toggle(value) => json!(value),
        }
    }

    /// The value in use: the stored one, or the default.
    pub fn current(&self, stored: &Value) -> SettingValue {
        self.value_from_json(&stored[&self.id])
            .unwrap_or_else(|| self.default.clone())
    }
}

/// The variables of `settings` with the values `stored` (by setting), or
/// their defaults.
pub fn variables(settings: &[Setting], stored: &Value) -> Vec<(String, String)> {
    settings
        .iter()
        .map(|setting| (setting.variable(), setting.css(&setting.current(stored))))
        .collect()
}

fn trim_number(number: f64) -> String {
    let text = format!("{number:.4}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" {
        "0".to_owned()
    } else {
        text.to_owned()
    }
}

fn snap(number: f64, min: f64, max: f64, step: f64) -> f64 {
    let clamped = number.clamp(min, max);
    if step > 0. {
        (min + ((clamped - min) / step).round() * step).clamp(min, max)
    } else {
        clamped
    }
}

fn valid_color(text: &str) -> bool {
    text.len() <= MAX_VALUE && parse_value(Property::Color, text).is_ok()
}

/// CSS text a setting may bind: short, on one line, and unable to end the
/// declaration it is substituted into.
fn valid_css(text: &str) -> bool {
    !text.trim().is_empty()
        && text.len() <= MAX_VALUE
        && !text
            .chars()
            .any(|c| matches!(c, ';' | '{' | '}' | '\n' | '\r') || c.is_control())
}

fn valid_id(id: &str) -> bool {
    id.len() <= 64
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Settings that are not as specified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidSettings;

/// Reads and checks the `settings` of a manifest. Any setting that is not
/// as specified makes the whole list invalid.
pub fn parse_settings(value: &Value) -> Result<Vec<Setting>, InvalidSettings> {
    parse_all(value).map_err(|()| InvalidSettings)
}

fn parse_all(value: &Value) -> Result<Vec<Setting>, ()> {
    let entries = match value {
        Value::Null => return Ok(Vec::new()),
        Value::Array(entries) if entries.len() <= MAX_SETTINGS => entries,
        _ => return Err(()),
    };
    let mut settings: Vec<Setting> = Vec::new();
    for entry in entries {
        let setting = parse_setting(entry)?;
        if settings.iter().any(|known| known.id == setting.id) {
            return Err(());
        }
        settings.push(setting);
    }
    Ok(settings)
}

fn parse_setting(entry: &Value) -> Result<Setting, ()> {
    let id = entry["id"].as_str().filter(|id| valid_id(id)).ok_or(())?;
    let labels: Vec<(String, String)> = entry["label"]
        .as_object()
        .ok_or(())?
        .iter()
        .map(|(tag, label)| {
            let label = label
                .as_str()
                .map(str::trim)
                .filter(|label| !label.is_empty() && label.chars().count() <= MAX_LABEL)
                .ok_or(())?;
            let tag_ok = !tag.is_empty()
                && tag.len() <= 35
                && tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
            if !tag_ok {
                return Err(());
            }
            Ok((tag.clone(), label.to_owned()))
        })
        .collect::<Result<_, ()>>()?;
    if !labels.iter().any(|(tag, _)| tag == "en") {
        return Err(());
    }
    let (kind, default) = match entry["type"].as_str().ok_or(())? {
        "color" => {
            let default = entry["default"]
                .as_str()
                .filter(|text| valid_color(text))
                .ok_or(())?;
            (SettingKind::Color, SettingValue::Color(default.to_owned()))
        }
        "number" => {
            let number = |name: &str| entry[name].as_f64().filter(|value| value.is_finite());
            let min = number("min").ok_or(())?;
            let max = number("max").ok_or(())?;
            let step = number("step").unwrap_or(0.);
            let unit = entry["unit"].as_str().unwrap_or_default();
            if min >= max || step < 0. || !UNITS.contains(&unit) {
                return Err(());
            }
            let default = number("default")
                .filter(|value| (min..=max).contains(value))
                .ok_or(())?;
            (
                SettingKind::Number {
                    min,
                    max,
                    step,
                    unit: unit.to_owned(),
                },
                SettingValue::Number(default),
            )
        }
        "choice" => {
            let options: Vec<(String, String)> = entry["options"]
                .as_object()
                .filter(|options| !options.is_empty() && options.len() <= MAX_OPTIONS)
                .ok_or(())?
                .iter()
                .map(|(name, css)| {
                    let css = css.as_str().filter(|css| valid_css(css)).ok_or(())?;
                    if !valid_id(name) {
                        return Err(());
                    }
                    Ok((name.clone(), css.trim().to_owned()))
                })
                .collect::<Result<_, ()>>()?;
            let default = entry["default"]
                .as_str()
                .filter(|name| options.iter().any(|(option, _)| option == name))
                .ok_or(())?;
            (
                SettingKind::Choice { options },
                SettingValue::Choice(default.to_owned()),
            )
        }
        "toggle" => {
            let css = |name: &str| {
                entry[name]
                    .as_str()
                    .filter(|css| valid_css(css))
                    .map(|css| css.trim().to_owned())
                    .ok_or(())
            };
            let default = entry["default"].as_bool().ok_or(())?;
            (
                SettingKind::Toggle {
                    off: css("off")?,
                    on: css("on")?,
                },
                SettingValue::Toggle(default),
            )
        }
        _ => return Err(()),
    };
    Ok(Setting {
        id: id.to_owned(),
        labels,
        kind,
        default,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Vec<Setting> {
        parse_settings(&json!([
            { "id": "accent", "label": { "en": "Accent", "ja": "アクセント" },
              "type": "color", "default": "#5e81ac" },
            { "id": "content-width", "label": { "en": "Line width" },
              "type": "choice", "default": "normal",
              "options": { "narrow": "38rem", "normal": "46rem", "wide": "60rem" } },
            { "id": "size", "label": { "en": "Size" }, "type": "number",
              "min": 12, "max": 20, "step": 0.5, "unit": "px", "default": 15 },
            { "id": "rounded", "label": { "en": "Rounded" }, "type": "toggle",
              "off": "0px", "on": "8px", "default": true }
        ]))
        .unwrap()
    }

    #[test]
    fn settings_give_variables_from_values_or_defaults() {
        let settings = settings();
        let defaults = variables(&settings, &json!({}));
        assert_eq!(
            defaults,
            vec![
                ("--accent".to_owned(), "#5e81ac".to_owned()),
                ("--content-width".to_owned(), "46rem".to_owned()),
                ("--size".to_owned(), "15px".to_owned()),
                ("--rounded".to_owned(), "8px".to_owned()),
            ]
        );
        let stored = json!({
            "accent": "hsl(0, 100%, 50%)",
            "content-width": "wide",
            "size": 99,
            "rounded": false
        });
        let values = variables(&settings, &stored);
        assert_eq!(values[0].1, "hsl(0, 100%, 50%)");
        assert_eq!(values[1].1, "60rem");
        // Clamped to the range.
        assert_eq!(values[2].1, "20px");
        assert_eq!(values[3].1, "0px");
        // Values the setting does not take fall back to the default.
        let wrong =
            json!({ "accent": "url(x)", "content-width": "huge", "size": "12", "rounded": 1 });
        assert_eq!(variables(&settings, &wrong), defaults);
        // Numbers snap to the step.
        assert_eq!(
            settings[2].css(&settings[2].current(&json!({ "size": 13.3 }))),
            "13.5px"
        );
    }

    #[test]
    fn labels_follow_the_language_with_english_as_fallback() {
        let settings = settings();
        assert_eq!(settings[0].label("ja"), "アクセント");
        assert_eq!(settings[0].label("ja-JP"), "アクセント");
        assert_eq!(settings[0].label("fr"), "Accent");
    }

    #[test]
    fn malformed_settings_are_refused() {
        let base = json!({ "id": "a", "label": { "en": "A" }, "type": "color", "default": "#000" });
        assert!(parse_settings(&json!([base])).is_ok());
        let bad = [
            json!({ "id": "A", "label": { "en": "A" }, "type": "color", "default": "#000" }),
            json!({ "id": "a", "label": { "ja": "A" }, "type": "color", "default": "#000" }),
            json!({ "id": "a", "label": { "en": "A" }, "type": "color", "default": "nope" }),
            json!({ "id": "a", "label": { "en": "A" }, "type": "number", "min": 5, "max": 1, "default": 3 }),
            json!({ "id": "a", "label": { "en": "A" }, "type": "number", "min": 1, "max": 5, "default": 9 }),
            json!({ "id": "a", "label": { "en": "A" }, "type": "number", "min": 1, "max": 5, "unit": "em", "default": 2 }),
            json!({ "id": "a", "label": { "en": "A" }, "type": "choice", "options": { "x": "1px" }, "default": "y" }),
            json!({ "id": "a", "label": { "en": "A" }, "type": "choice", "options": { "x": "red; color: blue" }, "default": "x" }),
            json!({ "id": "a", "label": { "en": "A" }, "type": "toggle", "off": "0", "on": "}", "default": true }),
            json!({ "id": "a", "label": { "en": "A" }, "type": "slider", "default": 1 }),
        ];
        for entry in bad {
            assert!(parse_settings(&json!([entry])).is_err(), "{entry}");
        }
        // Repeated identifiers.
        assert!(parse_settings(&json!([base, base])).is_err());
        assert!(parse_settings(&json!({})).is_err());
    }
}
