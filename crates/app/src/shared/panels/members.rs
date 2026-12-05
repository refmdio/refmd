//! The members of a workspace: inviting by email, confirming an account's
//! identity by its safety number before adding it, changing roles, removing
//! members, and leaving (sync, section 11.3).

use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::backend::settle;
use crate::shared::manage::{InvitationItem, Invited, Manage, MemberItem, Members};
use crate::shared::model::ItemId;

pub enum MembersEvent {
    /// This account left the workspace.
    Left,
}

/// An account waiting for the user to compare its safety number.
#[derive(Clone)]
struct Confirming {
    email: String,
    account: ItemId,
    role: ItemId,
    safety_number: Option<String>,
}

pub struct MembersPanel<B: Manage> {
    backend: Rc<B>,
    workspace: ItemId,
    members: Members,
    accepted: Vec<InvitationItem>,
    selected: Option<ItemId>,
    email: Entity<InputState>,
    invite_role: Option<ItemId>,
    confirming: Option<Confirming>,
    message: Option<(SharedString, bool)>,
    busy: bool,
    _subscriptions: Vec<Subscription>,
}

impl<B: Manage> EventEmitter<MembersEvent> for MembersPanel<B> {}

impl<B: Manage> MembersPanel<B> {
    pub fn new(
        backend: Rc<B>,
        workspace: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let email =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("members.email_address")));
        let subscriptions = vec![cx.subscribe_in(&email, window, |this, _, event, _, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.invite(cx);
            }
        })];
        let mut panel = Self {
            backend,
            workspace,
            members: Members::default(),
            accepted: Vec::new(),
            selected: None,
            email,
            invite_role: None,
            confirming: None,
            message: None,
            busy: false,
            _subscriptions: subscriptions,
        };
        panel.refresh(cx);
        panel
    }

    pub fn workspace(&self) -> ItemId {
        self.workspace
    }

    pub fn members(&self) -> &[MemberItem] {
        &self.members.members
    }

    /// Reads the members, roles, and accepted invitations again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.members(self.workspace);
        settle(self, cx, reply, |this, result, cx| {
            match result {
                Ok(members) => {
                    // Invitations default to the Editor role.
                    if this
                        .invite_role
                        .is_none_or(|role| !members.roles.iter().any(|r| r.role == role))
                    {
                        this.invite_role = members
                            .roles
                            .iter()
                            .find(|role| role.name == "Editor")
                            .or_else(|| members.roles.first())
                            .map(|role| role.role);
                    }
                    this.members = members;
                }
                Err(error) => this.message = Some((error.into(), true)),
            }
            cx.notify();
        });
        let workspace = self.workspace;
        let reply = self.backend.accepted_invitations();
        settle(self, cx, reply, move |this, result, cx| {
            this.accepted = result
                .unwrap_or_default()
                .into_iter()
                .filter(|invitation| invitation.workspace == workspace)
                .collect();
            cx.notify();
        });
    }

    fn display_name(&self, member: &MemberItem) -> String {
        if member.you {
            return tr("common.you").to_string();
        }
        member.email.clone().unwrap_or_else(|| {
            let short: String = member.account.0[..3]
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            tr_with("common.account_named", &[("short", &short)]).to_string()
        })
    }

    fn invite(&mut self, cx: &mut Context<Self>) {
        let email = self.email.read(cx).value().trim().to_owned();
        if email.is_empty() {
            self.message = Some((tr("members.enter_email"), true));
            cx.notify();
            return;
        }
        let Some(role) = self.invite_role else {
            return;
        };
        self.busy = true;
        self.message = None;
        cx.notify();
        let reply = self.backend.invite(self.workspace, email.clone(), role);
        settle(self, cx, reply, move |this, result, cx| {
            this.busy = false;
            this.message = Some(match result {
                Ok(Invited::Account {
                    account,
                    safety_number,
                }) => {
                    // The server says which account the address belongs to;
                    // the user confirms its identity before it is added.
                    this.confirming = Some(Confirming {
                        email,
                        account,
                        role,
                        safety_number,
                    });
                    cx.notify();
                    return;
                }
                Ok(Invited::AlreadyMember) => (
                    tr_with("members.already_member", &[("email", &email)]),
                    false,
                ),
                Ok(Invited::Pending) => (tr_with("members.invited", &[("email", &email)]), false),
                Err(error) => (
                    tr_with(
                        "members.invite_failed",
                        &[("email", &email), ("error", &error)],
                    ),
                    true,
                ),
            });
            cx.notify();
        });
    }

    /// Adds the account waiting for confirmation.
    fn confirm(&mut self, cx: &mut Context<Self>) {
        let Some(confirming) = self.confirming.take() else {
            return;
        };
        let reply = self.backend.add_member(
            self.workspace,
            confirming.account,
            confirming.role,
            confirming.email.clone(),
        );
        let email = confirming.email;
        settle(self, cx, reply, move |this, result, cx| {
            this.message = Some(match result {
                Ok(()) => (tr_with("members.added", &[("email", &email)]), false),
                Err(error) => (error.into(), true),
            });
            this.refresh(cx);
        });
    }

    fn settle_invitation(&mut self, invitation: InvitationItem, add: bool, cx: &mut Context<Self>) {
        let email = invitation.email.clone();
        let reply = self.backend.settle_invitation(invitation, add);
        settle(self, cx, reply, move |this, result, cx| {
            this.message = Some(match result {
                Ok(()) if add => (tr_with("members.added", &[("email", &email)]), false),
                Ok(()) => (tr_with("members.declined", &[("email", &email)]), false),
                Err(error) => (error.into(), true),
            });
            this.refresh(cx);
        });
    }

    fn change_role(&mut self, account: ItemId, role: ItemId, cx: &mut Context<Self>) {
        let reply = self
            .backend
            .change_member_role(self.workspace, account, role);
        settle(self, cx, reply, |this, result, cx| {
            if let Err(error) = result {
                this.message = Some((error.into(), true));
            }
            this.refresh(cx);
        });
    }

    fn confirm_remove(&mut self, member: MemberItem, window: &mut Window, cx: &mut Context<Self>) {
        let (title, description, action) = if member.you {
            (
                tr("members.leave_title"),
                tr("members.leave_hint"),
                tr("members.leave"),
            )
        } else {
            let name = self.display_name(&member);
            (
                tr_with("members.remove_title", &[("name", &name)]),
                tr("members.remove_hint"),
                tr("members.remove_from"),
            )
        };
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            let member = member.clone();
            alert
                .title(title.clone())
                .description(description.clone())
                .confirm()
                .ok_text(action.clone())
                .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    let member = member.clone();
                    this.update(cx, |this, cx| this.remove(member, cx)).ok();
                    true
                })
        });
    }

    fn remove(&mut self, member: MemberItem, cx: &mut Context<Self>) {
        let reply = self.backend.remove_member(self.workspace, member.account);
        settle(self, cx, reply, move |this, result, cx| match result {
            Ok(()) if member.you => cx.emit(MembersEvent::Left),
            Ok(()) => {
                this.selected = None;
                this.refresh(cx);
            }
            Err(error) => {
                this.message = Some((error.into(), true));
                cx.notify();
            }
        });
    }

    fn render_identity(&self, email: &str, safety_number: Option<&str>, cx: &App) -> AnyElement {
        let code = safety_number
            .map(str::to_owned)
            .unwrap_or_else(|| tr("members.unavailable").to_string());
        v_flex()
            .gap_2()
            .child(Label::new(tr_with("members.compare_safety", &[("email", email)])).text_sm())
            .child(
                div()
                    .id("safety-number")
                    .role(Role::Status)
                    .aria_label(SharedString::from(code.clone()))
                    .test_support()
                    .p_2()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(code),
            )
            .into_any_element()
    }

    fn render_selected(&self, member: &MemberItem, cx: &mut Context<Self>) -> AnyElement {
        let editable = self.members.can_manage && !member.owner && !member.you;
        let removable = member.you || (self.members.can_manage && !member.owner);
        let account = member.account;
        let target = member.clone();
        v_flex()
            .gap_2()
            .p_3()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .child(Label::new(self.display_name(member)).font_weight(FontWeight::SEMIBOLD))
            .when(editable, |this| {
                this.child(h_flex().id("member-role").gap_1().children(
                    self.members.roles.iter().enumerate().map(|(index, role)| {
                        let id = role.role;
                        let button = Button::new(("member-role-option", index))
                            .small()
                            .label(role.name.clone())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.change_role(account, id, cx);
                            }));
                        if member.role == id {
                            button.primary()
                        } else {
                            button
                        }
                    }),
                ))
            })
            .when(!editable, |this| {
                this.child(
                    Label::new(member.role_name.clone())
                        .text_sm()
                        .text_color(cx.theme().muted_foreground),
                )
            })
            .when(removable, |this| {
                this.child(
                    h_flex().justify_end().child(
                        Button::new("remove-member")
                            .danger()
                            .label(if target.you {
                                tr("members.leave")
                            } else {
                                tr("members.remove_from")
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.confirm_remove(target.clone(), window, cx)
                            })),
                    ),
                )
            })
            .into_any_element()
    }
}

impl<B: Manage> Render for MembersPanel<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let selected = self.selected.and_then(|selected| {
            self.members
                .members
                .iter()
                .find(|member| member.account == selected)
                .cloned()
        });
        let rows: Vec<AnyElement> = self
            .members
            .members
            .iter()
            .enumerate()
            .map(|(index, member)| {
                let account = member.account;
                let button = Button::new(("member", index))
                    .ghost()
                    .w_full()
                    .justify_start()
                    .label(format!(
                        "{} · {}",
                        self.display_name(member),
                        member.role_name
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = Some(account);
                        cx.notify();
                    }));
                if self.selected == Some(account) {
                    button.primary().into_any_element()
                } else {
                    button.into_any_element()
                }
            })
            .collect();
        let can_manage = self.members.can_manage;
        v_flex()
            .id("members-panel")
            .test_support()
            .w_full()
            .min_w_0()
            .gap_4()
            .when(can_manage, |this| {
                this.child(
                    v_flex()
                        .gap_2()
                        .child(
                            Label::new(tr("members.invite_by_email"))
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                        .child(
                            Input::new(&self.email)
                                .id("invite-email")
                                .aria_label(tr("members.email_address")),
                        )
                        .child(h_flex().id("invite-role").gap_1().children(
                            self.members.roles.iter().enumerate().map(|(index, role)| {
                                let id = role.role;
                                let button = Button::new(("invite-role-option", index))
                                    .small()
                                    .label(role.name.clone())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.invite_role = Some(id);
                                        cx.notify();
                                    }));
                                if self.invite_role == Some(id) {
                                    button.primary()
                                } else {
                                    button
                                }
                            }),
                        ))
                        .child(
                            h_flex().justify_end().child(
                                Button::new("invite-member")
                                    .primary()
                                    .label(tr("members.invite"))
                                    .loading(self.busy)
                                    .on_click(cx.listener(|this, _, _, cx| this.invite(cx))),
                            ),
                        ),
                )
            })
            .when_some(self.confirming.clone(), |this, confirming| {
                this.child(
                    v_flex()
                        .gap_2()
                        .p_3()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(
                            Label::new(tr_with(
                                "members.confirm_email",
                                &[("email", &confirming.email)],
                            ))
                            .font_weight(FontWeight::SEMIBOLD),
                        )
                        .child(self.render_identity(
                            &confirming.email,
                            confirming.safety_number.as_deref(),
                            cx,
                        ))
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("cancel-invite")
                                        .ghost()
                                        .label(tr("common.cancel"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.confirming = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("confirm-invite")
                                        .primary()
                                        .label(tr("members.add_to_workspace"))
                                        .on_click(cx.listener(|this, _, _, cx| this.confirm(cx))),
                                ),
                        ),
                )
            })
            .when(can_manage && !self.accepted.is_empty(), |this| {
                this.child(
                    v_flex()
                        .gap_2()
                        .child(Label::new(tr("members.waiting")).font_weight(FontWeight::SEMIBOLD))
                        .children(self.accepted.iter().enumerate().map(|(index, invitation)| {
                            let add = invitation.clone();
                            let decline = invitation.clone();
                            v_flex()
                                .id(("accepted", index))
                                .gap_2()
                                .p_3()
                                .rounded(cx.theme().radius)
                                .border_1()
                                .border_color(cx.theme().border)
                                .child(Label::new(tr_with(
                                    "members.created_account",
                                    &[("email", &invitation.email)],
                                )))
                                .child(self.render_identity(
                                    &invitation.email,
                                    invitation.safety_number.as_deref(),
                                    cx,
                                ))
                                .child(
                                    h_flex()
                                        .justify_end()
                                        .gap_2()
                                        .child(
                                            Button::new(("decline-invited", index))
                                                .ghost()
                                                .label(tr("members.decline"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.settle_invitation(
                                                        decline.clone(),
                                                        false,
                                                        cx,
                                                    )
                                                })),
                                        )
                                        .child(
                                            Button::new(("add-invited", index))
                                                .primary()
                                                .label(tr("members.add_to_workspace"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.settle_invitation(add.clone(), true, cx)
                                                })),
                                        ),
                                )
                        })),
                )
            })
            .when_some(self.message.clone(), |this, (message, error)| {
                this.child(
                    div()
                        .id("members-message")
                        .role(Role::Status)
                        .aria_label(message.clone())
                        .test_support()
                        .text_color(if error { cx.theme().danger } else { muted })
                        .child(message),
                )
            })
            .child(
                v_flex()
                    .gap_1()
                    .child(Label::new(tr("members.members")).font_weight(FontWeight::SEMIBOLD))
                    .children(rows),
            )
            .when_some(selected, |this, member| {
                this.child(self.render_selected(&member, cx))
            })
    }
}
