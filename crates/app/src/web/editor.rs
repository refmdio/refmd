//! The Markdown source editor of one document in the web client. It reads
//! and writes the document through the engine worker: local edits are saved
//! after a short pause, and changes from others are merged into the text
//! without moving the caret.

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::input::{
    Input, InputEvent, InputState, Position, Textarea, TextareaState,
};
use gpui_kit::component::{ActiveTheme as _, StyledExt as _, v_flex};
use gpui_kit::*;
use refmd_engine::document::splice;
use refmd_engine::web::messages::{Call, Reply};

use super::bridge::Bridge;

/// How long typing pauses before the edits are saved and sent.
const SAVE_DELAY: Duration = Duration::from_millis(300);

/// Something the workbench shows outside the editor.
pub enum EditorEvent {
    /// The title or text was saved.
    Saved,
    /// Saving failed with this message.
    Failed(SharedString),
}

pub struct WebEditor {
    bridge: Rc<Bridge>,
    workspace: String,
    resource: String,
    title: Entity<InputState>,
    body: Entity<TextareaState>,
    /// The text and title last read from or written to the engine.
    synced_text: Option<String>,
    synced_title: String,
    save: Option<Task<()>>,
    saving: bool,
    /// Changes from others arrived while text was composed or saved.
    remote_waiting: bool,
    focus: FocusHandle,
    _load: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<EditorEvent> for WebEditor {}

impl WebEditor {
    pub fn new(
        bridge: Rc<Bridge>,
        workspace: String,
        resource: String,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title_value = title.to_owned();
        let title = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Untitled")
                .default_value(title_value.clone())
        });
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .soft_wrap(true)
                .placeholder("Write in Markdown")
        });
        let subscriptions = vec![
            cx.subscribe_in(&body, window, |this, _, event, window, cx| match event {
                InputEvent::Change => {
                    this.schedule_save(window, cx);
                    if this.remote_waiting && !this.body.read(cx).is_composing() {
                        this.refresh(window, cx);
                    }
                }
                InputEvent::Blur => this.save_now(window, cx),
                _ => {}
            }),
            cx.subscribe_in(&title, window, |this, _, event, window, cx| match event {
                InputEvent::Change => this.schedule_save(window, cx),
                InputEvent::PressEnter { .. } => {
                    this.save_now(window, cx);
                    this.body.update(cx, |body, cx| body.focus(window, cx));
                }
                InputEvent::Blur => this.save_now(window, cx),
                _ => {}
            }),
        ];
        let mut editor = Self {
            bridge,
            workspace,
            resource,
            title,
            body,
            synced_text: None,
            synced_title: title_value,
            save: None,
            saving: false,
            remote_waiting: false,
            focus: cx.focus_handle(),
            _load: None,
            _subscriptions: subscriptions,
        };
        editor.refresh(window, cx);
        editor
    }

    pub fn resource(&self) -> &str {
        &self.resource
    }

    pub fn body(&self) -> &Entity<TextareaState> {
        &self.body
    }

    /// Moves focus to the title, for a document just created.
    pub fn focus_title(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.title.update(cx, |title, cx| title.focus(window, cx));
    }

    fn schedule_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            this.update_in(cx, |this, window, cx| this.save_now(window, cx))
                .ok();
        }));
    }

    /// Saves the title and text if they changed since they were last synced.
    pub fn save_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save = None;
        // The text is not saved before it has been loaded.
        let Some(synced_text) = self.synced_text.clone() else {
            return;
        };
        let text = self.body.read(cx).value().to_string();
        let title = self.title.read(cx).value().trim().to_owned();
        let mut calls = Vec::new();
        if text != synced_text {
            calls.push(Call::SetText {
                workspace: self.workspace.clone(),
                resource: self.resource.clone(),
                text: text.clone(),
            });
        }
        if title != self.synced_title {
            calls.push(Call::Rename {
                workspace: self.workspace.clone(),
                resource: self.resource.clone(),
                title: title.clone(),
            });
        }
        if calls.is_empty() {
            return;
        }
        self.synced_text = Some(text);
        self.synced_title = title;
        self.saving = true;
        let requests: Vec<_> = calls
            .into_iter()
            .map(|call| self.bridge.call(call))
            .collect();
        cx.spawn_in(window, async move |this, cx| {
            let mut failure = None;
            for request in requests {
                if let Err(error) = request.await {
                    failure = Some(error);
                }
            }
            this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match failure {
                    None => cx.emit(EditorEvent::Saved),
                    Some(error) => cx.emit(EditorEvent::Failed(
                        format!("This change wasn't saved: {error}.").into(),
                    )),
                }
                if this.remote_waiting {
                    this.refresh(window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Reads the document from the engine and merges it into the editor,
    /// keeping the caret where it was in the text around it.
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.body.read(cx).is_composing() || self.saving {
            // Replacing the text would end a composition or undo a save in
            // flight; the refresh runs when they end.
            self.remote_waiting = true;
            return;
        }
        if self.save.is_some() {
            self.save_now(window, cx);
            self.remote_waiting = true;
            return;
        }
        self.remote_waiting = false;
        let text = self.bridge.call(Call::DocumentText {
            workspace: self.workspace.clone(),
            resource: self.resource.clone(),
        });
        let documents = self.bridge.call(Call::Documents {
            workspace: self.workspace.clone(),
        });
        self._load = Some(cx.spawn_in(window, async move |this, cx| {
            let text = match text.await {
                Ok(Reply::Text { text }) => text,
                _ => return,
            };
            let title = match documents.await {
                Ok(Reply::Documents { documents }) => Some(documents),
                _ => None,
            };
            this.update_in(cx, |this, window, cx| {
                let title = title.and_then(|documents| {
                    documents
                        .into_iter()
                        .find(|document| document.id == this.resource)
                        .map(|document| document.title)
                });
                this.merge(text, title, window, cx);
            })
            .ok();
        }));
    }

    fn merge(
        &mut self,
        text: String,
        title: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.saving || self.save.is_some() || self.body.read(cx).is_composing() {
            // Local edits happened while reading; read again after they are
            // saved.
            self.remote_waiting = true;
            return;
        }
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
        self.synced_text = Some(text);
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
fn map_offset(old: &str, new: &str, offset: usize) -> usize {
    let Some((start, removed, inserted)) = splice(old, new) else {
        return offset.min(new.len());
    };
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

impl Focusable for WebEditor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for WebEditor {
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
