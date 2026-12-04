//! The Markdown source editor of one document, bound to the engine: local
//! edits are saved as changes after a short pause, and changes from others
//! are merged into the text without moving the caret.

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::input::{
    Input, InputEvent, InputState, Position, Textarea, TextareaState,
};
use gpui_kit::component::{ActiveTheme as _, StyledExt as _, v_flex};
use gpui_kit::*;
use refmd_engine::Id;
use refmd_engine::document::splice;

use super::backend::{Backend, describe, now};

/// How long typing pauses before the edits are saved and sent.
pub const SAVE_DELAY: Duration = Duration::from_millis(300);

/// Something the workbench shows outside the editor.
pub enum EditorEvent {
    /// The title or text was saved.
    Saved,
    /// Saving failed with this message.
    Failed(SharedString),
}

pub struct DocumentEditor {
    backend: Rc<Backend>,
    workspace: Id,
    resource: Id,
    title: Entity<InputState>,
    body: Entity<TextareaState>,
    /// The text and title last read from or written to the engine.
    synced_text: String,
    synced_title: String,
    save: Option<Task<()>>,
    /// A change from others arrived while text was being composed.
    remote_waiting: bool,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<EditorEvent> for DocumentEditor {}

impl DocumentEditor {
    pub fn new(
        backend: Rc<Backend>,
        workspace: Id,
        resource: Id,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text = backend
            .engine()
            .document_text(workspace, resource)
            .unwrap_or_default();
        let title_value = title.to_owned();
        let title = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Untitled")
                .default_value(title_value.clone())
        });
        let body_value = text.clone();
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .soft_wrap(true)
                .placeholder("Write in Markdown")
                .default_value(body_value)
        });
        let subscriptions = vec![
            cx.subscribe_in(&body, window, |this, _, event, window, cx| match event {
                InputEvent::Change => {
                    this.schedule_save(cx);
                    if this.remote_waiting && !this.body.read(cx).is_composing() {
                        this.refresh(window, cx);
                    }
                }
                InputEvent::Blur => this.save_now(cx),
                _ => {}
            }),
            cx.subscribe_in(&title, window, |this, _, event, window, cx| match event {
                InputEvent::Change => this.schedule_save(cx),
                InputEvent::PressEnter { .. } => {
                    this.save_now(cx);
                    this.body.update(cx, |body, cx| body.focus(window, cx));
                }
                InputEvent::Blur => this.save_now(cx),
                _ => {}
            }),
        ];
        Self {
            backend,
            workspace,
            resource,
            title,
            body,
            synced_text: text,
            synced_title: title_value,
            save: None,
            remote_waiting: false,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    pub fn workspace(&self) -> Id {
        self.workspace
    }

    pub fn resource(&self) -> Id {
        self.resource
    }

    pub fn title_input(&self) -> &Entity<InputState> {
        &self.title
    }

    pub fn body(&self) -> &Entity<TextareaState> {
        &self.body
    }

    /// Inserts text at the caret, as a change of the document.
    pub fn insert_at_cursor(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.body.read(cx).value().to_string();
        let cursor = self.body.read(cx).cursor().min(current.len());
        let mut cursor = cursor;
        while !current.is_char_boundary(cursor) {
            cursor -= 1;
        }
        let updated = format!("{}{text}{}", &current[..cursor], &current[cursor..]);
        let caret = position(&updated, cursor + text.len());
        self.body.update(cx, |body, cx| {
            body.set_value(updated.clone(), window, cx);
            body.set_cursor_position(caret, window, cx);
        });
        self.save_now(cx);
    }

    /// Moves focus to the title, for a document just created.
    pub fn focus_title(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.title.update(cx, |title, cx| title.focus(window, cx));
    }

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self.save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            this.update(cx, |this, cx| this.save_now(cx)).ok();
        }));
    }

    /// Saves the title and text now if they changed.
    pub fn save_now(&mut self, cx: &mut Context<Self>) {
        self.save = None;
        let text = self.body.read(cx).value().to_string();
        let title = self.title.read(cx).value().trim().to_owned();
        let mut saved = false;
        let result = {
            let mut engine = self.backend.engine();
            let mut result = Ok(());
            if text != self.synced_text {
                result = engine
                    .set_document_text(self.workspace, self.resource, &text, now())
                    .map(|_| ());
                if result.is_ok() {
                    self.synced_text = text;
                    saved = true;
                }
            }
            if result.is_ok() && title != self.synced_title {
                result = engine.rename_document(self.workspace, self.resource, &title, now());
                if result.is_ok() {
                    self.synced_title = title;
                    saved = true;
                }
            }
            result
        };
        match result {
            Ok(()) if saved => {
                self.backend.changed();
                cx.emit(EditorEvent::Saved);
            }
            Ok(()) => {}
            Err(error) => cx.emit(EditorEvent::Failed(describe(&error).into())),
        }
    }

    /// Merges the document's current state from the engine, after changes
    /// from others, keeping the caret where it was in the text around it.
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.body.read(cx).is_composing() {
            // Replacing the text would end the composition; wait for it.
            self.remote_waiting = true;
            return;
        }
        self.remote_waiting = false;
        if self.save.is_some() {
            self.save_now(cx);
        }
        let (text, title) = {
            let engine = self.backend.engine();
            let text = engine
                .document_text(self.workspace, self.resource)
                .unwrap_or_default();
            let title = engine
                .documents(self.workspace)
                .ok()
                .and_then(|documents| {
                    documents
                        .into_iter()
                        .find(|document| document.resource == self.resource)
                })
                .map(|document| document.title);
            (text, title)
        };
        let current = self.body.read(cx).value().to_string();
        if text != current {
            let focused = self.body.focus_handle(cx).is_focused(window);
            let cursor = map_offset(&current, &text, self.body.read(cx).cursor());
            let value = text.clone();
            self.body.update(cx, |body, cx| {
                body.set_value(value.clone(), window, cx);
                if focused {
                    body.set_cursor_position(position(&value, cursor), window, cx);
                }
            });
        }
        self.synced_text = text;
        if let Some(title) = title
            && title != self.synced_title
            && !self.title.focus_handle(cx).is_focused(window)
        {
            self.title
                .update(cx, |input, cx| input.set_value(title.clone(), window, cx));
            self.synced_title = title;
        }
        cx.notify();
    }
}

/// Where a byte offset in `old` lands in `new`, when `new` differs from
/// `old` by one replaced span.
pub fn map_offset(old: &str, new: &str, offset: usize) -> usize {
    let Some((start, removed, inserted)) = splice(old, new) else {
        return offset.min(new.len());
    };
    // Text inserted exactly at the caret stays after it.
    let mapped = if offset <= start {
        offset
    } else if offset >= start + removed {
        offset - removed + inserted.len()
    } else {
        start + inserted.len()
    };
    let mut mapped = mapped.min(new.len());
    while !new.is_char_boundary(mapped) {
        mapped -= 1;
    }
    mapped
}

/// The line and character of a byte offset.
fn position(text: &str, offset: usize) -> Position {
    let before = &text[..offset.min(text.len())];
    let line = before.matches('\n').count();
    let column = before.rsplit('\n').next().unwrap_or("").chars().count();
    Position::new(line as u32, column as u32)
}

impl Focusable for DocumentEditor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DocumentEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("document-editor")
            .track_focus(&self.focus)
            .size_full()
            .min_h_0()
            .gap_2()
            .px_6()
            .pt_4()
            .pb_2()
            .child(
                Input::new(&self.title)
                    .id("document-title")
                    .appearance(false)
                    .text_xl()
                    .font_semibold()
                    .aria_label("Title"),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .pt_2()
                    .child(
                        Textarea::new(&self.body)
                            .accessibility_id("document-body")
                            .h_full()
                            .appearance(false)
                            .aria_label("Document text"),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{Position, map_offset, position};

    #[test]
    fn keeps_the_caret_in_the_text_around_it() {
        // Text inserted before the caret moves it; text after does not.
        assert_eq!(map_offset("hello", "XXhello", 3), 5);
        assert_eq!(map_offset("hello", "helloXX", 3), 3);
        // A caret inside a replaced span goes to the end of the new text.
        assert_eq!(map_offset("abcdef", "aXf", 3), 2);
        assert_eq!(map_offset("日本", "日本語", 6), 6);
        assert_eq!(map_offset("abc", "abc", 9), 3);
        assert_eq!(position("ab\nc日d", 7), Position::new(1, 2));
    }
}
