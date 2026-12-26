//! The comments of the focused document in the right sidebar, for members:
//! the view follows the document of the focused pane, marks the ranges its
//! threads comment on in every pane that shows it, shows a thread's text
//! when the reader picks the thread, and starts threads on the selected
//! text.

use std::ops::Range;
use std::rc::Rc;

use gpui_kit::*;

use crate::shared::comments::MemberComments;
use crate::shared::comments_view::{CommentsEvent, CommentsView};
use crate::shared::layout::Mode;
use crate::shared::model::ItemId;
use crate::shared::shell::RightView;
use crate::shared::workbench::{Hooks, Workbench};

gpui_kit::actions!(
    comments,
    [
        /// Starts a thread on the selected text, from a context menu.
        AddComment
    ]
);

impl<B: Hooks> Workbench<B> {
    /// Whether the focused pane shows a document.
    pub(crate) fn focused_document_shown(&self) -> bool {
        self.focused_document().is_some()
    }

    /// The comments view, made the first time it is asked for.
    pub(crate) fn ensure_comments_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shell.comments.is_some() {
            return;
        }
        let view = cx.new(|cx| CommentsView::new(window, cx));
        let subscription = cx.subscribe_in(&view, window, |this, _, event, window, cx| {
            this.comments_event(event, window, cx)
        });
        self.shell.comments = Some((view, subscription));
    }

    /// The comments view, while it exists.
    pub fn comments_view(&self) -> Option<&Entity<CommentsView>> {
        self.shell.comments.as_ref().map(|(view, _)| view)
    }

    /// Whether the right sidebar shows the comments.
    pub fn comments_shown(&self) -> bool {
        self.shell.right_open && self.shell.right == RightView::Comments
    }

    /// Shows the comments of the focused document in the right sidebar.
    pub fn show_comments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_comments_view(window, cx);
        self.shell.right = RightView::Comments;
        self.shell.right_open = true;
        self.sync_comments(cx);
        cx.notify();
    }

    /// Shows the comments, or hides the right sidebar when they show.
    pub fn toggle_comments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.comments_shown() {
            self.shell.right_open = false;
            cx.notify();
        } else {
            self.show_comments(window, cx);
        }
    }

    /// Starts a thread on the text selected in the focused document, or on
    /// the whole document if none is, in the comments.
    pub fn add_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focused_document().is_none() {
            return;
        }
        let range = self.focused_selection(cx);
        self.show_comments(window, cx);
        if let Some(view) = self.comments_view().cloned() {
            view.update(cx, |view, cx| view.compose(range, window, cx));
        }
    }

    /// The document of the focused pane (excluding device-local temporary notes).
    pub(crate) fn focused_document(&self) -> Option<(ItemId, ItemId)> {
        self.editing
            .layout
            .active_tab()
            .and_then(crate::shared::layout::Tab::document)
            .filter(|(ws, _)| !crate::shared::scratch::is_scratch_workspace(*ws))
    }

    /// The characters selected in the focused pane's document, in plain
    /// Markdown or the view.
    fn focused_selection(&self, cx: &App) -> Option<Range<usize>> {
        let tab = self.editing.layout.active_tab()?;
        let open = self.active_tab()?;
        match tab.mode {
            Mode::Preview | Mode::Rendered | Mode::Source => open
                .rendered
                .as_ref()
                .and_then(|r| r.read(cx).selected_chars(cx))
                .or_else(|| {
                    (tab.mode == Mode::Source)
                        .then(|| open.editor.read(cx).selected_chars(cx))
                        .flatten()
                }),
        }
    }

    /// Points the comments view at the focused document, with its text.
    pub(crate) fn sync_comments(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.comments_view().cloned() else {
            return;
        };
        let Some((workspace, resource)) = self.focused_document() else {
            return;
        };
        let Some(text) = self
            .active_tab()
            .map(|open| open.editor.read(cx).body().read(cx).value())
        else {
            return;
        };
        let key = SharedString::from(format!("{}/{}", workspace.encode(), resource.encode()));
        let source = Rc::new(MemberComments {
            backend: self.backend.clone(),
            workspace,
            resource,
        });
        view.update(cx, |view, cx| view.show(key, source, text, cx));
    }

    /// Whether the comments view shows the comments of `document`.
    pub(crate) fn comments_of(&self, (workspace, resource): (ItemId, ItemId), cx: &App) -> bool {
        self.comments_view().is_some_and(|view| {
            *view.read(cx).key() == format!("{}/{}", workspace.encode(), resource.encode())
        })
    }

    /// Reads the comments again when changes to the document shown arrive.
    pub fn comments_changed(&mut self, documents: &[(ItemId, ItemId)], cx: &mut Context<Self>) {
        let Some(view) = self.comments_view().cloned() else {
            return;
        };
        if documents
            .iter()
            .any(|document| self.comments_of(*document, cx))
        {
            view.update(cx, |view, cx| view.refresh(cx));
        }
    }

    /// After a document was saved: the view quotes its new text, and its
    /// threads' ranges are read again shortly.
    pub(crate) fn comments_saved(
        &mut self,
        document: (ItemId, ItemId),
        text: SharedString,
        cx: &mut Context<Self>,
    ) {
        if !self.comments_of(document, cx) {
            return;
        }
        if let Some(view) = self.comments_view().cloned() {
            view.update(cx, |view, cx| {
                view.set_text(text, cx);
                view.refresh_later(cx);
            });
        }
    }

    /// Tells the comments view where the caret is in the focused document,
    /// in characters.
    pub(crate) fn comments_caret(&mut self, offset: usize, cx: &mut Context<Self>) {
        let Some(document) = self.focused_document() else {
            return;
        };
        if !self.comments_of(document, cx) {
            return;
        }
        if let Some(view) = self.comments_view().cloned() {
            view.update(cx, |view, cx| view.caret(offset, cx));
        }
    }

    fn comments_event(
        &mut self,
        event: &CommentsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(document) = self.focused_document() else {
            return;
        };
        match event {
            CommentsEvent::Reveal(range) => self.reveal_text(document, range.clone(), window, cx),
            CommentsEvent::Marks(marks) => {
                self.editing.marks.insert(document, marks.clone());
                self.apply_marks(document, cx);
            }
            CommentsEvent::Compose => self.add_comment(window, cx),
        }
    }

    /// Shows and selects characters of a document in the focused pane, as
    /// it shows it: in plain Markdown or the view.
    fn reveal_text(
        &mut self,
        document: (ItemId, ItemId),
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.focused_document() != Some(document) {
            return;
        }
        let Some(tab) = self.editing.layout.active_tab().cloned() else {
            return;
        };
        let Some(open) = self.active_tab() else {
            return;
        };
        let editor = open.editor.clone();
        let rendered = open.rendered.clone();
        match tab.mode {
            Mode::Rendered | Mode::Preview | Mode::Source => {
                if let Some(rendered) = rendered {
                    rendered.update(cx, |rendered, cx| rendered.reveal_chars(range, window, cx));
                } else {
                    editor.update(cx, |editor, cx| editor.reveal(range, window, cx));
                }
            }
        }
    }

    /// Marks a document's commented ranges in every pane that shows it.
    pub(crate) fn apply_marks(&mut self, document: (ItemId, ItemId), cx: &mut Context<Self>) {
        let marks = self
            .editing
            .marks
            .get(&document)
            .cloned()
            .unwrap_or_default();
        let open: Vec<_> = self
            .editing
            .open
            .iter()
            .filter(|(key, _)| (key.1, key.2) == document)
            .map(|(_, open)| (open.editor.clone(), open.rendered.clone()))
            .collect();
        for (editor, rendered) in open {
            editor.update(cx, |editor, cx| editor.set_comment_marks(&marks, cx));
            if let Some(rendered) = rendered {
                let marks = marks.clone();
                rendered.update(cx, |rendered, cx| rendered.set_marks(marks, cx));
            }
        }
    }
}
