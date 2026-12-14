//! A document's properties (F-EDIT-8): the YAML front matter at the start of
//! its text, between `---` lines, shown in the view and in rendered editing
//! as keys and values rather than as Markdown, which would draw it as a rule
//! and a heading. Plain Markdown shows and edits it as written; rendered
//! editing edits it as Markdown, like any block.
//!
//! The values read are those front matter mostly holds: text, lists, inline
//! (`[a, b]`) or one item a line (`- a`), `true` and `false`, and text in
//! several lines (`|`, `>`). Anything else is shown as written.

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::theme_parts::{PartName, Themed as _, content_chain, within};
use crate::i18n::tr;

pub use refmd_markdown::front_matter::{Value, end, mask, of};

/// Global toggle mirroring `FeatureId::Properties` (default enabled).
#[derive(Clone, Copy)]
struct PropertiesEnabled(bool);

impl Global for PropertiesEnabled {}

/// Updates whether structured frontmatter properties are rendered above
/// documents (used by `Preview` and `RenderedEditor`).
pub fn set_enabled(enabled: bool, cx: &mut App) {
    cx.set_global(PropertiesEnabled(enabled));
}

/// Resets the properties display toggle to its default (enabled) on sign-out.
pub fn reset_enabled(cx: &mut App) {
    cx.set_global(PropertiesEnabled(true));
}

/// Whether structured frontmatter properties are currently enabled.
pub fn is_enabled(cx: &App) -> bool {
    cx.try_global::<PropertiesEnabled>().is_none_or(|g| g.0)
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
    if !is_enabled(cx) {
        return None;
    }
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
