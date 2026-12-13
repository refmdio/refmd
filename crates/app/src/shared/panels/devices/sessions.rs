//! Storage usage, active browser/OAuth sessions, and received invitations for
//! [`AccountPanel`].

use gpui_kit::component::button::{Button, ButtonVariants as _};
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
            if let Err(error) = result {
                this.error = Some(error.into());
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

    pub(super) fn render_sessions(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let rows: Vec<AnyElement> =
            self.sessions
                .iter()
                .enumerate()
                .map(|(idx, session)| {
                    let kind = session.kind.clone();
                    let id = session.id.clone();
                    let title = match session.kind.as_str() {
                        "oauth" => tr_with("sessions.oauth_client", &[("client", &session.label)])
                            .to_string(),
                        _ => tr("sessions.browser_session").to_string(),
                    };
                    let created = session
                        .created_at
                        .as_deref()
                        .and_then(|s| s.get(..10))
                        .unwrap_or("-");
                    let detail = tr_with("sessions.created_at", &[("date", created)]).to_string();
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
                        .into_any_element()
                })
                .collect();

        v_flex()
            .id("account-sessions-section")
            .w_full()
            .p_4()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .child(crate::shared::workbench::section_heading(
                "heading-account-sessions",
                tr("sessions.section"),
            ))
            .children(rows)
            .when_some(self.session_status.clone(), |this, (msg, err)| {
                this.child(Label::new(msg).text_sm().text_color(if err {
                    theme.danger
                } else {
                    muted
                }))
            })
            .into_any_element()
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
}
