//! The members of a workspace: inviting by email address, changing roles,
//! removing members, and leaving.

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
use refmd_engine::Permission;
use refmd_engine::session::api::Invited;
use refmd_engine::{AcceptedInvitation, Id, Intent, MemberSummary};

use super::backend::{Backend, describe, now};
use crate::i18n::{tr, tr_with};

pub enum MembersEvent {
    /// This account left the workspace.
    Left,
}

pub struct MembersPanel {
    backend: Rc<Backend>,
    workspace: Id,
    members: Vec<MemberSummary>,
    /// Assignable roles: identifier and name.
    roles: Vec<(Id, String)>,
    can_manage: bool,
    selected: Option<Id>,
    email: Entity<InputState>,
    /// The workspace's settings, for members holding manage_workspace.
    can_configure: bool,
    settings_name: Entity<InputState>,
    trash_days: Entity<InputState>,
    history_days: Entity<InputState>,
    recommendations: Entity<super::plugins::recommend::RecommendationsPanel>,
    invite_role: usize,
    message: Option<(SharedString, bool)>,
    /// An account found for an invited address, waiting for the member to
    /// confirm its identity: email, account, role.
    confirming: Option<(String, Id, Id)>,
    /// Invited addresses that created accounts, waiting for confirmation.
    accepted: Vec<AcceptedInvitation>,
    busy: bool,
    _task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<MembersEvent> for MembersPanel {}

impl MembersPanel {
    pub fn new(
        backend: Rc<Backend>,
        workspace: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let email = cx.new(|cx| InputState::new(window, cx).placeholder("name@example.com"));
        let (settings_name, trash_days, history_days) = {
            let settings = backend.engine().workspace_settings(workspace);
            let (name, trash, history) = settings
                .map(|settings| {
                    (
                        settings.name,
                        settings.trash_days.to_string(),
                        settings.history_days.to_string(),
                    )
                })
                .unwrap_or_default();
            (
                cx.new(|cx| InputState::new(window, cx).default_value(name)),
                cx.new(|cx| InputState::new(window, cx).default_value(trash)),
                cx.new(|cx| InputState::new(window, cx).default_value(history)),
            )
        };
        let recommendations = {
            let backend = backend.clone();
            cx.new(|cx| {
                super::plugins::recommend::RecommendationsPanel::new(backend, workspace, window, cx)
            })
        };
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
            selected: None,
            email,
            can_configure: false,
            settings_name,
            trash_days,
            history_days,
            recommendations,
            invite_role: 0,
            message: None,
            confirming: None,
            accepted: Vec::new(),
            busy: false,
            _task: None,
            _subscriptions: vec![subscription],
        };
        panel.refresh(cx);
        panel
    }

    pub fn workspace(&self) -> Id {
        self.workspace
    }

    pub fn members(&self) -> &[MemberSummary] {
        &self.members
    }

    /// The account waiting for identity confirmation, if any.
    pub fn confirming(&self) -> Option<Id> {
        self.confirming.as_ref().map(|(_, account, _)| *account)
    }

    pub fn accepted(&self) -> &[AcceptedInvitation] {
        &self.accepted
    }

    /// The plugins the workspace recommends, for members who may change
    /// them.
    pub fn recommendations(&self) -> &Entity<super::plugins::recommend::RecommendationsPanel> {
        &self.recommendations
    }

    pub fn message(&self) -> Option<&str> {
        self.message.as_ref().map(|(message, _)| message.as_ref())
    }

    /// Reads the members and roles again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let engine = self.backend.engine();
        self.members = engine.members(self.workspace).unwrap_or_default();
        let mut roles: Vec<(Id, String)> = engine
            .roles(self.workspace)
            .unwrap_or_default()
            .into_iter()
            .map(|(id, name, _)| (id, name))
            .collect();
        // The usual order, from most to least access.
        let rank = |name: &str| match name {
            "Admin" => 0,
            "Editor" => 1,
            "Viewer" => 2,
            _ => 3,
        };
        roles.sort_by(|a, b| rank(&a.1).cmp(&rank(&b.1)).then(a.1.cmp(&b.1)));
        if self.roles.is_empty() {
            self.invite_role = roles
                .iter()
                .position(|(_, name)| name == "Editor")
                .unwrap_or(0);
        }
        self.roles = roles;
        self.can_manage = engine
            .permissions(self.workspace)
            .is_some_and(|permissions| permissions.contains(Permission::ManageMembers));
        self.can_configure = engine
            .permissions(self.workspace)
            .is_some_and(|permissions| permissions.contains(Permission::ManageWorkspace));
        self.accepted = engine
            .accepted_invitations()
            .unwrap_or_default()
            .into_iter()
            .filter(|invitation| invitation.workspace == self.workspace)
            .collect();
        drop(engine);
        if self
            .selected
            .is_some_and(|selected| !self.members.iter().any(|m| m.account == selected))
        {
            self.selected = None;
        }
        cx.notify();
    }

    fn display_name(&self, member: &MemberSummary) -> String {
        if member.you {
            return tr("common.you").to_string();
        }
        self.backend
            .engine()
            .member_email(member.account)
            .unwrap_or_else(|| {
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
            self.message = Some((tr("members.enter_email").into(), true));
            cx.notify();
            return;
        }
        let Some((role, _)) = self.roles.get(self.invite_role).cloned() else {
            return;
        };
        let inviter = self.backend.inviter();
        let workspace = self.workspace;
        self.busy = true;
        self.message = None;
        cx.notify();
        let background = cx.background_spawn({
            let email = email.clone();
            async move { inviter.invite(&email, workspace) }
        });
        self._task = Some(cx.spawn(async move |this, cx| {
            let result = background.await;
            this.update(cx, |this, cx| this.invited(email, role, result, cx))
                .ok();
        }));
    }

    fn invited(
        &mut self,
        email: String,
        role: Id,
        result: Result<Invited, String>,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        self.message = Some(match result {
            Ok(Invited::Account(account)) => {
                let member = self.members.iter().any(|member| member.account == account);
                if member {
                    (
                        tr_with("members.already_member", &[("email", &email)]),
                        false,
                    )
                } else {
                    // The server says which account the address belongs to;
                    // the member confirms its identity before it is added.
                    self.confirming = Some((email.clone(), account, role));
                    self.refresh(cx);
                    return;
                }
            }
            Ok(Invited::Pending) => {
                let _ = self
                    .backend
                    .engine()
                    .remember_invitation(self.workspace, &email, role);
                (tr_with("members.invited", &[("email", &email)]), false)
            }
            Err(error) => (
                tr_with(
                    "members.invite_failed",
                    &[("email", &email), ("error", &error.to_string())],
                ),
                true,
            ),
        });
        self.refresh(cx);
    }

    /// Adds the account waiting for confirmation, after the member compared
    /// the safety number.
    fn confirm(&mut self, cx: &mut Context<Self>) {
        let Some((email, account, role)) = self.confirming.take() else {
            return;
        };
        let result = {
            let mut engine = self.backend.engine();
            let _ = engine.remember_member_email(account, &email);
            engine.change_members(self.workspace, Intent::AddMember { account, role }, now())
        };
        self.message = Some(match result {
            Ok(()) => {
                self.backend.changed();
                (tr_with("members.added", &[("email", &email)]), false)
            }
            Err(error) => (describe(&error).into(), true),
        });
        self.refresh(cx);
    }

    fn settle(&mut self, invitation: AcceptedInvitation, add: bool, cx: &mut Context<Self>) {
        let result = self
            .backend
            .engine()
            .settle_invitation(&invitation, add, now());
        self.message = Some(match result {
            Ok(()) => {
                self.backend.changed();
                if add {
                    (
                        tr_with("members.added", &[("email", &invitation.email)]),
                        false,
                    )
                } else {
                    (
                        tr_with("members.declined", &[("email", &invitation.email)]),
                        false,
                    )
                }
            }
            Err(error) => (describe(&error).into(), true),
        });
        self.refresh(cx);
    }

    /// The identity check of an account: its safety number and what to do
    /// with it.
    fn render_identity(&self, email: &str, account: Id, cx: &App) -> impl IntoElement {
        let code = self
            .backend
            .engine()
            .safety_number(account)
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
    }

    /// Saves the workspace's name and retention periods.
    fn save_settings(&mut self, cx: &mut Context<Self>) {
        let number = |input: &Entity<InputState>, cx: &App| {
            input.read(cx).value().trim().parse::<u32>().ok()
        };
        let retention = self.backend.engine().retention();
        let (Some(trash), Some(history)) =
            (number(&self.trash_days, cx), number(&self.history_days, cx))
        else {
            self.message = Some((tr("members.enter_retention").into(), true));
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
        let settings = refmd_engine::WorkspaceSettingsSummary {
            name: self.settings_name.read(cx).value().trim().to_owned(),
            trash_days: trash,
            history_days: history,
        };
        let result =
            self.backend
                .engine()
                .change_workspace_settings(self.workspace, &settings, now());
        self.message = Some(match result {
            Ok(()) => {
                self.backend.changed();
                (tr("members.settings_saved").into(), false)
            }
            Err(error) => (describe(&error).into(), true),
        });
        self.refresh(cx);
    }

    fn render_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let retention = self.backend.engine().retention();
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
            .child(Label::new(tr("members.settings")).font_weight(FontWeight::SEMIBOLD))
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
            .child(self.recommendations.clone())
            .into_any_element()
    }

    fn change(&mut self, intent: Intent, cx: &mut Context<Self>) {
        let result = self
            .backend
            .engine()
            .change_members(self.workspace, intent, now());
        match result {
            Ok(()) => {
                self.message = None;
                self.backend.changed();
            }
            Err(error) => self.message = Some((describe(&error).into(), true)),
        }
        self.refresh(cx);
    }

    fn confirm_remove(
        &mut self,
        member: MemberSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self.display_name(&member);
        let this = cx.entity().downgrade();
        let leaving = member.you;
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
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
                    this.update(cx, |this, cx| {
                        this.change(
                            Intent::RemoveMember {
                                account: member.account,
                            },
                            cx,
                        );
                        if leaving {
                            cx.emit(MembersEvent::Left);
                        }
                    })
                    .ok();
                    true
                })
        });
    }

    fn render_selected(&self, member: &MemberSummary, cx: &mut Context<Self>) -> AnyElement {
        let current = self.roles.iter().position(|(id, _)| *id == member.role);
        let editable = self.can_manage && !member.owner && !member.you;
        let roles = self.roles.clone();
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
                    roles.iter().enumerate().map(|(index, (role, name))| {
                        let role = *role;
                        Button::new(("member-role-option", index))
                            .small()
                            .label(name.clone())
                            .selected(current == Some(index))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.change(Intent::ChangeMemberRole { account, role }, cx);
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

impl Render for MembersPanel {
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
                Button::new(("member", index))
                    .ghost()
                    .w_full()
                    .justify_start()
                    .selected(self.selected == Some(account))
                    .label(format!("{name} · {}", member.role_name))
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
            .test_support()
            .w_full()
            .min_w_0()
            .gap_4()
            .when(self.can_manage, |this| {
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
                        .child(
                            RadioGroup::horizontal("invite-role")
                                .selected_index(Some(self.invite_role))
                                .children(roles.iter().enumerate().map(|(index, (_, name))| {
                                    Radio::new(("invite-role-option", index)).label(name.clone())
                                }))
                                .on_change(cx.listener(|this, index: &usize, _, cx| {
                                    this.invite_role = *index;
                                    cx.notify();
                                })),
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
            .when_some(self.confirming.clone(), |this, (email, account, _)| {
                this.child(
                    v_flex()
                        .gap_2()
                        .p_3()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(
                            Label::new(tr_with("members.confirm_email", &[("email", &email)]))
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                        .child(self.render_identity(&email, account, cx))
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
                                    invitation.account,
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
                                                    this.settle(decline.clone(), false, cx)
                                                })),
                                        )
                                        .child(
                                            Button::new(("add-invited", index))
                                                .primary()
                                                .label(tr("members.add_to_workspace"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.settle(add.clone(), true, cx)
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
            // Settings change rarely, so they follow the members.
            .when(self.can_configure, |this| {
                this.child(self.render_settings(cx))
            })
    }
}
