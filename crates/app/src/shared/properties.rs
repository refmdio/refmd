//! A document's properties (F-EDIT-8): the YAML front matter at the start of
//! its text, between `---` lines, shown in the view and in rendered editing
//! as keys and values rather than as Markdown, which would draw it as a rule
//! and a heading. Plain Markdown shows and edits it as written; rendered
//! editing edits it as Markdown, like any block.
//!
//! The values read are those front matter mostly holds: text, lists, inline
//! (`[a, b]`) or one item a line (`- a`), `true` and `false`, and text in
//! several lines (`|`, `>`). Anything else is shown as written.

use std::borrow::Cow;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::theme_parts::{PartName, Themed as _, content_chain, within};
use crate::i18n::tr;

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
/// it; as the engine reads front matter when it imports and exports
/// Markdown, which the web client's page does not link.
fn split_front_matter(text: &str) -> (Option<&str>, &str) {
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
    match split_front_matter(text) {
        (Some(_), body) => Some(text.len() - body.len()),
        (None, _) => None,
    }
}

/// The text with its front matter blanked out, byte for byte, so that the
/// Markdown view draws nothing of it and offsets into the text stay the
/// same.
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
    split_front_matter(text).0.map(parse)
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

/// Whether a key holds tags, which are shown as tags.
fn is_tags(key: &str) -> bool {
    matches!(key.to_ascii_lowercase().as_str(), "tags" | "tag")
}

/// The properties of a document's text, as the view and rendered editing
/// show them, or nothing for a text without front matter.
/// With `empty`, front matter without properties shows that it has none,
/// as a block of rendered editing that can be clicked to edit.
pub fn render(text: &str, empty: bool, cx: &App) -> Option<AnyElement> {
    let properties = of(text)?;
    if properties.is_empty() && !empty {
        return None;
    }
    let none = properties.is_empty();
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let chip = |text: String, accent: bool| {
        div()
            .px_2()
            .rounded(theme.radius)
            .bg(theme.secondary)
            .text_xs()
            .text_color(if accent {
                theme.link
            } else {
                theme.secondary_foreground
            })
            .child(text)
    };
    let rows = properties.into_iter().map(|property| {
        let tags = is_tags(&property.key);
        let value: AnyElement = match property.value {
            Value::Text(text) if tags => {
                chip(format!("#{}", text.trim_start_matches('#')), true).into_any_element()
            }
            Value::Text(text) => div().min_w_0().child(text).into_any_element(),
            Value::List(items) => h_flex()
                .flex_wrap()
                .gap_1()
                .children(items.into_iter().map(|item| {
                    if tags {
                        chip(format!("#{}", item.trim_start_matches('#')), true)
                    } else {
                        chip(item, false)
                    }
                }))
                .into_any_element(),
            Value::Flag(on) => div()
                .child(tr(if on {
                    "properties.yes"
                } else {
                    "properties.no"
                }))
                .into_any_element(),
            Value::Empty => div().text_color(muted).child("—").into_any_element(),
        };
        h_flex()
            .w_full()
            .items_start()
            .gap_3()
            .text_sm()
            .when(!property.key.is_empty(), |row| {
                row.child(
                    div()
                        .w(rems(9.))
                        .flex_none()
                        .truncate()
                        .text_color(muted)
                        .child(property.key),
                )
            })
            .child(div().flex_1().min_w_0().child(value))
    });
    let part = within(&content_chain("preview"), PartName::new("properties"));
    Some(
        v_flex()
            .id("properties")
            .test_support()
            .role(Role::Group)
            .aria_label(tr("properties.title"))
            .w_full()
            .gap_1()
            .pb_3()
            .mb_4()
            .border_b_1()
            .border_color(theme.border)
            .child(
                Label::new(tr("properties.title"))
                    .text_xs()
                    .text_color(muted),
            )
            .children(rows)
            .when(none, |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(tr("properties.none")),
                )
            })
            .themed(&part, cx)
            .into_any_element(),
    )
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
}
