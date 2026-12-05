//! The web client opened from a share link: what the link shares, read-only
//! or editable by the link's level, with the guest's display name. The guest
//! has no account; its keys and copy live in a store of their own.

use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_web_api::{Call, Document, Guest, KIND_FOLDER, Reply, ShareLevel, Status, WorkerMessage};

use super::bridge::Bridge;
use super::guest_comments::GuestComments;
use crate::shared::ItemId;
use crate::shared::editor::{DocumentEditor, EditorEvent};
use crate::shared::text::display_title;
use crate::web_backend::{self, WebBackend};

type Backend = WebBackend<Bridge>;

/// What the main area shows.
enum Open {
    Nothing,
    /// The editor of a document, at the edit level.
    Editor {
        resource: String,
        editor: Entity<DocumentEditor<Backend>>,
    },
    /// A document's text, read-only.
    Reader {
        resource: String,
        title: SharedString,
        text: Entity<TextareaState>,
    },
}

pub struct GuestView {
    bridge: Rc<Bridge>,
    backend: Rc<Backend>,
    guest: Guest,
    documents: Vec<Document>,
    open: Open,
    status: Status,
    name: Entity<InputState>,
    /// The comments of the open document.
    comments: Option<Entity<GuestComments>>,
    _subscriptions: Vec<Subscription>,
}

impl GuestView {
    pub fn new(
        bridge: Rc<Bridge>,
        guest: Guest,
        status: Status,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let backend = Rc::new(WebBackend::new(
            bridge.clone(),
            super::bridge::origin(),
            web_backend::status(status.clone()),
        ));
        let name_value = guest.display_name.clone().unwrap_or_default();
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Your name")
                .default_value(name_value)
        });
        let subscriptions = vec![
            cx.subscribe_in(&name, window, |this, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.save_name(window, cx);
                }
            }),
        ];
        let mut view = Self {
            bridge,
            backend,
            guest,
            documents: Vec::new(),
            open: Open::Nothing,
            status,
            name,
            comments: None,
            _subscriptions: subscriptions,
        };
        view.refresh(window, cx);
        view
    }

    /// Handles a report of the engine worker.
    pub fn on_message(
        &mut self,
        message: WorkerMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match message {
            WorkerMessage::Status { status } => {
                self.status = status;
                cx.notify();
            }
            WorkerMessage::Changed { documents, .. } => {
                let open = self.open_resource();
                let reread = open
                    .as_ref()
                    .is_some_and(|open| documents.iter().any(|(_, resource)| resource == open));
                if reread && let Some(comments) = &self.comments {
                    comments.update(cx, |comments, cx| comments.refresh(window, cx));
                }
                if reread {
                    match &self.open {
                        Open::Editor { editor, .. } => {
                            editor.update(cx, |editor, cx| editor.refresh(window, cx));
                        }
                        Open::Reader { resource, .. } => {
                            let resource = resource.clone();
                            self.read(resource, window, cx);
                        }
                        Open::Nothing => {}
                    }
                }
                self.refresh(window, cx);
            }
            WorkerMessage::Rejected { reason } => window.push_notification(
                format!("The server didn't accept a change ({reason}). It was not saved."),
                cx,
            ),
            WorkerMessage::Warning { message } => window.push_notification(message, cx),
            _ => {}
        }
    }

    fn open_resource(&self) -> Option<String> {
        match &self.open {
            Open::Editor { resource, .. } => Some(resource.clone()),
            Open::Reader { resource, .. } => Some(resource.clone()),
            Open::Nothing => None,
        }
    }

    /// Reads the link's state and documents again, and opens the shared
    /// document when nothing is open.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let info = self.bridge.call(Call::GuestInfo);
        let documents = self.bridge.call(Call::Documents {
            workspace: self.guest.workspace.clone(),
        });
        cx.spawn_in(window, async move |this, cx| {
            let info = info.await;
            let documents = documents.await;
            this.update_in(cx, |this, window, cx| {
                if let Ok(Reply::Guest { guest }) = info {
                    if let Some(comments) = &this.comments {
                        let can_comment = guest.can_comment;
                        comments
                            .update(cx, |comments, cx| comments.set_can_comment(can_comment, cx));
                    }
                    this.guest = guest;
                }
                if let Ok(Reply::Documents { documents }) = documents {
                    this.documents = documents
                        .into_iter()
                        .filter(|document| document.kind != KIND_FOLDER)
                        .collect();
                }
                if matches!(this.open, Open::Nothing) {
                    let first = this
                        .documents
                        .iter()
                        .find(|document| Some(&document.id) == this.guest.resource.as_ref())
                        .or_else(|| this.documents.first())
                        .cloned();
                    if let Some(document) = first {
                        this.open_document(&document, window, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn editable(&self) -> bool {
        self.guest.level == ShareLevel::Edit && !self.guest.revoked
    }

    fn open_document(&mut self, document: &Document, window: &mut Window, cx: &mut Context<Self>) {
        let bridge = self.bridge.clone();
        let (resource, can_comment) = (document.id.clone(), self.guest.can_comment);
        self.comments =
            Some(cx.new(|cx| GuestComments::new(bridge, resource, can_comment, window, cx)));
        if self.editable() {
            let (Some(workspace), Some(resource)) = (
                ItemId::decode(&self.guest.workspace),
                ItemId::decode(&document.id),
            ) else {
                return;
            };
            let backend = self.backend.clone();
            let title = document.title.clone();
            let editor =
                cx.new(|cx| DocumentEditor::new(backend, workspace, resource, &title, window, cx));
            let subscription = cx.subscribe_in(&editor, window, |_, _, event, window, cx| {
                if let EditorEvent::Failed(message) = event {
                    window.push_notification(message.clone(), cx);
                }
            });
            self._subscriptions.push(subscription);
            self.open = Open::Editor {
                resource: document.id.clone(),
                editor,
            };
        } else {
            let text = cx.new(|cx| TextareaState::new(window, cx).soft_wrap(true));
            self.open = Open::Reader {
                resource: document.id.clone(),
                title: display_title(&document.title).into(),
                text,
            };
            self.read(document.id.clone(), window, cx);
        }
        cx.notify();
    }

    /// Reads a document's text into the reader.
    fn read(&mut self, resource: String, window: &mut Window, cx: &mut Context<Self>) {
        let request = self.bridge.call(Call::DocumentText {
            workspace: self.guest.workspace.clone(),
            resource: resource.clone(),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Reply::Text { text }) = request.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                if let Open::Reader {
                    resource: open,
                    text: state,
                    ..
                } = &this.open
                    && *open == resource
                {
                    state.update(cx, |state, cx| state.set_value(text, window, cx));
                }
            })
            .ok();
        })
        .detach();
    }

    fn save_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_owned();
        let request = self
            .bridge
            .call(Call::SetDisplayName { name: name.clone() });
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(_) => {
                    this.guest.display_name = Some(name.clone());
                    window.push_notification(format!("Others now see you as {name}."), cx);
                    cx.notify();
                }
                Err(error) => window.push_notification(error, cx),
            })
            .ok();
        })
        .detach();
    }

    fn level_text(&self) -> &'static str {
        if self.guest.revoked {
            return "This link was turned off";
        }
        match self.guest.level {
            ShareLevel::View => "You can view",
            ShareLevel::Comment => "You can view and comment",
            ShareLevel::Edit => "You can edit",
        }
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.documents.len() < 2 {
            return None;
        }
        let open = self.open_resource();
        let this = cx.entity().downgrade();
        Some(
            v_flex()
                .id("guest-documents")
                .w(px(240.))
                .h_full()
                .p_2()
                .gap_1()
                .border_r_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().sidebar)
                .overflow_y_scroll()
                .children(self.documents.iter().enumerate().map(|(index, document)| {
                    let this = this.clone();
                    let target = document.clone();
                    Button::new(("guest-document", index))
                        .ghost()
                        .w_full()
                        .justify_start()
                        .icon(IconName::FileText)
                        .label(display_title(&document.title))
                        .when(open.as_ref() == Some(&document.id), |button| {
                            button.primary()
                        })
                        .on_click(move |_, window, cx| {
                            this.update(cx, |this, cx| this.open_document(&target, window, cx))
                                .ok();
                        })
                }))
                .into_any_element(),
        )
    }

    fn render_main(&self, cx: &mut Context<Self>) -> AnyElement {
        match &self.open {
            Open::Editor { editor, .. } => editor.clone().into_any_element(),
            Open::Reader { title, text, .. } => v_flex()
                .size_full()
                .min_h_0()
                .gap_2()
                .px_6()
                .pt_4()
                .pb_2()
                .child(Label::new(title.clone()).text_xl().font_semibold())
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .pt_2()
                        .child(
                            Textarea::new(text)
                                .accessibility_id("document-body")
                                .readonly(true)
                                .h_full()
                                .appearance(false)
                                .aria_label("Document text"),
                        ),
                )
                .into_any_element(),
            Open::Nothing => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(
                    Label::new("Opening what was shared with you")
                        .text_color(cx.theme().muted_foreground),
                )
                .into_any_element(),
        }
    }

    fn render_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let others = match self.guest.names.as_slice() {
            [] => None,
            names => Some(format!("Also here: {}", names.join(", "))),
        };
        h_flex()
            .px_4()
            .py_2()
            .gap_3()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_2()
                    .child(Icon::new(IconName::Globe).small())
                    .child(Label::new("Shared with you").font_semibold())
                    .child(
                        div()
                            .id("guest-level")
                            .role(Role::Status)
                            .aria_label(self.level_text())
                            .test_support()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(self.level_text()),
                    ),
            )
            .child(div().flex_1())
            .when_some(others, |bar, others| {
                bar.child(
                    Label::new(others)
                        .text_sm()
                        .text_color(cx.theme().muted_foreground),
                )
            })
            .child(
                div().w(px(200.)).child(
                    Input::new(&self.name)
                        .id("guest-name")
                        .small()
                        .aria_label("Your name"),
                ),
            )
            .child(
                Button::new("save-guest-name")
                    .small()
                    .label("Save Name")
                    .on_click(cx.listener(|this, _, window, cx| this.save_name(window, cx))),
            )
    }

    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let text = match &self.status {
            Status::Connecting => "Connecting",
            Status::Online => "Synced",
            Status::Offline { .. } => {
                "Offline. Changes are saved in this browser and sent when the connection returns."
            }
            Status::SignedOut => "This link can't be opened now.",
        };
        h_flex()
            .px_3()
            .py_1()
            .border_t_1()
            .border_color(cx.theme().border)
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(
                div()
                    .id("sync-status")
                    .role(Role::Status)
                    .aria_label(text)
                    .test_support()
                    .child(text),
            )
    }
}

impl Render for GuestView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A new comment thread starts at the reader's caret.
        let caret = match &self.open {
            Open::Editor { editor, .. } => {
                let body = editor.read(cx).body().read(cx);
                Some(
                    body.value()[..body.cursor().min(body.value().len())]
                        .chars()
                        .count() as u64,
                )
            }
            Open::Reader { text, .. } => {
                let text = text.read(cx);
                Some(
                    text.value()[..text.cursor().min(text.value().len())]
                        .chars()
                        .count() as u64,
                )
            }
            Open::Nothing => None,
        };
        if let Some(comments) = &self.comments {
            comments.update(cx, |comments, _| comments.set_anchor(caret));
        }
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_bar(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .children(self.render_sidebar(cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.render_main(cx)),
                    )
                    .when_some(self.comments.clone(), |this, comments| this.child(comments)),
            )
            .child(self.render_status(cx))
    }
}
