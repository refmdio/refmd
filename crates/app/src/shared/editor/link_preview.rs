//! Previews of linked documents (F-ORG-3): resting the pointer on a link to
//! a document, in the view or in rendered editing, shows the document in a
//! card under the pointer. The card stays while the pointer is on the link
//! or the card, and closes when the pointer leaves both, on Escape, or on a
//! click elsewhere, so that it can be read and dismissed (WCAG 1.4.13).

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use futures::FutureExt as _;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, v_flex};
use gpui_kit::*;

use crate::i18n::tr_with;
use crate::shared::model::ItemId;
use crate::shared::workbench::{Hooks, Workbench};

/// How long the pointer rests on a link before its preview shows.
const OPEN_DELAY: Duration = Duration::from_millis(400);
/// How long the pointer may be away from the link and the card, as on its
/// way from one to the other, before the card closes.
const CLOSE_DELAY: Duration = Duration::from_millis(300);
/// How far around the points where the pointer rested on the link it still
/// counts as on the link.
const NEAR: Pixels = px(12.);

/// A preview being opened, or shown.
pub struct LinkPreview {
    pub target: (ItemId, ItemId),
    /// Where the pointer first rested on the link, under which the card
    /// shows.
    anchor: Point<Pixels>,
    /// The area of the points where the pointer rested on the link.
    zone: Bounds<Pixels>,
    /// Where the pointer is, as last seen.
    pointer: Point<Pixels>,
    pub shown: bool,
    content: Option<AnyView>,
    /// The card's bounds as last drawn.
    card: Rc<Cell<Option<Bounds<Pixels>>>>,
    closing: Option<Task<()>>,
    _opening: Task<()>,
}

impl LinkPreview {
    /// Whether the linked document's text is shown.
    #[cfg(test)]
    pub fn loaded(&self) -> bool {
        self.content.is_some()
    }

    /// Whether the pointer is on the link, the card, or between them.
    fn holds(&self, pointer: Point<Pixels>) -> bool {
        let zone = Bounds::from_corners(
            self.zone.origin - point(NEAR, NEAR),
            self.zone.bottom_right() + point(NEAR, NEAR),
        );
        let area = match self.card.get() {
            Some(card) => zone.union(&card),
            None => zone,
        };
        area.contains(&pointer)
    }
}

impl<B: Hooks> Workbench<B> {
    /// The pointer rests on a link to a document at `pointer`, in a frame
    /// that draws it there.
    pub(crate) fn link_hovered(
        &mut self,
        workspace: ItemId,
        item: ItemId,
        pointer: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.features.page_preview {
            return;
        }
        if let Some(preview) = &mut self.link_preview {
            // A link inside a shown card does not replace it.
            if preview.shown
                && preview
                    .card
                    .get()
                    .is_some_and(|card| card.contains(&pointer))
            {
                return;
            }
            if preview.target == (workspace, item) {
                preview.zone = preview
                    .zone
                    .union(&Bounds::new(pointer, size(px(1.), px(1.))));
                preview.pointer = pointer;
                preview.closing = None;
                return;
            }
        }
        let opening = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(OPEN_DELAY).await;
            this.update_in(cx, |this, window, cx| this.show_link_preview(window, cx))
                .ok();
        });
        self.link_preview = Some(LinkPreview {
            target: (workspace, item),
            anchor: pointer,
            zone: Bounds::new(pointer, size(px(1.), px(1.))),
            pointer,
            shown: false,
            content: None,
            card: Rc::default(),
            closing: None,
            _opening: opening,
        });
        cx.notify();
    }

    /// Shows the preview being opened, if the pointer still rests on its
    /// link.
    fn show_link_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pointer = window.mouse_position();
        let Some(preview) = self.link_preview.as_mut() else {
            return;
        };
        if preview.shown {
            return;
        }
        if !preview.holds(pointer) {
            self.link_preview = None;
            return;
        }
        preview.shown = true;
        preview.pointer = pointer;
        let (workspace, item) = preview.target;
        let mut reply = self.backend.document_text(workspace, item);
        match (&mut reply).now_or_never() {
            Some(text) => {
                self.fill_link_preview(workspace, item, text.unwrap_or_default(), window, cx)
            }
            None => cx
                .spawn_in(window, async move |this, cx| {
                    let text = reply.await.unwrap_or_default();
                    this.update_in(cx, |this, window, cx| {
                        this.fill_link_preview(workspace, item, text, window, cx)
                    })
                    .ok();
                })
                .detach(),
        }
        cx.notify();
    }

    fn fill_link_preview(
        &mut self,
        workspace: ItemId,
        item: ItemId,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let content = B::markdown_view(&self.backend, text.clone().into(), workspace, window, cx)
            .inspect(|view| {
                B::set_markdown_document(view, item, cx);
                // Without the page's padding, which the card has.
                if let Ok(preview) = view.clone().downcast::<crate::shared::preview::Preview>() {
                    preview.update(cx, |preview, cx| preview.set_inline(true, cx));
                }
            })
            .unwrap_or_else(|| {
                let masked = crate::shared::properties::mask(&text);
                let prepared =
                    crate::shared::rendered_markdown::prepare_markdown_for_text_view(&masked, true);
                let state = cx.new(|cx| TextViewState::markdown(&prepared.markdown, cx));
                cx.new(|_| PlainPreview {
                    state,
                    prepared,
                    marked: false,
                })
                .into()
            });
        if let Some(preview) = self
            .link_preview
            .as_mut()
            .filter(|preview| preview.target == (workspace, item))
        {
            let content_for_attachments = content.clone();
            preview.content = Some(content);
            if crate::shared::preview::embeds_attachment(&text) {
                let reply = self.backend.document_attachments(workspace, item);
                cx.spawn_in(window, async move |this, cx| {
                    let Ok(map) = reply.await else {
                        return;
                    };
                    this.update(cx, |_, cx| {
                        B::set_markdown_attachments(&content_for_attachments, map, cx);
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
            cx.notify();
        }
    }

    /// The pointer moved while a card is shown: it closes once the pointer
    /// has been away from the link and the card for a moment.
    fn link_preview_pointer(&mut self, pointer: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(preview) = self.link_preview.as_mut() else {
            return;
        };
        preview.pointer = pointer;
        if preview.holds(pointer) {
            preview.closing = None;
            return;
        }
        if preview.closing.is_some() {
            return;
        }
        preview.closing = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CLOSE_DELAY).await;
            this.update(cx, |this, cx| {
                if this
                    .link_preview
                    .as_ref()
                    .is_some_and(|preview| !preview.holds(preview.pointer))
                {
                    this.close_link_preview(cx);
                }
            })
            .ok();
        }));
    }

    /// Escape closes a shown card, before anything else acts on it.
    pub(crate) fn link_preview_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape"
            && self
                .link_preview
                .as_ref()
                .is_some_and(|preview| preview.shown)
        {
            self.close_link_preview(cx);
            cx.stop_propagation();
        }
    }

    pub(crate) fn close_link_preview(&mut self, cx: &mut Context<Self>) {
        if self.link_preview.take().is_some() {
            cx.notify();
        }
    }

    /// The shown card, under the point where the pointer rested on the link.
    pub(crate) fn render_link_preview(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let preview = self.link_preview.as_ref().filter(|preview| preview.shown)?;
        let (workspace, item) = preview.target;
        let title = self
            .documents
            .iter()
            .find(|document| document.resource == item)
            .map(|document| crate::shared::text::display_title(&document.title))
            .unwrap_or_default();
        let card = preview.card.clone();
        let this = cx.entity().downgrade();
        let theme = cx.theme().clone();
        let open_title = SharedString::from(title.clone());
        Some(
            deferred(
                anchored()
                    .position(preview.anchor + point(px(0.), px(18.)))
                    .snap_to_window_with_margin(px(8.))
                    .child(
                        v_flex()
                            .id("link-preview")
                            .test_support()
                            .role(Role::Group)
                            .aria_label(tr_with("links.preview_of", &[("title", &title)]))
                            .occlude()
                            .relative()
                            .w(px(420.))
                            .max_h(px(320.))
                            .gap_2()
                            .p_3()
                            .bg(theme.popover)
                            .text_color(theme.popover_foreground)
                            .border_1()
                            .border_color(theme.border)
                            .rounded(theme.radius_lg)
                            .shadow_lg()
                            .child(
                                div().flex().child(
                                    gpui_kit::component::button::Button::new("link-preview-title")
                                        .ghost()
                                        .small()
                                        .label(open_title)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.close_link_preview(cx);
                                            this.open_item(workspace, item, window, cx);
                                        })),
                                ),
                            )
                            .child(
                                div()
                                    .id("link-preview-body")
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .children(preview.content.clone()),
                            )
                            .child(
                                canvas(
                                    |_, _, _| {},
                                    move |bounds, _, window, _| {
                                        card.set(Some(bounds));
                                        let moved = this.clone();
                                        window.on_mouse_event(
                                            move |event: &MouseMoveEvent, phase, _, cx| {
                                                if phase == DispatchPhase::Bubble {
                                                    moved
                                                        .update(cx, |this, cx| {
                                                            this.link_preview_pointer(
                                                                event.position,
                                                                cx,
                                                            )
                                                        })
                                                        .ok();
                                                }
                                            },
                                        );
                                        let pressed = this.clone();
                                        window.on_mouse_event(
                                            move |event: &MouseDownEvent, phase, _, cx| {
                                                if phase == DispatchPhase::Bubble
                                                    && !bounds.contains(&event.position)
                                                {
                                                    pressed
                                                        .update(cx, |this, cx| {
                                                            this.close_link_preview(cx)
                                                        })
                                                        .ok();
                                                }
                                            },
                                        );
                                    },
                                )
                                .absolute()
                                .top_0()
                                .left_0()
                                .size_full(),
                            ),
                    ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }
}

/// A linked document's text, drawn without the plugins a client's own view
/// of Markdown draws.
struct PlainPreview {
    state: Entity<TextViewState>,
    prepared: crate::shared::rendered_markdown::PreparedMarkdown,
    marked: bool,
}

impl Render for PlainPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.marked
            && (!self.prepared.highlight_ranges.is_empty() || !self.prepared.tag_ranges.is_empty())
            && crate::shared::rendered_markdown::apply_refmd_range_highlights(
                &self.state,
                &self.prepared,
                &[],
                None,
                cx,
            )
        {
            self.marked = true;
        }
        crate::shared::links::guard(
            TextView::new(&self.state)
                .markdown_extensions(crate::shared::rendered_markdown::refmd_markdown_extensions()),
        )
    }
}
