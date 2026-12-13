//! Filling a plugin's templates with its data (docs/plugins.md, section
//! 5.2): Jinja syntax, every value escaped as text, so that markup comes only
//! from the plugin's templates, with Jinja's filters and tests but `safe`,
//! Jinja's `range`, the client's `date` filter and `t` function, and a
//! budget of steps and nesting.

use std::collections::BTreeMap;
use std::sync::Arc;

use minijinja::value::{Kwargs, Rest};
use minijinja::{AutoEscape, Environment, Error, ErrorKind, State, Value};

/// The steps one filling may take.
const FUEL: u64 = 1_000_000;
/// How deep includes, macros, and nesting may go.
const DEPTH: usize = 64;
/// The longest output of a filling.
pub const MAX_OUTPUT: usize = 8 * 1024 * 1024;

/// A plugin's texts by language tag and key.
pub type Messages = BTreeMap<String, BTreeMap<String, String>>;

/// A plugin's templates, ready to fill.
pub struct Templates {
    env: Environment<'static>,
    /// Templates that could not be read, with why, for the plugin's report.
    pub errors: Vec<(String, String)>,
}

impl Templates {
    pub fn new(sources: &BTreeMap<String, String>, messages: &Messages) -> Self {
        let mut env = Environment::empty();
        env.set_auto_escape_callback(|_| AutoEscape::Html);
        env.set_fuel(Some(FUEL));
        env.set_recursion_limit(DEPTH);
        add_filters(&mut env);
        add_tests(&mut env);
        env.add_function("range", minijinja::functions::range);
        let messages = Arc::new(messages.clone());
        env.add_function(
            "t",
            move |state: &State, key: String, kwargs: Kwargs| -> String {
                format_message(&messages, &language(state), &key, kwargs)
            },
        );
        let mut errors = Vec::new();
        for (name, source) in sources {
            if let Err(error) = env.add_template_owned(name.clone(), source.clone()) {
                errors.push((name.clone(), describe(&error)));
            }
        }
        Self { env, errors }
    }

    /// The markup of `name` filled with `data`, whose keys are its variables,
    /// with `language`, the interface language tag, and `theme`.
    pub fn fill(
        &self,
        name: &str,
        data: &serde_json::Value,
        language: &str,
        theme: &serde_json::Value,
    ) -> Result<String, String> {
        let template = self
            .env
            .get_template(name)
            .map_err(|error| describe(&error))?;
        let mut context = match data {
            serde_json::Value::Object(object) => object.clone(),
            serde_json::Value::Null => serde_json::Map::new(),
            _ => return Err("the data is not an object".into()),
        };
        context.insert("language".into(), language.into());
        context.insert("theme".into(), theme.clone());
        let output = template
            .render(Value::from(minijinja::value::Serde(&context)))
            .map_err(|error| describe(&error))?;
        if output.len() > MAX_OUTPUT {
            return Err("the template's output is larger than 8 MiB".into());
        }
        Ok(output)
    }
}

/// An error as the plugin's report shows it: what failed, and where.
fn describe(error: &Error) -> String {
    match (error.name(), error.line()) {
        (Some(name), Some(line)) => format!("{name}, line {line}: {error}"),
        _ => error.to_string(),
    }
}

fn language(state: &State) -> String {
    state
        .lookup("language")
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "en".into())
}

/// Looks up `key` in `language`, its base language, or English.
fn lookup<'a>(messages: &'a Messages, language: &str, key: &str) -> Option<&'a str> {
    let base = language.split(['-', '_']).next().unwrap_or(language);
    [language, base, "en"]
        .iter()
        .find_map(|tag| messages.get(*tag).and_then(|texts| texts.get(key)))
        .map(String::as_str)
}

/// Resolves `t(key, ...)` with optional CLDR plural selection (when `count` is
/// supplied and `<key>.<category>` / `<key>.other` exists) and `%{name}`
/// placeholder interpolation.
fn format_message(messages: &Messages, language: &str, key: &str, kwargs: Kwargs) -> String {
    let count_arg: Option<usize> = kwargs
        .peek::<Value>("count")
        .ok()
        .and_then(|value| value.as_i64())
        .and_then(|n| usize::try_from(n).ok());
    let mut text = if let Some(count) = count_arg {
        let category = crate::i18n::plural_category_for_tag(language, count);
        lookup(messages, language, &format!("{key}.{category}"))
            .or_else(|| lookup(messages, language, &format!("{key}.other")))
            .or_else(|| lookup(messages, language, key))
            .unwrap_or(key)
            .to_owned()
    } else {
        lookup(messages, language, key).unwrap_or(key).to_owned()
    };
    for name in kwargs.args() {
        if let Ok(value) = kwargs.get::<Value>(name) {
            text = text.replace(&format!("%{{{name}}}"), &value.to_string());
        }
    }
    text
}

fn add_filters(env: &mut Environment<'static>) {
    use minijinja::filters::*;
    env.add_filter("abs", abs);
    env.add_filter("batch", batch);
    env.add_filter("capitalize", capitalize);
    env.add_filter("default", default);
    env.add_filter("d", default);
    env.add_filter("dictsort", dictsort);
    env.add_filter("first", first);
    env.add_filter("float", float);
    env.add_filter("groupby", groupby);
    env.add_filter("indent", indent);
    env.add_filter("int", int);
    env.add_filter("items", items);
    env.add_filter("join", join);
    env.add_filter("last", last);
    env.add_filter("length", length);
    env.add_filter("count", length);
    env.add_filter("lines", lines);
    env.add_filter("list", list);
    env.add_filter("lower", lower);
    env.add_filter("map", map);
    env.add_filter("max", max);
    env.add_filter("min", min);
    env.add_filter("reject", reject);
    env.add_filter("rejectattr", rejectattr);
    env.add_filter("replace", replace);
    env.add_filter("reverse", reverse);
    env.add_filter("round", round);
    env.add_filter("select", select);
    env.add_filter("selectattr", selectattr);
    env.add_filter("slice", slice);
    env.add_filter("sort", sort);
    env.add_filter("split", split);
    env.add_filter("string", string);
    env.add_filter("sum", sum);
    env.add_filter("title", title);
    env.add_filter("tojson", tojson);
    env.add_filter("trim", trim);
    env.add_filter("unique", unique);
    env.add_filter("upper", upper);
    env.add_filter("urlencode", urlencode);
    env.add_filter("date", date);
}

fn add_tests(env: &mut Environment<'static>) {
    use minijinja::tests::*;
    env.add_test("defined", is_defined);
    env.add_test("undefined", is_undefined);
    env.add_test("none", is_none);
    env.add_test("true", is_true);
    env.add_test("false", is_false);
    env.add_test("number", is_number);
    env.add_test("string", is_string);
    env.add_test("sequence", is_sequence);
    env.add_test("mapping", is_mapping);
    env.add_test("even", is_even);
    env.add_test("odd", is_odd);
    env.add_test("divisibleby", is_divisibleby);
    env.add_test("startingwith", is_startingwith);
    env.add_test("endingwith", is_endingwith);
    env.add_test("in", is_in);
    env.add_test("eq", is_eq);
    env.add_test("ne", is_ne);
    env.add_test("lt", is_lt);
    env.add_test("le", is_le);
    env.add_test("gt", is_gt);
    env.add_test("ge", is_ge);
}

/// `date`: a time in milliseconds since 1970-01-01T00:00:00Z in the
/// device's local time, with `strftime` fields: `%Y`, `%y`, `%m`, `%d`,
/// `%e`, `%H`, `%I`, `%p`, `%M`, `%S`, `%j`, `%u`, `%w`, and `%%`.
fn date(value: Value, format: Rest<String>, _: Kwargs) -> Result<String, Error> {
    let milliseconds = i64::try_from(value.clone())
        .or_else(|_| f64::try_from(value).map(|float| float as i64))
        .map_err(|_| Error::new(ErrorKind::InvalidOperation, "date takes milliseconds"))?;
    let format = format.first().map_or("%Y-%m-%d %H:%M", String::as_str);
    let local = milliseconds.div_euclid(1000) + local_offset_minutes(milliseconds) * 60;
    Ok(strftime(local, format))
}

/// Local Unix seconds (wall-clock adjusted for the device's local timezone)
/// corresponding to `milliseconds` since 1970-01-01T00:00:00Z.
pub(crate) fn local_seconds(milliseconds: i64) -> i64 {
    milliseconds.div_euclid(1000) + local_offset_minutes(milliseconds) * 60
}

/// A time in milliseconds since 1970-01-01T00:00:00Z in the device's local
/// time, with the fields of [`date`].
pub fn format_local(milliseconds: i64, format: &str) -> String {
    strftime(local_seconds(milliseconds), format)
}

/// The offset of the device's local time from UTC at `milliseconds`, in
/// minutes east of UTC.
fn local_offset_minutes(milliseconds: i64) -> i64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        jiff::Timestamp::from_millisecond(milliseconds)
            .map(|at| i64::from(jiff::tz::TimeZone::system().to_offset(at).seconds()) / 60)
            .unwrap_or(0)
    }
    #[cfg(target_arch = "wasm32")]
    {
        // The browser gives minutes west of UTC.
        let at = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(milliseconds as f64));
        -(at.get_timezone_offset() as i64)
    }
}

/// Writes `seconds`, a local time in seconds since 1970-01-01, with the
/// fields of `format`.
fn strftime(seconds: i64, format: &str) -> String {
    let days = seconds.div_euclid(86_400);
    let second_of_day = seconds.rem_euclid(86_400);
    let (hour, minute, second) = (
        second_of_day / 3600,
        second_of_day % 3600 / 60,
        second_of_day % 60,
    );
    let (year, month, day) = refmd_web_api::civil_from_days(days);
    let (month, day) = (i64::from(month), i64::from(day));
    // Days since the start of the year, and the weekday (Sunday is 0).
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    const BEFORE: [i64; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let yday = BEFORE[(month - 1) as usize] + day + i64::from(leap && month > 2);
    let weekday = (days + 4).rem_euclid(7);
    let mut out = String::new();
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('Y') => out.push_str(&format!("{year:04}")),
            Some('y') => out.push_str(&format!("{:02}", year.rem_euclid(100))),
            Some('m') => out.push_str(&format!("{month:02}")),
            Some('d') => out.push_str(&format!("{day:02}")),
            Some('e') => out.push_str(&format!("{day:>2}")),
            Some('H') => out.push_str(&format!("{hour:02}")),
            Some('I') => out.push_str(&format!("{:02}", (hour + 11) % 12 + 1)),
            Some('p') => out.push_str(if hour < 12 { "AM" } else { "PM" }),
            Some('M') => out.push_str(&format!("{minute:02}")),
            Some('S') => out.push_str(&format!("{second:02}")),
            Some('j') => out.push_str(&format!("{yday:03}")),
            Some('u') => out.push_str(&(if weekday == 0 { 7 } else { weekday }).to_string()),
            Some('w') => out.push_str(&weekday.to_string()),
            Some('%') => out.push('%'),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Messages, Templates, strftime};
    use serde_json::json;
    use std::collections::BTreeMap;

    fn made(sources: &[(&str, &str)]) -> Templates {
        let sources: BTreeMap<String, String> = sources
            .iter()
            .map(|(name, source)| (name.to_string(), source.to_string()))
            .collect();
        let messages: Messages = serde_json::from_value(json!({
            "en": { "empty": "No entries" }, "ja": { "empty": "メモはありません" }
        }))
        .unwrap();
        Templates::new(&sources, &messages)
    }

    #[test]
    fn data_never_becomes_markup() {
        let templates = made(&[
            (
                "list",
                r#"<ul id="entries">{% for e in entries %}{% include "entry" %}{% else %}<li>{{ t("empty") }}</li>{% endfor %}</ul>"#,
            ),
            (
                "entry",
                r#"<li class="entry" data-at="{{ e.at }}">{{ e.text }}</li>"#,
            ),
        ]);
        let filled = templates
            .fill(
                "list",
                &json!({ "entries": [{ "text": "<b onclick=\"x\">hi</b> & bye", "at": "\" onmouseover=\"y" }] }),
                "en",
                &json!(null),
            )
            .unwrap();
        assert!(!filled.contains("<b"), "{filled}");
        assert!(
            filled.contains("&lt;b onclick=&quot;x&quot;&gt;hi"),
            "{filled}"
        );
        assert!(filled.contains("&amp; bye"), "{filled}");
        assert!(!filled.contains("\" onmouseover"), "{filled}");
        // `safe` is not a filter.
        let unsafe_ = made(&[("x", "{{ v | safe }}")]);
        assert!(
            unsafe_
                .fill("x", &json!({ "v": "<b>" }), "en", &json!(null))
                .is_err()
        );
        // Messages in the interface language, then English, then the key.
        let empty = templates
            .fill("list", &json!({ "entries": [] }), "ja-JP", &json!(null))
            .unwrap();
        assert!(empty.contains("メモはありません"));
        let empty = templates
            .fill("list", &json!({ "entries": [] }), "fr", &json!(null))
            .unwrap();
        assert!(empty.contains("No entries"));
    }

    #[test]
    fn templates_have_a_budget() {
        let endless = made(&[("x", r#"{% include "x" %}"#)]);
        assert!(endless.fill("x", &json!({}), "en", &json!(null)).is_err());
        let long = made(&[(
            "x",
            "{% for a in xs %}{% for b in xs %}a{% endfor %}{% endfor %}",
        )]);
        let xs: Vec<u32> = (0..2000).collect();
        assert!(
            long.fill("x", &json!({ "xs": xs }), "en", &json!(null))
                .is_err()
        );
        let counted = made(&[("x", "{% for i in range(3) %}{{ i }}{% endfor %}")]);
        assert_eq!(
            counted.fill("x", &json!({}), "en", &json!(null)).unwrap(),
            "012"
        );
        let broken = made(&[("x", "{% if %}")]);
        assert_eq!(broken.errors.len(), 1);
    }

    #[test]
    fn dates_take_strftime_fields() {
        // 2026-12-07 10:31:05 and a weekday of Monday.
        let seconds = 1_796_639_465;
        assert_eq!(
            strftime(seconds, "%Y/%m/%d %H:%M:%S %u %w %j %%"),
            "2026/12/07 10:31:05 1 1 341 %"
        );
        assert_eq!(strftime(seconds, "%y %e %I %p"), "26  7 10 AM");
    }

    #[test]
    fn t_supports_interpolation_and_cldr_plurals() {
        let sources: BTreeMap<String, String> = [(
            "card".to_owned(),
            r#"{{ t("hello", name=user) }} | {{ t("items", count=n) }}"#.to_owned(),
        )]
        .into_iter()
        .collect();
        let messages: Messages = serde_json::from_value(json!({
            "en": {
                "hello": "Hello %{name}",
                "items.one": "%{count} item",
                "items.other": "%{count} items"
            },
            "ja": {
                "hello": "こんにちは %{name}",
                "items.other": "%{count} 件の項目"
            }
        }))
        .unwrap();
        let templates = Templates::new(&sources, &messages);
        assert_eq!(
            templates
                .fill(
                    "card",
                    &json!({ "user": "Ada", "n": 1 }),
                    "en",
                    &json!(null)
                )
                .unwrap(),
            "Hello Ada | 1 item"
        );
        assert_eq!(
            templates
                .fill(
                    "card",
                    &json!({ "user": "Ada", "n": 3 }),
                    "en",
                    &json!(null)
                )
                .unwrap(),
            "Hello Ada | 3 items"
        );
        assert_eq!(
            templates
                .fill(
                    "card",
                    &json!({ "user": "Ada", "n": 3 }),
                    "ja-JP",
                    &json!(null)
                )
                .unwrap(),
            "こんにちは Ada | 3 件の項目"
        );
    }
}
