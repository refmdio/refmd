//! Moment-style date/time formatting and template expansion for Daily Notes
//! and Templates.

use serde::{Deserialize, Serialize};

pub const DEFAULT_DATE_FORMAT: &str = "YYYY-MM-DD";
pub const DEFAULT_TIME_FORMAT: &str = "HH:mm";

/// Configuration for the built-in Daily notes core plugin.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyNotesConfig {
    /// Moment-style date format used for daily note titles (empty -> `YYYY-MM-DD`).
    #[serde(default)]
    pub date_format: String,
    /// Folder path inside the workspace where daily notes are created
    /// (e.g. `Daily` or `Journal/Daily`). Empty falls back to the conventional
    /// `Daily` / `Daily Notes` / `デイリー` folder or the workspace root.
    #[serde(default)]
    pub folder: String,
    /// Path or title of the template note applied when creating a new daily note
    /// (e.g. `Templates/Daily`). Empty falls back to a matching daily template
    /// inside the templates folder, or an empty note.
    #[serde(default)]
    pub template: String,
    /// Automatically open (or create) today's daily note when the workbench starts.
    #[serde(default)]
    pub open_on_startup: bool,
}

impl DailyNotesConfig {
    pub fn effective_date_format(&self) -> &str {
        let trimmed = self.date_format.trim();
        if trimmed.is_empty() {
            DEFAULT_DATE_FORMAT
        } else {
            trimmed
        }
    }
}

/// Configuration for the built-in Templates core plugin.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplatesConfig {
    /// Folder path inside the workspace containing template notes
    /// (e.g. `Templates`). Empty falls back to `Templates` / `Template` / `テンプレート`.
    #[serde(default)]
    pub folder: String,
    /// Moment-style date format used for `{{date}}` and Insert current date
    /// (empty -> `YYYY-MM-DD`).
    #[serde(default)]
    pub date_format: String,
    /// Moment-style time format used for `{{time}}` and Insert current time
    /// (empty -> `HH:mm`).
    #[serde(default)]
    pub time_format: String,
}

impl TemplatesConfig {
    pub fn effective_date_format(&self) -> &str {
        let trimmed = self.date_format.trim();
        if trimmed.is_empty() {
            DEFAULT_DATE_FORMAT
        } else {
            trimmed
        }
    }

    pub fn effective_time_format(&self) -> &str {
        let trimmed = self.time_format.trim();
        if trimmed.is_empty() {
            DEFAULT_TIME_FORMAT
        } else {
            trimmed
        }
    }
}

/// Formats `local_secs` (wall-clock local Unix seconds) using Moment.js-style
/// date/time tokens (`YYYY`, `YY`, `MMMM`, `MMM`, `MM`, `M`, `DD`, `D`, `dddd`,
/// `ddd`, `HH`, `H`, `hh`, `h`, `mm`, `m`, `ss`, `s`, `A`, `a`, and `[escaped]`).
pub fn format_moment_seconds(local_secs: i64, pattern: &str) -> String {
    const MONTHS_FULL: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const MONTHS_SHORT: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    const DAYS_FULL: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const DAYS_SHORT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

    let days = local_secs.div_euclid(86_400);
    let second_of_day = local_secs.rem_euclid(86_400);
    let hour = second_of_day / 3600;
    let minute = second_of_day % 3600 / 60;
    let second = second_of_day % 60;
    let hour12 = (hour + 11) % 12 + 1;
    let (year, month, day) = refmd_model::civil_from_days(days);
    let month_idx = (month.saturating_sub(1) as usize).min(11);
    let weekday = (days + 4).rem_euclid(7) as usize;

    let bytes = pattern.as_bytes();
    let mut i = 0usize;
    let mut out = String::with_capacity(pattern.len() + 8);
    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(rel_end) = pattern[i + 1..].find(']') {
                out.push_str(&pattern[i + 1..i + 1 + rel_end]);
                i += rel_end + 2;
                continue;
            }
            out.push('[');
            i += 1;
            continue;
        }
        let rest = &pattern[i..];
        if rest.starts_with("YYYY") {
            out.push_str(&format!("{year:04}"));
            i += 4;
        } else if rest.starts_with("YY") {
            out.push_str(&format!("{:02}", year.rem_euclid(100)));
            i += 2;
        } else if rest.starts_with("MMMM") {
            out.push_str(MONTHS_FULL[month_idx]);
            i += 4;
        } else if rest.starts_with("MMM") {
            out.push_str(MONTHS_SHORT[month_idx]);
            i += 3;
        } else if rest.starts_with("MM") {
            out.push_str(&format!("{month:02}"));
            i += 2;
        } else if rest.starts_with('M') {
            out.push_str(&month.to_string());
            i += 1;
        } else if rest.starts_with("DD") {
            out.push_str(&format!("{day:02}"));
            i += 2;
        } else if rest.starts_with('D') {
            out.push_str(&day.to_string());
            i += 1;
        } else if rest.starts_with("dddd") {
            out.push_str(DAYS_FULL[weekday]);
            i += 4;
        } else if rest.starts_with("ddd") {
            out.push_str(DAYS_SHORT[weekday]);
            i += 3;
        } else if rest.starts_with("HH") {
            out.push_str(&format!("{hour:02}"));
            i += 2;
        } else if rest.starts_with('H') {
            out.push_str(&hour.to_string());
            i += 1;
        } else if rest.starts_with("hh") {
            out.push_str(&format!("{hour12:02}"));
            i += 2;
        } else if rest.starts_with('h') {
            out.push_str(&hour12.to_string());
            i += 1;
        } else if rest.starts_with("mm") {
            out.push_str(&format!("{minute:02}"));
            i += 2;
        } else if rest.starts_with('m') {
            out.push_str(&minute.to_string());
            i += 1;
        } else if rest.starts_with("ss") {
            out.push_str(&format!("{second:02}"));
            i += 2;
        } else if rest.starts_with('s') {
            out.push_str(&second.to_string());
            i += 1;
        } else if rest.starts_with('A') {
            out.push_str(if hour < 12 { "AM" } else { "PM" });
            i += 1;
        } else if rest.starts_with('a') {
            out.push_str(if hour < 12 { "am" } else { "pm" });
            i += 1;
        } else if let Some(ch) = rest.chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// Formats a UTC timestamp in milliseconds using the device's local timezone
/// and a Moment.js-style format string.
pub fn format_moment_local(now_ms: i64, pattern: &str) -> String {
    let local_secs = crate::shared::plugins::template::local_seconds(now_ms);
    format_moment_seconds(local_secs, pattern)
}

/// Expands template placeholders (`{{title}}`, `{{date}}`, `{{time}}`,
/// `{{date:FORMAT}}`, and `{{time:FORMAT}}`).
pub fn expand_template_with_seconds(
    template: &str,
    title: &str,
    local_secs: i64,
    default_date_format: &str,
    default_time_format: &str,
) -> String {
    let date_fmt = if default_date_format.trim().is_empty() {
        DEFAULT_DATE_FORMAT
    } else {
        default_date_format.trim()
    };
    let time_fmt = if default_time_format.trim().is_empty() {
        DEFAULT_TIME_FORMAT
    } else {
        default_time_format.trim()
    };
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let token = &after_open[..end];
        let trimmed = token.trim();
        if trimmed == "title" {
            out.push_str(title);
        } else if trimmed == "date" {
            out.push_str(&format_moment_seconds(local_secs, date_fmt));
        } else if trimmed == "time" {
            out.push_str(&format_moment_seconds(local_secs, time_fmt));
        } else if let Some(fmt) = trimmed.strip_prefix("date:") {
            let fmt = fmt.trim();
            out.push_str(&format_moment_seconds(
                local_secs,
                if fmt.is_empty() { date_fmt } else { fmt },
            ));
        } else if let Some(fmt) = trimmed.strip_prefix("time:") {
            let fmt = fmt.trim();
            out.push_str(&format_moment_seconds(
                local_secs,
                if fmt.is_empty() { time_fmt } else { fmt },
            ));
        } else {
            // Preserve unknown `{{...}}` sequences verbatim.
            out.push_str(&rest[start..start + 2 + end + 2]);
        }
        rest = &after_open[end + 2..];
    }
    out.push_str(rest);
    out
}

/// Expands template placeholders in local time at `now_ms`.
pub fn expand_template_at(
    template: &str,
    title: &str,
    now_ms: i64,
    templates_config: &TemplatesConfig,
) -> String {
    let local_secs = crate::shared::plugins::template::local_seconds(now_ms);
    expand_template_with_seconds(
        template,
        title,
        local_secs,
        templates_config.effective_date_format(),
        templates_config.effective_time_format(),
    )
}

/// Expands template placeholders (`{{title}}`, `{{date}}`, `{{time}}`).
#[cfg(test)]
pub fn expand_template(template: &str, title: &str, date: &str, time: &str) -> String {
    template
        .replace("{{title}}", title)
        .replace("{{date}}", date)
        .replace("{{time}}", time)
}

