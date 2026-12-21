use std::collections::BTreeMap;

use super::parser::{
    format_json_string, is_date, is_datetime, is_plain_decimal, is_plain_key_start, parse_model,
    parse_scalar, value_fits,
};
use super::{ModelResult, PropertyType, PropertyValue, TextEdit};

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
