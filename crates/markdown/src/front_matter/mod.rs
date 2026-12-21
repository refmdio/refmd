//! YAML front matter at the start of a document's text, between `---` lines,
//! and the properties it holds: the values front matter mostly holds, which
//! are text, lists, inline (`[a, b]`) or one item a line (`- a`), `true` and
//! `false`, and text in several lines (`|`, `>`). Anything else is read as
//! written.

use std::borrow::Cow;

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

mod edit;
mod parser;

pub use edit::{add, coerce, emit_key, emit_str, remove, rename, retype_value, set_value};
pub use parser::{infer_type, is_date, is_datetime, parse_model, type_of, value_fits};

#[cfg(test)]
mod tests;
