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

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::label::Label;
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _, h_flex,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::backend::settle;
use crate::shared::manage::{Invited, Manage, MemberItem, PendingInvitationItem, RoleItem};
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

/// Live server-side availability status for a handle typed during setup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum HandleAvailability {
    #[default]
    Idle,
    Checking(String),
    Available(String),
    Taken(String),
}

/// Whether `raw` is a valid federated handle localpart (the part between `@`
/// and `:` in `@localpart:server`).
pub(crate) use refmd_model::is_valid_handle_localpart_input as is_valid_handle_localpart;

/// Whether `address` looks like an email address or a federated `@user:server` handle.
fn is_address(address: &str) -> bool {
    if refmd_model::is_federated_handle(address) {
        return true;
    }
    match address.split_once('@') {
        Some((local, domain)) => !local.is_empty() && !domain.is_empty() && !domain.contains('@'),
        None => false,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum RoleFilter {
    #[default]
    All,
    Role(ItemId),
    Unverified,
}

fn remove_address(current: &str, addr: &str) -> String {
    parse_addresses(current)
        .into_iter()
        .filter(|a| a != addr)
        .collect::<Vec<_>>()
        .join(", ")
}

fn member_row_title(member: &MemberItem) -> String {
    if member.you {
        match &member.name {
            Some(name) => format!("{name} ({})", tr("common.you")),
            None => tr("common.you").to_string(),
        }
    } else if let Some(name) = &member.name {
        name.clone()
    } else if let Some(email) = &member.email {
        email.clone()
    } else {
        tr_with(
            "common.account_named",
            &[("short", &crate::shared::text::short_id(&member.account.0))],
        )
        .to_string()
    }
}

fn prune_role_filter(filter: &mut RoleFilter, members: &[MemberItem]) {
    match filter {
        RoleFilter::All => {}
        RoleFilter::Unverified => {
            if !members.iter().any(|m| !m.you && !m.verified) {
                *filter = RoleFilter::All;
            }
        }
        RoleFilter::Role(role_id) => {
            if !members.iter().any(|m| m.role == *role_id) {
                *filter = RoleFilter::All;
            }
        }
    }
}

fn filter_members(
    members: &[MemberItem],
    role_filter: &RoleFilter,
    raw_query: &str,
) -> Vec<(usize, MemberItem)> {
    let query = raw_query.trim().to_lowercase();
    members
        .iter()
        .enumerate()
        .filter(|(_, member)| match role_filter {
            RoleFilter::All => true,
            RoleFilter::Role(role_id) => member.role == *role_id,
            RoleFilter::Unverified => !member.you && !member.verified,
        })
        .filter(|(_, member)| {
            if query.is_empty() {
                return true;
            }
            member_row_title(member).to_lowercase().contains(&query)
                || member
                    .name
                    .as_deref()
                    .is_some_and(|n| n.to_lowercase().contains(&query))
                || member
                    .email
                    .as_deref()
                    .is_some_and(|e| e.to_lowercase().contains(&query))
                || member
                    .home_server
                    .as_deref()
                    .is_some_and(|s| s.to_lowercase().contains(&query))
                || role_label(&member.role_name)
                    .to_lowercase()
                    .contains(&query)
        })
        .map(|(index, member)| (index, member.clone()))
        .collect()
}

pub struct MembersPanel<B: Manage> {
    backend: Rc<B>,
    workspace: ItemId,
    members: Vec<MemberItem>,
    /// Assignable roles, from most to least access.
    roles: Vec<RoleItem>,
    can_manage: bool,
    can_delete_workspace: bool,
    is_last_owner: bool,
    selected: Option<ItemId>,
    /// Live search input filtering members by name, email, `@handle:server`,
    /// home server, or role.
    search: Entity<InputState>,
    role_filter: RoleFilter,
    member_scroll: UniformListScrollHandle,
    /// The addresses to invite, one or many.
    email: Entity<TextareaState>,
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
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("members.search_placeholder")));
        let email = cx.new(|cx| {
            // Starts compact (1 row) and grows up to 3 rows for multi-line
            // paste so the member list keeps maximum vertical space.
            TextareaState::new(window, cx)
                .auto_grow(1, 3)
                .submit_on_enter(true)
                .placeholder("name@example.com, @user:server")
        });
        let search_sub = cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.member_scroll.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            }
        });
        let subscription =
            cx.subscribe_in(&email, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => {
                    this.invite(window, cx);
                }
                InputEvent::Change => {
                    cx.notify();
                }
                _ => {}
            });
        let mut panel = Self {
            backend,
            workspace,
            members: Vec::new(),
            roles: Vec::new(),
            can_manage: false,
            can_delete_workspace: false,
            is_last_owner: false,
            selected: None,
            search,
            role_filter: RoleFilter::All,
            member_scroll: UniformListScrollHandle::new(),
            email,
            invite_role: 0,
            message: None,
            results: Vec::new(),
            retry: Vec::new(),
            pending: Vec::new(),
            busy: false,
            _subscriptions: vec![search_sub, subscription],
        };
        panel.refresh(cx);
        panel
    }

    fn remove_invite_chip(&mut self, addr: &str, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.email.read(cx).value().to_string();
        let next = remove_address(&current, addr);
        self.email.update(cx, |input, cx| {
            input.set_value(next, window, cx);
        });
        cx.notify();
    }

    fn filtered_members(&self, cx: &App) -> Vec<(usize, MemberItem)> {
        filter_members(
            &self.members,
            &self.role_filter,
            &self.search.read(cx).value(),
        )
    }

    pub fn workspace(&self) -> ItemId {
        self.workspace
    }

    #[cfg(test)]
    pub fn members(&self) -> &[MemberItem] {
        &self.members
    }

    /// The invitations the server holds, as listed.
    #[cfg(test)]
    pub fn pending(&self) -> &[PendingInvitationItem] {
        &self.pending
    }

    /// What happened to each address of the last invitation.
    #[cfg(test)]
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
            prune_role_filter(&mut this.role_filter, &this.members);
            this.can_manage = members.can_manage;
            this.can_delete_workspace = members.can_delete_workspace;
            this.is_last_owner = members.is_last_owner;
            if this
                .selected
                .is_some_and(|selected| !this.members.iter().any(|m| m.account == selected))
            {
                this.selected = None;
            }
            cx.notify();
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
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .child(invitation.email.clone()),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(detail),
                    ),
            )
            .when(self.can_manage, |this| {
                let resend_email = email.clone();
                let unaccepted = !invitation.accepted;
                this.child(
                    h_flex()
                        .gap_1()
                        .when(unaccepted, |this| {
                            this.child(
                                Button::new(("resend-invitation", index))
                                    .small()
                                    .ghost()
                                    .label(tr("members.resend_invitation"))
                                    .disabled(!self.backend.connected())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.resend_invitation(resend_email.clone(), cx)
                                    })),
                            )
                        })
                        .child(
                            Button::new(("cancel-invitation", index))
                                .small()
                                .ghost()
                                .label(tr("members.cancel_invitation"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.cancel_invitation(email.clone(), cx)
                                })),
                        ),
                )
            })
            .into_any_element()
    }

    fn resend_invitation(&mut self, email: String, cx: &mut Context<Self>) {
        let reply = self.backend.resend_invitation(self.workspace, email);
        settle(self, cx, reply, |this, result, cx| {
            this.message = Some(match result {
                Ok(()) => (tr("members.invitation_resent"), false),
                Err(error) => (error.into(), true),
            });
            cx.notify();
        });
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
        prune_role_filter(&mut self.role_filter, &self.members);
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

    fn default_demote_role(&self) -> Option<&RoleItem> {
        self.roles
            .iter()
            .find(|role| role.name == "Admin")
            .or_else(|| {
                self.roles
                    .iter()
                    .max_by_key(|role| role.permissions.count_ones())
            })
    }

    fn promote_to_owner(&mut self, account: ItemId, cx: &mut Context<Self>) {
        let reply = self.backend.promote_to_owner(self.workspace, account);
        settle(self, cx, reply, |this, result, cx| {
            this.message = Some(match result {
                Ok(()) => (tr("members.owner_promoted"), false),
                Err(error) => (error.into(), true),
            });
            this.refresh(cx);
        });
    }

    fn confirm_promote_owner(
        &mut self,
        member: MemberItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self.display_name(&member);
        let account = member.account;
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                alert
                    .title(tr_with("members.promote_owner_title", &[("name", &name)]))
                    .description(tr("members.promote_owner_hint"))
                    .confirm()
                    .ok_text(tr("members.make_co_owner"))
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |this, cx| this.promote_to_owner(account, cx))
                            .ok();
                        true
                    })
            }),
        );
    }

    fn transfer_ownership(&mut self, account: ItemId, demote_to: ItemId, cx: &mut Context<Self>) {
        let reply = self
            .backend
            .transfer_ownership(self.workspace, account, demote_to);
        settle(self, cx, reply, |this, result, cx| {
            this.message = Some(match result {
                Ok(()) => (tr("members.ownership_transferred"), false),
                Err(error) => (error.into(), true),
            });
            this.refresh(cx);
        });
    }

    fn confirm_transfer_ownership(
        &mut self,
        member: MemberItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(demote) = self.default_demote_role().cloned() else {
            return;
        };
        let name = self.display_name(&member);
        let role_name = role_label(&demote.name).to_string();
        let account = member.account;
        let demote_role = demote.role;
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                alert
                    .title(tr_with(
                        "members.transfer_ownership_title",
                        &[("name", &name)],
                    ))
                    .description(tr_with(
                        "members.transfer_ownership_hint",
                        &[("name", &name), ("role", &role_name)],
                    ))
                    .confirm()
                    .ok_text(tr("members.transfer_ownership"))
                    .ok_variant(ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            this.transfer_ownership(account, demote_role, cx)
                        })
                        .ok();
                        true
                    })
            }),
        );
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
        let editable = !member.you
            && ((self.can_manage && !member.owner) || (self.can_delete_workspace && member.owner));
        let can_owner_actions = self.can_delete_workspace && !member.owner && !member.you;
        let can_transfer = can_owner_actions && self.default_demote_role().is_some();
        let account = member.account;
        let blocked_leave = member.you && self.is_last_owner;
        let removable = member.you
            || (self.can_manage && !member.owner)
            || (self.can_delete_workspace && member.owner);
        let target = member.clone();
        let promote_target = member.clone();
        let transfer_target = member.clone();
        v_flex()
            .gap_2()
            .p_3()
            .w_full()
            .min_w_0()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(member_row_title(member)),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .px_2()
                                    .py(px(1.))
                                    .rounded(px(999.))
                                    .bg(cx.theme().secondary)
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cx.theme().secondary_foreground)
                                    .child(role_label(&member.role_name)),
                            ),
                    )
                    .when_some(member.email.clone(), |this, email| {
                        this.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(email),
                        )
                    })
                    .when_some(member.home_server.clone(), |this, server| {
                        this.child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap_1()
                                .items_center()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(Icon::new(Lucide::Link2).size(px(12.)).flex_none())
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .child(format!("{}: {server}", tr("members.server"))),
                                ),
                        )
                    })
                    .when_some(member.added_by.clone(), |this, by| {
                        this.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr_with("members.added_by", &[("name", &by)])),
                        )
                    }),
            )
            .when(!member.you, |this| {
                let target = member.clone();
                this.child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .flex_wrap()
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
                this.child(h_flex().id("member-role").gap_1().flex_wrap().children(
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
            .when(can_owner_actions, |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            Button::new("promote-owner")
                                .small()
                                .outline()
                                .label(tr("members.make_co_owner"))
                                .disabled(!self.backend.connected())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.confirm_promote_owner(promote_target.clone(), window, cx)
                                })),
                        )
                        .when(can_transfer, |this| {
                            this.child(
                                Button::new("transfer-ownership")
                                    .small()
                                    .outline()
                                    .label(tr("members.transfer_ownership"))
                                    .disabled(!self.backend.connected())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.confirm_transfer_ownership(
                                            transfer_target.clone(),
                                            window,
                                            cx,
                                        )
                                    })),
                            )
                        }),
                )
            })
            .when(blocked_leave, |this| {
                this.child(
                    Label::new(tr("members.last_owner_leave_hint"))
                        .text_xs()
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
                            .disabled(blocked_leave || !self.backend.connected())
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let wide = window.viewport_size().width >= px(860.);
        let selected = self
            .selected
            .and_then(|selected| self.members.iter().find(|m| m.account == selected).cloned());
        let filtered = self.filtered_members(cx);
        let filtered_rc = Rc::new(filtered);
        let filtered_count = filtered_rc.len();
        let total_members = self.members.len();
        let unverified_count = self
            .members
            .iter()
            .filter(|m| !m.you && !m.verified)
            .count();
        let selected_account = self.selected;
        let view_weak = cx.entity().downgrade();

        // Build live parsed chips for the invite input.
        let invite_text = self.email.read(cx).value().to_string();
        let parsed_chips = parse_addresses(&invite_text);
        let member_emails: std::collections::HashSet<String> = self
            .members
            .iter()
            .filter_map(|m| m.email.as_deref().map(str::to_lowercase))
            .collect();

        let roles = self.roles.clone();
        let mut filter_roles: Vec<(ItemId, SharedString)> = Vec::new();
        for m in &self.members {
            if !filter_roles.iter().any(|(id, _)| *id == m.role) {
                filter_roles.push((m.role, role_label(&m.role_name)));
            }
        }

        let list_height = px(((filtered_count.clamp(1, 7)) as f32) * 56.);
        let filtered_for_list = filtered_rc.clone();
        let member_list = uniform_list(
            "members-virtual-list",
            filtered_count,
            move |range, _window, cx| {
                let theme = cx.theme();
                range
                    .filter_map(|row_idx| {
                        let (orig_index, member) = filtered_for_list.get(row_idx)?;
                        let account = member.account;
                        let is_selected = selected_account == Some(account);
                        let display = member_row_title(member);
                        let mut meta_parts: Vec<String> = Vec::new();
                        if let Some(email) = &member.email
                            && email != &display
                        {
                            meta_parts.push(email.clone());
                        }
                        if let Some(server) = &member.home_server
                            && !member.email.as_deref().is_some_and(|e| {
                                e.to_ascii_lowercase()
                                    .ends_with(&format!(":{}", server.to_ascii_lowercase()))
                            })
                        {
                            meta_parts.push(server.clone());
                        }
                        if let Some(by) = &member.added_by {
                            meta_parts
                                .push(tr_with("members.added_by", &[("name", by)]).to_string());
                        }
                        let meta_line = meta_parts.join(" · ");
                        let role_text = role_label(&member.role_name);
                        let role_aria = if member.verified {
                            tr_with("members.role_verified", &[("role", &role_text)])
                        } else {
                            role_text.clone()
                        };
                        let mut aria_parts = meta_parts;
                        aria_parts.push(role_aria.to_string());
                        let aria_label = format!("{display}, {}", aria_parts.join(" · "));
                        let view = view_weak.clone();
                        Some(
                            Button::new(("member", *orig_index))
                                .ghost()
                                .w_full()
                                .h(px(56.))
                                .px_3()
                                .py_2()
                                .selected(is_selected)
                                .toggled(is_selected)
                                .accessibility_label(SharedString::from(aria_label))
                                .on_click(move |_, _, cx| {
                                    let _ = view.update(cx, |this, cx| {
                                        this.selected = Some(account);
                                        cx.notify();
                                    });
                                })
                                .child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            v_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .gap(px(2.))
                                                .child(
                                                    h_flex()
                                                        .min_w_0()
                                                        .items_center()
                                                        .gap_1p5()
                                                        .child(
                                                            div()
                                                                .min_w_0()
                                                                .truncate()
                                                                .text_sm()
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(theme.foreground)
                                                                .child(display),
                                                        )
                                                        .when(member.verified, |row| {
                                                            row.child(
                                                                Icon::new(Lucide::Shield)
                                                                    .size(px(12.))
                                                                    .flex_none()
                                                                    .text_color(theme.success),
                                                            )
                                                        }),
                                                )
                                                .when(!meta_line.is_empty(), |col| {
                                                    col.child(
                                                        div()
                                                            .min_w_0()
                                                            .truncate()
                                                            .text_xs()
                                                            .text_color(theme.muted_foreground)
                                                            .child(meta_line),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .px_2()
                                                .py(px(2.))
                                                .rounded(px(999.))
                                                .bg(theme.secondary)
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.secondary_foreground)
                                                .child(role_text),
                                        ),
                                )
                                .into_any_element(),
                        )
                    })
                    .collect()
            },
        )
        .track_scroll(&self.member_scroll)
        .w_full()
        .h(list_height);

        let detail_pane: Option<AnyElement> = selected
            .as_ref()
            .map(|member| self.render_selected(member, cx));

        let members_body: AnyElement = {
            let list_column = v_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .when(total_members > 3, |col| {
                    col.child(
                        div().id("members-search").test_support().w_full().child(
                            Input::new(&self.search)
                                .small()
                                .prefix(Icon::new(Lucide::Search).xsmall().text_color(muted)),
                        ),
                    )
                })
                .when(
                    filter_roles.len() > 1
                        || unverified_count > 0
                        || self.role_filter != RoleFilter::All,
                    |col| {
                        col.child(
                            h_flex()
                                .gap_1()
                                .flex_wrap()
                                .child(
                                    Button::new("members-filter-all")
                                        .xsmall()
                                        .ghost()
                                        .label(format!(
                                            "{} ({total_members})",
                                            tr("members.filter_all")
                                        ))
                                        .selected(self.role_filter == RoleFilter::All)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.role_filter = RoleFilter::All;
                                            this.member_scroll
                                                .scroll_to_item(0, ScrollStrategy::Top);
                                            cx.notify();
                                        })),
                                )
                                .children(filter_roles.iter().enumerate().map(
                                    |(i, (role_id, label))| {
                                        let role_id = *role_id;
                                        Button::new(("members-filter-role", i))
                                            .xsmall()
                                            .ghost()
                                            .label(label.clone())
                                            .selected(self.role_filter == RoleFilter::Role(role_id))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.role_filter = RoleFilter::Role(role_id);
                                                this.member_scroll
                                                    .scroll_to_item(0, ScrollStrategy::Top);
                                                cx.notify();
                                            }))
                                    },
                                ))
                                .when(unverified_count > 0, |row| {
                                    row.child(
                                        Button::new("members-filter-unverified")
                                            .xsmall()
                                            .ghost()
                                            .label(format!(
                                                "{} ({unverified_count})",
                                                tr("members.filter_unverified")
                                            ))
                                            .selected(self.role_filter == RoleFilter::Unverified)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.role_filter = RoleFilter::Unverified;
                                                this.member_scroll
                                                    .scroll_to_item(0, ScrollStrategy::Top);
                                                cx.notify();
                                            })),
                                    )
                                }),
                        )
                    },
                )
                .child(if filtered_count == 0 {
                    div()
                        .w_full()
                        .py_6()
                        .flex()
                        .justify_center()
                        .child(
                            Label::new(tr("members.no_matching_members"))
                                .text_sm()
                                .text_color(muted),
                        )
                        .into_any_element()
                } else {
                    div()
                        .w_full()
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.background)
                        .overflow_hidden()
                        .child(member_list)
                        .into_any_element()
                });

            match detail_pane {
                Some(detail) if wide => h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_3()
                    .items_start()
                    .child(list_column)
                    .child(div().w(px(260.)).flex_none().child(detail))
                    .into_any_element(),
                Some(detail) => v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_3()
                    .child(list_column)
                    .child(detail)
                    .into_any_element(),
                None => list_column.into_any_element(),
            }
        };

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
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap_2()
                                .items_start()
                                .child(
                                    div()
                                        .id("invite-email")
                                        .flex_1()
                                        .min_w_0()
                                        .test_support()
                                        .child(
                                            Textarea::new(&self.email)
                                                .aria_label(tr("members.email_addresses")),
                                        ),
                                )
                                .child(
                                    Button::new("invite-member")
                                        .primary()
                                        .icon(Lucide::Plus)
                                        .label(tr("members.invite"))
                                        .loading(self.busy)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.invite(window, cx)
                                        })),
                                ),
                        )
                        .when(!parsed_chips.is_empty(), |card| {
                            card.child(h_flex().gap_1p5().flex_wrap().children(
                                parsed_chips.iter().enumerate().map(|(idx, addr)| {
                                    let valid = is_address(addr);
                                    let is_fed = refmd_model::is_federated_handle(addr);
                                    let already = member_emails.contains(addr);
                                    let (bg, fg, icon, tag) = if !valid {
                                        (
                                            theme.danger.opacity(0.14),
                                            theme.danger,
                                            Lucide::TriangleAlert,
                                            Some(tr("members.chip_invalid")),
                                        )
                                    } else if already {
                                        (
                                            theme.warning.opacity(0.18),
                                            theme.warning_foreground,
                                            Lucide::Info,
                                            Some(tr("members.chip_member")),
                                        )
                                    } else if is_fed {
                                        (
                                            theme.primary.opacity(0.14),
                                            theme.link,
                                            Lucide::Link2,
                                            None,
                                        )
                                    } else {
                                        (
                                            theme.secondary,
                                            theme.secondary_foreground,
                                            Lucide::User,
                                            None,
                                        )
                                    };
                                    let addr_remove = addr.clone();
                                    h_flex()
                                        .id(("invite-chip", idx))
                                        .test_support()
                                        .items_center()
                                        .gap_1()
                                        .pl_2()
                                        .pr_1()
                                        .py(px(2.))
                                        .rounded(px(999.))
                                        .bg(bg)
                                        .text_xs()
                                        .text_color(fg)
                                        .child(Icon::new(icon).size(px(11.)))
                                        .child(addr.clone())
                                        .when_some(tag, |chip, badge| {
                                            chip.child(
                                                div()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(format!("· {badge}")),
                                            )
                                        })
                                        .child(
                                            Button::new(("invite-chip-remove", idx))
                                                .ghost()
                                                .xsmall()
                                                .icon(Lucide::X)
                                                .disabled(self.busy)
                                                .accessibility_label(tr_with(
                                                    "members.chip_remove",
                                                    &[("address", addr)],
                                                ))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.remove_invite_chip(
                                                            &addr_remove,
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                        )
                                }),
                            ))
                        })
                        .child(
                            h_flex()
                                .gap_3()
                                .items_center()
                                .justify_between()
                                .flex_wrap()
                                .child(
                                    h_flex()
                                        .gap_2()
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
                                                .children(roles.iter().enumerate().map(
                                                    |(index, role)| {
                                                        Radio::new(("invite-role-option", index))
                                                            .label(role_label(&role.name))
                                                    },
                                                ))
                                                .on_change(cx.listener(
                                                    |this, index: &usize, _, cx| {
                                                        this.invite_role = *index;
                                                        cx.notify();
                                                    },
                                                )),
                                        ),
                                )
                                .child(
                                    Label::new(tr("members.invite_hint"))
                                        .text_xs()
                                        .text_color(muted),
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
                                h_flex()
                                    .id(("invite-result", index))
                                    .items_center()
                                    .gap_1p5()
                                    .text_sm()
                                    .text_color(if *failed { theme.danger } else { muted })
                                    .child(
                                        Icon::new(if *failed {
                                            Lucide::CircleX
                                        } else {
                                            Lucide::Check
                                        })
                                        .size(px(13.)),
                                    )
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
                        .text_color(if error { theme.danger } else { muted })
                        .child(message),
                )
            })
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .p_4()
                    .gap_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary.opacity(0.15))
                    .child(crate::shared::workbench::section_heading(
                        "heading-members-members",
                        SharedString::from(format!("{} ({total_members})", tr("members.members"))),
                    ))
                    .child(members_body),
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
                        .min_w_0()
                        .p_4()
                        .gap_2()
                        .rounded_lg()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.secondary.opacity(0.15))
                        .child(crate::shared::workbench::section_heading(
                            "heading-members-invitations",
                            SharedString::from(format!(
                                "{} ({})",
                                tr("members.invitations"),
                                self.pending.len()
                            )),
                        ))
                        .children(pending),
                )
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

    #[test]
    fn address_validation_accepts_emails_and_federated_handles() {
        assert!(super::is_address("alice@example.com"));
        assert!(super::is_address("@alice:example.com"));
        assert!(super::is_address("@Alice:Example.com"));
        assert!(super::is_address("@bob.smith:notes.example.org:8443"));
        assert!(!super::is_address("@notahandle"));
        assert!(!super::is_address("@:example.com"));
        assert!(!super::is_address("@alice:"));
        assert!(!super::is_address("@alice:.."));
        assert!(!super::is_address("@admin:example.com"));
        assert!(!super::is_address("plain-text"));
    }

    #[test]
    fn remove_address_is_token_exact_for_overlapping_addresses() {
        assert_eq!(
            super::remove_address(
                "ada@example.com, ada@example.com.au, @ada:notes.example.org",
                "ada@example.com",
            ),
            "ada@example.com.au, @ada:notes.example.org"
        );
    }

    #[test]
    fn filter_members_matches_own_name_federated_handle_and_home_server() {
        use crate::shared::manage::MemberItem;
        use crate::shared::model::ItemId;

        let owner_role = ItemId([1; 16]);
        let editor_role = ItemId([2; 16]);
        let you_id = ItemId([10; 16]);
        let fed_id = ItemId([11; 16]);
        let members = vec![
            MemberItem {
                account: you_id,
                name: Some("Alice".into()),
                email: Some("me@local.test".into()),
                home_server: Some("local.test".into()),
                role: owner_role,
                role_name: "Owner".into(),
                owner: true,
                you: true,
                added_by: None,
                safety_number: None,
                verified: true,
            },
            MemberItem {
                account: fed_id,
                name: Some("Bob".into()),
                email: Some("@bob:notes.example.org".into()),
                home_server: Some("notes.example.org".into()),
                role: editor_role,
                role_name: "Editor".into(),
                owner: false,
                you: false,
                added_by: Some("Alice".into()),
                safety_number: None,
                verified: false,
            },
        ];

        let own = super::filter_members(&members, &super::RoleFilter::All, "alice");
        assert_eq!(own.len(), 1);
        assert_eq!(own[0].1.account, you_id);

        let by_server = super::filter_members(&members, &super::RoleFilter::All, "notes.example");
        assert_eq!(by_server.len(), 1);
        assert_eq!(by_server[0].1.account, fed_id);

        let by_handle = super::filter_members(&members, &super::RoleFilter::All, "@bob:notes");
        assert_eq!(by_handle.len(), 1);
        assert_eq!(by_handle[0].1.account, fed_id);
    }

    #[test]
    fn prune_role_filter_resets_when_no_members_remain() {
        use crate::shared::manage::MemberItem;
        use crate::shared::model::ItemId;

        let owner_role = ItemId([1; 16]);
        let editor_role = ItemId([2; 16]);
        let mut members = vec![MemberItem {
            account: ItemId([20; 16]),
            name: Some("Bob".into()),
            email: Some("bob@example.com".into()),
            home_server: None,
            role: editor_role,
            role_name: "Editor".into(),
            owner: false,
            you: false,
            added_by: None,
            safety_number: None,
            verified: false,
        }];

        let mut filter = super::RoleFilter::Unverified;
        super::prune_role_filter(&mut filter, &members);
        assert_eq!(filter, super::RoleFilter::Unverified);

        members[0].verified = true;
        super::prune_role_filter(&mut filter, &members);
        assert_eq!(filter, super::RoleFilter::All);

        let mut role_filter = super::RoleFilter::Role(owner_role);
        super::prune_role_filter(&mut role_filter, &members);
        assert_eq!(role_filter, super::RoleFilter::All);
    }
}
