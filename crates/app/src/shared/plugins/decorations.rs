//! Decorations plugins draw over the editor's text (docs/plugins.md,
//! section 6.5): ranges of the active document, each with a style from a
//! fixed set, which the client draws with its own colors. Decorations change
//! only how text is drawn, never the text, its layout, or what can be
//! selected.

use std::ops::Range;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::TextDecoration;
use gpui_kit::{App, FontWeight, HighlightStyle, UnderlineStyle, px};
use serde_json::{Value, json};

use super::{Host, decorators, enabled};

/// The most decorations one plugin gives for a text.
pub const MAX_DECORATIONS: usize = 10_000;

/// The styles a decoration may have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecorationStyle {
    Emphasis,
    Muted,
    Highlight,
    Info,
    Warning,
    Error,
}

impl DecorationStyle {
    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "emphasis" => Self::Emphasis,
            "muted" => Self::Muted,
            "highlight" => Self::Highlight,
            "info" => Self::Info,
            "warning" => Self::Warning,
            "error" => Self::Error,
            _ => return None,
        })
    }
}

/// A styled range of a document's text, in UTF-8 bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decoration {
    pub plugin: String,
    pub id: Option<String>,
    pub range: Range<usize>,
    pub style: DecorationStyle,
}

/// The decorations a plugin returned for `text`: those within the text, at
/// character boundaries, not empty, and of a known style; others are left
/// out.
#[cfg(test)]
pub fn read_decorations(result: &Value, text: &str) -> Vec<Decoration> {
    read_decorations_for("", result, text)
}

pub fn read_decorations_for(plugin: &str, result: &Value, text: &str) -> Vec<Decoration> {
    result["decorations"]
        .as_array()
        .into_iter()
        .flatten()
        .take(MAX_DECORATIONS)
        .filter_map(|decoration| {
            let start = usize::try_from(decoration["start"].as_u64()?).ok()?;
            let end = usize::try_from(decoration["end"].as_u64()?).ok()?;
            let style = DecorationStyle::parse(decoration["style"].as_str()?)?;
            let id = decoration["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
            (start < end
                && end <= text.len()
                && text.is_char_boundary(start)
                && text.is_char_boundary(end))
            .then_some(Decoration {
                plugin: plugin.to_owned(),
                id,
                range: start..end,
                style,
            })
        })
        .collect()
}

/// Asks every plugin that decorates the editor for the decorations of a
/// document's text. A plugin that fails adds none.
pub async fn decorate(
    host: Host,
    document: String,
    text: String,
    cx: &gpui_kit::AsyncApp,
) -> Vec<Decoration> {
    let all = enabled(host.as_ref());
    let plugins = decorators(&all);
    let mut decorations = Vec::new();
    for plugin in plugins {
        let reply = cx.update(|cx: &mut App| {
            host.request(
                &plugin,
                "editor.decorate",
                json!({ "document": document, "text": text }),
                vec![document.clone()],
                cx,
            )
        });
        if let Ok(result) = reply.await {
            decorations.extend(read_decorations_for(&plugin, &result, &text));
        }
    }
    decorations
}

/// The decorations within `range`, relative to its start, as for the block
/// that rendered editing edits.
pub fn within(decorations: &[Decoration], range: Range<usize>) -> Vec<Decoration> {
    decorations
        .iter()
        .filter_map(|decoration| {
            let start = decoration.range.start.max(range.start);
            let end = decoration.range.end.min(range.end);
            (start < end).then(|| Decoration {
                plugin: decoration.plugin.clone(),
                id: decoration.id.clone(),
                range: start - range.start..end - range.start,
                style: decoration.style,
            })
        })
        .collect()
}

/// How the editor draws decorations, in the theme's colors.
pub fn text_decorations(decorations: &[Decoration], cx: &App) -> Vec<TextDecoration> {
    let theme = cx.theme();
    let underline = |color, wavy| UnderlineStyle {
        thickness: px(1.),
        color: Some(color),
        wavy,
    };
    decorations
        .iter()
        .map(|decoration| {
            let style = match decoration.style {
                DecorationStyle::Emphasis => HighlightStyle {
                    font_weight: Some(FontWeight::SEMIBOLD),
                    ..Default::default()
                },
                DecorationStyle::Muted => HighlightStyle {
                    color: Some(theme.muted_foreground),
                    ..Default::default()
                },
                DecorationStyle::Highlight => HighlightStyle {
                    background_color: Some(theme.yellow_light.opacity(0.5)),
                    ..Default::default()
                },
                DecorationStyle::Info => HighlightStyle {
                    underline: Some(underline(theme.info, false)),
                    ..Default::default()
                },
                DecorationStyle::Warning => HighlightStyle {
                    underline: Some(underline(theme.warning, true)),
                    ..Default::default()
                },
                DecorationStyle::Error => HighlightStyle {
                    underline: Some(underline(theme.danger, true)),
                    ..Default::default()
                },
            };
            TextDecoration::new(decoration.range.clone(), style)
        })
        .collect()
}
