//! Filling a plugin's templates with its data (docs/plugins.md, section
//! 5.2): Jinja syntax, every value escaped as text, so that markup comes only
//! from the plugin's templates, with Jinja's filters and tests but `safe`,
//! Jinja's `range`, the client's `date` filter and `t` function, and a
//! budget of steps and nesting.

use std::collections::BTreeMap;
use std::sync::Arc;

use minijinja::value::{Kwargs, Rest};
use minijinja::{AutoEscape, Environment, Error, ErrorKind, State, Value};

/// The steps one filling may take. MiniJinja 3.1 charges 64 units per fuel
/// (1 unit per byte of intermediate string/list allocation across `~`, `+`,
/// `*`, slicing, and filters), so 250,000 fuel caps intermediate memory growth
/// to at most 16 MiB.
const FUEL: u64 = 250_000;
/// How deep includes, macros, and nesting may go.
const DEPTH: usize = 32;
/// The longest output of a filling.
pub const MAX_OUTPUT: usize = 8 * 1024 * 1024;
/// Maximum number of elements a bounded range or collection filter may produce.
const MAX_COLLECTION_LEN: usize = 100_000;

/// Writer that aborts template rendering as soon as output exceeds `limit`
/// bytes, preventing unbounded memory allocation before completion.
struct BoundedWriter {
    buf: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

impl BoundedWriter {
    fn new(limit: usize) -> Self {
        Self {
            buf: Vec::new(),
            limit,
            exceeded: false,
        }
    }
}

impl std::io::Write for BoundedWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.buf.len().saturating_add(bytes.len()) > self.limit {
            self.exceeded = true;
            return Err(std::io::Error::other(
                "the template's output is larger than 8 MiB",
            ));
        }
        self.buf.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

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
        env.add_function("range", bounded_range);
        let messages = Arc::new(messages.clone());
        env.add_function(
            "t",
            move |state: &State, key: String, kwargs: Kwargs| -> Result<String, Error> {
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
        self.render_context(&template, Value::from(minijinja::value::Serde(&context)))
    }

    /// Renders a `<refmd-list>` item template with `item`, `index`, `language`,
    /// `theme`, and pre-converted inherited parent view context (excluding list
    /// arrays so large collections are never cloned or re-serialized per row).
    pub fn fill_list_item(
        &self,
        name: &str,
        parent: &Value,
        item: &serde_json::Value,
        index: usize,
        language: &str,
        theme: &serde_json::Value,
    ) -> Result<String, String> {
        let template = self
            .env
            .get_template(name)
            .map_err(|error| describe(&error))?;
        let mut overlay = serde_json::Map::with_capacity(4);
        overlay.insert("item".into(), item.clone());
        overlay.insert("index".into(), serde_json::Value::from(index));
        overlay.insert("language".into(), language.into());
        overlay.insert("theme".into(), theme.clone());
        // MiniJinja's `merge_maps` gives *latter* sources precedence, so
        // `overlay` comes last and always shadows identically named keys in `parent`.
        let merged = minijinja::value::merge_maps([
            parent.clone(),
            Value::from(minijinja::value::Serde(&overlay)),
        ]);
        self.render_context(&template, merged)
    }

    fn render_context(
        &self,
        template: &minijinja::Template<'_, '_>,
        context: Value,
    ) -> Result<String, String> {
        let mut writer = BoundedWriter::new(MAX_OUTPUT);
        if let Err(error) = template.render_captured_to(context, &mut writer) {
            if writer.exceeded {
                return Err("the template's output is larger than 8 MiB".into());
            }
            return Err(describe(&error));
        }
        String::from_utf8(writer.buf).map_err(|error| error.to_string())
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
fn format_message(
    messages: &Messages,
    language: &str,
    key: &str,
    kwargs: Kwargs,
) -> Result<String, Error> {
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
            let needle = format!("%{{{name}}}");
            let replacement = value.to_string();
            let count = text.matches(&needle).count();
            if count > 0 {
                let growth = replacement
                    .len()
                    .saturating_sub(needle.len())
                    .saturating_mul(count);
                if text.len().saturating_add(growth) > MAX_OUTPUT {
                    return Err(Error::new(
                        ErrorKind::OutOfFuel,
                        "the template's output is larger than 8 MiB",
                    ));
                }
                text = text.replace(&needle, &replacement);
            }
        }
    }
    Ok(text)
}

fn bounded_range(
    lower: isize,
    upper: Option<isize>,
    step: Option<isize>,
) -> Result<Vec<isize>, Error> {
    let (start, stop) = match upper {
        Some(upper) => (lower, upper),
        None => (0, lower),
    };
    let step = step.unwrap_or(1);
    if step == 0 {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            "range() step argument must not be zero",
        ));
    }
    let start_i = start as i128;
    let stop_i = stop as i128;
    let step_i = step as i128;
    let count: u128 = if step_i > 0 && stop_i > start_i {
        ((stop_i - start_i - 1) / step_i + 1) as u128
    } else if step_i < 0 && start_i > stop_i {
        ((start_i - stop_i - 1) / (-step_i) + 1) as u128
    } else {
        0
    };
    if count > MAX_COLLECTION_LEN as u128 {
        return Err(Error::new(
            ErrorKind::OutOfFuel,
            "range exceeds maximum length",
        ));
    }
    let count = count as usize;
    let mut out = Vec::with_capacity(count);
    let mut current = start;
    for _ in 0..count {
        out.push(current);
        current = current.saturating_add(step);
    }
    Ok(out)
}

fn bounded_replace(value: String, from: String, to: String) -> Result<String, Error> {
    let matches = if from.is_empty() {
        value.chars().count().saturating_add(1)
    } else {
        value.matches(&from).count()
    };
    let final_len = if to.len() >= from.len() {
        value
            .len()
            .saturating_add((to.len() - from.len()).saturating_mul(matches))
    } else {
        value.len()
    };
    if final_len > MAX_OUTPUT {
        return Err(Error::new(
            ErrorKind::OutOfFuel,
            "the template's output is larger than 8 MiB",
        ));
    }
    Ok(value.replace(&from, &to))
}

fn bounded_join(value: Value, sep: Option<String>) -> Result<String, Error> {
    let sep = sep.unwrap_or_default();
    let iter = value.try_iter()?;
    let mut out = String::new();
    for (idx, item) in iter.enumerate() {
        if idx >= MAX_COLLECTION_LEN {
            return Err(Error::new(
                ErrorKind::OutOfFuel,
                "join exceeds maximum item count",
            ));
        }
        if idx > 0 {
            if out.len().saturating_add(sep.len()) > MAX_OUTPUT {
                return Err(Error::new(
                    ErrorKind::OutOfFuel,
                    "the template's output is larger than 8 MiB",
                ));
            }
            out.push_str(&sep);
        }
        let piece = item.to_string();
        if out.len().saturating_add(piece.len()) > MAX_OUTPUT {
            return Err(Error::new(
                ErrorKind::OutOfFuel,
                "the template's output is larger than 8 MiB",
            ));
        }
        out.push_str(&piece);
    }
    Ok(out)
}

fn bounded_indent(
    value: String,
    width: Option<usize>,
    indent_first_line: Option<bool>,
    indent_blank_lines: Option<bool>,
) -> Result<String, Error> {
    let width = width.unwrap_or(4);
    let first = indent_first_line.unwrap_or(false);
    let blank = indent_blank_lines.unwrap_or(false);
    let lines = value.lines().count().max(1);
    if value.len().saturating_add(lines.saturating_mul(width)) > MAX_OUTPUT {
        return Err(Error::new(
            ErrorKind::OutOfFuel,
            "the template's output is larger than 8 MiB",
        ));
    }
    let pad = " ".repeat(width);
    let mut out = String::with_capacity(value.len());
    for (idx, line) in value.split_inclusive('\n').enumerate() {
        let is_blank = line.trim().is_empty();
        if (idx > 0 || first) && (!is_blank || blank) {
            out.push_str(&pad);
        }
        out.push_str(line);
    }
    Ok(out)
}

fn bounded_list(value: Value) -> Result<Vec<Value>, Error> {
    let iter = value.try_iter()?;
    let mut out = Vec::new();
    for item in iter {
        if out.len() >= MAX_COLLECTION_LEN {
            return Err(Error::new(
                ErrorKind::OutOfFuel,
                "list exceeds maximum length",
            ));
        }
        out.push(item);
    }
    Ok(out)
}

fn bounded_tojson(value: Value, indent: Option<Value>) -> Result<Value, Error> {
    let mut writer = BoundedWriter::new(MAX_OUTPUT);
    let res = match indent {
        Some(ind) if ind.is_true() => {
            if let Some(spaces) = ind.as_usize() {
                if spaces > 64 {
                    return Err(Error::new(
                        ErrorKind::OutOfFuel,
                        "tojson indent exceeds maximum width",
                    ));
                }
                let pad = vec![b' '; spaces];
                let formatter = serde_json::ser::PrettyFormatter::with_indent(&pad);
                let mut ser = serde_json::Serializer::with_formatter(&mut writer, formatter);
                serde::Serialize::serialize(&value, &mut ser)
            } else {
                serde_json::to_writer_pretty(&mut writer, &value)
            }
        }
        _ => serde_json::to_writer(&mut writer, &value),
    };
    if let Err(err) = res {
        if writer.exceeded {
            return Err(Error::new(
                ErrorKind::OutOfFuel,
                "the template's output is larger than 8 MiB",
            ));
        }
        return Err(Error::new(ErrorKind::InvalidOperation, err.to_string()));
    }
    let text = String::from_utf8(writer.buf)
        .map_err(|err| Error::new(ErrorKind::InvalidOperation, err.to_string()))?;
    // Return a plain (auto-escaped) string rather than `from_safe_string` so
    // `{{ user_data | tojson }}` can never inject HTML markup or break out of
    // HTML attributes.
    Ok(Value::from(text))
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
    env.add_filter("indent", bounded_indent);
    env.add_filter("int", int);
    env.add_filter("items", items);
    env.add_filter("join", bounded_join);
    env.add_filter("last", last);
    env.add_filter("length", length);
    env.add_filter("count", length);
    env.add_filter("lines", lines);
    env.add_filter("list", bounded_list);
    env.add_filter("lower", lower);
    env.add_filter("map", map);
    env.add_filter("max", max);
    env.add_filter("min", min);
    env.add_filter("reject", reject);
    env.add_filter("rejectattr", rejectattr);
    env.add_filter("replace", bounded_replace);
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
    env.add_filter("tojson", bounded_tojson);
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
pub(crate) fn local_offset_minutes(milliseconds: i64) -> i64 {
    crate::shared::text::local_offset_minutes(milliseconds)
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
    let (year, month, day) = refmd_model::civil_from_days(days);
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

    #[test]
    fn template_streaming_output_and_filter_amplification_are_bounded() {
        let sources: BTreeMap<String, String> = [
            (
                "stream".to_owned(),
                "{% for i in range(10000) %}{{ pad }}{% endfor %}".to_owned(),
            ),
            (
                "replace_bomb".to_owned(),
                "{{ 'aaaaaaaaaa'|replace('a', 'aaaaaaaaaa')|replace('a', 'aaaaaaaaaa')|replace('a', 'aaaaaaaaaa')|replace('a', 'aaaaaaaaaa')|replace('a', 'aaaaaaaaaa')|replace('a', 'aaaaaaaaaa')|replace('a', 'aaaaaaaaaa') }}".to_owned(),
            ),
            ("big_range".to_owned(), "{{ range(500000)|length }}".to_owned()),
            (
                "big_indent".to_owned(),
                "{{ text|indent(1000000, true, true) }}".to_owned(),
            ),
            (
                "big_join".to_owned(),
                "{{ range(10000)|join(pad) }}".to_owned(),
            ),
        ]
        .into_iter()
        .collect();
        let templates = Templates::new(&sources, &Messages::new());
        let pad = "x".repeat(4096);
        assert!(
            templates
                .fill("stream", &json!({ "pad": pad }), "en", &json!(null))
                .is_err()
        );
        assert!(
            templates
                .fill("replace_bomb", &json!({}), "en", &json!(null))
                .is_err()
        );
        assert!(
            templates
                .fill("big_range", &json!({}), "en", &json!(null))
                .is_err()
        );
        assert!(
            templates
                .fill(
                    "big_indent",
                    &json!({ "text": "a\nb\nc\nd\ne\nf\ng\nh\ni\nj" }),
                    "en",
                    &json!(null)
                )
                .is_err()
        );
        assert!(
            templates
                .fill("big_join", &json!({ "pad": pad }), "en", &json!(null))
                .is_err()
        );
    }

    #[test]
    fn tojson_escapes_html_and_range_overflow_and_concat_bomb_are_blocked() {
        let sources: BTreeMap<String, String> = [
            ("json_out".to_owned(), r#"<div>{{ payload | tojson }}</div>"#.to_owned()),
            (
                "range_overflow_1".to_owned(),
                "{{ range(-9223372036854775808, 1)|length }}".to_owned(),
            ),
            (
                "range_overflow_2".to_owned(),
                "{{ range(0, -10, -9223372036854775808)|length }}".to_owned(),
            ),
            (
                "concat_bomb".to_owned(),
                "{% macro boom(n, s) %}{% if n == 0 %}{{ s }}{% else %}{{ boom(n - 1, s ~ s) }}{% endif %}{% endmacro %}{{ boom(24, 'AAAAAAAA') }}".to_owned(),
            ),
            (
                "list_bomb".to_owned(),
                "{% macro boom(n, a) %}{% if n == 0 %}{{ a|length }}{% else %}{{ boom(n - 1, a + a) }}{% endif %}{% endmacro %}{{ boom(22, [1, 2, 3, 4]) }}".to_owned(),
            ),
        ]
        .into_iter()
        .collect();
        let templates = Templates::new(&sources, &Messages::new());
        let html = templates
            .fill(
                "json_out",
                &json!({ "payload": r#"</div ><button id="evil" data-action="attach">x</button>"# }),
                "en",
                &json!(null),
            )
            .unwrap();
        assert!(
            !html.contains("<button"),
            "tojson must auto-escape HTML tags: {html}"
        );
        assert!(
            templates
                .fill("range_overflow_1", &json!({}), "en", &json!(null))
                .is_err()
        );
        assert_eq!(
            templates
                .fill("range_overflow_2", &json!({}), "en", &json!(null))
                .unwrap(),
            "1"
        );
        assert!(
            templates
                .fill("concat_bomb", &json!({}), "en", &json!(null))
                .is_err()
        );
        assert!(
            templates
                .fill("list_bomb", &json!({}), "en", &json!(null))
                .is_err()
        );
    }

    #[test]
    fn fill_list_item_overlay_shadows_parent_keys() {
        let sources: BTreeMap<String, String> = [(
            "row".to_owned(),
            "{{ item.name }}|{{ index }}|{{ language }}|{{ theme.mode }}|{{ shared }}".to_owned(),
        )]
        .into_iter()
        .collect();
        let templates = Templates::new(&sources, &Messages::new());
        let parent_json = json!({
            "item": { "name": "WRONG_PARENT" },
            "index": 999,
            "language": "xx",
            "theme": { "mode": "wrong" },
            "shared": "from-parent",
        });
        let parent = minijinja::Value::from(minijinja::value::Serde(&parent_json));
        let out = templates
            .fill_list_item(
                "row",
                &parent,
                &json!({ "name": "row-val" }),
                3,
                "ja",
                &json!({ "mode": "dark" }),
            )
            .unwrap();
        assert_eq!(out, "row-val|3|ja|dark|from-parent");
    }

    #[rstest::rstest]
    #[case::below_cap(crate::shared::plugins::template::MAX_OUTPUT - 1, true)]
    #[case::at_cap(crate::shared::plugins::template::MAX_OUTPUT, true)]
    #[case::above_cap(crate::shared::plugins::template::MAX_OUTPUT + 1, false)]
    fn bounded_writer_enforces_exact_output_cap(#[case] len: usize, #[case] should_succeed: bool) {
        use std::io::Write as _;
        let mut writer = super::BoundedWriter::new(super::MAX_OUTPUT);
        let chunk = vec![b'a'; 64 * 1024];
        let mut remaining = len;
        let mut last = Ok(0usize);
        while remaining > 0 {
            let take = remaining.min(chunk.len());
            last = writer.write(&chunk[..take]);
            if last.is_err() {
                break;
            }
            remaining -= take;
        }
        assert_eq!(last.is_ok(), should_succeed);
        assert_eq!(writer.exceeded, !should_succeed);
    }

    #[test]
    fn tight_for_loop_exhausts_fuel_and_recursion_hits_depth_cap() {
        let sources: BTreeMap<String, String> = [
            (
                "fuel".to_owned(),
                "{% for i in range(1000) %}{% for j in range(1000) %}.{% endfor %}{% endfor %}"
                    .to_owned(),
            ),
            (
                "recurse".to_owned(),
                "{% macro r(n) %}{% if n > 0 %}{{ r(n - 1) }}{% else %}ok{% endif %}{% endmacro %}{{ r(depth) }}"
                    .to_owned(),
            ),
            (
                "self_include".to_owned(),
                "{% include 'self_include' %}".to_owned(),
            ),
        ]
        .into_iter()
        .collect();
        let templates = Templates::new(&sources, &Messages::new());
        assert!(
            templates
                .fill("fuel", &json!({}), "en", &json!(null))
                .is_err()
        );
        assert_eq!(
            templates
                .fill("recurse", &json!({ "depth": 2 }), "en", &json!(null))
                .unwrap(),
            "ok"
        );
        assert!(
            templates
                .fill(
                    "recurse",
                    &json!({ "depth": super::DEPTH + 4 }),
                    "en",
                    &json!(null)
                )
                .is_err()
        );
        assert!(
            templates
                .fill("self_include", &json!({}), "en", &json!(null))
                .is_err()
        );
    }

    #[rstest::rstest]
    #[case::script_tag("<script>alert(1)</script>")]
    #[case::attr_breakout("\" onclick=\"alert(1)")]
    #[case::single_quote_event("' onerror='alert(1)")]
    #[case::html_comment("<!-- <img src=x onerror=alert(1)> -->")]
    fn untrusted_variables_are_html_auto_escaped(#[case] payload: &str) {
        let sources: BTreeMap<String, String> = [(
            "card".to_owned(),
            r#"<div title="{{ v }}">{{ v }}</div>"#.to_owned(),
        )]
        .into_iter()
        .collect();
        let templates = Templates::new(&sources, &Messages::new());
        let html = templates
            .fill("card", &json!({ "v": payload }), "en", &json!(null))
            .unwrap();
        assert!(!html.contains("<script"), "raw script leaked: {html}");
        assert!(!html.contains("\" onclick=\""), "raw attr leaked: {html}");
        assert!(!html.contains("' onerror='"), "raw event leaked: {html}");
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(48))]

        #[test]
        fn arbitrary_multiline_values_are_escaped_without_panic(
            val in "(?s).{0,256}",
        ) {
            let sources: BTreeMap<String, String> =
                [("t".to_owned(), "<p>{{ v }}</p>".to_owned())].into_iter().collect();
            let templates = Templates::new(&sources, &Messages::new());
            let html = templates.fill("t", &json!({ "v": val }), "en", &json!(null)).unwrap();
            let inner = &html[3..html.len() - 4];
            proptest::prop_assert!(!inner.contains('<'));
            proptest::prop_assert!(!inner.contains('>'));
        }
    }
}
