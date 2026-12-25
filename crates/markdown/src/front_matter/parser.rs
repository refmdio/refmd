use std::collections::{BTreeMap, HashMap, HashSet};

use super::{FrontMatterBlock, ModelResult, PropertyEntry, PropertyType, PropertyValue};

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

pub(super) fn format_json_string(s: &str) -> String {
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

pub(super) fn is_plain_decimal(s: &str) -> bool {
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
pub(super) fn parse_scalar(s: &str) -> Option<PropertyValue> {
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
        let item_raw = inner.get(i..j)?.trim();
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

pub(super) fn is_plain_key_start(b: u8) -> bool {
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
        let mut closed = false;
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
                closed = true;
                break;
            }
            if b == first {
                idx += 1;
                closed = true;
                break;
            }
            idx += 1;
        }
        if !closed {
            return None;
        }
        let key_raw = line.get(..idx)?;
        let key = if first == b'"' {
            parse_json_string(key_raw)?
        } else {
            parse_single_quoted_string(key_raw)?
        };
        if key.is_empty() {
            return None;
        }
        let rest = line.get(idx..)?.trim_start_matches([' ', '\t']);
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
