//! The multi-line text inputs a document is edited in: the plain Markdown
//! editor, with line numbers, and the field of a block in rendered editing.
//! They share GPUI Kit's engine; this names the part of it the editing
//! helpers use, so that one helper serves both.

use std::ops::Range;

use gpui_kit::component::input::{EditorState, InputEvent, TextareaState};
use gpui_kit::{Context, EventEmitter, FocusHandle, SharedString, Window};

/// A multi-line text input.
pub trait TextInput: EventEmitter<InputEvent> + Sized + 'static {
    fn value(&self) -> SharedString;
    fn cursor(&self) -> usize;
    fn selected_range(&self) -> Range<usize>;
    fn is_composing(&self) -> bool;
    fn focus_handle_of(&self, cx: &gpui_kit::App) -> FocusHandle;
    fn set_selected_range(&mut self, range: Range<usize>, cx: &mut Context<Self>);
    fn replace(&mut self, text: SharedString, window: &mut Window, cx: &mut Context<Self>);
    fn focus(&self, window: &mut Window, cx: &mut Context<Self>);
}

macro_rules! text_input {
    ($state:ty) => {
        impl TextInput for $state {
            fn value(&self) -> SharedString {
                <$state>::value(self)
            }
            fn cursor(&self) -> usize {
                <$state>::cursor(self)
            }
            fn selected_range(&self) -> Range<usize> {
                <$state>::selected_range(self)
            }
            fn is_composing(&self) -> bool {
                <$state>::is_composing(self)
            }
            fn focus_handle_of(&self, cx: &gpui_kit::App) -> FocusHandle {
                gpui_kit::Focusable::focus_handle(self, cx)
            }
            fn set_selected_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
                <$state>::set_selected_range(self, range, cx)
            }
            fn replace(&mut self, text: SharedString, window: &mut Window, cx: &mut Context<Self>) {
                <$state>::replace(self, text, window, cx)
            }
            fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
                <$state>::focus(self, window, cx)
            }
        }
    };
}

text_input!(TextareaState);
text_input!(EditorState);
