//! A document's tags (requirement F-ORG-2) and the documents that link to it
//! (F-ORG-3), in a sheet opened from above the document. The sheet also
//! copies a link to the document, to paste into another one.

use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::backend::{Backend, Reply, settle_in};
use crate::shared::model::{DocumentItem, ItemId};
use crate::shared::text::display_title;
use crate::shared::workbench::{Hooks, Workbench};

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
        crate::shared::links::document_link(workspace, resource)
    )
}

pub enum DetailsEvent {
    /// The user chose a document that links here.
    Open(ItemId),
}

/// Extracts unique normalized tags written in `text` (YAML front matter `tags:`
/// / `tag:` and inline `#tag` spans), deduplicated ASCII case-insensitively.
pub fn extract_markdown_tags(text: &str) -> Vec<String> {
    let mut seen_lower = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    let mut push = |raw: &str| {
        if let Some(tag) = normalize_tag(raw)
            && seen_lower.insert(tag.to_ascii_lowercase())
        {
            out.push(tag);
        }
    };
    let (front, content) = refmd_markdown::front_matter::split(text);
    if let Some(front) = front {
        for property in refmd_markdown::front_matter::parse(front) {
            if property.key != "tags" && property.key != "tag" {
                continue;
            }
            match property.value {
                refmd_markdown::front_matter::Value::List(items) => {
                    for item in items {
                        for word in item.split_whitespace() {
                            push(word.trim_matches(['"', '\'', ',']));
                        }
                    }
                }
                refmd_markdown::front_matter::Value::Text(value) => {
                    for word in value.split_whitespace() {
                        push(word.trim_matches(['"', '\'', ',']));
                    }
                }
                _ => {}
            }
        }
    }
    for inline in refmd_markdown::references::inline_tags(content) {
        push(&inline);
    }
    out.sort_by_key(|tag| tag.to_ascii_lowercase());
    out
}

/// The tags and backlinks of one document.
pub struct DocumentDetails<B: References> {
    backend: Rc<B>,
    workspace: ItemId,
    resource: ItemId,
    title: String,
    tags: Vec<String>,
    body_tags: Vec<String>,
    live_markdown: bool,
    last_markdown: Option<SharedString>,
    suggestions: Vec<String>,
    backlinks: Option<Vec<DocumentItem>>,
    input: Entity<InputState>,
    message: Option<SharedString>,
    save_gen: u64,
    _subscription: Subscription,
}

impl<B: References> EventEmitter<DetailsEvent> for DocumentDetails<B> {}

impl<B: References> DocumentDetails<B> {
    #[cfg(test)]
    pub fn new(
        backend: Rc<B>,
        workspace: ItemId,
        resource: ItemId,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(backend, workspace, resource, title, None, window, cx)
    }

    pub(super) fn new_with_markdown(
        backend: Rc<B>,
        workspace: ItemId,
        resource: ItemId,
        title: String,
        initial_markdown: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(
            backend,
            workspace,
            resource,
            title,
            Some(initial_markdown),
            window,
            cx,
        )
    }

    fn build(
        backend: Rc<B>,
        workspace: ItemId,
        resource: ItemId,
        title: String,
        initial_markdown: Option<SharedString>,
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
        let (body_tags, live_markdown, last_markdown) = match initial_markdown {
            Some(markdown) => {
                let extracted = extract_markdown_tags(&markdown);
                (extracted, true, Some(markdown))
            }
            None => (Vec::new(), false, None),
        };
        let mut details = Self {
            backend,
            workspace,
            resource,
            title,
            tags: Vec::new(),
            body_tags,
            live_markdown,
            last_markdown,
            suggestions: Vec::new(),
            backlinks: None,
            input,
            message: None,
            save_gen: 0,
            _subscription: subscription,
        };
        details.refresh(window, cx);
        details
    }

    #[cfg(test)]
    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    #[cfg(test)]
    pub fn body_tags(&self) -> &[String] {
        &self.body_tags
    }

    /// Updates inline / front-matter tags extracted from the document's live Markdown text.
    pub(super) fn set_markdown_shared(&mut self, text: SharedString, cx: &mut Context<Self>) {
        if self
            .last_markdown
            .as_ref()
            .is_some_and(|prev| crate::shared::shell::same_shared_str(prev, &text))
        {
            return;
        }
        self.last_markdown = Some(text.clone());
        self.live_markdown = true;
        let next = extract_markdown_tags(&text);
        if self.body_tags != next {
            self.body_tags = next;
            cx.notify();
        }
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
        if !self.live_markdown {
            let text = self.backend.document_text(workspace, resource);
            settle_in(self, window, cx, text, |this, result, _, cx| {
                if !this.live_markdown
                    && let Ok(markdown) = result
                {
                    let next = extract_markdown_tags(&markdown);
                    if this.body_tags != next {
                        this.body_tags = next;
                        cx.notify();
                    }
                }
            });
        }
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
        self.save_gen = self.save_gen.wrapping_add(1);
        let save_gen = self.save_gen;
        let previous = std::mem::replace(&mut self.tags, tags.clone());
        let reply = self
            .backend
            .set_document_tags(self.workspace, self.resource, tags);
        settle_in(self, window, cx, reply, move |this, result, _, cx| {
            if let Err(error) = result
                && this.save_gen == save_gen
            {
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
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let primary = theme.primary;
        let link_color = theme.link;
        let inline_tags: Vec<String> = self
            .body_tags
            .iter()
            .filter(|tag| {
                !self
                    .tags
                    .iter()
                    .any(|explicit| explicit.eq_ignore_ascii_case(tag))
            })
            .cloned()
            .collect();
        let has_any_tags = !self.tags.is_empty() || !inline_tags.is_empty();
        let suggestions: Vec<String> = self
            .suggestions
            .iter()
            .filter(|tag| {
                !self
                    .tags
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(tag))
                    && !self
                        .body_tags
                        .iter()
                        .any(|existing| existing.eq_ignore_ascii_case(tag))
            })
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
                    .when(!has_any_tags, |this| {
                        this.child(Label::new(tr("tags.none")).text_sm().text_color(muted))
                    })
                    .child(
                        h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .children(self.tags.iter().map(|tag| {
                                let clicked = tag.clone();
                                let removed = tag.clone();
                                h_flex()
                                    .id(SharedString::from(format!("tag-{tag}")))
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("search-tag-{tag}")))
                                            .cursor_pointer()
                                            .on_click(move |_, window, cx| {
                                                crate::shared::links::activate_tag(
                                                    &clicked, window, cx,
                                                );
                                            })
                                            .child(
                                                Tag::secondary().small().child(format!("#{tag}")),
                                            ),
                                    )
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
                            }))
                            .children(inline_tags.into_iter().map(|tag| {
                                let clicked = tag.clone();
                                div()
                                    .id(SharedString::from(format!("inline-tag-{tag}")))
                                    .test_support()
                                    .px_2()
                                    .py(px(1.))
                                    .rounded(px(999.))
                                    .bg(primary.opacity(0.14))
                                    .text_xs()
                                    .text_color(link_color)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(primary.opacity(0.24)))
                                    .on_click(move |_, window, cx| {
                                        crate::shared::links::activate_tag(&clicked, window, cx);
                                    })
                                    .child(format!("#{tag}"))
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

/// Shows the open document's tags and links in the right sidebar.
pub fn open_details<B: Hooks + References>(
    workbench: &mut Workbench<B>,
    _: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    workbench.show_right_view(crate::shared::shell::RightView::Links, cx);
}

/// Keeps the links and tags of the active document for the right sidebar.
pub fn side_details<B: Hooks + References>(
    workbench: &mut Workbench<B>,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    let Some(editor) = workbench.editor.clone() else {
        workbench.shell.details = None;
        workbench.shell.details_body = None;
        return;
    };
    let (document, body) = {
        let editor = editor.read(cx);
        if editor.is_scratch() {
            workbench.shell.details = None;
            workbench.shell.details_body = None;
            return;
        }
        (
            (editor.workspace(), editor.resource()),
            editor.body().clone(),
        )
    };
    let body_id = body.entity_id();
    if let Some((shown, _)) = workbench.shell.details.as_ref()
        && *shown == document
        && workbench.shell.details_body == Some(body_id)
    {
        return;
    }
    let current_text = body.read(cx).value();
    let title = workbench
        .documents
        .iter()
        .find(|item| item.resource == document.1)
        .map(|item| item.title.clone())
        .unwrap_or_default();
    let backend = workbench.backend.clone();
    let details = cx.new(|cx| {
        DocumentDetails::new_with_markdown(
            backend,
            document.0,
            document.1,
            title,
            current_text,
            window,
            cx,
        )
    });
    let details_for_body = details.downgrade();
    cx.observe(&body, move |_, body, cx| {
        let text = body.read(cx).value();
        let _ = details_for_body.update(cx, |details, cx| details.set_markdown_shared(text, cx));
    })
    .detach();
    cx.subscribe_in(&details, window, |this, _, event, window, cx| {
        let DetailsEvent::Open(resource) = event;
        this.open_in_new_tab(*resource, window, cx);
    })
    .detach();
    workbench.shell.details_body = Some(body_id);
    workbench.shell.details = Some((document, details.into()));
}

#[cfg(test)]
#[path = "tests/tags.rs"]
mod tests;
