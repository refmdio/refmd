//! Budgeted CSS `var()` substitution.

use std::collections::HashMap;

/// How deeply `var()` substitutes.
const MAX_SUBSTITUTIONS: usize = 16;
/// The most `var()` one value may resolve, and one part's style in all, and
/// the longest a value may grow to: a stylesheet cannot make substitution
/// take unbounded time or memory.
const MAX_RESOLUTIONS_PER_VALUE: usize = 256;
const MAX_RESOLUTIONS_PER_PART: usize = 4096;
const MAX_SUBSTITUTED: usize = 4096;

/// What substitution may still do for one part.
pub(super) struct Budget {
    remaining: usize,
}

impl Budget {
    pub(super) fn new() -> Self {
        Self {
            remaining: MAX_RESOLUTIONS_PER_PART,
        }
    }
}

/// `text` with each `var(--name)` or `var(--name, fallback)` replaced by the
/// variable's value, or the fallback; `None` if a variable has neither, if
/// substitution goes too deep, as with a variable that refers to itself, or
/// if it exceeds its budget of resolutions or the longest value.
pub(super) fn substitute(
    text: &str,
    variables: &HashMap<String, String>,
    budget: &mut Budget,
) -> Option<String> {
    let mut local = MAX_RESOLUTIONS_PER_VALUE;
    expand(text, variables, budget, &mut local, 0)
}

fn expand(
    text: &str,
    variables: &HashMap<String, String>,
    budget: &mut Budget,
    local: &mut usize,
    depth: usize,
) -> Option<String> {
    if depth > MAX_SUBSTITUTIONS {
        return None;
    }
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = find_var(rest) {
        out.push_str(&rest[..start]);
        let open = start + "var(".len();
        // The matching parenthesis, outside strings.
        let mut level = 1usize;
        let mut quote = None;
        let mut end = None;
        for (offset, c) in rest[open..].char_indices() {
            match (quote, c) {
                (Some(q), c) if c == q => quote = None,
                (Some(_), _) => {}
                (None, '"' | '\'') => quote = Some(c),
                (None, '(') => level += 1,
                (None, ')') => {
                    level -= 1;
                    if level == 0 {
                        end = Some(open + offset);
                        break;
                    }
                }
                _ => {}
            }
        }
        let end = end?;
        let inside = &rest[open..end];
        let (name, fallback) = match top_level_comma(inside) {
            Some(comma) => (inside[..comma].trim(), Some(inside[comma + 1..].trim())),
            None => (inside.trim(), None),
        };
        if !name.starts_with("--") || *local == 0 || budget.remaining == 0 {
            return None;
        }
        *local -= 1;
        budget.remaining -= 1;
        let value = match variables.get(name) {
            Some(value) => expand(value, variables, budget, local, depth + 1)?,
            None => expand(fallback?, variables, budget, local, depth + 1)?,
        };
        out.push_str(&value);
        if out.len() > MAX_SUBSTITUTED {
            return None;
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    (out.len() <= MAX_SUBSTITUTED).then_some(out)
}

/// The position of the first `var(` outside strings, case-insensitively.
pub(super) fn find_var(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut quote = None;
    for (index, &byte) in bytes.iter().enumerate() {
        match (quote, byte) {
            (Some(q), b) if b == q => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(byte),
            (None, _) => {
                if bytes.len() >= index + 4
                    && bytes[index..index + 4].eq_ignore_ascii_case(b"var(")
                    && (index == 0 || !is_name_byte(bytes[index - 1]))
                {
                    return Some(index);
                }
            }
        }
    }
    None
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
}

/// The first comma of `text` outside parentheses and strings.
fn top_level_comma(text: &str) -> Option<usize> {
    let mut level = 0usize;
    let mut quote = None;
    for (index, c) in text.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(') => level += 1,
            (None, ')') => level = level.saturating_sub(1),
            (None, ',') if level == 0 => return Some(index),
            _ => {}
        }
    }
    None
}
