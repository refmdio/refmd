//! A document's tags (requirement F-ORG-2) and the documents that link to it
//! (F-ORG-3), in a sheet opened from above the document. The sheet also
//! copies a link to the document, to paste into another one.

use crate::shared::theme_parts::{dialog_sheet, focus_sheet, sheet_part};
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{
    ActiveTheme as _, IconName, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::backend::{Backend, Reply, settle_in};
use super::model::{DocumentItem, ItemId};
use super::text::display_title;
use super::workbench::{Hooks, Workbench};
use crate::i18n::{tr, tr_with};

/// What tags and backlinks need from a client's engine.
pub trait References: Backend {
    /// A document's tags, in order.
    fn document_tags(&self, workspace: ItemId, resource: ItemId) -> Reply<Vec<String>>;
    /// Replaces a document's tags.
    fn set_document_tags(
        &self,
        workspace: ItemId,
        resource: ItemId,
        tags: Vec<String>,
    ) -> Reply<()>;
    /// The tags used in a workspace, for suggestions.
    fn workspace_tags(&self, workspace: ItemId) -> Reply<Vec<String>>;
    /// The documents of the workspace that link to a document, by title.
    fn backlinks(&self, workspace: ItemId, resource: ItemId) -> Reply<Vec<DocumentItem>>;
}

/// A tag as it is stored: without `#`, of letters, digits, `_`, `-`, and
/// `/`, and not only digits; `None` if the text is not a tag.
pub fn normalize_tag(text: &str) -> Option<String> {
    let tag = text.trim().trim_start_matches('#');
    let valid = !tag.is_empty()
        && tag.chars().count() <= 100
        && tag
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '/'))
        && !tag.chars().all(|c| c.is_ascii_digit());
    valid.then(|| tag.to_owned())
}

/// The link to a document, as Markdown to paste into another document.
pub fn markdown_link(title: &str, workspace: ItemId, resource: ItemId) -> String {
    let text = display_title(title).replace(['[', ']'], "");
    format!(
        "[{text}]({})",
        super::links::document_link(workspace, resource)
    )
}

pub enum DetailsEvent {
    /// The user chose a document that links here.
    Open(ItemId),
}

/// The tags and backlinks of one document.
pub struct DocumentDetails<B: References> {
    backend: Rc<B>,
    workspace: ItemId,
    resource: ItemId,
    title: String,
    tags: Vec<String>,
    suggestions: Vec<String>,
    backlinks: Option<Vec<DocumentItem>>,
    input: Entity<InputState>,
    message: Option<SharedString>,
    _subscription: Subscription,
}

impl<B: References> EventEmitter<DetailsEvent> for DocumentDetails<B> {}

impl<B: References> DocumentDetails<B> {
    pub fn new(
        backend: Rc<B>,
        workspace: ItemId,
        resource: ItemId,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("tags.add_placeholder")));
        let subscription = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.add_typed(window, cx);
            }
        });
        let mut details = Self {
            backend,
            workspace,
            resource,
            title,
            tags: Vec::new(),
            suggestions: Vec::new(),
            backlinks: None,
            input,
            message: None,
            _subscription: subscription,
        };
        details.refresh(window, cx);
        details
    }

    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    pub fn backlinks(&self) -> Option<&[DocumentItem]> {
        self.backlinks.as_deref()
    }

    pub fn message(&self) -> Option<&SharedString> {
        self.message.as_ref()
    }

    /// Reads the tags, suggestions, and backlinks again.
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (workspace, resource) = (self.workspace, self.resource);
        let tags = self.backend.document_tags(workspace, resource);
        settle_in(self, window, cx, tags, |this, result, _, cx| {
            match result {
                Ok(tags) => this.tags = tags,
                Err(error) => this.message = Some(error.into()),
            }
            cx.notify();
        });
        let suggestions = self.backend.workspace_tags(workspace);
        settle_in(self, window, cx, suggestions, |this, result, _, cx| {
            this.suggestions = result.unwrap_or_default();
            cx.notify();
        });
        let backlinks = self.backend.backlinks(workspace, resource);
        settle_in(self, window, cx, backlinks, |this, result, _, cx| {
            match result {
                Ok(backlinks) => this.backlinks = Some(backlinks),
                Err(error) => this.message = Some(error.into()),
            }
            cx.notify();
        });
    }

    /// Adds the tag typed in the field.
    pub fn add_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.input.read(cx).value().to_string();
        if typed.trim().is_empty() {
            return;
        }
        let Some(tag) = normalize_tag(&typed) else {
            self.message = Some(tr("tags.invalid"));
            cx.notify();
            return;
        };
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.add(tag, window, cx);
    }

    pub fn add(&mut self, tag: String, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .tags
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&tag))
        {
            return;
        }
        let mut tags = self.tags.clone();
        tags.push(tag);
        tags.sort();
        self.save(tags, window, cx);
    }

    pub fn remove(&mut self, tag: &str, window: &mut Window, cx: &mut Context<Self>) {
        let tags = self.tags.iter().filter(|t| *t != tag).cloned().collect();
        self.save(tags, window, cx);
    }

    fn save(&mut self, tags: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.message = None;
        let previous = std::mem::replace(&mut self.tags, tags.clone());
        let reply = self
            .backend
            .set_document_tags(self.workspace, self.resource, tags);
        settle_in(self, window, cx, reply, move |this, result, _, cx| {
            if let Err(error) = result {
                this.tags = previous;
                this.message = Some(error.into());
            }
            cx.notify();
        });
        cx.notify();
    }
}

impl<B: References> Render for DocumentDetails<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let suggestions: Vec<String> = self
            .suggestions
            .iter()
            .filter(|tag| !self.tags.contains(tag))
            .take(12)
            .cloned()
            .collect();
        let link = markdown_link(&self.title, self.workspace, self.resource);
        v_flex()
            .id("document-details")
            .test_support()
            .w_full()
            .gap_4()
            .child(
                v_flex()
                    .gap_2()
                    .child(crate::shared::workbench::section_heading(
                        "heading-tags",
                        tr("tags.title"),
                    ))
                    .when(self.tags.is_empty(), |this| {
                        this.child(Label::new(tr("tags.none")).text_sm().text_color(muted))
                    })
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_1()
                            .children(self.tags.iter().map(|tag| {
                                let removed = tag.clone();
                                h_flex()
                                    .id(SharedString::from(format!("tag-{tag}")))
                                    .gap_0p5()
                                    .child(Tag::secondary().small().child(format!("#{tag}")))
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "remove-tag-{tag}"
                                        )))
                                        .ghost()
                                        .small()
                                        .icon(IconName::Close)
                                        .tooltip(tr_with("tags.remove", &[("tag", tag)]))
                                        .accessibility_label(tr_with(
                                            "tags.remove",
                                            &[("tag", tag)],
                                        ))
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.remove(&removed, window, cx)
                                            }),
                                        ),
                                    )
                            })),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div().flex_1().child(
                                    Input::new(&self.input)
                                        .id("tag-input")
                                        .aria_label(tr("tags.add_placeholder")),
                                ),
                            )
                            .child(Button::new("add-tag").label(tr("tags.add")).on_click(
                                cx.listener(|this, _, window, cx| this.add_typed(window, cx)),
                            )),
                    )
                    .when(!suggestions.is_empty(), |this| {
                        this.child(
                            h_flex()
                                .flex_wrap()
                                .gap_1()
                                .child(Label::new(tr("tags.used")).text_xs().text_color(muted))
                                .children(suggestions.into_iter().map(|tag| {
                                    let added = tag.clone();
                                    Button::new(SharedString::from(format!("suggest-{tag}")))
                                        .ghost()
                                        .small()
                                        .label(format!("#{tag}"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.add(added.clone(), window, cx)
                                        }))
                                })),
                        )
                    }),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(crate::shared::workbench::section_heading(
                        "heading-linked-from",
                        tr("tags.linked_from"),
                    ))
                    .map(|this| match &self.backlinks {
                        None => this.child(Label::new(tr("tags.loading")).text_color(muted)),
                        Some(backlinks) if backlinks.is_empty() => this.child(
                            Label::new(tr("tags.no_backlinks"))
                                .text_sm()
                                .text_color(muted),
                        ),
                        Some(backlinks) => {
                            this.children(backlinks.iter().map(|item| {
                                let resource = item.resource;
                                crate::shared::workbench::list_row(
                                    SharedString::from(format!("backlink-{}", resource.encode())),
                                    Some(IconName::FileText),
                                    display_title(&item.title),
                                    None,
                                    cx,
                                )
                                .on_click(cx.listener(
                                    move |_, _, _, cx| cx.emit(DetailsEvent::Open(resource)),
                                ))
                            }))
                        }
                    })
                    .child(
                        h_flex().child(
                            Button::new("copy-document-link")
                                .label(tr("tags.copy_link"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
                                    this.message = Some(tr("tags.link_copied"));
                                    cx.notify();
                                })),
                        ),
                    ),
            )
            .when_some(self.message.clone(), |this, message| {
                this.child(
                    div()
                        .id("details-message")
                        .role(Role::Status)
                        .aria_label(message.clone())
                        .test_support()
                        .text_sm()
                        .text_color(muted)
                        .child(message),
                )
            })
    }
}

/// Opens the tags and backlinks of the open document in a sheet.
pub fn open_details<B: Hooks + References>(
    workbench: &mut Workbench<B>,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    let Some(editor) = workbench.editor.clone() else {
        return;
    };
    let (workspace, resource) = {
        let editor = editor.read(cx);
        (editor.workspace(), editor.resource())
    };
    let title = workbench
        .documents
        .iter()
        .find(|item| item.resource == resource)
        .map(|item| item.title.clone())
        .unwrap_or_default();
    let backend = workbench.backend.clone();
    let details =
        cx.new(|cx| DocumentDetails::new(backend, workspace, resource, title.clone(), window, cx));
    cx.subscribe_in(&details, window, |this, _, event, window, cx| {
        let DetailsEvent::Open(resource) = event;
        window.close_sheet(cx);
        this.open_document(*resource, window, cx);
    })
    .detach();
    let heading = tr_with("tags.sheet_title", &[("title", &display_title(&title))]);
    // The sheet is a dialog named by its title, and takes focus.
    let sheet_focus = cx.focus_handle();
    let content_focus = sheet_focus.clone();
    window.open_sheet(
        cx,
        sheet_part(move |sheet, _, _| {
            dialog_sheet(
                sheet,
                heading.clone(),
                px(380.),
                &content_focus,
                details.clone(),
            )
        }),
    );
    focus_sheet(&sheet_focus, window, cx);
}

/// Keeps the links and tags of the active document for the right sidebar.
pub fn side_details<B: Hooks + References>(
    workbench: &mut Workbench<B>,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    let Some(editor) = workbench.editor.clone() else {
        workbench.shell.details = None;
        return;
    };
    let document = {
        let editor = editor.read(cx);
        (editor.workspace(), editor.resource())
    };
    if workbench
        .shell
        .details
        .as_ref()
        .is_some_and(|(shown, _)| *shown == document)
    {
        return;
    }
    let title = workbench
        .documents
        .iter()
        .find(|item| item.resource == document.1)
        .map(|item| item.title.clone())
        .unwrap_or_default();
    let backend = workbench.backend.clone();
    let details =
        cx.new(|cx| DocumentDetails::new(backend, document.0, document.1, title, window, cx));
    cx.subscribe_in(&details, window, |this, _, event, window, cx| {
        let DetailsEvent::Open(resource) = event;
        this.open_document(*resource, window, cx);
    })
    .detach();
    workbench.shell.details = Some((document, details.into()));
}

/// The Tags and Links command above the open document.
pub fn details_button<B: Hooks + References>(workbench: &WeakEntity<Workbench<B>>) -> AnyElement {
    let workbench = workbench.clone();
    Button::new("document-details")
        .ghost()
        .small()
        .label(tr("tags.button"))
        .on_click(move |_, window, cx| {
            workbench
                .update(cx, |this, cx| open_details(this, window, cx))
                .ok();
        })
        .into_any_element()
}

#[cfg(test)]
#[path = "tags_tests.rs"]
mod tests;
