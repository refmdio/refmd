//! The members of a workspace: inviting one or many email addresses at once,
//! verifying a member's identity by its safety number at any time, changing
//! roles, removing members, leaving, and the workspace's settings (sync,
//! section 11.3; key hierarchy, section 3).

use crate::shared::theme_parts::{
    PINNED_MONO, SafeButton, SafeTone, Themed as _, alert_part, panel_chain, protected_dialog,
    protected_surface, safe_button, safe_text,
};
use std::collections::VecDeque;
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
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
    Invited, Manage, MemberItem, PendingInvitationItem, Retention, RoleItem, WorkspaceSettings,
};
use crate::shared::model::ItemId;

pub enum MembersEvent {
    /// This account left the workspace.
    Left,
}

/// The addresses in pasted text: separated by commas, semicolons, spaces, or
/// new lines, in lowercase, each once, in their order.
pub fn parse_addresses(text: &str) -> Vec<String> {
    let mut addresses: Vec<String> = Vec::new();
    for address in text
        .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .map(|address| {
            address
                .trim_matches(|c| c == '<' || c == '>')
                .to_lowercase()
        })
        .filter(|address| !address.is_empty())
    {
        if !addresses.contains(&address) {
            addresses.push(address);
        }
    }
    addresses
}

/// Whether `address` looks like an email address.
fn is_address(address: &str) -> bool {
    match address.split_once('@') {
        Some((local, domain)) => !local.is_empty() && !domain.is_empty() && !domain.contains('@'),
        None => false,
    }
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
    /// The addresses to invite, one or many.
    email: Entity<TextareaState>,
    settings_name: Entity<InputState>,
    trash_days: Entity<InputState>,
    history_days: Entity<InputState>,
    retention: Retention,
    invite_role: usize,
    message: Option<(SharedString, bool)>,
    /// What happened to each address of the last invitation, and whether it
    /// failed.
    results: Vec<(SharedString, bool)>,
    /// The addresses of the last invitation that could not be invited, which
    /// stay in the field.
    retry: Vec<String>,
    /// The invitations the server holds for the workspace.
    pending: Vec<PendingInvitationItem>,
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
        let email = cx.new(|cx| {
            // A fixed height, so that the controls below stay in place while
            // addresses are entered; longer lists scroll.
            TextareaState::new(window, cx)
                .auto_grow(3, 3)
                .submit_on_enter(true)
                .placeholder("name@example.com, other@example.com")
        });
        let settings_name = cx.new(|cx| InputState::new(window, cx));
        let trash_days = cx.new(|cx| InputState::new(window, cx));
        let history_days = cx.new(|cx| InputState::new(window, cx));
        let subscription = cx.subscribe_in(&email, window, |this, _, event, window, cx| {
            if let InputEvent::PressEnter { shift: false, .. } = event {
                this.invite(window, cx);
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
            invite_role: 0,
            message: None,
            results: Vec::new(),
            retry: Vec::new(),
            pending: Vec::new(),
            busy: false,
            _subscriptions: vec![subscription],
        };
        panel.refresh(cx);
        panel.load_settings(window, cx);
        panel
    }

    pub fn workspace(&self) -> ItemId {
        self.workspace
    }

    pub fn members(&self) -> &[MemberItem] {
        &self.members
    }

    pub fn message(&self) -> Option<&str> {
        self.message.as_ref().map(|(message, _)| message.as_ref())
    }

    /// The invitations the server holds, as listed.
    pub fn pending(&self) -> &[PendingInvitationItem] {
        &self.pending
    }

    /// What happened to each address of the last invitation.
    pub fn results(&self) -> Vec<String> {
        self.results
            .iter()
            .map(|(message, _)| message.to_string())
            .collect()
    }

    /// Reads the members, roles, and held invitations again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.pending_invitations(self.workspace);
        settle(self, cx, reply, |this, result, cx| {
            this.pending = result.unwrap_or_default();
            cx.notify();
        });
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
        // The name the member published, then the address it was added with
        // (key hierarchy, section 6.9).
        member
            .name
            .clone()
            .or_else(|| member.email.clone())
            .unwrap_or_else(|| {
                let short = crate::shared::text::short_id(&member.account.0);
                tr_with("common.account_named", &[("short", &short)]).to_string()
            })
    }

    /// Invites every address in the field with the chosen role: accounts are
    /// added at once, and addresses without one are invited (sync, section
    /// 11.3).
    fn invite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let addresses = parse_addresses(&self.email.read(cx).value());
        if addresses.is_empty() {
            self.message = Some((tr("members.enter_email"), true));
            cx.notify();
            return;
        }
        let Some(role) = self.roles.get(self.invite_role).map(|role| role.role) else {
            return;
        };
        let (valid, invalid): (Vec<String>, Vec<String>) = addresses
            .into_iter()
            .partition(|address| is_address(address));
        self.message = None;
        self.results = invalid
            .iter()
            .map(|address| {
                (
                    tr_with("members.not_an_address", &[("email", address)]),
                    true,
                )
            })
            .collect();
        self.retry = invalid;
        self.busy = !valid.is_empty();
        cx.notify();
        self.invite_next(valid.into(), role, window, cx);
    }

    /// Invites the next address of `queue`, one at a time.
    fn invite_next(
        &mut self,
        mut queue: VecDeque<String>,
        role: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(email) = queue.pop_front() else {
            self.busy = false;
            // The field keeps only what could not be invited.
            let remaining = self.retry.join(", ");
            self.email
                .update(cx, |input, cx| input.set_value(remaining, window, cx));
            self.refresh(cx);
            return;
        };
        let reply = self.backend.invite(self.workspace, email.clone(), role);
        crate::shared::backend::settle_in(
            self,
            window,
            cx,
            reply,
            move |this, result, window, cx| {
                this.results.push(match result {
                    Ok(Invited::Added {
                        identity_changed: false,
                        ..
                    }) => (tr_with("members.added", &[("email", &email)]), false),
                    Ok(Invited::Added {
                        identity_changed: true,
                        ..
                    }) => (
                        tr_with("members.added_identity_changed", &[("email", &email)]),
                        false,
                    ),
                    Ok(Invited::AlreadyMember) => (
                        tr_with("members.already_member", &[("email", &email)]),
                        false,
                    ),
                    Ok(Invited::Pending) => {
                        (tr_with("members.invited", &[("email", &email)]), false)
                    }
                    Err(error) => {
                        this.retry.push(email.clone());
                        (
                            tr_with(
                                "members.invite_failed",
                                &[("email", &email), ("error", &error)],
                            ),
                            true,
                        )
                    }
                });
                cx.notify();
                this.invite_next(queue, role, window, cx);
            },
        );
    }

    /// Asks the server to forget an invitation; managers and the inviter may.
    fn cancel_invitation(&mut self, email: String, cx: &mut Context<Self>) {
        let reply = self
            .backend
            .cancel_invitation(self.workspace, email.clone());
        settle(self, cx, reply, move |this, result, cx| {
            this.message = Some(match result {
                Ok(()) => (
                    tr_with("members.invitation_cancelled", &[("email", &email)]),
                    false,
                ),
                Err(error) => (error.into(), true),
            });
            this.refresh(cx);
        });
    }

    /// One held invitation: the address, its role and state, and a way to
    /// cancel it.
    fn render_pending(
        &self,
        index: usize,
        invitation: &PendingInvitationItem,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let date = crate::shared::text::format_time(invitation.created);
        let status = if invitation.accepted {
            tr("members.invitation_joining")
        } else if invitation.lapsed {
            tr("members.invitation_lapsed")
        } else {
            match &invitation.inviter {
                Some(name) => tr_with(
                    "members.invitation_sent_by",
                    &[("date", &date), ("name", name)],
                ),
                None => tr_with("members.invitation_sent", &[("date", &date)]),
            }
        };
        let detail = tr_with(
            "members.invitation_detail",
            &[
                ("role", &role_label(&invitation.role_name)),
                ("status", &status),
            ],
        );
        let email = invitation.email.clone();
        h_flex()
            .id(("pending-invitation", index))
            .test_support()
            .gap_2()
            .px_2()
            .py_1()
            .items_center()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(Label::new(invitation.email.clone()).text_sm())
                    .child(
                        Label::new(detail)
                            .text_xs()
                            .text_color(cx.theme().muted_foreground),
                    ),
            )
            .when(self.can_manage, |this| {
                this.child(
                    Button::new(("cancel-invitation", index))
                        .small()
                        .ghost()
                        .label(tr("members.cancel_invitation"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.cancel_invitation(email.clone(), cx)
                        })),
                )
            })
            .into_any_element()
    }

    /// Marks a member as verified on this device, or removes the mark.
    fn set_verified(&mut self, account: ItemId, verified: bool, cx: &mut Context<Self>) {
        // The row shows the new state at once; the members are read again
        // once the change is stored.
        if let Some(member) = self
            .members
            .iter_mut()
            .find(|member| member.account == account)
        {
            member.verified = verified;
        }
        cx.notify();
        let reply = self.backend.set_identity_verified(account, verified);
        settle(self, cx, reply, |this, result, cx| {
            this.message = result.err().map(|error| (error.into(), true));
            this.refresh(cx);
        });
    }

    /// Shows the safety number of this account and a member, which the two
    /// users compare in person or on a call (key hierarchy, section 3).
    fn verify_identity(&mut self, member: MemberItem, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.display_name(&member);
        let this = cx.entity().downgrade();
        window.open_dialog(
            cx,
            protected_dialog(move |dialog, _, cx| {
                let code = member
                    .safety_number
                    .clone()
                    .unwrap_or_else(|| tr("members.unavailable").to_string());
                let account = member.account;
                let verified = member.verified;
                let this = this.clone();
                dialog
                    .title(tr_with("members.verify_title", &[("name", &name)]))
                    .child(
                        protected_surface(true, cx).child(
                            v_flex()
                                .gap_3()
                                .child(
                                    safe_text(
                                        tr_with("members.compare_safety", &[("email", &name)]),
                                        SafeTone::Normal,
                                        cx,
                                    )
                                    .text_sm(),
                                )
                                .child(
                                    // A safety number: a protected part (themes
                                    // section 8).
                                    div()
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
                                .child(
                                    h_flex().justify_end().child(
                                        safe_button(
                                            Button::new("toggle-verified"),
                                            if verified {
                                                SafeButton::Secondary
                                            } else {
                                                SafeButton::Primary
                                            },
                                            cx,
                                        )
                                        .label(if verified {
                                            tr("members.remove_verification")
                                        } else {
                                            tr("members.mark_verified")
                                        })
                                        .on_click(
                                            move |_, window, cx| {
                                                this.update(cx, |this, cx| {
                                                    this.set_verified(account, !verified, cx)
                                                })
                                                .ok();
                                                window.close_dialog(cx);
                                            },
                                        ),
                                    ),
                                ),
                        ),
                    )
            }),
        );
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
        let theme = cx.theme();
        let field =
            |label: SharedString, hint: String, input: &Entity<InputState>, id: &'static str| {
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        Label::new(label.clone())
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground),
                    )
                    .child(Input::new(input).id(id).aria_label(label))
                    .child(
                        Label::new(hint)
                            .text_xs()
                            .text_color(theme.muted_foreground),
                    )
            };
        v_flex()
            .w_full()
            .p_4()
            .gap_3()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary.opacity(0.2))
            .child(crate::shared::workbench::section_heading(
                "heading-members-settings",
                tr("members.settings"),
            ))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        Label::new(tr("members.name"))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground),
                    )
                    .child(
                        Input::new(&self.settings_name)
                            .id("workspace-name")
                            .aria_label(tr("members.name")),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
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
                h_flex().pt_1().justify_end().child(
                    Button::new("save-settings")
                        .primary()
                        .label(tr("members.save_settings"))
                        .on_click(cx.listener(|this, _, _, cx| this.save_settings(cx))),
                ),
            )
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
            .when(!member.you, |this| {
                let target = member.clone();
                this.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Label::new(if member.verified {
                                tr("members.verified")
                            } else {
                                tr("members.not_verified")
                            })
                            .text_sm()
                            .text_color(cx.theme().muted_foreground),
                        )
                        .child(
                            Button::new("verify-identity")
                                .small()
                                .label(tr("members.verify_identity"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.verify_identity(target.clone(), window, cx)
                                })),
                        ),
                )
            })
            .when(editable, |this| {
                this.child(h_flex().id("member-role").gap_1().children(
                    self.roles.iter().enumerate().map(|(index, role)| {
                        let role = role.clone();
                        Button::new(("member-role-option", index))
                            .small()
                            .label(role_label(&role.name))
                            .selected(current == Some(index))
                            .toggled(current == Some(index))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.change_role(account, role.role, cx);
                            }))
                    }),
                ))
            })
            .when(!editable, |this| {
                this.child(
                    Label::new(role_label(&member.role_name))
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

/// A role's name as the interface shows it: the built-in roles in the
/// interface's language, a role a workspace named itself as it is named.
pub fn role_label(name: &str) -> SharedString {
    match name {
        "Owner" => tr("members.role_owner"),
        "Admin" => tr("members.role_admin"),
        "Editor" => tr("members.role_editor"),
        "Viewer" => tr("members.role_viewer"),
        _ => SharedString::from(name.to_owned()),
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
                let role = if member.verified {
                    tr_with(
                        "members.role_verified",
                        &[("role", &role_label(&member.role_name))],
                    )
                } else {
                    role_label(&member.role_name)
                };
                // The address under a published name, and who attested it.
                let mut parts: Vec<String> = Vec::new();
                if member.name.is_some()
                    && let Some(email) = &member.email
                {
                    parts.push(email.clone());
                }
                if let Some(by) = &member.added_by {
                    parts.push(tr_with("members.added_by", &[("name", by)]).to_string());
                }
                parts.push(role.to_string());
                let detail: SharedString = parts.join(" · ").into();
                crate::shared::workbench::list_row(("member", index), None, name, Some(detail), cx)
                    .selected(self.selected == Some(account))
                    .toggled(self.selected == Some(account))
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
            .gap_6()
            .when(self.can_manage, |this| {
                let theme = cx.theme();
                this.child(
                    v_flex()
                        .flex_none()
                        .w_full()
                        .p_3()
                        .gap_2()
                        .rounded_lg()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.secondary.opacity(0.2))
                        .child(crate::shared::workbench::section_heading(
                            "heading-members-invite-by-email",
                            tr("members.invite_by_email"),
                        ))
                        .child(div().id("invite-email").w_full().test_support().child(
                            Textarea::new(&self.email).aria_label(tr("members.email_addresses")),
                        ))
                        .child(
                            Label::new(tr("members.invite_hint"))
                                .text_xs()
                                .text_color(muted),
                        )
                        .child(
                            h_flex()
                                .gap_3()
                                .items_center()
                                .flex_wrap()
                                .child(
                                    Label::new(tr("members.role"))
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(muted),
                                )
                                .child(
                                    RadioGroup::horizontal("invite-role")
                                        .selected_index(Some(self.invite_role))
                                        .children(roles.iter().enumerate().map(|(index, role)| {
                                            Radio::new(("invite-role-option", index))
                                                .label(role_label(&role.name))
                                        }))
                                        .on_change(cx.listener(|this, index: &usize, _, cx| {
                                            this.invite_role = *index;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(
                            h_flex().pt_1().justify_end().child(
                                Button::new("invite-member")
                                    .primary()
                                    .label(tr("members.invite"))
                                    .loading(self.busy)
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.invite(window, cx)),
                                    ),
                            ),
                        ),
                )
            })
            .when(!self.results.is_empty(), |this| {
                this.child(
                    v_flex()
                        .id("invite-results")
                        .role(Role::Status)
                        .test_support()
                        .gap_1()
                        .children(self.results.iter().enumerate().map(
                            |(index, (message, failed))| {
                                div()
                                    .id(("invite-result", index))
                                    .text_sm()
                                    .text_color(if *failed { cx.theme().danger } else { muted })
                                    .child(message.clone())
                            },
                        )),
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
                    .w_full()
                    .p_4()
                    .gap_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().secondary.opacity(0.15))
                    .child(crate::shared::workbench::section_heading(
                        "heading-members-members",
                        tr("members.members"),
                    ))
                    .child(crate::shared::workbench::list_rows().children(rows)),
            )
            .when(self.can_manage && !self.pending.is_empty(), |this| {
                let pending: Vec<AnyElement> = self
                    .pending
                    .iter()
                    .enumerate()
                    .map(|(index, invitation)| self.render_pending(index, invitation, cx))
                    .collect();
                this.child(
                    v_flex()
                        .w_full()
                        .p_4()
                        .gap_2()
                        .rounded_lg()
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().secondary.opacity(0.15))
                        .child(crate::shared::workbench::section_heading(
                            "heading-members-invitations",
                            tr("members.invitations"),
                        ))
                        .children(pending),
                )
            })
            .when_some(selected, |this, member| {
                this.child(self.render_selected(&member, cx))
            })
            // Settings change rarely, so they follow the members.
            .when(self.can_configure, |this| {
                this.child(self.render_settings(cx))
            })
    }
}

#[cfg(test)]
mod role_tests {
    #[test]
    fn built_in_roles_are_named_in_the_interface_s_language() {
        assert_eq!(
            super::role_label("Editor"),
            crate::i18n::tr("members.role_editor")
        );
        assert_eq!(
            super::role_label("Owner"),
            crate::i18n::tr("members.role_owner")
        );
        // A workspace's own role keeps its name.
        assert_eq!(super::role_label("Reviewers").as_ref(), "Reviewers");
    }
}
