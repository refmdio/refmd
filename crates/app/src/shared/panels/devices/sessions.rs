//! Storage usage, active browser/OAuth session rows (rendered inside the
//! unified Devices dialog), and received invitations for [`AccountPanel`].

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::AccountPanel;
use crate::i18n::{tr, tr_with};
use crate::shared::backend::settle;
use crate::shared::manage::{AccountUsage, Manage};
use crate::shared::panels::{format_bytes, usage_bar};

impl<B: Manage> AccountPanel<B> {
    fn revoke_session(&mut self, kind: String, id: String, cx: &mut Context<Self>) {
        let reply = self.backend.revoke_session(kind, id);
        settle(self, cx, reply, |this, result, cx| {
            this.session_status = Some(match result {
                Ok(()) => (tr("sessions.revoked"), false),
                Err(error) => (error.into(), true),
            });
            this.refresh(cx);
        });
    }

    fn decline_received_invitation(&mut self, id: String, cx: &mut Context<Self>) {
        let reply = self.backend.decline_invitation(id);
        settle(self, cx, reply, |this, result, cx| {
            match result {
                Ok(()) => cx.emit(super::AccountEvent::InvitationsChanged),
                Err(error) => this.error = Some(error.into()),
            }
            this.refresh(cx);
        });
    }

    pub(super) fn claim_federated_handle(&mut self, cx: &mut Context<Self>) {
        let localpart = self.handle_input.read(cx).value().trim().to_owned();
        if localpart.is_empty() || self.handle_busy {
            return;
        }
        self.handle_busy = true;
        self.handle_status = None;
        cx.notify();
        let reply = self.backend.claim_handle(localpart);
        settle(self, cx, reply, |this, result, cx| {
            this.handle_busy = false;
            match result {
                Ok(full_handle) => {
                    this.handle_status = Some((
                        tr_with("federation.handle_saved", &[("handle", &full_handle)]),
                        false,
                    ));
                }
                Err(error) => {
                    let message = if error.contains("handle_taken") {
                        tr("federation.handle_taken")
                    } else {
                        error.into()
                    };
                    this.handle_status = Some((message, true));
                }
            }
            this.refresh(cx);
        });
    }

    fn accept_federated_invite(&mut self, id: String, invite: String, cx: &mut Context<Self>) {
        if self.federated_invite_busy.is_some() {
            return;
        }
        self.federated_invite_busy = Some(id.clone());
        self.federated_invite_status = None;
        cx.notify();
        let reply = self.backend.accept_federated_invite(id, invite);
        settle(self, cx, reply, |this, result, cx| {
            this.federated_invite_busy = None;
            match result {
                Ok(_) => {
                    this.federated_invite_status = Some((tr("invitations.accepted"), false));
                    cx.emit(super::AccountEvent::InvitationsChanged);
                }
                Err(error) => {
                    this.federated_invite_status = Some((error.into(), true));
                }
            }
            this.refresh(cx);
        });
    }

    fn decline_federated_invite(&mut self, id: String, cx: &mut Context<Self>) {
        if self.federated_invite_busy.is_some() {
            return;
        }
        self.federated_invite_busy = Some(id.clone());
        cx.notify();
        let reply = self.backend.decline_federated_invite(id);
        settle(self, cx, reply, |this, result, cx| {
            this.federated_invite_busy = None;
            match result {
                Ok(()) => cx.emit(super::AccountEvent::InvitationsChanged),
                Err(error) => this.federated_invite_status = Some((error.into(), true)),
            }
            this.refresh(cx);
        });
    }

    pub(super) fn render_usage(&self, usage: &AccountUsage, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        v_flex()
            .id("account-storage-section")
            .w_full()
            .p_4()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .child(crate::shared::workbench::section_heading(
                "heading-account-storage",
                tr("storage.account_section"),
            ))
            .child(usage_bar(
                usage.account_bytes_used,
                usage.account_bytes_limit,
                cx,
            ))
            .when_some(usage.max_attachment_bytes, |this, max_att| {
                this.child(
                    Label::new(tr_with(
                        "storage.max_attachment",
                        &[("size", &format_bytes(max_att))],
                    ))
                    .text_xs()
                    .text_color(theme.muted_foreground),
                )
            })
            .into_any_element()
    }

    /// Renders active browser/OAuth session rows filtered by `query`, for
    /// inclusion in the unified Devices dialog.
    pub(super) fn render_session_rows(
        &self,
        query: &str,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let muted = cx.theme().muted_foreground;
        let needle = query.trim().to_ascii_lowercase();
        self.sessions
            .iter()
            .enumerate()
            .filter_map(|(idx, session)| {
                let title = match session.kind.as_str() {
                    "oauth" => {
                        tr_with("sessions.oauth_client", &[("client", &session.label)]).to_string()
                    }
                    _ => tr("sessions.browser_session").to_string(),
                };
                let created = session
                    .created_at
                    .as_deref()
                    .and_then(|s| s.get(..10))
                    .unwrap_or("-");
                if !needle.is_empty()
                    && !title.to_ascii_lowercase().contains(&needle)
                    && !session.label.to_ascii_lowercase().contains(&needle)
                    && !created.contains(&needle)
                {
                    return None;
                }
                let kind = session.kind.clone();
                let id = session.id.clone();
                let detail = tr_with("sessions.created_at", &[("date", created)]).to_string();
                Some(
                    h_flex()
                        .id(("session-row", idx))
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
                            Button::new(("revoke-session", idx))
                                .ghost()
                                .small()
                                .label(tr("sessions.revoke"))
                                .disabled(!self.backend.connected())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.revoke_session(kind.clone(), id.clone(), cx)
                                })),
                        )
                        .into_any_element(),
                )
            })
            .collect()
    }

    pub(super) fn render_received_invitations(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let rows: Vec<AnyElement> = self
            .received_invitations
            .iter()
            .enumerate()
            .map(|(idx, inv)| {
                let id = inv.id.clone();
                let ws_label = self.workspace_label(&inv.workspace);
                let date = inv.inserted_at.get(..10).unwrap_or(&inv.inserted_at);
                let status = if inv.accepted {
                    tr("invitations.waiting_for_member")
                } else {
                    tr("invitations.pending")
                };
                h_flex()
                    .id(("received-invitation", idx))
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .py_1()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(Label::new(ws_label).text_sm())
                            .child(
                                Label::new(format!("{status} · {date}"))
                                    .text_xs()
                                    .text_color(muted),
                            ),
                    )
                    .child(
                        Button::new(("decline-invitation", idx))
                            .ghost()
                            .small()
                            .label(tr("invitations.decline"))
                            .disabled(!self.backend.connected())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.decline_received_invitation(id.clone(), cx)
                            })),
                    )
                    .into_any_element()
            })
            .collect();

        v_flex()
            .id("received-invitations-section")
            .w_full()
            .p_4()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .child(crate::shared::workbench::section_heading(
                "heading-received-invitations",
                tr("invitations.received_section"),
            ))
            .children(rows)
            .into_any_element()
    }

    pub(super) fn render_federated_handle(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let server = self.handle_info.server_name.as_str();
        let hint = match &self.handle_info.handle {
            Some(handle) => tr_with(
                "federation.handle_hint",
                &[("handle", handle), ("server", server)],
            ),
            None => tr_with("federation.handle_empty_hint", &[("server", server)]),
        };
        v_flex()
            .id("federated-handle-section")
            .w_full()
            .p_4()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .child(crate::shared::workbench::section_heading(
                "heading-federated-handle",
                tr("federation.handle_section"),
            ))
            .when_some(self.handle_info.full_handle.clone(), |this, full| {
                this.child(Label::new(full).text_sm())
            })
            .child(Label::new(hint).text_xs().text_color(muted))
            .when(
                self.handle_info.federation_enabled && self.is_this_full_device(),
                |this| {
                    this.child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.handle_input).small()))
                            .child(
                                Button::new("claim-federated-handle")
                                    .primary()
                                    .small()
                                    .label(tr("federation.claim_handle"))
                                    .disabled(!self.backend.connected() || self.handle_busy)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.claim_federated_handle(cx)
                                    })),
                            ),
                    )
                },
            )
            .when_some(self.handle_status.clone(), |this, (msg, failed)| {
                this.child(Label::new(msg).text_xs().text_color(if failed {
                    theme.danger
                } else {
                    muted
                }))
            })
            .into_any_element()
    }

    pub(super) fn render_federated_invites(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let busy = self.federated_invite_busy.is_some();
        let rows: Vec<AnyElement> = self
            .federated_invites
            .iter()
            .map(|inv| {
                let id_accept = inv.id.clone();
                let id_decline = inv.id.clone();
                let raw_invite = inv.invite.clone();
                let row_id = ElementId::Name(format!("federated-invite-{}", inv.id).into());
                let accept_id =
                    ElementId::Name(format!("accept-federated-invite-{}", inv.id).into());
                let decline_id =
                    ElementId::Name(format!("decline-federated-invite-{}", inv.id).into());
                let title = inv
                    .preview_name
                    .clone()
                    .unwrap_or_else(|| self.workspace_label(&inv.workspace));
                let date = inv.received_at.get(..10).unwrap_or(&inv.received_at);
                let subtitle = format!(
                    "{} · {date}",
                    tr_with(
                        "invitations.from_server",
                        &[("server", &inv.inviter_server)]
                    )
                );
                h_flex()
                    .id(row_id)
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .py_1()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(Label::new(title).text_sm())
                            .child(Label::new(subtitle).text_xs().text_color(muted)),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new(accept_id)
                                    .primary()
                                    .small()
                                    .label(tr("invitations.accept"))
                                    .disabled(!self.backend.connected() || busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.accept_federated_invite(
                                            id_accept.clone(),
                                            raw_invite.clone(),
                                            cx,
                                        )
                                    })),
                            )
                            .child(
                                Button::new(decline_id)
                                    .ghost()
                                    .small()
                                    .label(tr("invitations.decline"))
                                    .disabled(!self.backend.connected() || busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.decline_federated_invite(id_decline.clone(), cx)
                                    })),
                            ),
                    )
                    .into_any_element()
            })
            .collect();

        v_flex()
            .id("federated-invitations-section")
            .w_full()
            .p_4()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .child(crate::shared::workbench::section_heading(
                "heading-federated-invitations",
                tr("invitations.federated_section"),
            ))
            .children(rows)
            .when_some(
                self.federated_invite_status.clone(),
                |this, (msg, failed)| {
                    this.child(Label::new(msg).text_xs().text_color(if failed {
                        theme.danger
                    } else {
                        muted
                    }))
                },
            )
            .into_any_element()
    }
}
