//! The web client opened from a share link: what the link shares, rendered and
//! edited with the same `DocumentEditor`, `RenderedEditor`, `KeyboardTree`,
//! outline, comments, and shell chrome as the main workbench. The guest has no
//! account; its keys and copy live in a store of their own.

use std::collections::BTreeSet;
use std::rc::Rc;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex,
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
use crate::shared::rendered::RenderedEditor;
use crate::shared::shell::{HEADER, SIDEBAR, counts, outline};
use crate::shared::sidebar_tree::{KeyboardTree, TreeRow, TreeState};
use crate::shared::text::display_title;
use crate::shared::theme_parts::{PartName, Themed as _, chain, within};
use crate::shared::theme_style::States;
use crate::shared::workbench::{segment, segmented};
use crate::web_backend::{self, WebBackend};

type Backend = WebBackend<Bridge>;

/// How the open document is shown, matching the workbench's modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ViewMode {
    /// Live Preview (`RenderedEditor` editable).
    Rendered,
    /// Markdown source (`DocumentEditor`).
    Source,
    /// Read-only rendered preview (`RenderedEditor` read-only).
    Preview,
}

/// Which tab the right sidebar shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RightTab {
    Outline,
    Comments,
}

/// What a narrow window shows, in turns (WCAG 1.4.10).
#[derive(Clone, Copy, PartialEq, Eq)]
enum NarrowPane {
    Documents,
    Document,
    Right,
}

/// The currently open document, backed by the same `DocumentEditor` and
/// `RenderedEditor` pair used in the main workbench.
struct OpenDocument {
    resource: String,
    title: SharedString,
    editor: Entity<DocumentEditor<Backend>>,
    rendered: Entity<RenderedEditor<Backend>>,
    _subscriptions: Vec<Subscription>,
}

pub struct GuestView {
    bridge: Rc<Bridge>,
    backend: Rc<Backend>,
    guest: Guest,
    /// All items shared by the link, including folders for the sidebar tree.
    all_documents: Vec<Document>,
    /// Non-folder documents that can be opened.
    documents: Vec<Document>,
    open: Option<OpenDocument>,
    mode: ViewMode,
    status: Status,
    name: Entity<InputState>,
    tree_state: Entity<TreeState>,
    left_open: bool,
    right_open: bool,
    right_tab: RightTab,
    /// The comments of the open document, and where they come from.
    comments: Option<(Entity<CommentsView>, Rc<GuestComments>)>,
    /// The ranges the open document's threads comment on.
    marks: Vec<Mark>,
    /// What a narrow window shows.
    narrow_pane: NarrowPane,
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
        let tree_state = cx.new(|cx| TreeState::new(cx));
        let subscriptions = vec![
            cx.subscribe_in(&name, window, |this, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.save_name(window, cx);
                }
            }),
        ];
        let editable = guest.level == ShareLevel::Edit && !guest.revoked;
        let can_comment = guest.can_comment;
        let mut view = Self {
            bridge,
            backend,
            guest,
            all_documents: Vec::new(),
            documents: Vec::new(),
            open: None,
            mode: if editable {
                ViewMode::Rendered
            } else {
                ViewMode::Preview
            },
            status,
            name,
            tree_state,
            left_open: true,
            right_open: can_comment,
            right_tab: if can_comment {
                RightTab::Comments
            } else {
                RightTab::Outline
            },
            comments: None,
            marks: Vec::new(),
            narrow_pane: NarrowPane::Document,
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
                if reread && let Some(open) = &self.open {
                    open.editor
                        .update(cx, |editor, cx| editor.refresh(window, cx));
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
        self.open.as_ref().map(|open| open.resource.clone())
    }

    fn editable(&self) -> bool {
        self.guest.level == ShareLevel::Edit && !self.guest.revoked
    }

    fn has_sidebar(&self) -> bool {
        self.all_documents.len() > 1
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
                    this.sync_editability(cx);
                }
                if let Ok(Reply::Documents { documents }) = documents {
                    this.all_documents = documents.clone();
                    this.documents = documents
                        .into_iter()
                        .filter(|document| document.kind != KIND_FOLDER)
                        .collect();
                    // Keep open document title up to date if renamed.
                    if let Some(open) = &mut this.open
                        && let Some(doc) = this
                            .documents
                            .iter()
                            .find(|doc| doc.id == open.resource)
                    {
                        open.title = display_title(&doc.title).into();
                    }
                }
                if this.open.is_none() {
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

    /// Keeps the open editor and rendered view aligned with the link's current
    /// editability (e.g., if the link is revoked while open).
    fn sync_editability(&mut self, cx: &mut Context<Self>) {
        let editable = self.editable();
        if !editable && self.mode == ViewMode::Rendered {
            self.mode = ViewMode::Preview;
        }
        if let Some(open) = &self.open {
            open.editor
                .update(cx, |editor, cx| editor.set_editable(editable, cx));
            let read_only = !editable || self.mode == ViewMode::Preview;
            open.rendered
                .update(cx, |rendered, cx| rendered.set_read_only(read_only, cx));
        }
    }

    fn set_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        let mode = if !self.editable() && mode == ViewMode::Rendered {
            ViewMode::Preview
        } else {
            mode
        };
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        if let Some(open) = &self.open {
            let read_only = !self.editable() || mode == ViewMode::Preview;
            open.rendered
                .update(cx, |rendered, cx| rendered.set_read_only(read_only, cx));
        }
        cx.notify();
    }

    fn open_document(&mut self, document: &Document, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(workspace), Some(resource)) = (
            ItemId::decode(&self.guest.workspace),
            ItemId::decode(&document.id),
        ) else {
            return;
        };
        self.close_presence(cx);

        let source = Rc::new(GuestComments {
            bridge: self.bridge.clone(),
            resource: document.id.clone(),
            can_comment: std::cell::Cell::new(self.guest.can_comment),
        });
        let comments_view = match &self.comments {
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
        comments_view.update(cx, |view, cx| {
            view.show(key, shown, SharedString::default(), cx)
        });
        self.comments = Some((comments_view, source));

        let editable = self.editable();
        if !editable && self.mode == ViewMode::Rendered {
            self.mode = ViewMode::Preview;
        }
        let backend = self.backend.clone();
        let title = document.title.clone();
        let editor = cx.new(|cx| {
            let mut ed = DocumentEditor::new(backend, workspace, resource, &title, window, cx);
            ed.set_editable(editable, cx);
            ed
        });
        let backend_for_rendered = self.backend.clone();
        let rendered = cx.new(|cx| {
            let mut r = RenderedEditor::new(backend_for_rendered, editor.clone(), window, cx);
            r.set_read_only(!editable || self.mode == ViewMode::Preview, cx);
            r
        });

        let mut doc_subscriptions = Vec::new();
        doc_subscriptions.push(cx.subscribe_in(
            &editor,
            window,
            |this, editor, event, window, cx| match event {
                EditorEvent::Failed(message) => {
                    window.push_notification(message.clone(), cx)
                }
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
            },
        ));

        let body = editor.read(cx).body().clone();
        doc_subscriptions.push(cx.observe(&body, |this, body, cx| {
            if this.editable() {
                this.selection_moved(cx);
            }
            let text = body.read(cx).value();
            if let Some((comments, _)) = &this.comments {
                comments.update(cx, |comments, cx| comments.set_text(text, cx));
            }
            cx.notify();
        }));

        if editable {
            self.backend.open_presence(workspace, resource);
        }

        self.open = Some(OpenDocument {
            resource: document.id.clone(),
            title: display_title(&document.title).into(),
            editor,
            rendered,
            _subscriptions: doc_subscriptions,
        });
        self.narrow_pane = NarrowPane::Document;
        self.apply_marks(cx);
        cx.notify();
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

    /// Builds `TreeRow`s for `KeyboardTree`, preserving folder hierarchy even
    /// when a subfolder (whose parent is outside the shared set) is the root.
    fn build_tree_rows(&self) -> Vec<TreeRow> {
        let known: BTreeSet<ItemId> = self
            .all_documents
            .iter()
            .filter_map(|doc| ItemId::decode(&doc.id))
            .collect();
        let selected = self
            .open_resource()
            .and_then(|id| ItemId::decode(&id));

        let mut rows = Vec::new();
        self.collect_tree_rows(None, &known, selected, 0, &mut rows);
        rows
    }

    fn collect_tree_rows(
        &self,
        parent: Option<ItemId>,
        known: &BTreeSet<ItemId>,
        selected: Option<ItemId>,
        depth: usize,
        rows: &mut Vec<TreeRow>,
    ) {
        if depth > 32 {
            return;
        }
        let mut entries: Vec<(&Document, ItemId)> = self
            .all_documents
            .iter()
            .filter_map(|doc| {
                let id = ItemId::decode(&doc.id)?;
                let doc_parent = doc
                    .parent
                    .as_deref()
                    .and_then(ItemId::decode)
                    .filter(|pid| known.contains(pid));
                (doc_parent == parent).then_some((doc, id))
            })
            .collect();
        entries.sort_by(|(a, _), (b, _)| {
            let a_folder = a.kind == KIND_FOLDER;
            let b_folder = b.kind == KIND_FOLDER;
            (!a_folder).cmp(&!b_folder).then_with(|| {
                display_title(&a.title)
                    .to_lowercase()
                    .cmp(&display_title(&b.title).to_lowercase())
            })
        });
        for (doc, id) in entries {
            let folder = doc.kind == KIND_FOLDER;
            let active = !folder && selected == Some(id);
            let part = PartName::new("tree-item")
                .attribute("kind", if folder { "folder" } else { "document" })
                .state(States::SELECTED, active);
            rows.push(TreeRow {
                id,
                parent,
                title: display_title(&doc.title).into(),
                folder,
                selected: active,
                theme: Some(within(&chain(&["window", "sidebar", "tree"]), part)),
                detail: None,
                icon: None,
                color: None,
            });
            if folder {
                self.collect_tree_rows(Some(id), known, selected, depth + 1, rows);
            }
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_sidebar = self.has_sidebar();
        let editable = self.editable();
        let title = self
            .open
            .as_ref()
            .map(|open| open.title.clone())
            .unwrap_or_else(|| tr("guest.shared_with_you"));
        let others = match self.guest.names.as_slice() {
            [] => None,
            names => Some(tr_with("guest.also_here", &[("names", &names.join(", "))])),
        };
        let mode = self.mode;

        h_flex()
            .id("guest-header")
            .h(rems(HEADER))
            .w_full()
            .px_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .when(has_sidebar, |bar| {
                bar.child(
                    Button::new("guest-toggle-left")
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(Lucide::PanelLeft))
                        .tooltip(tr("shell.left_sidebar"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.left_open = !this.left_open;
                            cx.notify();
                        })),
                )
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .items_center()
                    .child(Icon::new(IconName::Globe).small().text_color(cx.theme().muted_foreground))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_semibold()
                            .child(title),
                    )
                    .child(
                        div()
                            .id("guest-level")
                            .role(Role::Status)
                            .aria_label(self.level_text())
                            .test_support()
                            .flex_none()
                            .px_2()
                            .py(px(2.))
                            .rounded(rems(0.375))
                            .bg(cx.theme().secondary)
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(self.level_text()),
                    ),
            )
            .when(self.open.is_some(), |bar| {
                bar.child(
                    segmented("guest-view-mode", tr("tabs.modes"), cx)
                        .when(editable, |seg| {
                            seg.child(
                                segment(
                                    "guest-rendered",
                                    tr("tabs.mode_rendered"),
                                    mode == ViewMode::Rendered,
                                    cx,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_mode(ViewMode::Rendered, cx);
                                })),
                            )
                        })
                        .child(
                            segment(
                                "guest-preview",
                                tr("tabs.mode_preview"),
                                mode == ViewMode::Preview,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_mode(ViewMode::Preview, cx);
                            })),
                        )
                        .child(
                            segment(
                                "guest-source",
                                tr("tabs.mode_source"),
                                mode == ViewMode::Source,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_mode(ViewMode::Source, cx);
                            })),
                        ),
                )
            })
            .when_some(others, |bar, others| {
                bar.child(
                    Label::new(others)
                        .text_xs()
                        .text_color(cx.theme().muted_foreground),
                )
            })
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div().w(px(140.)).child(
                            Input::new(&self.name)
                                .id("guest-name")
                                .xsmall()
                                .aria_label(tr("guest.your_name")),
                        ),
                    )
                    .child(
                        Button::new("save-guest-name")
                            .ghost()
                            .xsmall()
                            .label(tr("guest.save_name"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save_name(window, cx)),
                            ),
                    ),
            )
            .child(
                Button::new("guest-toggle-right")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(Lucide::PanelRight))
                    .tooltip(tr("shell.right_sidebar"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.right_open = !this.right_open;
                        cx.notify();
                    })),
            )
    }

    fn render_left_sidebar(&self, full: bool, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.build_tree_rows();
        let this = cx.entity().downgrade();
        let tree = KeyboardTree::new(
            "guest-documents",
            tr("workbench.documents"),
            &self.tree_state,
            rows,
            chain(&["window", "sidebar", "tree"]),
            move |id, window, cx| {
                this.update(cx, |this, cx| {
                    let target = this
                        .documents
                        .iter()
                        .find(|doc| ItemId::decode(&doc.id) == Some(id))
                        .cloned();
                    if let Some(doc) = target {
                        this.open_document(&doc, window, cx);
                    }
                })
                .ok();
            },
        );
        v_flex()
            .id("left-sidebar")
            .role(Role::Navigation)
            .aria_label(tr("shell.left_sidebar"))
            .when(full, |this| this.w_full())
            .when(!full, |this| this.w(rems(SIDEBAR)).flex_none())
            .h_full()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .themed(
                &within(
                    &chain(&["window"]),
                    PartName::new("sidebar").attribute("side", "left"),
                ),
                cx,
            )
            .child(
                h_flex()
                    .h(rems(HEADER))
                    .px_3()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().sidebar_border)
                    .child(
                        Label::new(tr("workbench.documents"))
                            .text_xs()
                            .font_semibold()
                            .text_color(cx.theme().muted_foreground),
                    ),
            )
            .child(div().flex_1().min_h_0().p_2().child(tree))
            .into_any_element()
    }

    fn render_right_sidebar(&self, full: bool, cx: &mut Context<Self>) -> AnyElement {
        let tab = self.right_tab;
        let header = h_flex()
            .id("right-views")
            .h(rems(HEADER))
            .px_2()
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().sidebar_border)
            .child(
                Button::new("view-outline")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(Lucide::ListTree))
                    .tooltip(tr("shell.outline"))
                    .when(tab == RightTab::Outline, |btn| btn.bg(cx.theme().sidebar_accent))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.right_tab = RightTab::Outline;
                        cx.notify();
                    })),
            )
            .when(self.comments.is_some(), |bar| {
                bar.child(
                    Button::new("view-comments")
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(Lucide::MessageSquare))
                        .tooltip(tr("comments.title"))
                        .when(tab == RightTab::Comments, |btn| {
                            btn.bg(cx.theme().sidebar_accent)
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.right_tab = RightTab::Comments;
                            cx.notify();
                        })),
                )
            });

        let body = match (tab, self.comments.as_ref().map(|(view, _)| view.clone())) {
            (RightTab::Comments, Some(comments)) => comments.into_any_element(),
            _ => self.render_outline(cx),
        };

        v_flex()
            .id("right-sidebar")
            .role(Role::Complementary)
            .aria_label(tr("shell.right_sidebar"))
            .when(full, |this| this.w_full())
            .when(!full, |this| this.w(rems(SIDEBAR)).flex_none())
            .h_full()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .border_l_1()
            .border_color(cx.theme().sidebar_border)
            .themed(
                &within(
                    &chain(&["window"]),
                    PartName::new("sidebar").attribute("side", "right"),
                ),
                cx,
            )
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_outline(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = &self.open else {
            return div()
                .p_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr("shell.no_headings"))
                .into_any_element();
        };
        let editor = open.editor.clone();
        let text = editor.read(cx).body().read(cx).value();
        let headings = outline(&text);
        if headings.is_empty() {
            return div()
                .p_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr("shell.no_headings"))
                .into_any_element();
        }
        let lowest = headings
            .iter()
            .map(|heading| heading.level)
            .min()
            .unwrap_or(1);
        v_flex()
            .id("outline")
            .role(Role::List)
            .aria_label(tr("shell.outline"))
            .size_full()
            .px_2()
            .py_2()
            .overflow_y_scroll()
            .children(headings.into_iter().enumerate().map(|(index, heading)| {
                let editor = editor.clone();
                let line = heading.line;
                div()
                    .id(("outline-heading", index))
                    .role(Role::ListItem)
                    .aria_label(SharedString::from(heading.text.clone()))
                    .test_support()
                    .h(rems(1.5625))
                    .flex()
                    .items_center()
                    .pl(rems(0.5 + 1.0625 * (heading.level - lowest) as f32))
                    .pr_2()
                    .rounded(rems(0.5))
                    .text_size(rems(0.8125))
                    .hover(|this| this.bg(cx.theme().sidebar_accent))
                    .child(div().truncate().child(heading.text))
                    .on_click(move |_, window, cx| {
                        editor.update(cx, |editor, cx| editor.go_to_line(line, window, cx));
                    })
            }))
            .into_any_element()
    }

    fn render_main(&self, cx: &mut Context<Self>) -> AnyElement {
        match &self.open {
            Some(open) => match self.mode {
                ViewMode::Source => open.editor.clone().into_any_element(),
                ViewMode::Rendered | ViewMode::Preview => open.rendered.clone().into_any_element(),
            },
            None => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(Label::new(tr("guest.opening")).text_color(cx.theme().muted_foreground))
                .into_any_element(),
        }
    }

    fn render_status(&self, cx: &mut Context<Self>) -> AnyElement {
        let (icon, text) = match &self.status {
            Status::Connecting => (IconName::LoaderCircle, tr("status.connecting")),
            Status::Online => (IconName::CircleCheck, tr("status.synced")),
            Status::Offline { .. } => (IconName::TriangleAlert, tr("web.offline")),
            Status::SignedOut => (IconName::CircleAlert, tr("guest.unavailable")),
        };
        let doc_counts = self.open.as_ref().map(|open| {
            let text = open.editor.read(cx).body().read(cx).value();
            counts(&text)
        });
        h_flex()
            .id("status-bar")
            .absolute()
            .bottom_0()
            .right_0()
            .gap_2()
            .pl_2()
            .pr_2()
            .py_1()
            .items_center()
            .rounded_tl(rems(0.5))
            .border_t_1()
            .border_l_1()
            .border_color(cx.theme().sidebar_border)
            .bg(cx.theme().sidebar)
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .themed(&chain(&["window", "status-bar"]), cx)
            .when_some(doc_counts, |this, (words, characters)| {
                this.child(div().id("document-counts").test_support().child(format!(
                    "{} {}",
                    crate::i18n::count("count.words", words),
                    crate::i18n::count("count.characters", characters)
                )))
            })
            .child(Icon::new(icon).xsmall())
            .child(
                div()
                    .id("sync-status")
                    .role(Role::Status)
                    .aria_label(text.clone())
                    .test_support()
                    .child(text),
            )
            .child(super::language_choice())
            .into_any_element()
    }
}

impl GuestView {
    /// The workspace and document being edited, if one is.
    fn edited(&self, cx: &App) -> Option<(ItemId, ItemId)> {
        if !self.editable() {
            return None;
        }
        let open = self.open.as_ref()?;
        let editor = open.editor.read(cx);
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

    /// Draws others' carets and selections in both the source and rendered editors.
    fn show_carets(&mut self, cx: &mut Context<Self>) {
        let (Some(open), Some(document)) = (&self.open, self.edited(cx)) else {
            return;
        };
        let carets = self.peers.of(document);
        open.editor
            .update(cx, |editor, cx| editor.set_presence_carets(carets.clone(), cx));
        open.rendered
            .update(cx, |rendered, cx| rendered.set_carets(carets, cx));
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
        let (Some(open), Some((workspace, resource))) = (&self.open, self.edited(cx)) else {
            return;
        };
        let selection = match self.mode {
            ViewMode::Source => open.editor.read(cx).selection(cx),
            ViewMode::Rendered | ViewMode::Preview => open
                .rendered
                .read(cx)
                .selection(cx)
                .unwrap_or_else(|| open.editor.read(cx).selection(cx)),
        };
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

    /// The characters selected in the open document, if any.
    fn selection(&self, cx: &App) -> Option<std::ops::Range<usize>> {
        let open = self.open.as_ref()?;
        match self.mode {
            ViewMode::Source => open.editor.read(cx).selected_chars(cx),
            ViewMode::Rendered | ViewMode::Preview => open
                .rendered
                .read(cx)
                .selected_chars(cx)
                .or_else(|| open.editor.read(cx).selected_chars(cx)),
        }
    }

    /// Shows and selects characters of the open document.
    fn reveal(
        &mut self,
        range: std::ops::Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(open) = &self.open {
            open.editor
                .update(cx, |editor, cx| editor.reveal(range, window, cx));
        }
    }

    /// Marks the commented ranges in both the source and rendered editors.
    fn apply_marks(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else {
            return;
        };
        let marks = self.marks.clone();
        open.editor
            .update(cx, |editor, cx| editor.set_comment_marks(&marks, cx));
        open.rendered
            .update(cx, |rendered, cx| rendered.set_marks(marks, cx));
    }
}

impl Render for GuestView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Keep the active comment thread synced with the caret position.
        if let (Some((comments, _)), Some(open)) = (&self.comments, &self.open) {
            let body = open.editor.read(cx).body().read(cx);
            let caret = body.value()[..body.cursor().min(body.value().len())]
                .chars()
                .count();
            comments.update(cx, |comments, cx| comments.caret(caret, cx));
        }

        // In a window narrower than 40 rem, as at 320 CSS pixels or with
        // text at 200%, the documents, the document, and the right sidebar take
        // turns (WCAG 1.4.10, 1.4.4).
        let narrow = window.bounds().size.width < window.rem_size() * 40.;
        let has_sidebar = self.has_sidebar();
        let body = if narrow {
            let pane = match self.narrow_pane {
                NarrowPane::Documents if !has_sidebar => NarrowPane::Document,
                pane => pane,
            };
            let choice = |id: &'static str, label: SharedString, target: NarrowPane| {
                segment(id, label, pane == target, cx).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.narrow_pane = target;
                        cx.notify();
                    },
                ))
            };
            v_flex()
                .relative()
                .flex_1()
                .min_h_0()
                .child(
                    h_flex().px_2().py_1().child(
                        segmented("guest-panes", tr("guest.shared_with_you"), cx)
                            .when(has_sidebar, |this| {
                                this.child(choice(
                                    "guest-pane-documents",
                                    tr("workbench.documents"),
                                    NarrowPane::Documents,
                                ))
                            })
                            .child(choice(
                                "guest-pane-document",
                                tr("guest.document"),
                                NarrowPane::Document,
                            ))
                            .child(choice(
                                "guest-pane-comments",
                                tr("comments.title"),
                                NarrowPane::Right,
                            )),
                    ),
                )
                .child(div().flex_1().min_h_0().map(|this| match pane {
                    NarrowPane::Documents => this.child(self.render_left_sidebar(true, cx)),
                    NarrowPane::Right => this.child(self.render_right_sidebar(true, cx)),
                    NarrowPane::Document => this.size_full().child(self.render_main(cx)),
                }))
                .child(self.render_status(cx))
                .into_any_element()
        } else {
            h_flex()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .when(has_sidebar && self.left_open, |this| {
                    this.child(self.render_left_sidebar(false, cx))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(self.render_main(cx)),
                )
                .when(self.right_open, |this| {
                    this.child(self.render_right_sidebar(false, cx))
                })
                .child(self.render_status(cx))
                .into_any_element()
        };

        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_header(cx))
            .child(body)
    }
}
