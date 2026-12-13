//! The trash of a workspace: restoring documents and folders, and deleting
//! them permanently for every member, one by one or by emptying the trash
//! (F-ORG-5; sync, section 8.4).

use crate::shared::theme_parts::alert_part;
use crate::shared::theme_parts::{Themed as _, panel_chain};
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::{
    ActiveTheme as _, IconName, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::backend::settle;
use crate::shared::manage::Manage;
use crate::shared::model::{DocumentItem, ItemId};
use crate::shared::text::display_title;

pub enum TrashEvent {
    /// Something was restored or deleted; the lists change.
    Changed,
}

pub struct TrashView<B: Manage> {
    backend: Rc<B>,
    workspace: ItemId,
    items: Vec<DocumentItem>,
    can_purge: bool,
    message: Option<(SharedString, bool)>,
}

impl<B: Manage> EventEmitter<TrashEvent> for TrashView<B> {}

impl<B: Manage> TrashView<B> {
    pub fn new(backend: Rc<B>, workspace: ItemId, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            backend,
            workspace,
            items: Vec::new(),
            can_purge: false,
            message: None,
        };
        view.refresh(cx);
        view
    }

    #[cfg(any(not(target_arch = "wasm32"), test))]
    pub fn workspace(&self) -> ItemId {
        self.workspace
    }

    #[cfg(test)]
    pub fn items(&self) -> &[DocumentItem] {
        &self.items
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.trashed(self.workspace);
        settle(self, cx, reply, |this, result, cx| {
            match result {
                Ok(items) => this.items = items,
                Err(error) => this.message = Some((error.into(), true)),
            }
            cx.notify();
        });
        let reply = self.backend.can_purge(self.workspace);
        settle(self, cx, reply, |this, result, cx| {
            this.can_purge = result.unwrap_or(false);
            cx.notify();
        });
    }

    fn restore(&mut self, resource: ItemId, cx: &mut Context<Self>) {
        let reply = self.backend.restore(self.workspace, resource);
        settle(self, cx, reply, |this, result, cx| {
            if let Err(error) = result {
                this.message = Some((error.into(), true));
            }
            cx.emit(TrashEvent::Changed);
            this.refresh(cx);
        });
    }

    fn confirm_purge(&mut self, item: DocumentItem, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let title = tr_with("tree.purge_title", &[("name", &display_title(&item.title))]);
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                let resource = item.resource;
                alert
                    .title(title.clone())
                    .description(tr("tree.purge_hint"))
                    .confirm()
                    .ok_text(tr("tree.purge"))
                    .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |this, cx| this.purge(resource, cx)).ok();
                        true
                    })
            }),
        );
    }

    /// The items to delete to empty the trash: those not beneath a folder
    /// that is in the trash too, which takes them with it.
    fn roots(&self) -> Vec<ItemId> {
        self.items
            .iter()
            .filter(|item| {
                item.parent
                    .is_none_or(|parent| !self.items.iter().any(|other| other.resource == parent))
            })
            .map(|item| item.resource)
            .collect()
    }

    /// Asks before deleting everything in the trash for every member.
    pub fn confirm_empty(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let description = crate::i18n::count("tree.empty_trash_hint", self.items.len());
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                alert
                    .title(tr("tree.empty_trash_title"))
                    .description(description.clone())
                    .confirm()
                    .ok_text(tr("tree.empty_trash"))
                    .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |this, cx| this.empty(cx)).ok();
                        true
                    })
            }),
        );
    }

    /// Deletes everything in the trash for every member.
    pub fn empty(&mut self, cx: &mut Context<Self>) {
        let roots = self.roots();
        let (backend, workspace) = (self.backend.clone(), self.workspace);
        cx.spawn(async move |this, cx| {
            let mut failed = None;
            for resource in roots {
                if let Err(error) = backend.purge(workspace, resource).await {
                    failed = Some(error);
                    break;
                }
            }
            this.update(cx, |this, cx| {
                if let Some(error) = failed {
                    this.message = Some((error.into(), true));
                }
                cx.emit(TrashEvent::Changed);
                this.refresh(cx);
            })
            .ok();
        })
        .detach();
    }

    fn purge(&mut self, resource: ItemId, cx: &mut Context<Self>) {
        let reply = self.backend.purge(self.workspace, resource);
        settle(self, cx, reply, |this, result, cx| {
            if let Err(error) = result {
                this.message = Some((error.into(), true));
            }
            cx.emit(TrashEvent::Changed);
            this.refresh(cx);
        });
    }
}

impl<B: Manage> Render for TrashView<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        // A page of the workspace's dialog, under the page's own heading
        // and within its padding.
        v_flex()
            .id("trash")
            .themed(&panel_chain(false), cx)
            .test_support()
            .w_full()
            .gap_3()
            .child(
                Label::new(tr("tree.trash_hint"))
                    .text_sm()
                    .text_color(muted),
            )
            .when(self.can_purge && !self.items.is_empty(), |this| {
                this.child(
                    h_flex().child(
                        Button::new("empty-trash")
                            .small()
                            .danger()
                            .label(tr("tree.empty_trash_ellipsis"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.confirm_empty(window, cx)),
                            ),
                    ),
                )
            })
            .when(self.items.is_empty(), |this| {
                this.child(
                    Label::new(tr("tree.trash_empty"))
                        .text_sm()
                        .text_color(muted),
                )
            })
            .children(self.items.iter().enumerate().map(|(index, item)| {
                let resource = item.resource;
                let target = item.clone();
                h_flex()
                    .id(("trashed", index))
                    .gap_2()
                    .child(gpui_kit::component::Icon::new(if item.is_folder() {
                        IconName::Folder
                    } else {
                        IconName::FileText
                    }))
                    .child(div().flex_1().child(display_title(&item.title)))
                    .child(
                        Button::new(("restore-document", index))
                            .small()
                            .label(tr("tree.restore"))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.restore(resource, cx)),
                            ),
                    )
                    .when(self.can_purge, |this| {
                        this.child(
                            Button::new(("purge-document", index))
                                .small()
                                .ghost()
                                .label(tr("tree.purge"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.confirm_purge(target.clone(), window, cx)
                                })),
                        )
                    })
            }))
            .when_some(self.message.clone(), |this, (message, error)| {
                this.child(
                    div()
                        .id("trash-message")
                        .role(Role::Status)
                        .aria_label(message.clone())
                        .test_support()
                        .text_color(if error { cx.theme().danger } else { muted })
                        .child(message),
                )
            })
    }
}
