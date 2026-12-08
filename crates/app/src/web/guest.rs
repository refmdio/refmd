//! The web client opened from a share link: what the link shares, read-only
//! or editable by the link's level, with the guest's display name. The guest
//! has no account; its keys and copy live in a store of their own.

use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, StyledExt as _,
    WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_web_api::{Call, Document, Guest, KIND_FOLDER, Reply, ShareLevel, Status, WorkerMessage};

use super::bridge::Bridge;
use super::guest_comments::GuestComments;
use crate::i18n::{tr, tr_with};
use crate::shared::ItemId;
use crate::shared::backend::Backend as _;
use crate::shared::comments::Mark;
use crate::shared::comments_view::{CommentsEvent, CommentsView};
use crate::shared::editor::{DocumentEditor, EditorEvent};
use crate::shared::presence::{HEARTBEAT_SECONDS, Peers};
use crate::shared::text::display_title;
use crate::shared::workbench::{Hooks as _, segment, segmented};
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
    /// A document, read-only: drawn as its preview, or its Markdown text,
    /// where the caret places a new comment.
    Reader {
        resource: String,
        title: SharedString,
        text: Entity<TextareaState>,
        preview: Option<AnyView>,
        source: bool,
    },
}

/// What a narrow window shows, in turns (WCAG 1.4.10).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    Documents,
    Document,
    Comments,
}

pub struct GuestView {
    bridge: Rc<Bridge>,
    backend: Rc<Backend>,
    guest: Guest,
    documents: Vec<Document>,
    open: Open,
    status: Status,
    name: Entity<InputState>,
    /// The comments of the open document, and where they come from.
    comments: Option<(Entity<CommentsView>, Rc<GuestComments>)>,
    /// The ranges the open document's threads comment on.
    marks: Vec<Mark>,
    /// What a narrow window shows.
    pane: Pane,
    /// Others' carets in the document being edited, the caret this guest
    /// last sent, and a sending due shortly (requirement F-EDIT-5).
    peers: Peers,
    sent: Option<(usize, usize)>,
    sending: Option<Task<()>>,
    _heartbeat: Task<()>,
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
                .placeholder(tr("guest.your_name"))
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
            marks: Vec::new(),
            pane: Pane::Document,
            peers: Peers::default(),
            sent: None,
            sending: None,
            _heartbeat: cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(HEARTBEAT_SECONDS))
                        .await;
                    if this.update(cx, |this, cx| this.heartbeat(cx)).is_err() {
                        break;
                    }
                }
            }),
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
                if reread && let Some((comments, _)) = &self.comments {
                    comments.update(cx, |comments, cx| comments.refresh(cx));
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
            WorkerMessage::Presence { .. } => {
                if let Some(update) = web_backend::presence(&message) {
                    self.presence_arrived(update, cx);
                }
            }
            WorkerMessage::Rejected { reason } => {
                window.push_notification(tr_with("guest.rejected", &[("reason", &reason)]), cx)
            }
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
                    if let Some((comments, source)) = &this.comments {
                        source.can_comment.set(guest.can_comment);
                        comments.update(cx, |_, cx| cx.notify());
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
        self.close_presence(cx);
        let source = Rc::new(GuestComments {
            bridge: self.bridge.clone(),
            resource: document.id.clone(),
            can_comment: std::cell::Cell::new(self.guest.can_comment),
        });
        let view = match &self.comments {
            Some((view, _)) => view.clone(),
            None => {
                let view = cx.new(|cx| CommentsView::new(window, cx));
                let subscription = cx.subscribe_in(&view, window, |this, _, event, window, cx| {
                    this.comments_event(event, window, cx)
                });
                self._subscriptions.push(subscription);
                view
            }
        };
        self.marks.clear();
        let key = SharedString::from(document.id.clone());
        let shown = source.clone();
        view.update(cx, |view, cx| {
            view.show(key, shown, SharedString::default(), cx)
        });
        self.comments = Some((view, source));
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
            let subscription =
                cx.subscribe_in(&editor, window, |this, editor, event, window, cx| {
                    match event {
                        EditorEvent::Failed(message) => {
                            window.push_notification(message.clone(), cx)
                        }
                        // The comments quote the text as saved.
                        EditorEvent::Saved { .. } => {
                            let text = editor.read(cx).body().read(cx).value();
                            if let Some((comments, _)) = &this.comments {
                                comments.update(cx, |comments, cx| {
                                    comments.set_text(text, cx);
                                    comments.refresh_later(cx);
                                });
                            }
                        }
                        EditorEvent::NvimAction(_) | EditorEvent::NvimStateChanged => {}
                    }
                });
            self._subscriptions.push(subscription);
            // The guest's caret goes to the others editing, as it moves; the
            // comments quote the text as it is.
            let body = editor.read(cx).body().clone();
            let moved = cx.observe(&body, |this, body, cx| {
                this.selection_moved(cx);
                let text = body.read(cx).value();
                if let Some((comments, _)) = &this.comments {
                    comments.update(cx, |comments, cx| comments.set_text(text, cx));
                }
            });
            self._subscriptions.push(moved);
            self.backend.open_presence(workspace, resource);
            self.open = Open::Editor {
                resource: document.id.clone(),
                editor,
            };
        } else {
            let text = cx.new(|cx| TextareaState::new(window, cx).soft_wrap(true));
            let preview = ItemId::decode(&self.guest.workspace).and_then(|workspace| {
                Backend::markdown_view(
                    &self.backend,
                    SharedString::default(),
                    workspace,
                    window,
                    cx,
                )
            });
            self.open = Open::Reader {
                resource: document.id.clone(),
                title: display_title(&document.title).into(),
                text,
                preview,
                source: false,
            };
            self.read(document.id.clone(), window, cx);
        }
        self.pane = Pane::Document;
        cx.notify();
    }

    /// Reads a document's text into the reader.
    fn read(&mut self, resource: String, window: &mut Window, cx: &mut Context<Self>) {
        let request = self.bridge.call(Call::DocumentText {
            workspace: self.guest.workspace.clone(),
            resource: resource.clone(),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Reply::Text { text, .. }) = request.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                if let Open::Reader {
                    resource: open,
                    text: state,
                    preview,
                    ..
                } = &this.open
                    && *open == resource
                {
                    if let Some(preview) = preview {
                        Backend::update_markdown_view(preview, text.clone().into(), cx);
                    }
                    state.update(cx, |state, cx| state.set_value(text.clone(), window, cx));
                    if let Some((comments, _)) = &this.comments {
                        comments.update(cx, |comments, cx| comments.set_text(text.into(), cx));
                    }
                    this.apply_marks(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Shows the reader's Markdown text, where the caret places a new
    /// comment, or its preview.
    fn show_source(&mut self, show: bool, cx: &mut Context<Self>) {
        if let Open::Reader { source, .. } = &mut self.open {
            *source = show;
            cx.notify();
        }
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
                    window.push_notification(tr_with("guest.named", &[("name", &name)]), cx);
                    cx.notify();
                }
                Err(error) => window.push_notification(error, cx),
            })
            .ok();
        })
        .detach();
    }

    fn level_text(&self) -> SharedString {
        if self.guest.revoked {
            return tr("guest.revoked");
        }
        match self.guest.level {
            ShareLevel::View => tr("guest.can_view"),
            ShareLevel::Comment => tr("guest.can_comment"),
            ShareLevel::Edit => tr("guest.can_edit"),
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
                .max_w_full()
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
                    crate::shared::workbench::list_row(
                        ("guest-document", index),
                        Some(IconName::FileText),
                        display_title(&document.title),
                        None,
                        cx,
                    )
                    .selected(open.as_ref() == Some(&document.id))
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
            Open::Reader {
                title,
                text,
                preview,
                source,
                ..
            } => {
                let showing_source = *source || preview.is_none();
                v_flex()
                    .size_full()
                    .min_h_0()
                    .gap_2()
                    .px_6()
                    .pt_4()
                    .pb_2()
                    .child(
                        h_flex()
                            .gap_3()
                            .flex_wrap()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Label::new(title.clone()).text_xl().font_semibold()),
                            )
                            .when(preview.is_some(), |this| {
                                this.child(
                                    segmented("guest-view-mode", tr("tabs.modes"), cx)
                                        .child(
                                            segment(
                                                "guest-preview",
                                                tr("tabs.mode_preview"),
                                                !showing_source,
                                                cx,
                                            )
                                            .on_click(
                                                cx.listener(|this, _, _, cx| {
                                                    this.show_source(false, cx)
                                                }),
                                            ),
                                        )
                                        .child(
                                            segment(
                                                "guest-source",
                                                tr("tabs.mode_source"),
                                                showing_source,
                                                cx,
                                            )
                                            .on_click(
                                                cx.listener(|this, _, _, cx| {
                                                    this.show_source(true, cx)
                                                }),
                                            ),
                                        ),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .pt_2()
                            .map(|this| match preview {
                                Some(preview) if !showing_source => this.child(preview.clone()),
                                _ => this.child(
                                    Textarea::new(text)
                                        .accessibility_id("document-body")
                                        .readonly(true)
                                        .h_full()
                                        .appearance(false)
                                        .aria_label(tr("guest.document_text")),
                                ),
                            }),
                    )
                    .into_any_element()
            }
            Open::Nothing => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(Label::new(tr("guest.opening")).text_color(cx.theme().muted_foreground))
                .into_any_element(),
        }
    }

    fn render_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let others = match self.guest.names.as_slice() {
            [] => None,
            names => Some(tr_with("guest.also_here", &[("names", &names.join(", "))])),
        };
        h_flex()
            .px_4()
            .py_2()
            .gap_3()
            .flex_wrap()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_2()
                    .child(Icon::new(IconName::Globe).small())
                    .child(Label::new(tr("guest.shared_with_you")).font_semibold())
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
            // The name and its button wrap together.
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div().w(px(200.)).child(
                            Input::new(&self.name)
                                .id("guest-name")
                                .small()
                                .aria_label(tr("guest.your_name")),
                        ),
                    )
                    .child(
                        Button::new("save-guest-name")
                            .small()
                            .label(tr("guest.save_name"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save_name(window, cx)),
                            ),
                    ),
            )
    }

    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let text = match &self.status {
            Status::Connecting => tr("status.connecting"),
            Status::Online => tr("status.synced"),
            Status::Offline { .. } => tr("web.offline"),
            Status::SignedOut => tr("guest.unavailable"),
        };
        h_flex()
            .px_3()
            .py_1()
            .items_center()
            .border_t_1()
            .border_color(cx.theme().border)
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(
                div()
                    .id("sync-status")
                    .role(Role::Status)
                    .aria_label(text.clone())
                    .test_support()
                    .child(text),
            )
            .child(div().flex_1())
            .child(super::language_choice())
    }
}

impl GuestView {
    /// The workspace and document being edited, if one is.
    fn edited(&self, cx: &App) -> Option<(ItemId, ItemId)> {
        let Open::Editor { editor, .. } = &self.open else {
            return None;
        };
        let editor = editor.read(cx);
        Some((editor.workspace(), editor.resource()))
    }

    /// Leaves the presence of the document being edited.
    fn close_presence(&mut self, cx: &App) {
        if let Some((workspace, resource)) = self.edited(cx) {
            self.backend.close_presence(workspace, resource);
            self.peers.forget((workspace, resource));
        }
        self.sent = None;
    }

    fn presence_arrived(
        &mut self,
        update: crate::shared::model::PresenceUpdate,
        cx: &mut Context<Self>,
    ) {
        let document = (update.workspace, update.resource);
        if self.edited(cx) != Some(document) {
            return;
        }
        let device = update.device.clone();
        let joined = self.peers.update(update);
        self.show_carets(cx);
        if let Some(label_id) = joined {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(crate::shared::presence::BADGE_DURATION)
                    .await;
                this.update(cx, |this, cx| {
                    if this.peers.hide_label(document, &device, label_id) {
                        this.show_carets(cx);
                    }
                })
                .ok();
            })
            .detach();
        }
    }

    /// Draws others' carets and selections in the editor.
    fn show_carets(&mut self, cx: &mut Context<Self>) {
        let (Open::Editor { editor, .. }, Some(document)) = (&self.open, self.edited(cx)) else {
            return;
        };
        let carets = self.peers.of(document);
        editor.update(cx, |editor, cx| editor.set_presence_carets(carets, cx));
    }

    /// Sends the guest's caret shortly after it moves, at most once in that
    /// while.
    fn selection_moved(&mut self, cx: &mut Context<Self>) {
        if self.sending.is_some() {
            return;
        }
        self.send_presence(cx);
        self.sending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(50))
                .await;
            this.update(cx, |this, cx| {
                this.sending = None;
                this.send_presence(cx);
            })
            .ok();
        }));
    }

    fn send_presence(&mut self, cx: &mut Context<Self>) {
        let (Open::Editor { editor, .. }, Some((workspace, resource))) =
            (&self.open, self.edited(cx))
        else {
            return;
        };
        let selection = editor.read(cx).selection(cx);
        if self.sent == Some(selection) {
            return;
        }
        self.sent = Some(selection);
        self.backend
            .send_presence(workspace, resource, selection.0, selection.1);
    }

    /// Drops carets no longer repeated, and repeats this guest's.
    fn heartbeat(&mut self, cx: &mut Context<Self>) {
        if self.peers.tick() {
            self.show_carets(cx);
        }
        self.sent = None;
        self.send_presence(cx);
    }

    fn comments_event(
        &mut self,
        event: &CommentsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            CommentsEvent::Reveal(range) => self.reveal(range.clone(), window, cx),
            CommentsEvent::Marks(marks) => {
                self.marks = marks.clone();
                self.apply_marks(cx);
            }
            CommentsEvent::Compose => {
                let range = self.selection(cx);
                if let Some((comments, _)) = &self.comments {
                    comments.update(cx, |comments, cx| comments.compose(range, window, cx));
                }
            }
        }
    }

    /// The preview of the open document, if it shows.
    fn shown_preview(&self) -> Option<Entity<crate::shared::preview::Preview>> {
        match &self.open {
            Open::Reader {
                preview: Some(preview),
                source: false,
                ..
            } => preview.clone().downcast().ok(),
            _ => None,
        }
    }

    /// The characters selected in the open document, if any.
    fn selection(&self, cx: &App) -> Option<std::ops::Range<usize>> {
        if let Some(preview) = self.shown_preview() {
            return preview.read(cx).selection(cx);
        }
        match &self.open {
            Open::Editor { editor, .. } => editor.read(cx).selected_chars(cx),
            Open::Reader { text, .. } => {
                let text = text.read(cx);
                let range =
                    crate::shared::comments::char_range(&text.value(), &text.selected_range());
                (!range.is_empty()).then_some(range)
            }
            Open::Nothing => None,
        }
    }

    /// Shows and selects characters of the open document.
    fn reveal(
        &mut self,
        range: std::ops::Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(preview) = self.shown_preview() {
            preview.update(cx, |preview, cx| preview.reveal(range, cx));
            return;
        }
        match &self.open {
            Open::Editor { editor, .. } => {
                editor.update(cx, |editor, cx| editor.reveal(range, window, cx))
            }
            Open::Reader { text, .. } => text.update(cx, |text, cx| {
                let value = text.value();
                let bytes = crate::shared::comments::byte_range(&value, &range);
                let (line, column) = crate::shared::text::line_and_column(&value, bytes.start);
                text.set_cursor_position(
                    gpui_kit::component::input::Position::new(line, column),
                    window,
                    cx,
                );
                text.set_selected_range(bytes, cx);
            }),
            Open::Nothing => {}
        }
    }

    /// Marks the commented ranges in the open document.
    fn apply_marks(&mut self, cx: &mut Context<Self>) {
        let marks = self.marks.clone();
        match &self.open {
            Open::Editor { editor, .. } => {
                editor.update(cx, |editor, cx| editor.set_comment_marks(&marks, cx))
            }
            Open::Reader { text, preview, .. } => {
                if let Some(preview) = preview
                    .clone()
                    .and_then(|view| view.downcast::<crate::shared::preview::Preview>().ok())
                {
                    let marks = marks.clone();
                    preview.update(cx, |preview, cx| preview.set_marks(marks, cx));
                }
                let warning = cx.theme().warning;
                text.update(cx, |text, cx| {
                    let value = text.value();
                    let decorations = marks
                        .iter()
                        .map(|mark| {
                            gpui_kit::component::input::TextDecoration::new(
                                crate::shared::comments::byte_range(&value, &mark.range),
                                gpui_kit::HighlightStyle {
                                    background_color: Some(warning.opacity(if mark.active {
                                        0.4
                                    } else {
                                        0.18
                                    })),
                                    ..Default::default()
                                },
                            )
                        })
                        .collect();
                    text.set_decorations(decorations, cx);
                });
            }
            Open::Nothing => {}
        }
    }
}

impl Render for GuestView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                // The caret of the text, also while the preview shows, as in
                // the workbench.
                let text = text.read(cx);
                Some(
                    text.value()[..text.cursor().min(text.value().len())]
                        .chars()
                        .count() as u64,
                )
            }
            Open::Nothing => None,
        };
        // The thread whose text holds the caret is the one the guest is on.
        if let (Some((comments, _)), Some(caret)) = (&self.comments, caret) {
            comments.update(cx, |comments, cx| comments.caret(caret as usize, cx));
        }
        // In a window narrower than 40 rem, as at 320 CSS pixels or with
        // text at 200%, the documents, the document, and its comments take
        // turns (WCAG 1.4.10, 1.4.4).
        let narrow = window.bounds().size.width < window.rem_size() * 40.;
        let body = if narrow {
            let several = self.documents.len() > 1;
            let pane = match self.pane {
                Pane::Documents if !several => Pane::Document,
                Pane::Comments if self.comments.is_none() => Pane::Document,
                pane => pane,
            };
            let choice = |id: &'static str, label: SharedString, target: Pane| {
                segment(id, label, pane == target, cx).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.pane = target;
                        cx.notify();
                    },
                ))
            };
            v_flex()
                .flex_1()
                .min_h_0()
                .child(
                    h_flex().px_2().py_1().child(
                        segmented("guest-panes", tr("guest.shared_with_you"), cx)
                            .when(several, |this| {
                                this.child(choice(
                                    "guest-pane-documents",
                                    tr("workbench.documents"),
                                    Pane::Documents,
                                ))
                            })
                            .child(choice(
                                "guest-pane-document",
                                tr("guest.document"),
                                Pane::Document,
                            ))
                            .when(self.comments.is_some(), |this| {
                                this.child(choice(
                                    "guest-pane-comments",
                                    tr("comments.title"),
                                    Pane::Comments,
                                ))
                            }),
                    ),
                )
                .child(div().flex_1().min_h_0().map(|this| match pane {
                    Pane::Documents => this.children(self.render_sidebar(cx)),
                    Pane::Comments => {
                        this.children(self.comments.as_ref().map(|(view, _)| view.clone()))
                    }
                    Pane::Document => this.size_full().child(self.render_main(cx)),
                }))
                .into_any_element()
        } else {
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
                .when_some(
                    self.comments.as_ref().map(|(view, _)| view.clone()),
                    |this, comments| {
                        this.child(
                            div()
                                .w(rems(20.))
                                .flex_none()
                                .h_full()
                                .border_l_1()
                                .border_color(cx.theme().border)
                                .child(comments),
                        )
                    },
                )
                .into_any_element()
        };
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_bar(cx))
            .child(body)
            .child(self.render_status(cx))
    }
}
