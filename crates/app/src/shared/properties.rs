//! Document properties (YAML front matter at the start of a note, between `---`
//! lines).
//!
//! - **Live Preview**: rendered as an interactive collapsible Properties card
//!   inside [`super::rendered::RenderedEditor`] (see `rendered/props.rs`), where
//!   clicking edits properties inline without dropping to raw YAML unless the
//!   frontmatter is invalid YAML.
//! - **Reading View**: rendered read-only via [`render`], with type icons,
//!   formatted values, checkboxes, and clickable `#tag` chips.
//! - **Source Mode**: always shown as raw YAML lines with subtle styling.

use std::collections::BTreeMap;

use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::Icon;
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::theme_parts::{PartName, Themed as _, content_chain, within};
use crate::i18n::tr;

pub use refmd_markdown::front_matter::{
    FrontMatterBlock, ModelResult, PropertyEntry, PropertyType, PropertyValue, TextEdit, add,
    apply_edit, coerce, end, mask, parse_model, remove, rename, retype_value, set_value, type_of,
    value_fits,
};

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

/// Lucide icon embedded in `AppIcons` representing a property's type.
pub fn property_type_icon(prop_type: PropertyType) -> IconName {
    match prop_type {
        PropertyType::Text => IconName::FileText,
        PropertyType::List => IconName::List,
        PropertyType::Number => IconName::Hash,
        PropertyType::Checkbox => IconName::ListTodo,
        PropertyType::Date => IconName::Calendar,
        PropertyType::DateTime => IconName::Clock,
        PropertyType::Tags => IconName::Tag,
        PropertyType::Aliases => IconName::ArrowRight,
    }
}

/// Localized display label for a property's type.
pub fn property_type_label(prop_type: PropertyType) -> SharedString {
    match prop_type {
        PropertyType::Text => tr("properties.type_text"),
        PropertyType::List => tr("properties.type_list"),
        PropertyType::Number => tr("properties.type_number"),
        PropertyType::Checkbox => tr("properties.type_checkbox"),
        PropertyType::Date => tr("properties.type_date"),
        PropertyType::DateTime => tr("properties.type_datetime"),
        PropertyType::Tags => tr("properties.type_tags"),
        PropertyType::Aliases => tr("properties.type_aliases"),
    }
}

/// Formats a numeric value without unnecessary trailing `.0`.
pub fn format_number(n: f64) -> String {
    if n == 0.0 {
        return "0".into();
    }
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

/// Renders read-only properties for Reading View (`Preview`), with type icons,
/// checkboxes, and clickable tags.
pub fn render(text: &str, empty: bool, cx: &App) -> Option<AnyElement> {
    if !is_enabled(cx) {
        return None;
    }
    let ModelResult::Valid(block) = parse_model(text, &BTreeMap::new()) else {
        return None;
    };
    if block.entries.is_empty() && !empty {
        return None;
    }
    let none = block.entries.is_empty();
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let primary = theme.primary;
    let primary_fg = theme.primary_foreground;
    let link = theme.link;
    let border = theme.border;
    let secondary = theme.secondary;
    let secondary_fg = theme.secondary_foreground;
    let radius = theme.radius;
    let mono = theme.mono_font_family.clone();

    let rows = block
        .entries
        .into_iter()
        .enumerate()
        .map(|(row_idx, entry)| {
            let is_tags = entry.prop_type == PropertyType::Tags;
            let value: AnyElement = if !entry.editable {
                div()
                    .min_w_0()
                    .font_family(mono.clone())
                    .text_xs()
                    .text_color(muted)
                    .child(entry.raw_value_preview().to_owned())
                    .into_any_element()
            } else {
                match entry.value {
                    Some(PropertyValue::List(items)) if !items.is_empty() => h_flex()
                        .flex_wrap()
                        .gap_1()
                        .children(items.into_iter().enumerate().map(|(item_idx, item)| {
                            if is_tags {
                                let clean = item.trim_start_matches('#').to_owned();
                                let tag_url = format!("#tag:{clean}");
                                div()
                                    .id(ElementId::NamedInteger(
                                        "readonly-prop-tag".into(),
                                        ((row_idx as u64) << 16) | (item_idx as u64),
                                    ))
                                    .px_2()
                                    .py(px(1.))
                                    .rounded(px(999.))
                                    .bg(primary.opacity(0.14))
                                    .text_xs()
                                    .text_color(link)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(primary.opacity(0.24)))
                                    .on_click(move |_, window, cx| {
                                        cx.stop_propagation();
                                        super::links::activate(&tag_url, window, cx);
                                    })
                                    .child(format!("#{clean}"))
                                    .into_any_element()
                            } else {
                                div()
                                    .px_2()
                                    .py(px(1.))
                                    .rounded(px(999.))
                                    .bg(secondary)
                                    .text_xs()
                                    .text_color(secondary_fg)
                                    .child(item)
                                    .into_any_element()
                            }
                        }))
                        .into_any_element(),
                    Some(PropertyValue::Bool(checked)) => div()
                        .size(rems(0.9375))
                        .rounded(px(3.5))
                        .border(px(1.5))
                        .border_color(if checked { primary } else { muted })
                        .bg(if checked {
                            primary
                        } else {
                            transparent_black()
                        })
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(primary_fg)
                        .when(checked, |this| {
                            this.child(Icon::new(IconName::Check).size(px(11.)))
                        })
                        .into_any_element(),
                    Some(PropertyValue::Number(n)) => {
                        div().min_w_0().child(format_number(n)).into_any_element()
                    }
                    Some(PropertyValue::Text(s)) if !s.is_empty() => {
                        div().min_w_0().child(s).into_any_element()
                    }
                    _ => div()
                        .text_color(muted.opacity(0.7))
                        .child(tr("properties.empty"))
                        .into_any_element(),
                }
            };

            h_flex()
                .w_full()
                .items_center()
                .gap_2()
                .py(px(2.))
                .text_sm()
                .child(
                    h_flex()
                        .w(rems(10.))
                        .flex_none()
                        .items_center()
                        .gap_1p5()
                        .text_color(muted)
                        .child(Icon::new(property_type_icon(entry.prop_type)).size(px(13.)))
                        .child(div().flex_1().min_w_0().truncate().child(entry.key)),
                )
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
            .border_color(border)
            .rounded(radius)
            .child(
                Label::new(tr("properties.title"))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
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
