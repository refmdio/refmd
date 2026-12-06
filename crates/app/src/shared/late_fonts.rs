//! Fonts added while the client runs: the subsets the web client loads when
//! text needs characters no loaded font has, and the fonts of a theme. GPUI
//! Kit's Markdown view keeps the lines it laid out from one frame to the
//! next while their text and style are unchanged, so text laid out before
//! the font with its characters was added would go on showing them missing.
//! Markdown views are made under an id that changes with every font added,
//! so that each is laid out again with the fonts there are.

use std::borrow::Cow;
use std::sync::Arc;

use gpui_kit::component::text::TextView;
use gpui_kit::{App, ElementId, Global, SharedString};

/// How many times fonts were added.
#[derive(Default)]
struct Added(u64);

impl Global for Added {}

/// Adds fonts to the text system, after which Markdown views lay their
/// text out again.
pub fn add(fonts: Vec<Cow<'static, [u8]>>, cx: &mut App) -> gpui_kit::Result<()> {
    cx.text_system().add_fonts(fonts)?;
    cx.default_global::<Added>().0 += 1;
    Ok(())
}

/// How many times fonts were added so far.
pub fn generation(cx: &App) -> u64 {
    cx.try_global::<Added>().map_or(0, |added| added.0)
}

/// The id a Markdown view of `id` has with the fonts added so far.
pub fn view_id(id: impl Into<ElementId>, cx: &App) -> ElementId {
    let id = id.into();
    match cx.try_global::<Added>().map_or(0, |added| added.0) {
        0 => id,
        added => ElementId::NamedChild(Arc::new(id), SharedString::from(format!("fonts-{added}"))),
    }
}

/// A Markdown view of `text`, laid out again when fonts are added.
pub fn markdown(id: impl Into<ElementId>, text: impl Into<SharedString>, cx: &App) -> TextView {
    TextView::markdown(view_id(id, cx), text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The id is the view's own until fonts are added, and another after
    /// each.
    #[gpui_kit::test]
    fn the_id_changes_with_each_font_added(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            let first = view_id("document-preview", cx);
            assert_eq!(first, ElementId::from("document-preview"));
            cx.default_global::<Added>().0 += 1;
            let second = view_id("document-preview", cx);
            assert_ne!(second, first);
            cx.default_global::<Added>().0 += 1;
            assert_ne!(view_id("document-preview", cx), second);
        });
    }
}
