use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::{Position, TextDecoration, TextDecorationCollection};
use gpui_kit::*;

use super::DocumentEditor;
use crate::shared::backend::Backend;

impl<B: Backend> DocumentEditor<B> {
    /// Stores others' raw carets and renders their selection/caret layers
    /// against the current document text.
    pub fn set_presence_carets(
        &mut self,
        carets: Vec<crate::shared::presence::Caret>,
        cx: &mut Context<Self>,
    ) {
        self.remote_carets = carets;
        self.refresh_presence_marks(cx);
    }

    pub(super) fn refresh_presence_marks(&mut self, cx: &mut Context<Self>) {
        let text = self.body.read(cx).value().to_string();
        let decorations = crate::shared::presence::decorations(&text, 0, &self.remote_carets, cx);
        let marks = crate::shared::presence::caret_marks(&text, 0, &self.remote_carets, cx);
        self.set_presence_marks(decorations, marks, cx);
    }

    /// Draws others' selections over the text, and their carets as bars.
    pub fn set_presence_marks(
        &mut self,
        marks: Vec<TextDecoration>,
        carets: Vec<crate::shared::presence::CaretMark>,
        cx: &mut Context<Self>,
    ) {
        let layer = self.presence_marks.take();
        self.presence_marks = Some(self.set_layer(layer, marks, cx));
        if self.carets != carets {
            self.carets = carets;
            cx.notify();
        }
    }

    /// Others' carets, as drawn over the text.
    #[cfg(test)]
    pub fn carets(&self) -> &[crate::shared::presence::CaretMark] {
        &self.carets
    }

    /// Draws plugins' decorations over the text.
    pub fn set_plugin_marks(&mut self, marks: Vec<TextDecoration>, cx: &mut Context<Self>) {
        let layer = self.plugin_marks.take();
        self.plugin_marks = Some(self.set_layer(layer, marks, cx));
    }

    /// The ranges of others' selections, and of plugins' decorations, as
    /// drawn now.
    #[cfg(test)]
    pub fn presence_ranges(&self, cx: &App) -> Vec<std::ops::Range<usize>> {
        self.presence_marks
            .as_ref()
            .map(|layer| layer.get_ranges(cx))
            .unwrap_or_default()
    }

    /// Marks the ranges threads comment on, in characters: a background
    /// and an underline in the `warning` token, stronger for the thread the
    /// reader is on.
    pub fn set_comment_marks(
        &mut self,
        marks: &[crate::shared::comments::Mark],
        cx: &mut Context<Self>,
    ) {
        let text = self.body.read(cx).value();
        let warning = cx.theme().warning;
        let decorations = marks
            .iter()
            .map(|mark| {
                TextDecoration::new(
                    crate::shared::comments::byte_range(&text, &mark.range),
                    gpui_kit::HighlightStyle {
                        background_color: Some(warning.opacity(if mark.active {
                            0.4
                        } else {
                            0.18
                        })),
                        underline: Some(gpui_kit::UnderlineStyle {
                            thickness: px(1.),
                            color: Some(warning),
                            wavy: false,
                        }),
                        ..Default::default()
                    },
                )
            })
            .collect();
        let layer = self.comment_marks.take();
        self.comment_marks = Some(self.set_layer(layer, decorations, cx));
    }

    /// The ranges of the comment marks, as drawn now, in bytes.
    #[cfg(test)]
    pub fn comment_ranges(&self, cx: &App) -> Vec<std::ops::Range<usize>> {
        self.comment_marks
            .as_ref()
            .map(|layer| layer.get_ranges(cx))
            .unwrap_or_default()
    }

    /// The characters selected in the text, if any.
    pub fn selected_chars(&self, cx: &App) -> Option<std::ops::Range<usize>> {
        let body = self.body.read(cx);
        let range = crate::shared::comments::char_range(&body.value(), &body.selected_range());
        (!range.is_empty()).then_some(range)
    }

    /// Places the caret where a plugin opened the document (docs/plugins.md,
    /// section 2.4), selecting what it asked, and scrolls it into view.
    pub fn reveal_position(
        &mut self,
        position: &crate::shared::plugins::Position,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.body.update(cx, |body, cx| {
            let text = body.value().to_string();
            let caret = position.offset_in(&text);
            let (line, column) = crate::shared::text::line_and_column(&text, caret);
            body.set_cursor_position(Position::new(line, column), window, cx);
            if let Some((start, end)) = position.select {
                let bound = |offset: usize| {
                    let mut offset = offset.min(text.len());
                    while !text.is_char_boundary(offset) {
                        offset -= 1;
                    }
                    offset
                };
                let (start, end) = (bound(start), bound(end));
                body.set_selected_range(start.min(end)..start.max(end), cx);
            }
        });
    }

    /// Selects the characters `range` of the text and scrolls them into
    /// view, without taking focus.
    pub fn reveal(
        &mut self,
        range: std::ops::Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.body.update(cx, |body, cx| {
            let text = body.value();
            let bytes = crate::shared::comments::byte_range(&text, &range);
            let (line, column) = crate::shared::text::line_and_column(&text, bytes.start);
            body.set_cursor_position(Position::new(line, column), window, cx);
            body.set_selected_range(bytes, cx);
        });
    }

    pub(super) fn set_layer(
        &mut self,
        layer: Option<TextDecorationCollection>,
        marks: Vec<TextDecoration>,
        cx: &mut Context<Self>,
    ) -> TextDecorationCollection {
        match layer {
            Some(layer) => {
                layer.set(marks, cx);
                layer
            }
            None => self
                .body
                .update(cx, |body, cx| body.create_decorations_collection(marks, cx)),
        }
    }
}
