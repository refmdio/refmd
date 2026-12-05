//! The members of a workspace: inviting by email address, confirming an
//! account's identity by its safety number before adding it, changing roles,
//! removing members, leaving, and the workspace's settings (sync, section
//! 11.3).

use crate::shared::theme_parts::alert_part;
use crate::shared::theme_parts::{
    PINNED_MONO, SafeTone, Themed as _, panel_chain, protected_surface, safe_text,
};
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::backend::settle;
use crate::shared::manage::{
    InvitationItem, Invited, Manage, MemberItem, Retention, RoleItem, WorkspaceSettings,
};
use crate::shared::model::ItemId;

pub enum MembersEvent {
    /// This account left the workspace.
    Left,
}

/// An account found for an invited address, waiting for the user to
/// compare its safety number.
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
    members: Vec<MemberItem>,
    /// Assignable roles, from most to least access.
    roles: Vec<RoleItem>,
    can_manage: bool,
    can_configure: bool,
    selected: Option<ItemId>,
    email: Entity<InputState>,
    settings_name: Entity<InputState>,
    trash_days: Entity<InputState>,
    history_days: Entity<InputState>,
    retention: Retention,
    /// What the client adds below the settings, such as the plugins the
    /// workspace recommends.
    extra: Option<AnyView>,
    invite_role: usize,
    message: Option<(SharedString, bool)>,
    confirming: Option<Confirming>,
    /// Invited addresses that created accounts, waiting for confirmation.
    accepted: Vec<InvitationItem>,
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
        let email = cx.new(|cx| InputState::new(window, cx).placeholder("name@example.com"));
        let settings_name = cx.new(|cx| InputState::new(window, cx));
        let trash_days = cx.new(|cx| InputState::new(window, cx));
        let history_days = cx.new(|cx| InputState::new(window, cx));
        let subscription = cx.subscribe_in(&email, window, |this, _, event, _, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.invite(cx);
            }
        });
        let mut panel = Self {
            backend,
            workspace,
            members: Vec::new(),
            roles: Vec::new(),
            can_manage: false,
            can_configure: false,
            selected: None,
            email,
            settings_name,
            trash_days,
            history_days,
            retention: Retention::default(),
            extra: None,
            invite_role: 0,
            message: None,
            confirming: None,
            accepted: Vec::new(),
            busy: false,
            _subscriptions: vec![subscription],
        };
        panel.refresh(cx);
        panel.load_settings(window, cx);
        panel
    }

    /// Shows `view` below the workspace's settings.
    pub fn set_extra(&mut self, view: AnyView, cx: &mut Context<Self>) {
        self.extra = Some(view);
        cx.notify();
    }

    pub fn workspace(&self) -> ItemId {
        self.workspace
    }

    pub fn members(&self) -> &[MemberItem] {
        &self.members
    }

    /// The account waiting for identity confirmation, if any.
    pub fn confirming(&self) -> Option<ItemId> {
        self.confirming
            .as_ref()
            .map(|confirming| confirming.account)
    }

    pub fn accepted(&self) -> &[InvitationItem] {
        &self.accepted
    }

    pub fn message(&self) -> Option<&str> {
        self.message.as_ref().map(|(message, _)| message.as_ref())
    }

    /// Reads the members, roles, and accepted invitations again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.members(self.workspace);
        settle(self, cx, reply, |this, result, cx| {
            let Ok(members) = result else {
                return;
            };
            let mut roles = members.roles;
            // The usual order, from most to least access.
            let rank = |name: &str| match name {
                "Admin" => 0,
                "Editor" => 1,
                "Viewer" => 2,
                _ => 3,
            };
            roles.sort_by(|a, b| rank(&a.name).cmp(&rank(&b.name)).then(a.name.cmp(&b.name)));
            if this.roles.is_empty() {
                this.invite_role = roles
                    .iter()
                    .position(|role| role.name == "Editor")
                    .unwrap_or(0);
            }
            this.roles = roles;
            this.members = members.members;
            this.can_manage = members.can_manage;
            this.can_configure = members.can_configure;
            if this
                .selected
                .is_some_and(|selected| !this.members.iter().any(|m| m.account == selected))
            {
                this.selected = None;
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

    /// Fills the settings fields with the workspace's settings.
    fn load_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reply = self.backend.retention();
        settle(self, cx, reply, |this, result, cx| {
            if let Ok(retention) = result {
                this.retention = retention;
                cx.notify();
            }
        });
        let reply = self.backend.workspace_settings(self.workspace);
        crate::shared::backend::settle_in(self, window, cx, reply, |this, result, window, cx| {
            let Ok(Some(settings)) = result else {
                return;
            };
            this.settings_name
                .update(cx, |input, cx| input.set_value(settings.name, window, cx));
            this.trash_days.update(cx, |input, cx| {
                input.set_value(settings.trash_days.to_string(), window, cx)
            });
            this.history_days.update(cx, |input, cx| {
                input.set_value(settings.history_days.to_string(), window, cx)
            });
        });
    }

    fn display_name(&self, member: &MemberItem) -> String {
        if member.you {
            return tr("common.you").to_string();
        }
        member.email.clone().unwrap_or_else(|| {
            let short: String = member.account.0[..3]
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect();
            tr_with("common.account_named", &[("short", &short)]).to_string()
        })
    }

    fn invite(&mut self, cx: &mut Context<Self>) {
        let email = self.email.read(cx).value().trim().to_lowercase();
        if !email.contains('@') || email.starts_with('@') || email.ends_with('@') {
            self.message = Some((tr("members.enter_email"), true));
            cx.notify();
            return;
        }
        let Some(role) = self.roles.get(self.invite_role).map(|role| role.role) else {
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
                    if this.members.iter().any(|member| member.account == account) {
                        (
                            tr_with("members.already_member", &[("email", &email)]),
                            false,
                        )
                    } else {
                        // The server says which account the address belongs
                        // to; the user confirms its identity before it is
                        // added.
                        this.confirming = Some(Confirming {
                            email,
                            account,
                            role,
                            safety_number,
                        });
                        this.refresh(cx);
                        return;
                    }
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
            this.refresh(cx);
        });
    }

    /// Adds the account waiting for confirmation, after the user compared
    /// the safety number.
    fn confirm(&mut self, cx: &mut Context<Self>) {
        let Some(confirming) = self.confirming.take() else {
            return;
        };
        let email = confirming.email.clone();
        let reply = self.backend.add_member(
            self.workspace,
            confirming.account,
            confirming.role,
            confirming.email,
        );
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

    /// The identity check of an account: its safety number and what to do
    /// with it.
    fn render_identity(&self, email: &str, safety_number: Option<&str>, cx: &App) -> AnyElement {
        let code = safety_number
            .map(str::to_owned)
            .unwrap_or_else(|| tr("members.unavailable").to_string());
        v_flex()
            .gap_2()
            .child(
                safe_text(
                    tr_with("members.compare_safety", &[("email", email)]),
                    SafeTone::Normal,
                    cx,
                )
                .text_sm(),
            )
            .child(
                // A safety number: a protected part (themes section 8).
                protected_surface(true, cx)
                    .id("safety-number")
                    .role(Role::Status)
                    .aria_label(SharedString::from(code.clone()))
                    .test_support()
                    .p_2()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .font_family(PINNED_MONO)
                    .child(code),
            )
            .into_any_element()
    }

    /// Saves the workspace's name and retention periods.
    fn save_settings(&mut self, cx: &mut Context<Self>) {
        let number = |input: &Entity<InputState>, cx: &App| {
            input.read(cx).value().trim().parse::<u32>().ok()
        };
        let retention = self.retention;
        let (Some(trash), Some(history)) =
            (number(&self.trash_days, cx), number(&self.history_days, cx))
        else {
            self.message = Some((tr("members.enter_retention"), true));
            cx.notify();
            return;
        };
        if !retention.trash_days.contains(trash) || !retention.history_days.contains(history) {
            self.message = Some((
                tr_with(
                    "members.retention_limits",
                    &[
                        ("trash_min", &retention.trash_days.min.to_string()),
                        ("trash_max", &retention.trash_days.max.to_string()),
                        ("history_min", &retention.history_days.min.to_string()),
                        ("history_max", &retention.history_days.max.to_string()),
                    ],
                ),
                true,
            ));
            cx.notify();
            return;
        }
        let settings = WorkspaceSettings {
            name: self.settings_name.read(cx).value().trim().to_owned(),
            trash_days: trash,
            history_days: history,
        };
        let reply = self
            .backend
            .save_workspace_settings(self.workspace, settings);
        settle(self, cx, reply, |this, result, cx| {
            this.message = Some(match result {
                Ok(()) => (tr("members.settings_saved"), false),
                Err(error) => (error.into(), true),
            });
            this.refresh(cx);
        });
    }

    fn render_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let retention = self.retention;
        let field =
            |label: SharedString, hint: String, input: &Entity<InputState>, id: &'static str| {
                v_flex()
                    .gap_1()
                    .child(Label::new(label.clone()).text_sm())
                    .child(Input::new(input).id(id).aria_label(label))
                    .child(
                        Label::new(hint)
                            .text_xs()
                            .text_color(cx.theme().muted_foreground),
                    )
            };
        v_flex()
            .gap_2()
            .child(crate::shared::workbench::section_heading(
                "heading-members-settings",
                tr("members.settings"),
            ))
            .child(
                v_flex()
                    .gap_1()
                    .child(Label::new(tr("members.name")).text_sm())
                    .child(
                        Input::new(&self.settings_name)
                            .id("workspace-name")
                            .aria_label(tr("members.name")),
                    ),
            )
            .child(
                h_flex()
                    .gap_3()
                    .items_start()
                    .child(field(
                        tr("members.trash_days"),
                        tr_with(
                            "members.day_range",
                            &[
                                ("min", &retention.trash_days.min.to_string()),
                                ("max", &retention.trash_days.max.to_string()),
                            ],
                        )
                        .to_string(),
                        &self.trash_days,
                        "trash-days",
                    ))
                    .child(field(
                        tr("members.history_days"),
                        tr_with(
                            "members.day_range",
                            &[
                                ("min", &retention.history_days.min.to_string()),
                                ("max", &retention.history_days.max.to_string()),
                            ],
                        )
                        .to_string(),
                        &self.history_days,
                        "history-days",
                    )),
            )
            .child(
                h_flex().justify_end().child(
                    Button::new("save-settings")
                        .label(tr("members.save_settings"))
                        .on_click(cx.listener(|this, _, _, cx| this.save_settings(cx))),
                ),
            )
            .children(self.extra.clone())
            .into_any_element()
    }

    fn change_role(&mut self, account: ItemId, role: ItemId, cx: &mut Context<Self>) {
        let reply = self
            .backend
            .change_member_role(self.workspace, account, role);
        settle(self, cx, reply, |this, result, cx| {
            this.message = result.err().map(|error| (error.into(), true));
            this.refresh(cx);
        });
    }

    fn remove(&mut self, member: MemberItem, cx: &mut Context<Self>) {
        let reply = self.backend.remove_member(self.workspace, member.account);
        settle(self, cx, reply, move |this, result, cx| match result {
            Ok(()) if member.you => cx.emit(MembersEvent::Left),
            Ok(()) => {
                this.message = None;
                this.refresh(cx);
            }
            Err(error) => {
                this.message = Some((error.into(), true));
                this.refresh(cx);
            }
        });
    }

    fn confirm_remove(&mut self, member: MemberItem, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.display_name(&member);
        let this = cx.entity().downgrade();
        let leaving = member.you;
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                let member = member.clone();
                let (title, description, action) = if leaving {
                    (
                        tr("members.leave_title"),
                        tr("members.leave_hint"),
                        tr("members.leave"),
                    )
                } else {
                    (
                        tr_with("members.remove_title", &[("name", &name)]),
                        tr("members.remove_hint"),
                        tr("common.remove"),
                    )
                };
                alert
                    .title(title)
                    .description(description)
                    .confirm()
                    .ok_text(action)
                    .ok_variant(ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        let member = member.clone();
                        this.update(cx, |this, cx| this.remove(member, cx)).ok();
                        true
                    })
            }),
        );
    }

    fn render_selected(&self, member: &MemberItem, cx: &mut Context<Self>) -> AnyElement {
        let current = self.roles.iter().position(|role| role.role == member.role);
        let editable = self.can_manage && !member.owner && !member.you;
        let account = member.account;
        let removable = member.you || (self.can_manage && !member.owner);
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
                    self.roles.iter().enumerate().map(|(index, role)| {
                        let role = role.clone();
                        Button::new(("member-role-option", index))
                            .small()
                            .label(role.name.clone())
                            .selected(current == Some(index))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.change_role(account, role.role, cx);
                            }))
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
        let selected = self
            .selected
            .and_then(|selected| self.members.iter().find(|m| m.account == selected).cloned());
        let rows: Vec<AnyElement> = self
            .members
            .iter()
            .enumerate()
            .map(|(index, member)| {
                let account = member.account;
                let name = self.display_name(member);
                crate::shared::workbench::list_row(
                    ("member", index),
                    None,
                    name,
                    Some(member.role_name.clone().into()),
                    cx,
                )
                .selected(self.selected == Some(account))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected = Some(account);
                    cx.notify();
                }))
                .into_any_element()
            })
            .collect();
        let roles = self.roles.clone();
        v_flex()
            .id("members-panel")
            // Holds codes, safety numbers, or permission prompts: a protected
            // part (themes section 8).
            .themed(&panel_chain(true), cx)
            .test_support()
            .children(super::offline_notice(self.backend.connected(), cx))
            .w_full()
            .min_w_0()
            .gap_4()
            .when(self.can_manage, |this| {
                this.child(
                    v_flex()
                        .gap_2()
                        .child(crate::shared::workbench::section_heading(
                            "heading-members-invite-by-email",
                            tr("members.invite_by_email"),
                        ))
                        .child(
                            Input::new(&self.email)
                                .id("invite-email")
                                .aria_label(tr("members.email_address")),
                        )
                        .child(
                            h_flex()
                                .gap_3()
                                .flex_wrap()
                                .child(Label::new(tr("members.role")).text_sm())
                                .child(
                                    RadioGroup::horizontal("invite-role")
                                        .selected_index(Some(self.invite_role))
                                        .children(roles.iter().enumerate().map(|(index, role)| {
                                            Radio::new(("invite-role-option", index))
                                                .label(role.name.clone())
                                        }))
                                        .on_change(cx.listener(|this, index: &usize, _, cx| {
                                            this.invite_role = *index;
                                            cx.notify();
                                        })),
                                ),
                        )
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
            .when(self.can_manage && !self.accepted.is_empty(), |this| {
                this.child(
                    v_flex()
                        .gap_2()
                        .child(crate::shared::workbench::section_heading(
                            "heading-members-waiting",
                            tr("members.waiting"),
                        ))
                        .children(self.accepted.iter().enumerate().map(|(index, invitation)| {
                            let (add, decline) = (invitation.clone(), invitation.clone());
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
                    .child(crate::shared::workbench::section_heading(
                        "heading-members-members",
                        tr("members.members"),
                    ))
                    .children(rows),
            )
            .when_some(selected, |this, member| {
                this.child(self.render_selected(&member, cx))
            })
            // Settings change rarely, so they follow the members.
            .when(self.can_configure, |this| {
                this.child(self.render_settings(cx))
            })
    }
}
