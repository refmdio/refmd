//! Workspace-wide overview of all active share links and published web pages,
//! allowing members to audit and revoke external access in one place.

use std::collections::BTreeMap;
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::backend::settle;
use crate::shared::manage::{LinkItem, Manage, ShareLevel, WorkspacePublicationItem};
use crate::shared::model::ItemId;
use crate::shared::theme_parts::{Themed as _, alert_part, panel_chain};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditExpiry {
    Keep,
    Never,
    Days(u64),
}

pub struct WorkspaceSharingPanel<B: Manage> {
    backend: Rc<B>,
    workspace: ItemId,
    links: Vec<LinkItem>,
    can_share: bool,
    editing_link: Option<ItemId>,
    edit_expiry: EditExpiry,
    edit_guest_limit: Option<Entity<InputState>>,
    publications: Vec<WorkspacePublicationItem>,
    titles: BTreeMap<ItemId, String>,
    message: Option<(SharedString, bool)>,
}

impl<B: Manage> WorkspaceSharingPanel<B> {
    pub fn new(backend: Rc<B>, workspace: ItemId, cx: &mut Context<Self>) -> Self {
        let mut panel = Self {
            backend,
            workspace,
            links: Vec::new(),
            can_share: false,
            editing_link: None,
            edit_expiry: EditExpiry::Never,
            edit_guest_limit: None,
            publications: Vec::new(),
            titles: BTreeMap::new(),
            message: None,
        };
        panel.refresh(cx);
        panel
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let workspace = self.workspace;
        let docs_reply = self.backend.documents(workspace);
        settle(self, cx, docs_reply, |this, result, cx| {
            if let Ok(docs) = result {
                this.titles = docs
                    .into_iter()
                    .map(|doc| (doc.resource, doc.title))
                    .collect();
                cx.notify();
            }
        });

        let links_reply = self.backend.share_links(workspace);
        settle(self, cx, links_reply, |this, result, cx| {
            if let Ok(links) = result {
                this.links = links.links;
                this.can_share = links.can_share;
                cx.notify();
            }
        });

        let pubs_reply = self.backend.workspace_publications(workspace);
        settle(self, cx, pubs_reply, |this, result, cx| {
            if let Ok(publications) = result {
                this.publications = publications;
                cx.notify();
            }
        });
    }

    fn resource_title(&self, resource: ItemId) -> String {
        self.titles
            .get(&resource)
            .filter(|title| !title.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| crate::shared::text::short_id(&resource.0))
    }

    fn level_label(level: ShareLevel) -> SharedString {
        match level {
            ShareLevel::View => tr("share.level_view"),
            ShareLevel::Comment => tr("share.level_comment"),
            ShareLevel::Edit => tr("share.level_edit"),
        }
    }

    fn copy_link(&mut self, link: ItemId, cx: &mut Context<Self>) {
        let reply = self.backend.share_link_url(self.workspace, link);
        settle(self, cx, reply, |this, result, cx| {
            match result {
                Ok(Some(url)) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(url));
                    this.message = Some((tr("share.link_copied"), false));
                }
                Ok(None) => {
                    this.message = Some((tr("workspace_sharing.link_secret_unavailable"), true));
                }
                Err(error) => this.message = Some((error.into(), true)),
            }
            cx.notify();
        });
    }

    fn start_edit_link(&mut self, link: &LinkItem, window: &mut Window, cx: &mut Context<Self>) {
        let current_limit = link.guest_limit.map(|n| n.to_string()).unwrap_or_default();
        self.editing_link = Some(link.link);
        self.edit_expiry = if link.expires.is_some() {
            EditExpiry::Keep
        } else {
            EditExpiry::Never
        };
        let input = self
            .edit_guest_limit
            .get_or_insert_with(|| {
                cx.new(|cx| InputState::new(window, cx).placeholder(tr("share.guest_limit_none")))
            })
            .clone();
        input.update(cx, |state, cx| state.set_value(current_limit, window, cx));
        self.message = None;
        cx.notify();
    }

    fn save_edit_link(&mut self, link_id: ItemId, cx: &mut Context<Self>) {
        let Some(existing) = self.links.iter().find(|item| item.link == link_id).cloned() else {
            self.editing_link = None;
            cx.notify();
            return;
        };
        let guest_limit = if existing.invitee_name.is_some() {
            Some(1)
        } else {
            let raw = self
                .edit_guest_limit
                .as_ref()
                .map(|input| input.read(cx).value().trim().to_owned())
                .unwrap_or_default();
            if raw.is_empty() {
                None
            } else {
                match raw.parse::<u32>() {
                    Ok(n) if (1..=10_000).contains(&n) => Some(n),
                    _ => {
                        self.message = Some((tr("share.invalid_guest_limit"), true));
                        cx.notify();
                        return;
                    }
                }
            }
        };
        let expires = match self.edit_expiry {
            EditExpiry::Keep => existing.expires,
            EditExpiry::Never => None,
            EditExpiry::Days(days) => {
                let now = super::super::text::now_millis();
                Some(now.saturating_add(days.saturating_mul(86_400_000)))
            }
        };
        let reply = self
            .backend
            .change_share_link(self.workspace, link_id, expires, guest_limit);
        settle(self, cx, reply, |this, result, cx| match result {
            Ok(()) => {
                this.editing_link = None;
                this.message = Some((tr("share.link_updated"), false));
                this.refresh(cx);
            }
            Err(error) => {
                this.message = Some((error.into(), true));
                cx.notify();
            }
        });
    }

    fn confirm_revoke_link(
        &mut self,
        link: ItemId,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                alert
                    .title(tr_with(
                        "workspace_sharing.revoke_link_title",
                        &[("name", &title)],
                    ))
                    .description(tr("workspace_sharing.revoke_link_hint"))
                    .confirm()
                    .ok_text(tr("share.revoke"))
                    .ok_variant(ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            let reply = this.backend.revoke_share_link(this.workspace, link);
                            settle(this, cx, reply, |this, result, cx| {
                                this.message = Some(match result {
                                    Ok(()) => (tr("workspace_sharing.link_revoked"), false),
                                    Err(error) => (error.into(), true),
                                });
                                this.refresh(cx);
                            });
                        })
                        .ok();
                        true
                    })
            }),
        );
    }

    fn confirm_withdraw_publication(
        &mut self,
        resource: ItemId,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                alert
                    .title(tr_with(
                        "workspace_sharing.withdraw_title",
                        &[("name", &title)],
                    ))
                    .description(tr("workspace_sharing.withdraw_hint"))
                    .confirm()
                    .ok_text(tr("share.withdraw"))
                    .ok_variant(ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            let reply = this.backend.withdraw_publication(this.workspace, resource);
                            settle(this, cx, reply, |this, result, cx| {
                                this.message = Some(match result {
                                    Ok(()) => (tr("share.withdrawn"), false),
                                    Err(error) => (error.into(), true),
                                });
                                this.refresh(cx);
                            });
                        })
                        .ok();
                        true
                    })
            }),
        );
    }
}

impl<B: Manage> Render for WorkspaceSharingPanel<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;

        let link_rows: Vec<AnyElement> = self
            .links
            .iter()
            .enumerate()
            .map(|(idx, link)| {
                let title = self.resource_title(link.resource);
                let link_id = link.link;
                let mut meta = vec![Self::level_label(link.level).to_string()];
                if let Some(guest) = &link.invitee_name {
                    meta.push(guest.clone());
                }
                if let Some(limit) = link.guest_limit {
                    meta.push(
                        tr_with(
                            "workspace_sharing.guest_limit",
                            &[("n", &limit.to_string())],
                        )
                        .to_string(),
                    );
                }
                let detail = meta.join(" · ");
                let title_for_revoke = title.clone();
                let is_editing = self.editing_link == Some(link_id);
                let link_for_edit = link.clone();
                let is_named = link.invitee_name.is_some();
                let has_existing_expiry = link.expires.is_some();
                let row = h_flex()
                    .id(("ws-share-link", idx))
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .py_1()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(Label::new(title).text_sm())
                            .child(Label::new(detail).text_xs().text_color(muted)),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .when(link.has_secret, |this| {
                                this.child(
                                    Button::new(("ws-copy-link", idx))
                                        .ghost()
                                        .small()
                                        .label(tr("common.copy"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.copy_link(link_id, cx)
                                        })),
                                )
                            })
                            .when(self.can_share && !is_editing, |this| {
                                this.child(
                                    Button::new(("ws-edit-link", idx))
                                        .ghost()
                                        .small()
                                        .label(tr("common.edit"))
                                        .disabled(!self.backend.connected())
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.start_edit_link(&link_for_edit, window, cx)
                                        })),
                                )
                            })
                            .child(
                                Button::new(("ws-revoke-link", idx))
                                    .ghost()
                                    .small()
                                    .label(tr("share.revoke"))
                                    .disabled(!self.backend.connected())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.confirm_revoke_link(
                                            link_id,
                                            title_for_revoke.clone(),
                                            window,
                                            cx,
                                        )
                                    })),
                            ),
                    );
                v_flex()
                    .gap_1()
                    .child(row)
                    .when(is_editing, |this| {
                        let mut expiry_choices: Vec<(EditExpiry, SharedString)> = Vec::new();
                        if has_existing_expiry {
                            expiry_choices.push((EditExpiry::Keep, tr("share.keep_expiry")));
                        }
                        expiry_choices.push((EditExpiry::Never, tr("share.expires_never")));
                        expiry_choices.push((EditExpiry::Days(1), tr("share.expires_day")));
                        expiry_choices.push((EditExpiry::Days(7), tr("share.expires_week")));
                        expiry_choices.push((EditExpiry::Days(30), tr("share.expires_month")));
                        let selected = self.edit_expiry;
                        this.child(
                            v_flex()
                                .id(("ws-edit-share-link-form", idx))
                                .gap_2()
                                .p_3()
                                .rounded(theme.radius)
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.secondary.opacity(0.2))
                                .child(
                                    v_flex()
                                        .gap_1()
                                        .child(
                                            Label::new(tr("share.expiry"))
                                                .text_xs()
                                                .text_color(muted),
                                        )
                                        .child(h_flex().gap_1().flex_wrap().children(
                                            expiry_choices.into_iter().enumerate().map(
                                                |(opt_idx, (choice, label))| {
                                                    let button = Button::new((
                                                        "ws-edit-link-expiry",
                                                        opt_idx,
                                                    ))
                                                    .small()
                                                    .label(label)
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.edit_expiry = choice;
                                                        cx.notify();
                                                    }));
                                                    if selected == choice {
                                                        button.primary()
                                                    } else {
                                                        button.outline()
                                                    }
                                                },
                                            ),
                                        )),
                                )
                                .when(!is_named, |this| {
                                    this.when_some(self.edit_guest_limit.clone(), |this, input| {
                                        this.child(
                                            v_flex()
                                                .gap_1()
                                                .child(
                                                    Label::new(tr("share.guest_limit"))
                                                        .text_xs()
                                                        .text_color(muted),
                                                )
                                                .child(
                                                    Input::new(&input)
                                                        .id("ws-edit-link-guest-limit")
                                                        .aria_label(tr("share.guest_limit")),
                                                ),
                                        )
                                    })
                                })
                                .child(
                                    h_flex()
                                        .justify_end()
                                        .gap_2()
                                        .child(
                                            Button::new("ws-cancel-edit-link")
                                                .small()
                                                .ghost()
                                                .label(tr("common.cancel"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.editing_link = None;
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new("ws-save-edit-link")
                                                .small()
                                                .primary()
                                                .label(tr("common.save"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.save_edit_link(link_id, cx)
                                                })),
                                        ),
                                ),
                        )
                    })
                    .into_any_element()
            })
            .collect();

        let pub_rows: Vec<AnyElement> = self
            .publications
            .iter()
            .enumerate()
            .map(|(idx, pub_item)| {
                let title = if pub_item.title.trim().is_empty() {
                    pub_item.slug.clone()
                } else {
                    pub_item.title.clone()
                };
                let url = pub_item.url.clone();
                let url_for_copy = url.clone();
                let listed = if pub_item.listed {
                    tr("workspace_sharing.listed")
                } else {
                    tr("workspace_sharing.unlisted")
                };
                let resource_id = refmd_web_api::decode_id(&pub_item.resource).map(ItemId);
                let title_for_withdraw = title.clone();
                h_flex()
                    .id(("ws-publication", idx))
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .py_1()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(Label::new(title).text_sm())
                            .child(
                                Label::new(format!("{listed} · {url}"))
                                    .text_xs()
                                    .text_color(muted),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new(("ws-copy-pub", idx))
                                    .ghost()
                                    .small()
                                    .label(tr("common.copy"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            url_for_copy.clone(),
                                        ));
                                        this.message = Some((tr("share.link_copied"), false));
                                        cx.notify();
                                    })),
                            )
                            .when_some(resource_id, |this, res| {
                                this.child(
                                    Button::new(("ws-withdraw-pub", idx))
                                        .ghost()
                                        .small()
                                        .label(tr("share.withdraw"))
                                        .disabled(!self.backend.connected())
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.confirm_withdraw_publication(
                                                res,
                                                title_for_withdraw.clone(),
                                                window,
                                                cx,
                                            )
                                        })),
                                )
                            }),
                    )
                    .into_any_element()
            })
            .collect();

        v_flex()
            .id("workspace-sharing-panel")
            .themed(&panel_chain(true), cx)
            .test_support()
            .children(super::offline_notice(self.backend.connected(), cx))
            .w_full()
            .min_w_0()
            .gap_6()
            .when_some(self.message.clone(), |this, (msg, err)| {
                this.child(
                    div()
                        .id("workspace-sharing-message")
                        .role(Role::Status)
                        .test_support()
                        .text_sm()
                        .text_color(if err { theme.danger } else { muted })
                        .child(msg),
                )
            })
            .child(
                v_flex()
                    .w_full()
                    .p_4()
                    .gap_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .child(crate::shared::workbench::section_heading(
                        "heading-ws-share-links",
                        tr("workspace_sharing.links_heading"),
                    ))
                    .when(link_rows.is_empty(), |this| {
                        this.child(
                            Label::new(tr("workspace_sharing.no_links"))
                                .text_sm()
                                .text_color(muted),
                        )
                    })
                    .children(link_rows),
            )
            .child(
                v_flex()
                    .w_full()
                    .p_4()
                    .gap_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .child(crate::shared::workbench::section_heading(
                        "heading-ws-publications",
                        tr("workspace_sharing.publications_heading"),
                    ))
                    .when(pub_rows.is_empty(), |this| {
                        this.child(
                            Label::new(tr("workspace_sharing.no_publications"))
                                .text_sm()
                                .text_color(muted),
                        )
                    })
                    .children(pub_rows),
            )
    }
}
