//! YAML front matter at the start of a document's text, between `---` lines,
//! and the properties it holds: the values front matter mostly holds, which
//! are text, lists, inline (`[a, b]`) or one item a line (`- a`), `true` and
//! `false`, and text in several lines (`|`, `>`). Anything else is read as
//! written.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

/// A property's value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Text(String),
    List(Vec<String>),
    Flag(bool),
    Empty,
}

/// A key and its value; a line that is not a property has no key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Property {
    pub key: String,
    pub value: Value,
}

/// The front matter of `text`, without its `---` lines, and the text after
/// it.
pub fn split(text: &str) -> (Option<&str>, &str) {
    let Some(after) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return (None, text);
    };
    let mut offset = 0;
    for line in after.split_inclusive('\n') {
        let trimmed = line.trim_end();
        if trimmed == "---" || trimmed == "..." {
            return (Some(&after[..offset]), &after[offset + line.len()..]);
        }
        offset += line.len();
    }
    (None, text)
}

/// Where the front matter ends in `text`, its closing line included, if the
/// text has front matter.
pub fn end(text: &str) -> Option<usize> {
    match split(text) {
        (Some(_), body) => Some(text.len() - body.len()),
        (None, _) => None,
    }
}

/// The text with its front matter blanked out, byte for byte, so that
/// offsets into the text stay the same.
pub fn mask(text: &str) -> Cow<'_, str> {
    let Some(end) = end(text) else {
        return Cow::Borrowed(text);
    };
    let mut masked = String::with_capacity(text.len());
    for c in text[..end].chars() {
        if c == '\n' {
            masked.push('\n');
        } else {
            masked.extend(std::iter::repeat_n(' ', c.len_utf8()));
        }
    }
    masked.push_str(&text[end..]);
    Cow::Owned(masked)
}

/// The properties of a document's text, if it has front matter.
pub fn of(text: &str) -> Option<Vec<Property>> {
    split(text).0.map(parse)
}

/// The properties written in front matter, without its `---` lines.
pub fn parse(front: &str) -> Vec<Property> {
    let lines: Vec<&str> = front.lines().collect();
    let mut properties = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        index += 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let key_value = (!line.starts_with([' ', '\t']))
            .then(|| line.split_once(':'))
            .flatten()
            .filter(|(key, rest)| {
                !key.trim().is_empty() && (rest.is_empty() || rest.starts_with([' ', '\t']))
            });
        let Some((key, rest)) = key_value else {
            properties.push(Property {
                key: String::new(),
                value: Value::Text(trimmed.to_owned()),
            });
            continue;
        };
        let key = unquote(key.trim());
        let rest = without_comment(rest.trim());
        // The lines indented under the key.
        let nested_start = index;
        while index < lines.len()
            && (lines[index].starts_with([' ', '\t']) || lines[index].trim().is_empty())
        {
            index += 1;
        }
        let nested: Vec<&str> = lines[nested_start..index]
            .iter()
            .map(|line| line.trim())
            .collect();
        let value = match rest {
            "" => {
                let items: Vec<&str> = nested.iter().copied().filter(|l| !l.is_empty()).collect();
                if items.is_empty() {
                    Value::Empty
                } else if items
                    .iter()
                    .all(|item| *item == "-" || item.starts_with("- "))
                {
                    Value::List(
                        items
                            .iter()
                            .map(|item| {
                                unquote(without_comment(item.trim_start_matches('-').trim()))
                            })
                            .filter(|item| !item.is_empty())
                            .collect(),
                    )
                } else {
                    Value::Text(items.join(" "))
                }
            }
            block if block.starts_with('|') || block.starts_with('>') => {
                let joiner = if block.starts_with('|') { "\n" } else { " " };
                Value::Text(nested.join(joiner).trim().to_owned())
            }
            inline if inline.starts_with('[') && inline.ends_with(']') => Value::List(
                split_list(&inline[1..inline.len() - 1])
                    .into_iter()
                    .map(|item| unquote(item.trim()))
                    .filter(|item| !item.is_empty())
                    .collect(),
            ),
            "true" | "True" | "TRUE" => Value::Flag(true),
            "false" | "False" | "FALSE" => Value::Flag(false),
            text => Value::Text(unquote(text)),
        };
        properties.push(Property { key, value });
    }
    properties
}

/// A value without a trailing comment, which follows a space and `#`
/// outside quotes.
fn without_comment(value: &str) -> &str {
    let mut quote = None;
    let mut previous = ' ';
    for (index, c) in value.char_indices() {
        match (quote, c) {
            (None, '"' | '\'') if previous == ' ' || index == 0 => quote = Some(c),
            (Some(open), c) if c == open => quote = None,
            (None, '#') if previous == ' ' => return value[..index].trim_end(),
            _ => {}
        }
        previous = c;
    }
    value
}

/// The items of an inline list, split at commas outside quotes.
fn split_list(list: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let mut quote = None;
    let mut start = 0;
    for (index, c) in list.char_indices() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(open), c) if c == open => quote = None,
            (None, ',') => {
                items.push(&list[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    items.push(&list[start..]);
    items
}

/// A scalar without the quotes around it.
fn unquote(value: &str) -> String {
    let value = value.trim();
    if value.len() >= 2 {
        if let Some(inner) = value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
            return inner.replace("''", "'");
        }
        if let Some(inner) = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
            return inner.replace("\\\"", "\"").replace("\\\\", "\\");
        }
    }
    value.to_owned()
}

/// Property types supported by Live Preview Properties.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PropertyType {
    Text,
    List,
    Number,
    Checkbox,
    Date,
    DateTime,
    Tags,
    Aliases,
}

impl PropertyType {
    /// Menu order for type switching (reserved `tags`/`aliases` are offered
    /// only on their reserved keys).
    pub const MENU_TYPES: &'static [Self] = &[
        Self::Text,
        Self::List,
        Self::Number,
        Self::Checkbox,
        Self::Date,
        Self::DateTime,
    ];

    /// Whether this property type stores a list of strings (rendered as pills).
    pub fn is_list(self) -> bool {
        matches!(self, Self::List | Self::Tags | Self::Aliases)
    }

    /// Reserved property type for well-known keys.
    pub fn reserved_for(key: &str) -> Option<Self> {
        match key.to_ascii_lowercase().as_str() {
            "tags" => Some(Self::Tags),
            "aliases" => Some(Self::Aliases),
            "cssclasses" => Some(Self::List),
            _ => None,
        }
    }

    /// Types available in the property type menu for `key`.
    pub fn menu_types_for(key: &str) -> &'static [Self] {
        match Self::reserved_for(key) {
            Some(Self::Tags) => &[Self::Tags],
            Some(Self::Aliases) => &[Self::Aliases],
            _ => Self::MENU_TYPES,
        }
    }

    /// Stable machine name for property type serialization.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::List => "multitext",
            Self::Number => "number",
            Self::Checkbox => "checkbox",
            Self::Date => "date",
            Self::DateTime => "datetime",
            Self::Tags => "tags",
            Self::Aliases => "aliases",
        }
    }
}

/// Typed value of an editable frontmatter property.
#[derive(Clone, Debug, PartialEq)]
pub enum PropertyValue {
    Empty,
    Text(String),
    Number(f64),
    Bool(bool),
    List(Vec<String>),
}

/// A single byte-range edit to apply to the original document text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextEdit {
    pub from: usize,
    pub to: usize,
    pub insert: String,
}

impl TextEdit {
    pub fn is_noop(&self) -> bool {
        self.from == self.to && self.insert.is_empty()
    }
}

/// Applies `edit` to `text`, returning the updated document.
pub fn apply_edit(text: &str, edit: &TextEdit) -> String {
    let mut out = String::with_capacity(text.len() - (edit.to - edit.from) + edit.insert.len());
    out.push_str(&text[..edit.from]);
    out.push_str(&edit.insert);
    out.push_str(&text[edit.to..]);
    out
}

/// One top-level YAML frontmatter entry.
#[derive(Clone, Debug, PartialEq)]
pub struct PropertyEntry {
    pub key: String,
    pub key_raw: String,
    pub from: usize,
    pub to: usize,
    pub item_indent: Option<String>,
    pub prop_type: PropertyType,
    pub value: Option<PropertyValue>,
    pub editable: bool,
    pub readonly_reason: Option<String>,
    /// Raw entry text (excluding trailing line ending).
    pub raw: String,
}

impl PropertyEntry {
    /// Raw value slice after the first `:` (trimmed of leading spaces/tabs),
    /// shown for read-only entries.
    pub fn raw_value_preview(&self) -> &str {
        self.raw
            .find(':')
            .map(|idx| self.raw[idx + 1..].trim_start_matches([' ', '\t']))
            .unwrap_or(&self.raw)
    }
}

/// Parsed YAML frontmatter block with exact byte offsets.
#[derive(Clone, Debug, PartialEq)]
pub struct FrontMatterBlock {
    pub from: usize,
    /// Byte offset immediately after the closing `---`/`...` line (including its EOL).
    pub to: usize,
    /// Line ending used by the opening `---` line (`"\n"` or `"\r\n"`).
    pub eol: String,
    /// Byte offset immediately after the opening `---` line (including its EOL).
    pub open_end: usize,
    /// Byte offset at the start of the closing `---`/`...` line.
    pub close_start: usize,
    pub entries: Vec<PropertyEntry>,
}

/// Result of parsing a document's frontmatter for interactive Properties editing.
#[derive(Clone, Debug, PartialEq)]
pub enum ModelResult {
    /// Document does not begin with a `---` frontmatter opener.
    None,
    /// Frontmatter syntax cannot be safely cut or rewritten (unterminated, tab
    /// indentation, duplicate key, non-key line): Live Preview must show raw
    /// YAML and refuse mutations.
    Invalid(String),
    /// Valid frontmatter block (individual entries may still be read-only).
    Valid(FrontMatterBlock),
}

#[derive(Clone, Copy)]
struct LineSpan<'a> {
    start: usize,
    /// End of line content (excluding `\r` and `\n`).
    end: usize,
    /// Start of next line (or `text.len()`).
    next: usize,
    text: &'a str,
}

fn line_spans(text: &str) -> Vec<LineSpan<'_>> {
    let mut out = Vec::new();
    let mut start = 0;
    while start < text.len() {
        match text[start..].find('\n') {
            None => {
                out.push(LineSpan {
                    start,
                    end: text.len(),
                    next: text.len(),
                    text: &text[start..],
                });
                break;
            }
            Some(rel) => {
                let nl = start + rel;
                let end = if nl > start && text.as_bytes()[nl - 1] == b'\r' {
                    nl - 1
                } else {
                    nl
                };
                out.push(LineSpan {
                    start,
                    end,
                    next: nl + 1,
                    text: &text[start..end],
                });
                start = nl + 1;
            }
        }
    }
    out
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
            if leap { 29 } else { 28 }
        }
        _ => 0,
    }
}

fn calendar_ok(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 10 {
        return false;
    }
    let Ok(year) = s[0..4].parse::<i32>() else {
        return false;
    };
    let Ok(month) = s[5..7].parse::<u32>() else {
        return false;
    };
    let Ok(day) = s[8..10].parse::<u32>() else {
        return false;
    };
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return false;
    }
    if bytes.len() > 10 {
        let Ok(hour) = s[11..13].parse::<u32>() else {
            return false;
        };
        let Ok(min) = s[14..16].parse::<u32>() else {
            return false;
        };
        if hour > 23 || min > 59 {
            return false;
        }
        if bytes.len() > 16 {
            let Ok(sec) = s[17..19].parse::<u32>() else {
                return false;
            };
            if sec > 59 {
                return false;
            }
        }
    }
    true
}

/// Whether `s` is a valid calendar `YYYY-MM-DD` date.
pub fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && calendar_ok(s)
}

/// Whether `s` is a valid calendar `YYYY-MM-DDTHH:MM` or `YYYY-MM-DDTHH:MM:SS` datetime.
pub fn is_datetime(s: &str) -> bool {
    let b = s.as_bytes();
    let shape_ok = match b.len() {
        16 => {
            b[0..4].iter().all(u8::is_ascii_digit)
                && b[4] == b'-'
                && b[5..7].iter().all(u8::is_ascii_digit)
                && b[7] == b'-'
                && b[8..10].iter().all(u8::is_ascii_digit)
                && b[10] == b'T'
                && b[11..13].iter().all(u8::is_ascii_digit)
                && b[13] == b':'
                && b[14..16].iter().all(u8::is_ascii_digit)
        }
        19 => {
            b[0..4].iter().all(u8::is_ascii_digit)
                && b[4] == b'-'
                && b[5..7].iter().all(u8::is_ascii_digit)
                && b[7] == b'-'
                && b[8..10].iter().all(u8::is_ascii_digit)
                && b[10] == b'T'
                && b[11..13].iter().all(u8::is_ascii_digit)
                && b[13] == b':'
                && b[14..16].iter().all(u8::is_ascii_digit)
                && b[16] == b':'
                && b[17..19].iter().all(u8::is_ascii_digit)
        }
        _ => false,
    };
    shape_ok && calendar_ok(s)
}

fn parse_json_string(s: &str) -> Option<String> {
    let inner = s.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '"' || (ch as u32) < 0x20 {
            return None;
        }
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next()? {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            '/' => out.push('/'),
            'b' => out.push('\u{0008}'),
            'f' => out.push('\u{000C}'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'u' => {
                let mut hex = [0u8; 4];
                for slot in &mut hex {
                    let c = chars.next()?;
                    if !c.is_ascii_hexdigit() {
                        return None;
                    }
                    *slot = c as u8;
                }
                let code = u16::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?;
                if (0xD800..=0xDBFF).contains(&code) {
                    if chars.next()? != '\\' || chars.next()? != 'u' {
                        return None;
                    }
                    let mut lo_hex = [0u8; 4];
                    for slot in &mut lo_hex {
                        let c = chars.next()?;
                        if !c.is_ascii_hexdigit() {
                            return None;
                        }
                        *slot = c as u8;
                    }
                    let lo = u16::from_str_radix(std::str::from_utf8(&lo_hex).ok()?, 16).ok()?;
                    if !(0xDC00..=0xDFFF).contains(&lo) {
                        return None;
                    }
                    let combined =
                        0x10000 + (((code as u32 - 0xD800) << 10) | (lo as u32 - 0xDC00));
                    out.push(char::from_u32(combined)?);
                } else {
                    out.push(char::from_u32(code as u32)?);
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

fn format_json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn parse_single_quoted_string(s: &str) -> Option<String> {
    let inner = s.strip_prefix('\'')?.strip_suffix('\'')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\'' {
            if chars.next() == Some('\'') {
                out.push('\'');
            } else {
                return None;
            }
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

fn is_plain_decimal(s: &str) -> bool {
    let rest = s.strip_prefix('-').unwrap_or(s);
    if rest.is_empty() {
        return false;
    }
    let (int_part, frac_part) = match rest.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (rest, None),
    };
    let int_ok = int_part == "0"
        || (!int_part.is_empty()
            && matches!(int_part.as_bytes()[0], b'1'..=b'9')
            && int_part.bytes().all(|b| b.is_ascii_digit()));
    let frac_ok = match frac_part {
        None => true,
        Some(f) => !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()),
    };
    int_ok && frac_ok
}

/// Rejects alternate YAML number spellings (hex, octal, binary, scientific,
/// underscores, `.inf`, `.nan`, sexagesimal `12:30`) so they stay read-only.
fn looks_like_other_yaml_number(s: &str) -> bool {
    let unsigned = s.strip_prefix(['+', '-']).unwrap_or(s);
    if matches!(
        unsigned,
        ".inf" | ".Inf" | ".INF" | ".nan" | ".NaN" | ".NAN"
    ) {
        return true;
    }
    if unsigned.len() >= 2
        && unsigned.as_bytes()[0] == b'0'
        && matches!(
            unsigned.as_bytes()[1],
            b'x' | b'X' | b'o' | b'O' | b'b' | b'B'
        )
    {
        return true;
    }
    // General float / underscore / leading-zero / scientific number spelling.
    let mut chars = unsigned.bytes().peekable();
    if let Some(&first) = chars.peek()
        && (first.is_ascii_digit() || first == b'.')
    {
        let mut idx = 0;
        let b = unsigned.as_bytes();
        let mut saw_digit = false;
        if b.get(idx) == Some(&b'.') {
            idx += 1;
            if b.get(idx).is_some_and(u8::is_ascii_digit) {
                saw_digit = true;
                while idx < b.len() && (b[idx].is_ascii_digit() || b[idx] == b'_') {
                    idx += 1;
                }
            }
        } else {
            while idx < b.len() && (b[idx].is_ascii_digit() || b[idx] == b'_') {
                if b[idx].is_ascii_digit() {
                    saw_digit = true;
                }
                idx += 1;
            }
            if b.get(idx) == Some(&b'.') {
                idx += 1;
                while idx < b.len() && (b[idx].is_ascii_digit() || b[idx] == b'_') {
                    idx += 1;
                }
            }
        }
        if saw_digit {
            if idx < b.len() && matches!(b[idx], b'e' | b'E') {
                idx += 1;
                if idx < b.len() && matches!(b[idx], b'+' | b'-') {
                    idx += 1;
                }
                let exp_start = idx;
                while idx < b.len() && b[idx].is_ascii_digit() {
                    idx += 1;
                }
                if idx > exp_start && idx == b.len() {
                    return true;
                }
            } else if idx == b.len() {
                return true;
            }
        }
    }
    // YAML 1.1 sexagesimal (e.g. 12:30 or 1:05:20.5).
    if let Some((head, tail)) = unsigned.split_once(':')
        && !head.is_empty()
        && head.bytes().all(|b| b.is_ascii_digit())
    {
        let (seg_part, frac) = match tail.split_once('.') {
            Some((a, b)) => (a, Some(b)),
            None => (tail, None),
        };
        let segs_ok = !seg_part.is_empty()
            && seg_part.split(':').all(|seg| {
                (1..=2).contains(&seg.len())
                    && seg.bytes().all(|b| b.is_ascii_digit())
                    && seg.parse::<u32>().is_ok_and(|n| n < 60)
            });
        let frac_ok = frac.is_none_or(|f| f.bytes().all(|b| b.is_ascii_digit()));
        if segs_ok && frac_ok {
            return true;
        }
    }
    false
}

/// Parses one YAML scalar in the faithful subset, or `None` if it should stay
/// read-only.
fn parse_scalar(s: &str) -> Option<PropertyValue> {
    if s.is_empty() {
        return Some(PropertyValue::Empty);
    }
    if s.starts_with('"') {
        return parse_json_string(s).map(PropertyValue::Text);
    }
    if s.starts_with('\'') {
        return parse_single_quoted_string(s).map(PropertyValue::Text);
    }
    let first = s.as_bytes()[0];
    if matches!(
        first,
        b'[' | b']'
            | b'{'
            | b'}'
            | b'#'
            | b'&'
            | b'*'
            | b'!'
            | b'|'
            | b'>'
            | b'%'
            | b'@'
            | b'`'
            | b','
            | b'?'
            | b':'
    ) {
        return None;
    }
    if s == "-" || s.starts_with("- ") || s.starts_with("-\t") {
        return None;
    }
    if s.contains(": ") || s.ends_with(':') || s.contains(" #") || s.contains('\t') {
        return None;
    }
    match s {
        "true" | "True" | "TRUE" => return Some(PropertyValue::Bool(true)),
        "false" | "False" | "FALSE" => return Some(PropertyValue::Bool(false)),
        "null" | "Null" | "NULL" | "~" => return Some(PropertyValue::Empty),
        _ => {}
    }
    if is_plain_decimal(s) {
        let num = s.parse::<f64>().ok()?;
        if num.is_finite() {
            return Some(PropertyValue::Number(num));
        }
        return None;
    }
    if looks_like_other_yaml_number(s) {
        return None;
    }
    Some(PropertyValue::Text(s.to_owned()))
}

/// Parses a single-line flow list `[a, 'b', "c"]` of non-null string scalars.
fn parse_flow_list(s: &str) -> Option<PropertyValue> {
    let inner = s.strip_prefix('[')?.strip_suffix(']')?.trim();
    if inner.is_empty() {
        return Some(PropertyValue::List(Vec::new()));
    }
    let mut items = Vec::new();
    let bytes = inner.as_bytes();
    let mut i = 0;
    while i <= bytes.len() {
        let mut j = i;
        let mut quote: Option<u8> = None;
        while j < bytes.len() {
            let b = bytes[j];
            if let Some(q) = quote {
                if b == b'\\' && q == b'"' {
                    j += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                j += 1;
                continue;
            }
            if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b',' {
                break;
            } else if matches!(b, b'[' | b']' | b'{' | b'}') {
                return None;
            }
            j += 1;
        }
        if quote.is_some() {
            return None;
        }
        let item_raw = inner[i..j].trim();
        match parse_scalar(item_raw)? {
            PropertyValue::Text(s) => items.push(s),
            _ => return None,
        }
        i = j + 1;
        if j >= bytes.len() {
            break;
        }
    }
    Some(PropertyValue::List(items))
}

fn is_plain_key_start(b: u8) -> bool {
    !b.is_ascii_whitespace()
        && !matches!(
            b,
            b'#' | b'-'
                | b'?'
                | b':'
                | b','
                | b'['
                | b']'
                | b'{'
                | b'}'
                | b'&'
                | b'*'
                | b'!'
                | b'|'
                | b'>'
                | b'\''
                | b'"'
                | b'%'
                | b'@'
                | b'`'
        )
}

/// Parses a top-level `key: inline` line at column 0 -> `(key_decoded, key_raw, inline_trimmed)`.
fn parse_key_line(line: &str) -> Option<(String, &str, &str)> {
    let bytes = line.as_bytes();
    let first = *bytes.first()?;
    if first == b'"' || first == b'\'' {
        let mut idx = 1;
        while idx < bytes.len() {
            let b = bytes[idx];
            if first == b'"' && b == b'\\' {
                idx += 2;
                continue;
            }
            if first == b'\'' && b == b'\'' {
                if bytes.get(idx + 1) == Some(&b'\'') {
                    idx += 2;
                    continue;
                }
                idx += 1;
                break;
            }
            if b == first {
                idx += 1;
                break;
            }
            idx += 1;
        }
        let key_raw = &line[..idx];
        let key = if first == b'"' {
            parse_json_string(key_raw)?
        } else {
            parse_single_quoted_string(key_raw)?
        };
        if key.is_empty() {
            return None;
        }
        let rest = line[idx..].trim_start_matches([' ', '\t']);
        let after_colon = rest.strip_prefix(':')?;
        if !after_colon.is_empty() && !matches!(after_colon.as_bytes()[0], b' ' | b'\t') {
            return None;
        }
        return Some((key, key_raw, after_colon.trim_matches([' ', '\t'])));
    }
    if !is_plain_key_start(first) {
        return None;
    }
    let colon = line.find(':')?;
    let raw_before = &line[..colon];
    if raw_before.contains('#') {
        return None;
    }
    let key_raw = raw_before.trim_end_matches([' ', '\t']);
    if key_raw.is_empty() {
        return None;
    }
    let after_colon = &line[colon + 1..];
    if !after_colon.is_empty() && !matches!(after_colon.as_bytes()[0], b' ' | b'\t') {
        return None;
    }
    Some((
        key_raw.to_owned(),
        key_raw,
        after_colon.trim_matches([' ', '\t']),
    ))
}

/// Parses a block-list item line `^( *)-(?:[ \t]+(.*?))?[ \t]*$` -> `(indent, item_raw)`.
fn parse_list_item_line(line: &str) -> Option<(&str, &str)> {
    let spaces = line.bytes().take_while(|&b| b == b' ').count();
    let rest = &line[spaces..];
    let after_dash = rest.strip_prefix('-')?;
    if !after_dash.is_empty() && !matches!(after_dash.as_bytes()[0], b' ' | b'\t') {
        return None;
    }
    Some((&line[..spaces], after_dash.trim_matches([' ', '\t'])))
}

/// Infers a `PropertyType` from a parsed value.
pub fn infer_type(value: Option<&PropertyValue>) -> PropertyType {
    match value {
        Some(PropertyValue::Number(_)) => PropertyType::Number,
        Some(PropertyValue::Bool(_)) => PropertyType::Checkbox,
        Some(PropertyValue::List(_)) => PropertyType::List,
        Some(PropertyValue::Text(s)) if is_date(s) => PropertyType::Date,
        Some(PropertyValue::Text(s)) if is_datetime(s) => PropertyType::DateTime,
        _ => PropertyType::Text,
    }
}

/// Resolves the `PropertyType` for `key` given optional type overrides and value.
pub fn type_of(
    key: &str,
    value: Option<&PropertyValue>,
    overrides: &BTreeMap<String, PropertyType>,
) -> PropertyType {
    let lower = key.to_ascii_lowercase();
    if let Some(&ty) = overrides.get(&lower) {
        return ty;
    }
    if let Some(reserved) = PropertyType::reserved_for(&lower) {
        return reserved;
    }
    infer_type(value)
}

/// Whether `value` fits `prop_type` without losing data or changing type.
pub fn value_fits(prop_type: PropertyType, value: &PropertyValue) -> bool {
    match value {
        PropertyValue::Empty => true,
        PropertyValue::List(_) => prop_type.is_list(),
        PropertyValue::Text(s) => match prop_type {
            PropertyType::Text
            | PropertyType::List
            | PropertyType::Tags
            | PropertyType::Aliases => true,
            PropertyType::Date => is_date(s),
            PropertyType::DateTime => is_datetime(s),
            PropertyType::Number | PropertyType::Checkbox => false,
        },
        PropertyValue::Number(_) => prop_type == PropertyType::Number,
        PropertyValue::Bool(_) => prop_type == PropertyType::Checkbox,
    }
}

/// Parses a document's YAML frontmatter into the surgical Properties model.
pub fn parse_model(text: &str, overrides: &BTreeMap<String, PropertyType>) -> ModelResult {
    let lines = line_spans(text);
    let Some(open) = lines.first().copied() else {
        return ModelResult::None;
    };
    if open.text.trim_end_matches([' ', '\t']) != "---" {
        return ModelResult::None;
    }
    let Some(close_idx) = lines[1..]
        .iter()
        .position(|l| matches!(l.text.trim_end_matches([' ', '\t']), "---" | "..."))
        .map(|i| i + 1)
    else {
        return ModelResult::Invalid("Frontmatter is not closed".into());
    };
    let close = lines[close_idx];
    let eol = if open.end < open.next {
        &text[open.end..open.next]
    } else {
        "\n"
    };

    struct RawEntry<'a> {
        key: String,
        key_raw: &'a str,
        inline: &'a str,
        lines: Vec<LineSpan<'a>>,
        indented: bool,
        gap_in: bool,
    }

    let mut raw_entries: Vec<RawEntry<'_>> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut gap: Vec<LineSpan<'_>> = Vec::new();

    for (idx, &line) in lines.iter().enumerate().take(close_idx).skip(1) {
        let trimmed = line.text.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            gap.push(line);
            continue;
        }
        let leading_spaces = line.text.bytes().take_while(|&b| b == b' ').count();
        if line.text.as_bytes().get(leading_spaces) == Some(&b'\t') {
            return ModelResult::Invalid(format!("Tab indentation on line {}", idx + 1));
        }
        let top = leading_spaces == 0;
        let is_col0_list_item = top
            && raw_entries.last().is_some_and(|cur| {
                cur.inline.is_empty() && !cur.indented && parse_list_item_line(line.text).is_some()
            });
        if top && !is_col0_list_item {
            let Some((key, key_raw, inline)) = parse_key_line(line.text) else {
                return ModelResult::Invalid(format!("Not a key on line {}", idx + 1));
            };
            if !seen.insert(key.clone()) {
                return ModelResult::Invalid(format!("Duplicate key {key}"));
            }
            gap.clear();
            raw_entries.push(RawEntry {
                key,
                key_raw,
                inline,
                lines: vec![line],
                indented: false,
                gap_in: false,
            });
            continue;
        }
        let Some(cur) = raw_entries.last_mut() else {
            return ModelResult::Invalid(format!(
                "Indented line before first key on line {}",
                idx + 1
            ));
        };
        if !gap.is_empty() {
            cur.gap_in = true;
            cur.lines.append(&mut gap);
        }
        if !top {
            cur.indented = true;
        }
        cur.lines.push(line);
    }

    let mut lower_counts: HashMap<String, usize> = HashMap::new();
    for entry in &raw_entries {
        *lower_counts
            .entry(entry.key.to_ascii_lowercase())
            .or_insert(0) += 1;
    }

    let mut entries = Vec::with_capacity(raw_entries.len());
    for raw_entry in raw_entries {
        let from = raw_entry.lines[0].start;
        let to = raw_entry.lines.last().unwrap().next;
        let raw_text = text[from..to]
            .trim_end_matches('\n')
            .trim_end_matches('\r')
            .to_owned();

        let (mut parsed_value, mut editable, mut reason, mut item_indent) =
            (None, false, None, None);

        if raw_entry.gap_in {
            reason = Some("Contains comments or blank lines inside value".into());
        } else if raw_entry.lines.len() == 1 {
            let v = raw_entry.inline;
            let parsed = if v.starts_with('[') {
                parse_flow_list(v)
            } else {
                parse_scalar(v)
            };
            if let Some(val) = parsed {
                parsed_value = Some(val);
                editable = true;
            } else {
                reason = Some("Value cannot be rewritten faithfully".into());
            }
        } else if !raw_entry.inline.is_empty() {
            reason = Some("Multi-line value".into());
        } else {
            let mut ind: Option<&str> = None;
            let mut items = Vec::new();
            let mut ok = true;
            let mut fail_why = "";
            for cont in &raw_entry.lines[1..] {
                let Some((spaces, item_raw)) = parse_list_item_line(cont.text) else {
                    ok = false;
                    fail_why = "Nested value";
                    break;
                };
                match ind {
                    None => ind = Some(spaces),
                    Some(prev) if prev != spaces => {
                        ok = false;
                        fail_why = "Nested list";
                        break;
                    }
                    _ => {}
                }
                match parse_scalar(item_raw) {
                    Some(PropertyValue::Text(s)) => items.push(s),
                    _ => {
                        ok = false;
                        fail_why = "List item cannot be rewritten faithfully";
                        break;
                    }
                }
            }
            if ok {
                parsed_value = Some(PropertyValue::List(items));
                editable = true;
                item_indent = ind.map(ToOwned::to_owned);
            } else {
                reason = Some(fail_why.into());
            }
        }

        if lower_counts
            .get(&raw_entry.key.to_ascii_lowercase())
            .copied()
            .unwrap_or(0)
            > 1
        {
            editable = false;
            reason = Some("Two keys differ only in case".into());
        }

        let prop_type = type_of(&raw_entry.key, parsed_value.as_ref(), overrides);
        if editable
            && let Some(ref val) = parsed_value
            && !value_fits(prop_type, val)
        {
            editable = false;
            reason = Some(format!(
                "Type mismatch: value does not fit {}",
                prop_type.as_str()
            ));
        }

        // Normalize single string under a list-typed key (e.g. `tags: foo` -> `["foo"]`).
        if editable
            && prop_type.is_list()
            && let Some(PropertyValue::Text(s)) = parsed_value
        {
            parsed_value = Some(PropertyValue::List(vec![s]));
        }

        entries.push(PropertyEntry {
            key: raw_entry.key,
            key_raw: raw_entry.key_raw.to_owned(),
            from,
            to,
            item_indent,
            prop_type,
            value: if editable { parsed_value } else { None },
            editable,
            readonly_reason: if editable { None } else { reason },
            raw: raw_text,
        });
    }

    ModelResult::Valid(FrontMatterBlock {
        from: 0,
        to: close.next,
        eol: eol.to_owned(),
        open_end: open.next,
        close_start: close.start,
        entries,
    })
}

/// Formats a property key for YAML, quoting only when necessary.
pub fn emit_key(name: &str) -> String {
    let trimmed = name.trim();
    let plain_ok = !trimmed.is_empty()
        && trimmed == name
        && !name.contains(['\r', '\n', '\t', ':', '#'])
        && is_plain_key_start(name.as_bytes()[0]);
    if plain_ok {
        name.to_owned()
    } else {
        format_json_string(name)
    }
}

/// Formats a string scalar so `parse_scalar` reads it back as the exact same string.
pub fn emit_str(s: &str) -> String {
    let plain_ok = s == s.trim()
        && !s.contains(['\r', '\n'])
        && matches!(parse_scalar(s), Some(PropertyValue::Text(ref back)) if back == s);
    if plain_ok {
        s.to_owned()
    } else {
        format_json_string(s)
    }
}

fn format_number(n: f64) -> Option<String> {
    if !n.is_finite() {
        return None;
    }
    if n == 0.0 {
        return Some("0".into());
    }
    if n.fract() == 0.0 && n.abs() < 1e15 {
        return Some(format!("{}", n as i64));
    }
    let s = format!("{n}");
    if is_plain_decimal(&s) { Some(s) } else { None }
}

fn emit_entry(
    key_raw: &str,
    prop_type: PropertyType,
    value: &PropertyValue,
    eol: &str,
    item_indent: Option<&str>,
) -> String {
    if prop_type.is_list() {
        let items: Vec<&str> = match value {
            PropertyValue::List(xs) => xs
                .iter()
                .map(String::as_str)
                .filter(|x| !x.is_empty())
                .collect(),
            PropertyValue::Text(s) if !s.is_empty() => vec![s.as_str()],
            _ => Vec::new(),
        };
        if items.is_empty() {
            return format!("{key_raw}:{eol}");
        }
        let ind = item_indent.unwrap_or("  ");
        let mut out = format!("{key_raw}:{eol}");
        for item in items {
            out.push_str(ind);
            out.push_str("- ");
            out.push_str(&emit_str(item));
            out.push_str(eol);
        }
        return out;
    }
    let val_str = match (prop_type, value) {
        (_, PropertyValue::Empty) => None,
        (PropertyType::Number, PropertyValue::Number(n)) => format_number(*n),
        (PropertyType::Checkbox, PropertyValue::Bool(b)) => {
            Some(if *b { "true" } else { "false" }.to_owned())
        }
        (_, PropertyValue::Text(s)) if !s.is_empty() => Some(emit_str(s)),
        _ => None,
    };
    match val_str {
        Some(s) => format!("{key_raw}: {s}{eol}"),
        None => format!("{key_raw}:{eol}"),
    }
}

/// Coerces raw user text input into a typed [`PropertyValue`] (`None` = invalid).
pub fn coerce(prop_type: PropertyType, raw: &str) -> Option<PropertyValue> {
    if prop_type.is_list() {
        let t = raw.trim();
        return if t.is_empty() {
            Some(PropertyValue::Empty)
        } else {
            Some(PropertyValue::List(vec![t.to_owned()]))
        };
    }
    if raw.is_empty() {
        return Some(PropertyValue::Empty);
    }
    match prop_type {
        PropertyType::Number => {
            let t = raw.trim();
            if t.is_empty() {
                return Some(PropertyValue::Empty);
            }
            if is_plain_decimal(t) {
                t.parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite())
                    .map(PropertyValue::Number)
            } else {
                None
            }
        }
        PropertyType::Checkbox => match raw.trim() {
            "true" | "True" | "TRUE" => Some(PropertyValue::Bool(true)),
            "false" | "False" | "FALSE" => Some(PropertyValue::Bool(false)),
            _ => None,
        },
        PropertyType::Date => {
            let t = raw.trim();
            if t.is_empty() {
                Some(PropertyValue::Empty)
            } else if is_date(t) {
                Some(PropertyValue::Text(t.to_owned()))
            } else {
                None
            }
        }
        PropertyType::DateTime => {
            let t = raw.trim();
            if t.is_empty() {
                Some(PropertyValue::Empty)
            } else if is_datetime(t) {
                Some(PropertyValue::Text(t.to_owned()))
            } else {
                None
            }
        }
        PropertyType::Text => Some(PropertyValue::Text(raw.to_owned())),
        PropertyType::List | PropertyType::Tags | PropertyType::Aliases => unreachable!(),
    }
}

/// Converts an existing property value to `target_type` when the conversion is
/// exact.
pub fn retype_value(value: &PropertyValue, target: PropertyType) -> Option<PropertyValue> {
    if target.is_list() {
        return match value {
            PropertyValue::Empty => Some(PropertyValue::Empty),
            PropertyValue::List(xs) => Some(PropertyValue::List(xs.clone())),
            PropertyValue::Text(s) => Some(PropertyValue::List(vec![s.clone()])),
            PropertyValue::Number(n) => Some(PropertyValue::List(vec![format_number(*n)?])),
            PropertyValue::Bool(b) => Some(PropertyValue::List(vec![
                if *b { "true" } else { "false" }.to_owned(),
            ])),
        };
    }
    match value {
        PropertyValue::Empty => Some(PropertyValue::Empty),
        PropertyValue::List(xs) => match xs.as_slice() {
            [] => Some(PropertyValue::Empty),
            [only] => coerce(target, only),
            _ => None,
        },
        PropertyValue::Text(s) => coerce(target, s),
        PropertyValue::Number(n) => coerce(target, &format_number(*n)?),
        PropertyValue::Bool(b) => coerce(target, if *b { "true" } else { "false" }),
    }
}

/// Surgical edit replacing ONLY the value of `key`.
pub fn set_value(
    text: &str,
    key: &str,
    prop_type: PropertyType,
    value: &PropertyValue,
    overrides: &BTreeMap<String, PropertyType>,
) -> Option<TextEdit> {
    let ModelResult::Valid(block) = parse_model(text, overrides) else {
        return None;
    };
    let entry = block.entries.iter().find(|e| e.key == key)?;
    if !entry.editable || !value_fits(prop_type, value) {
        return None;
    }
    let eol = if text[entry.from..entry.to].ends_with("\r\n") {
        "\r\n"
    } else if text[entry.from..entry.to].ends_with('\n') {
        "\n"
    } else {
        block.eol.as_str()
    };
    let insert = emit_entry(
        &entry.key_raw,
        prop_type,
        value,
        eol,
        entry.item_indent.as_deref(),
    );
    if insert == text[entry.from..entry.to] {
        return Some(TextEdit {
            from: entry.from,
            to: entry.from,
            insert: String::new(),
        });
    }
    Some(TextEdit {
        from: entry.from,
        to: entry.to,
        insert,
    })
}

/// Surgical edit renaming ONLY the key token of `old_key` (works on read-only
/// entries too).
pub fn rename(text: &str, old_key: &str, new_name: &str) -> Option<TextEdit> {
    let new_name = new_name.trim();
    if new_name.is_empty() {
        return None;
    }
    let ModelResult::Valid(block) = parse_model(text, &BTreeMap::new()) else {
        return None;
    };
    let entry = block.entries.iter().find(|e| e.key == old_key)?;
    if new_name == old_key {
        return Some(TextEdit {
            from: entry.from,
            to: entry.from,
            insert: String::new(),
        });
    }
    if block
        .entries
        .iter()
        .any(|other| other.from != entry.from && other.key.eq_ignore_ascii_case(new_name))
    {
        return None;
    }
    Some(TextEdit {
        from: entry.from,
        to: entry.from + entry.key_raw.len(),
        insert: emit_key(new_name),
    })
}

/// Surgical edit removing `key`; removes the entire frontmatter block when it
/// was the only entry and no comments remain.
pub fn remove(text: &str, key: &str) -> Option<TextEdit> {
    let ModelResult::Valid(block) = parse_model(text, &BTreeMap::new()) else {
        return None;
    };
    let entry = block.entries.iter().find(|e| e.key == key)?;
    if block.entries.len() == 1 {
        let before = &text[block.open_end..entry.from];
        let after = &text[entry.to..block.close_start];
        if before.trim().is_empty() && after.trim().is_empty() {
            return Some(TextEdit {
                from: 0,
                to: block.to,
                insert: String::new(),
            });
        }
    }
    Some(TextEdit {
        from: entry.from,
        to: entry.to,
        insert: String::new(),
    })
}

/// Surgical edit appending a new property at the end of frontmatter (or
/// creating a new frontmatter block at offset 0 when none exists).
pub fn add(
    text: &str,
    key: &str,
    prop_type: PropertyType,
    value: &PropertyValue,
) -> Option<TextEdit> {
    let name = key.trim();
    if name.is_empty() {
        return None;
    }
    match parse_model(text, &BTreeMap::new()) {
        ModelResult::Invalid(_) => None,
        ModelResult::None => {
            let first_eol_slice = text.find('\n').map(|i| &text[..=i]).unwrap_or(text);
            let eol = if first_eol_slice.contains("\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            let entry = emit_entry(&emit_key(name), prop_type, value, eol, None);
            Some(TextEdit {
                from: 0,
                to: 0,
                insert: format!("---{eol}{entry}---{eol}"),
            })
        }
        ModelResult::Valid(block) => {
            if block
                .entries
                .iter()
                .any(|e| e.key.eq_ignore_ascii_case(name))
            {
                return None;
            }
            let entry = emit_entry(&emit_key(name), prop_type, value, &block.eol, None);
            Some(TextEdit {
                from: block.close_start,
                to: block.close_start,
                insert: entry,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Property, Value, end, mask, parse};

    fn property(key: &str, value: Value) -> Property {
        Property {
            key: key.into(),
            value,
        }
    }

    #[test]
    fn reads_the_values_front_matter_holds() {
        let front = "title: \"Q3 plan\"\ntags: [work, 'idea']\naliases:\n  - Plan\n  - Q3 # the quarter\ndraft: true\nsummary: >\n  Two\n  lines\nempty:\nnotes: a # comment\n# a comment\nnot a property\n";
        assert_eq!(
            parse(front),
            vec![
                property("title", Value::Text("Q3 plan".into())),
                property("tags", Value::List(vec!["work".into(), "idea".into()])),
                property("aliases", Value::List(vec!["Plan".into(), "Q3".into()])),
                property("draft", Value::Flag(true)),
                property("summary", Value::Text("Two lines".into())),
                property("empty", Value::Empty),
                property("notes", Value::Text("a".into())),
                property("", Value::Text("not a property".into())),
            ]
        );
        // A URL's colon is part of its value; a key needs a space after it.
        assert_eq!(
            parse("source: https://example.com/a#b\n"),
            vec![property(
                "source",
                Value::Text("https://example.com/a#b".into())
            )]
        );
    }

    #[test]
    fn masks_front_matter_byte_for_byte() {
        let text = "---\nタイトル: 計画\n---\n# Heading\n";
        let masked = mask(text);
        assert_eq!(masked.len(), text.len());
        assert_eq!(end(text), Some(text.find("# Heading").unwrap()));
        assert!(masked.ends_with("# Heading\n"));
        assert!(masked[..end(text).unwrap()].trim().is_empty());
        assert_eq!(mask("# No front matter"), "# No front matter");
    }

    #[test]
    fn surgical_properties_model_preserves_formatting_and_types() {
        use std::collections::BTreeMap;

        use super::{
            ModelResult, PropertyType, PropertyValue, add, apply_edit, coerce, is_date,
            is_datetime, parse_model, remove, rename, retype_value, set_value,
        };

        // Calendar validation including leap years.
        assert!(is_date("2024-02-29"));
        assert!(!is_date("2023-02-29"));
        assert!(!is_date("2024-13-01"));
        assert!(is_datetime("2024-02-29T23:59"));
        assert!(is_datetime("2024-02-29T23:59:59"));
        assert!(!is_datetime("2024-02-29T25:00"));

        // Byte-exact preservation of comments, blank gaps, and untouched entries.
        let doc = "---\n# keep this comment\ntitle: \"Hello\"\n\ntags:\n  - rust\n  - notes\ndone: false\ncount: 42\ndue: 2026-04-15\nnested:\n  a: 1\n---\n# Body\n";
        let overrides = BTreeMap::new();
        let ModelResult::Valid(block) = parse_model(doc, &overrides) else {
            panic!("expected valid frontmatter");
        };
        assert_eq!(block.entries.len(), 6);
        assert_eq!(block.entries[0].prop_type, PropertyType::Text);
        assert_eq!(block.entries[1].prop_type, PropertyType::Tags);
        assert_eq!(block.entries[2].prop_type, PropertyType::Checkbox);
        assert_eq!(block.entries[3].prop_type, PropertyType::Number);
        assert_eq!(block.entries[4].prop_type, PropertyType::Date);
        assert!(!block.entries[5].editable); // nested map stays read-only

        // Surgical checkbox toggle touches ONLY `done: false\n`.
        let edit = set_value(
            doc,
            "done",
            PropertyType::Checkbox,
            &PropertyValue::Bool(true),
            &overrides,
        )
        .unwrap();
        let updated = apply_edit(doc, &edit);
        assert!(updated.contains("# keep this comment\ntitle: \"Hello\"\n\ntags:\n  - rust\n  - notes\ndone: true\ncount: 42\n"));
        assert!(updated.contains("nested:\n  a: 1\n---\n# Body\n"));

        // Read-only entry refuses set_value, but still allows rename and remove.
        assert!(
            set_value(
                doc,
                "nested",
                PropertyType::Text,
                &PropertyValue::Text("x".into()),
                &overrides
            )
            .is_none()
        );
        let renamed = apply_edit(doc, &rename(doc, "nested", "meta").unwrap());
        assert!(renamed.contains("meta:\n  a: 1\n"));

        // String quoting round-trips values that look like bool/number/colon.
        let edit_true_str = set_value(
            doc,
            "title",
            PropertyType::Text,
            &PropertyValue::Text("true".into()),
            &overrides,
        )
        .unwrap();
        let with_quoted = apply_edit(doc, &edit_true_str);
        assert!(with_quoted.contains("title: \"true\"\n"));

        // Adding a property to a note without frontmatter creates a clean block.
        let plain = "# Hello\n";
        let added = apply_edit(
            plain,
            &add(plain, "tags", PropertyType::Tags, &PropertyValue::Empty).unwrap(),
        );
        assert_eq!(added, "---\ntags:\n---\n# Hello\n");

        // Removing the only property removes the empty frontmatter block.
        let removed = apply_edit(&added, &remove(&added, "tags").unwrap());
        assert_eq!(removed, plain);

        // Invalid YAML (unclosed or tab-indented) returns Invalid and refuses all edits.
        assert!(matches!(
            parse_model("---\ntitle: hi\n", &overrides),
            ModelResult::Invalid(_)
        ));
        assert!(matches!(
            parse_model("---\n\tbad: 1\n---\n", &overrides),
            ModelResult::Invalid(_)
        ));
        assert!(
            add(
                "---\nunclosed: 1\n",
                "x",
                PropertyType::Text,
                &PropertyValue::Empty
            )
            .is_none()
        );

        // Coerce & retype.
        assert_eq!(
            coerce(PropertyType::Number, "3.5"),
            Some(PropertyValue::Number(3.5))
        );
        assert_eq!(coerce(PropertyType::Number, "abc"), None);
        assert_eq!(
            retype_value(&PropertyValue::Text("42".into()), PropertyType::Number),
            Some(PropertyValue::Number(42.0))
        );
    }
}
