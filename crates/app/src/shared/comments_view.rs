//! The comments of a document, in the right sidebar: each thread as a card
//! with the text it comments on, its comments with their authors and times,
//! and a reply; a new thread written in place, on the selected text or the
//! whole document; resolved threads folded away, threads whose text was
//! deleted apart, and a search. The view follows the document shown: the
//! host gives it the document's comments ([`CommentSource`]) and text, and
//! answers its events, showing a thread's text and marking the commented
//! ranges in the document.

use std::collections::BTreeMap;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::base::{ElementExt as _, TestSupportExt as _};
use gpui_kit::component::avatar::Avatar;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{
    Editor, EditorState, Enter, Escape, Input, InputEvent, InputState,
};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::backend::{Reply, settle};
use crate::shared::comments::{Author, Comment, CommentSource, CommentThread, Mark};
use crate::shared::model::ItemId;
use crate::shared::theme_parts::{PartName, Themed as _, alert_part, panel_chain, within};
use gpui_kit::assets::IconName as Lucide;

/// What the view asks of the document it shows comments on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommentsEvent {
    /// Show these characters of the document, selected.
    Reveal(Range<usize>),
    /// Mark these ranges of the document.
    Marks(Vec<Mark>),
    /// Start a thread on the text selected in the document, or the whole
    /// document if none is; the host answers with
    /// [`CommentsView::compose`].
    Compose,
}

/// A thread being started.
struct Composer {
    range: Option<Range<usize>>,
    input: Entity<EditorState>,
}

pub struct CommentsView {
    source: Option<Rc<dyn CommentSource>>,
    /// The document the comments are of, as the host names it.
    key: SharedString,
    threads: Vec<CommentThread>,
    /// The document's text, which the threads quote.
    text: SharedString,
    /// The thread the reader is on.
    active: Option<ItemId>,
    composer: Option<Composer>,
    /// The replies being written, by thread.
    replies: BTreeMap<ItemId, Entity<EditorState>>,
    /// The comment being edited.
    editing: Option<(ItemId, Entity<EditorState>)>,
    search: Entity<InputState>,
    show_resolved: bool,
    error: Option<SharedString>,
    /// A refresh due shortly, after the document changed.
    refresh_due: Option<Task<()>>,
    /// The people a comment may mention, as suggested after `@`.
    people: Rc<std::cell::RefCell<Vec<crate::shared::suggestions::Suggestion>>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<CommentsEvent> for CommentsView {}

impl CommentsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr("comments.search")));
        let subscriptions = vec![cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })];
        Self {
            source: None,
            key: SharedString::default(),
            threads: Vec::new(),
            text: SharedString::default(),
            active: None,
            composer: None,
            replies: BTreeMap::new(),
            editing: None,
            search,
            show_resolved: false,
            error: None,
            refresh_due: None,
            people: Rc::default(),
            _subscriptions: subscriptions,
        }
    }

    /// Reads the threads again in a moment, once edits pause.
    pub fn refresh_later(&mut self, cx: &mut Context<Self>) {
        self.refresh_due = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(800))
                .await;
            this.update(cx, |this, cx| {
                this.refresh_due = None;
                this.refresh(cx);
            })
            .ok();
        }));
    }

    /// Shows the comments of the document `key` from `source`, starting
    /// afresh when it is another document.
    pub fn show(
        &mut self,
        key: SharedString,
        source: Rc<dyn CommentSource>,
        text: SharedString,
        cx: &mut Context<Self>,
    ) {
        self.text = text;
        if self.key == key && self.source.is_some() {
            return;
        }
        self.key = key;
        let people = source.people();
        self.source = Some(source);
        self.threads.clear();
        self.active = None;
        self.composer = None;
        self.replies.clear();
        self.editing = None;
        self.error = None;
        self.people.borrow_mut().clear();
        let known = self.people.clone();
        settle(self, cx, people, move |_, result, _| {
            *known.borrow_mut() = result
                .unwrap_or_default()
                .iter()
                .map(crate::shared::comments::Person::suggestion)
                .collect();
        });
        self.refresh(cx);
    }

    /// The document whose comments show.
    pub fn key(&self) -> &SharedString {
        &self.key
    }

    #[cfg(test)]
    pub fn threads(&self) -> &[CommentThread] {
        &self.threads
    }

    /// The range of the thread being started, while one is: none for the
    /// whole document.
    #[cfg(test)]
    pub fn composing(&self) -> Option<Option<Range<usize>>> {
        self.composer
            .as_ref()
            .map(|composer| composer.range.clone())
    }

    #[cfg(test)]
    pub fn active(&self) -> Option<ItemId> {
        self.active
    }

    /// Takes the document's text again, which the threads quote.
    pub fn set_text(&mut self, text: SharedString, cx: &mut Context<Self>) {
        if self.text != text {
            self.text = text;
            cx.notify();
        }
    }

    /// Reads the threads again, after they or the document changed.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(source) = self.source.clone() else {
            return;
        };
        let key = self.key.clone();
        settle(self, cx, source.threads(), move |this, result, cx| {
            if this.key != key {
                return;
            }
            match result {
                Ok(threads) => {
                    this.threads = threads;
                    if this
                        .active
                        .is_some_and(|active| !this.threads.iter().any(|t| t.thread == active))
                    {
                        this.active = None;
                    }
                }
                Err(error) => this.error = Some(error.into()),
            }
            this.emit_marks(cx);
            cx.notify();
        });
    }

    /// Starts a thread on `range` of the document, or on the whole document
    /// with none, and puts the caret in it.
    pub fn compose(
        &mut self,
        range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_comment() {
            return;
        }
        let range = range.filter(|range| !range.is_empty());
        let input = match self.composer.take() {
            Some(composer) => composer.input,
            None => self.textarea(tr("comments.placeholder"), window, cx),
        };
        input.update(cx, |input, cx| input.focus(window, cx));
        self.composer = Some(Composer { range, input });
        cx.notify();
    }

    /// Makes the thread whose text holds the caret, at a character offset of
    /// the document, the one the reader is on.
    pub fn caret(&mut self, offset: usize, cx: &mut Context<Self>) {
        let thread = self
            .threads
            .iter()
            .filter(|thread| !thread.resolved)
            .find(|thread| {
                thread
                    .range
                    .as_ref()
                    .is_some_and(|range| !range.is_empty() && range.contains(&offset))
            })
            .map(|thread| thread.thread);
        if thread.is_some() && thread != self.active {
            self.active = thread;
            self.emit_marks(cx);
            cx.notify();
        }
    }

    fn abilities(&self) -> crate::shared::comments::Abilities {
        self.source
            .as_ref()
            .map(|source| source.abilities())
            .unwrap_or_default()
    }

    fn can_comment(&self) -> bool {
        self.abilities().comment
    }

    /// A box to write a comment in, which suggests the people to mention
    /// after `@`.
    fn textarea(
        &mut self,
        placeholder: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<EditorState> {
        let input = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .auto_close(false)
                .soft_wrap(true)
                .placeholder(placeholder)
        });
        let people = self.people.clone();
        crate::shared::suggestions::Suggestions::install(
            vec![crate::shared::suggestions::Trigger {
                prefix: "@",
                word_start: true,
                spaces: false,
                source: Rc::new(move |query, _| {
                    crate::shared::suggestions::narrow(people.borrow().clone(), query)
                }),
            }],
            &input,
            cx,
        );
        input
    }

    fn emit_marks(&self, cx: &mut Context<Self>) {
        let marks = self
            .threads
            .iter()
            .filter(|thread| !thread.resolved)
            .filter_map(|thread| {
                let range = thread.range.clone()?;
                (!range.is_empty()).then(|| Mark {
                    thread: thread.thread,
                    range,
                    active: self.active == Some(thread.thread),
                })
            })
            .collect();
        cx.emit(CommentsEvent::Marks(marks));
    }

    /// Makes a thread the one the reader is on, and shows its text.
    fn select(&mut self, thread: ItemId, cx: &mut Context<Self>) {
        let range = self
            .threads
            .iter()
            .find(|found| found.thread == thread)
            .and_then(|found| found.range.clone());
        self.active = Some(thread);
        self.emit_marks(cx);
        if let Some(range) = range.filter(|range| !range.is_empty()) {
            cx.emit(CommentsEvent::Reveal(range));
        }
        cx.notify();
    }

    fn post(&mut self, cx: &mut Context<Self>) {
        let (Some(source), Some(composer)) = (self.source.clone(), self.composer.as_ref()) else {
            return;
        };
        let text = composer.input.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        let reply = source.post(None, composer.range.clone(), text);
        self.composer = None;
        self.finish(reply, cx);
    }

    fn send_reply(&mut self, thread: ItemId, cx: &mut Context<Self>) {
        let (Some(source), Some(input)) = (self.source.clone(), self.replies.get(&thread)) else {
            return;
        };
        let text = input.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        let reply = source.post(Some(thread), None, text);
        self.replies.remove(&thread);
        self.finish(reply, cx);
    }

    fn start_editing(&mut self, comment: &Comment, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.textarea(tr("comments.placeholder"), window, cx);
        let text = comment.text.clone();
        input.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.focus(window, cx);
        });
        self.editing = Some((comment.comment, input));
        cx.notify();
    }

    fn save_edit(&mut self, cx: &mut Context<Self>) {
        let (Some(source), Some((comment, input))) = (self.source.clone(), self.editing.as_ref())
        else {
            return;
        };
        let text = input.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        let reply = source.edit(*comment, text);
        self.editing = None;
        self.finish(reply, cx);
    }

    fn resolve(&mut self, thread: ItemId, resolved: bool, cx: &mut Context<Self>) {
        let Some(source) = self.source.clone() else {
            return;
        };
        if resolved && self.active == Some(thread) {
            self.active = None;
        }
        self.finish(source.resolve(thread, resolved), cx);
    }

    /// Asks before deleting one's own comment, which others see deleted.
    fn confirm_delete(&mut self, comment: ItemId, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                alert
                    .title(tr("comments.delete_title"))
                    .description(tr("comments.delete_hint"))
                    .confirm()
                    .ok_text(tr("comments.delete"))
                    .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            if let Some(source) = this.source.clone() {
                                this.finish(source.delete(comment), cx);
                            }
                        })
                        .ok();
                        true
                    })
            }),
        );
    }

    /// Shows a change's failure, if any, and reads the threads again.
    fn finish(&mut self, reply: Reply<()>, cx: &mut Context<Self>) {
        settle(self, cx, reply, |this, result, cx| {
            this.error = result.err().map(Into::into);
            this.refresh(cx);
        });
        cx.notify();
    }

    /// The text a thread comments on, on one line.
    fn quote(&self, thread: &CommentThread) -> Option<String> {
        let range = thread.range.as_ref().filter(|range| !range.is_empty())?;
        let text: String = self
            .text
            .chars()
            .skip(range.start)
            .take(range.len().min(400))
            .collect();
        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        (!line.is_empty()).then_some(line)
    }

    /// Whether a thread matches the search.
    fn matches(&self, thread: &CommentThread, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        let query = query.to_lowercase();
        self.quote(thread)
            .is_some_and(|quote| quote.to_lowercase().contains(&query))
            || thread.comments.iter().any(|comment| {
                comment.text.to_lowercase().contains(&query)
                    || author_name(comment).to_lowercase().contains(&query)
            })
    }
}

/// How the reader names a comment's author.
fn author_name(comment: &Comment) -> String {
    if comment.mine {
        return tr("common.you").to_string();
    }
    match &comment.author {
        Author::Account { account, name } => name.clone().unwrap_or_else(|| {
            let short = crate::shared::text::short_id(&account.0);
            tr_with("common.account_named", &[("short", &short)]).to_string()
        }),
        Author::Guest { name } => name
            .clone()
            .unwrap_or_else(|| tr("common.guest").to_string()),
        #[cfg(any(target_arch = "wasm32", test))]
        Author::Member => tr("comments.member").to_string(),
    }
}

/// The name an author's avatar draws its initials and color from: their
/// own name where it is known, also for the reader's own comments.
fn avatar_name(comment: &Comment) -> String {
    match &comment.author {
        Author::Account {
            name: Some(name), ..
        }
        | Author::Guest { name: Some(name) } => name.clone(),
        _ => author_name(comment),
    }
}

/// When a comment was written, as the reader reads it: a while ago for the
/// last two days, the date and time before.
pub fn when(created: u64, now: u64) -> String {
    const MINUTE: u64 = 60_000;
    const HOUR: u64 = 60 * MINUTE;
    let ago = now.saturating_sub(created);
    if ago < MINUTE {
        tr("comments.just_now").to_string()
    } else if ago < HOUR {
        tr_with(
            "comments.minutes_ago",
            &[("count", &(ago / MINUTE).to_string())],
        )
        .to_string()
    } else if ago < 24 * HOUR {
        tr_with(
            "comments.hours_ago",
            &[("count", &(ago / HOUR).to_string())],
        )
        .to_string()
    } else if ago < 48 * HOUR {
        tr("comments.yesterday").to_string()
    } else {
        crate::shared::text::format_time(created)
    }
}

/// The keys that send a comment, as this platform writes them.
fn send_keys() -> SharedString {
    if crate::command_key() {
        tr("comments.send_hint_mac")
    } else {
        tr("comments.send_hint")
    }
}

/// What a box for writing does when sent or given up.
type Action = Rc<dyn Fn(&mut CommentsView, &mut Window, &mut Context<CommentsView>)>;

/// The text a thread comments on, quoted.
fn quote_line(text: SharedString, theme: &gpui_kit::component::Theme) -> AnyElement {
    div()
        .pl_2()
        .border_l_2()
        .border_color(theme.warning)
        .text_xs()
        .text_color(theme.muted_foreground)
        .line_clamp(2)
        .child(text)
        .into_any_element()
}

/// What a thread is on when it is not a quote: the whole document, or text
/// that was deleted.
fn scope_line(text: SharedString, theme: &gpui_kit::component::Theme) -> AnyElement {
    h_flex()
        .gap_1()
        .text_xs()
        .text_color(theme.muted_foreground)
        .child(text)
        .into_any_element()
}

impl CommentsView {
    /// A box for writing a comment, with what sends and what cancels it:
    /// the buttons, Ctrl+Enter (Cmd+Enter on macOS), and Escape.
    fn writing_box(
        &self,
        id: impl Into<ElementId>,
        input: &Entity<EditorState>,
        (label, send_label): (SharedString, SharedString),
        (send, cancel): (Action, Action),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id: ElementId = id.into();
        let muted = cx.theme().muted_foreground;
        let (on_enter, on_escape) = (send.clone(), cancel.clone());
        let theme = cx.theme().clone();
        let (focused, height) = {
            let state = input.read(cx);
            (
                state.focus_handle(cx).is_focused(window),
                state.content_height_f64() as f32,
            )
        };
        // As tall as its text, from three lines to fourteen.
        let height = px(height + 12.).clamp(
            rems(4.5).to_pixels(window.rem_size()),
            rems(14.).to_pixels(window.rem_size()),
        );
        let suggesting = input.clone();
        v_flex()
            .gap_1()
            .child(
                // One border, in the focus ring's color while it has focus,
                // as GPUI Kit's inputs have.
                div()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(if focused { theme.ring } else { theme.input })
                    .capture_action(cx.listener(move |this, action: &Enter, window, cx| {
                        if action.secondary {
                            cx.stop_propagation();
                            on_enter(this, window, cx);
                        }
                    }))
                    // Escape closes the suggestions first, as the box's own
                    // action, which reaches this before the box.
                    .capture_action(cx.listener(move |this, _: &Escape, window, cx| {
                        if !suggesting.read(cx).completion_menu_state().open {
                            cx.stop_propagation();
                            on_escape(this, window, cx);
                        }
                    }))
                    .child(
                        Editor::new(input)
                            .bordered(false)
                            .font_family(theme.font_family.clone())
                            .text_size(theme.font_size)
                            .h(height)
                            .aria_label(label),
                    ),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(muted)
                            .child(send_keys()),
                    )
                    .child(
                        Button::new(ElementId::NamedChild(id.clone().into(), "cancel".into()))
                            .ghost()
                            .xsmall()
                            .label(tr("common.cancel"))
                            .on_click(
                                cx.listener(move |this, _, window, cx| cancel(this, window, cx)),
                            ),
                    )
                    .child(
                        Button::new(ElementId::NamedChild(id.into(), "send".into()))
                            .primary()
                            .xsmall()
                            .label(send_label)
                            .on_click(
                                cx.listener(move |this, _, window, cx| send(this, window, cx)),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_composer(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let composer = self.composer.as_ref()?;
        let theme = cx.theme().clone();
        let scope = match &composer.range {
            Some(range) => {
                let line = self
                    .text
                    .chars()
                    .skip(range.start)
                    .take(range.len().min(400))
                    .collect::<String>()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                quote_line(line.into(), &theme)
            }
            None => scope_line(tr("comments.whole_document"), &theme),
        };
        let input = composer.input.clone();
        Some(
            v_flex()
                .id("comment-composer")
                .test_support()
                .gap_2()
                .p_2()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.primary)
                .child(scope)
                .child(self.writing_box(
                    "new-comment",
                    &input,
                    (tr("comments.new"), tr("comments.comment")),
                    (
                        Rc::new(|this, _, cx| this.post(cx)),
                        Rc::new(|this, _, cx| {
                            this.composer = None;
                            cx.notify();
                        }),
                    ),
                    window,
                    cx,
                ))
                .into_any_element(),
        )
    }

    /// A comment of a thread: its author, when it was written, its text,
    /// and one's own comment's commands.
    fn render_comment(
        &self,
        comment: &Comment,
        position: (usize, usize),
        now: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let name = author_name(comment);
        let id = comment.comment;
        let abilities = self.abilities();
        let editable = comment.mine && !comment.deleted && abilities.edit_own;
        let deletable = comment.mine && !comment.deleted && abilities.delete_own;
        let mut details = vec![when(comment.created, now)];
        if comment.edited.is_some() {
            details.push(tr("comments.edited").to_string());
        }
        if comment.pending {
            details.push(tr("comments.not_sent").to_string());
        }
        let editing = self
            .editing
            .as_ref()
            .filter(|(editing, _)| *editing == id)
            .map(|(_, input)| input.clone());
        let index = position.0 * 1000 + position.1;
        let actions = (editable || deletable).then(|| {
            let this = cx.entity().downgrade();
            let comment = comment.clone();
            Button::new(("comment-actions", index))
                .ghost()
                .xsmall()
                .icon(IconName::EllipsisVertical)
                .tooltip(tr("comments.actions"))
                .accessibility_label(tr("comments.actions"))
                .dropdown_menu(move |menu, _, _| {
                    let (edit, delete) = (this.clone(), this.clone());
                    let comment = comment.clone();
                    let menu = if editable {
                        menu.item(PopupMenuItem::new(tr("comments.edit")).on_click(
                            move |_, window, cx| {
                                edit.update(cx, |this, cx| {
                                    this.start_editing(&comment, window, cx)
                                })
                                .ok();
                            },
                        ))
                    } else {
                        menu
                    };
                    if !deletable {
                        return menu;
                    }
                    menu.item(PopupMenuItem::new(tr("common.delete")).danger().on_click(
                        move |_, window, cx| {
                            delete
                                .update(cx, |this, cx| this.confirm_delete(id, window, cx))
                                .ok();
                        },
                    ))
                })
        });
        let body = match (editing, comment.deleted) {
            (Some(input), _) => self.writing_box(
                ("edit-comment", index),
                &input,
                (tr("comments.edit"), tr("comments.save")),
                (
                    Rc::new(|this, _, cx| this.save_edit(cx)),
                    Rc::new(|this, _, cx| {
                        this.editing = None;
                        cx.notify();
                    }),
                ),
                window,
                cx,
            ),
            (None, true) => Label::new(tr("comments.deleted"))
                .text_sm()
                .text_color(theme.muted_foreground)
                .into_any_element(),
            (None, false) => div()
                .text_sm()
                .child(comment.text.clone())
                .into_any_element(),
        };
        // The avatar beside a column of the name, the time, and the text,
        // which share one edge.
        h_flex()
            .id(("comment", index))
            .themed(&within(&panel_chain(false), PartName::new("comment")), cx)
            .gap_2()
            .items_start()
            .child(Avatar::new().name(avatar_name(comment)).xsmall())
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_start()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .truncate()
                                            .child(name),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(details.join(" · ")),
                                    ),
                            )
                            .children(actions),
                    )
                    .child(body),
            )
            .into_any_element()
    }

    /// A thread's card: what it is on, its comments, a reply, and resolving
    /// it; folded when resolved.
    fn render_thread(
        &self,
        thread: &CommentThread,
        index: usize,
        now: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let id = thread.thread;
        let active = self.active == Some(id);
        let can_comment = self.can_comment();
        // The text quoted, once the document's text is at hand.
        let scope = match (&thread.range, self.quote(thread)) {
            (None, _) => scope_line(tr("comments.whole_document"), &theme),
            (Some(range), _) if range.is_empty() => scope_line(tr("comments.text_deleted"), &theme),
            (Some(_), Some(quote)) => quote_line(quote.into(), &theme),
            (Some(_), None) => quote_line("…".into(), &theme),
        };
        let resolve = Button::new(("resolve", index))
            .ghost()
            .xsmall()
            .icon(if thread.resolved {
                Icon::new(Lucide::RotateCcw)
            } else {
                Icon::new(Lucide::Check)
            })
            .tooltip(if thread.resolved {
                tr("comments.reopen")
            } else {
                tr("comments.resolve")
            })
            .accessibility_label(if thread.resolved {
                tr("comments.reopen")
            } else {
                tr("comments.resolve")
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                let resolved = this
                    .threads
                    .iter()
                    .find(|found| found.thread == id)
                    .is_some_and(|found| found.resolved);
                this.resolve(id, !resolved, cx)
            }));
        let header = h_flex()
            .gap_1()
            .items_start()
            .child(
                div()
                    .id(("show-thread", index))
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .cursor_pointer()
                    .role(Role::Button)
                    .aria_label(tr("comments.show_in_document"))
                    .child(scope)
                    .on_click(cx.listener(move |this, _, _, cx| this.select(id, cx))),
            )
            .when(self.abilities().resolve, |this| this.child(resolve));
        let card = v_flex()
            .id(("thread", index))
            .test_support()
            .gap_2()
            .p_2()
            .rounded(theme.radius)
            .border_1()
            .border_color(if active { theme.primary } else { theme.border })
            .when(thread.resolved, |this| this.opacity(0.8))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.active != Some(id) {
                    this.select(id, cx);
                }
            }))
            .child(header);
        if thread.resolved {
            // Folded: who started it and how.
            let first = thread.comments.first();
            return card
                .children(first.map(|comment| {
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .truncate()
                        .child(format!("{}: {}", author_name(comment), comment.text))
                }))
                .into_any_element();
        }
        let comments: Vec<AnyElement> = thread
            .comments
            .iter()
            .enumerate()
            .map(|(position, comment)| {
                self.render_comment(comment, (index, position), now, window, cx)
            })
            .collect();
        let reply = self.replies.get(&id).cloned();
        card.children(comments)
            .when(can_comment, |this| match reply {
                Some(input) => this.child(self.writing_box(
                    ("reply", index),
                    &input,
                    (tr("comments.reply"), tr("comments.reply")),
                    (
                        Rc::new(move |this, _, cx| this.send_reply(id, cx)),
                        Rc::new(move |this, _, cx| {
                            this.replies.remove(&id);
                            cx.notify();
                        }),
                    ),
                    window,
                    cx,
                )),
                None => this.child(
                    h_flex().child(
                        Button::new(("reply-to", index))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Lucide::Reply))
                            .label(tr("comments.reply"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let input =
                                    this.textarea(tr("comments.reply_placeholder"), window, cx);
                                input.update(cx, |input, cx| input.focus(window, cx));
                                this.replies.insert(id, input);
                                cx.notify();
                            })),
                    ),
                ),
            })
            .into_any_element()
    }
}

impl Render for CommentsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let now = crate::shared::text::now_millis();
        let query = self.search.read(cx).value().trim().to_owned();
        let mut open: Vec<(usize, CommentThread)> = Vec::new();
        let mut deleted: Vec<(usize, CommentThread)> = Vec::new();
        let mut resolved: Vec<(usize, CommentThread)> = Vec::new();
        for (index, thread) in self.threads.iter().enumerate() {
            if !self.matches(thread, &query) {
                continue;
            }
            let entry = (index, thread.clone());
            if thread.resolved {
                resolved.push(entry);
            } else if thread.text_deleted() {
                deleted.push(entry);
            } else {
                open.push(entry);
            }
        }
        // The whole document's threads first, then by where their text is.
        open.sort_by_key(|(index, thread)| {
            (
                thread.range.as_ref().map_or(0, |range| range.start + 1),
                *index,
            )
        });
        let can_comment = self.can_comment();
        let empty = open.is_empty() && deleted.is_empty() && self.composer.is_none();
        let open: Vec<AnyElement> = open
            .iter()
            .map(|(index, thread)| self.render_thread(thread, *index, now, window, cx))
            .collect();
        let deleted: Vec<AnyElement> = deleted
            .iter()
            .map(|(index, thread)| self.render_thread(thread, *index, now, window, cx))
            .collect();
        let resolved_count = resolved.len();
        let resolved: Vec<AnyElement> = if self.show_resolved {
            resolved
                .iter()
                .map(|(index, thread)| self.render_thread(thread, *index, now, window, cx))
                .collect()
        } else {
            Vec::new()
        };
        let composer = self.render_composer(window, cx);
        let section = |label: SharedString| {
            div()
                .pt_2()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .child(label)
        };
        v_flex()
            .id("comments")
            .themed(&panel_chain(false), cx)
            .test_support()
            .size_full()
            .child(
                h_flex()
                    .gap_1()
                    .p_2()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.search)
                                .small()
                                .cleanable(true)
                                .prefix(Icon::new(IconName::Search).small())
                                .aria_label(tr("comments.search")),
                        ),
                    )
                    .when(can_comment, |this| {
                        // Pressed, it keeps the text selected in the view,
                        // which the comment is then on.
                        this.child(
                            div().keep_text_selection("add-comment-keeps").child(
                                Button::new("add-comment")
                                    .ghost()
                                    .small()
                                    .icon(Icon::new(Lucide::MessageSquarePlus))
                                    .tooltip(tr("comments.add"))
                                    .accessibility_label(tr("comments.add"))
                                    .on_click(
                                        cx.listener(|_, _, _, cx| cx.emit(CommentsEvent::Compose)),
                                    ),
                            ),
                        )
                    }),
            )
            .child(
                v_flex()
                    .id("comment-threads")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_2()
                    .pb_3()
                    .gap_2()
                    .when_some(self.error.clone(), |this, error| {
                        this.child(Label::new(error).text_sm().text_color(theme.danger))
                    })
                    .children(composer)
                    .when(empty, |this| {
                        let text = if !query.is_empty() {
                            tr("comments.no_match")
                        } else if can_comment {
                            tr("comments.empty")
                        } else {
                            tr("comments.none")
                        };
                        this.child(
                            div()
                                .py_2()
                                .text_sm()
                                .text_color(theme.muted_foreground)
                                .child(text),
                        )
                    })
                    .children(open)
                    .when(!deleted.is_empty(), |this| {
                        this.child(section(tr("comments.deleted_section")))
                            .children(deleted)
                    })
                    .when(resolved_count > 0, |this| {
                        this.child(
                            h_flex().pt_1().child(
                                Button::new("toggle-resolved")
                                    .ghost()
                                    .xsmall()
                                    .label(if self.show_resolved {
                                        tr("comments.hide_resolved").to_string()
                                    } else {
                                        tr_with(
                                            "comments.show_resolved",
                                            &[("count", &resolved_count.to_string())],
                                        )
                                        .to_string()
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_resolved = !this.show_resolved;
                                        cx.notify();
                                    })),
                            ),
                        )
                        .children(resolved)
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::when;

    #[test]
    fn times_read_as_a_while_ago_then_as_dates() {
        let now = 1_796_428_800_000;
        assert_eq!(when(now - 20_000, now), "just now");
        assert_eq!(when(now - 5 * 60_000, now), "5 min ago");
        assert_eq!(when(now - 3 * 3_600_000, now), "3 h ago");
        assert_eq!(when(now - 30 * 3_600_000, now), "yesterday");
        assert_eq!(when(now - 72 * 3_600_000, now), "2026-12-02 00:00 UTC");
    }
}
