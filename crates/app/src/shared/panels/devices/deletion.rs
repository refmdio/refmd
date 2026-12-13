//! Account deletion wizard and blocking shared-workspace resolution for
//! [`AccountPanel`].

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::label::Label;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{AccountEvent, AccountPanel};
use crate::i18n::{tr, tr_with};
use crate::shared::backend::settle;
use crate::shared::manage::{Manage, MemberItem};
use crate::shared::model::ItemId;
use crate::shared::theme_parts::{SafeTone, alert_part, protected_surface, safe_text};

impl<B: Manage> AccountPanel<B> {
    fn start_delete_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.deleting_account = true;
        self.deletion_status = None;
        self.deletion_code_sent = false;
        self.deletion_password
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.deletion_code
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.deletion_confirm
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.load_deletion_preview(cx);
    }

    fn cancel_delete_account(&mut self, cx: &mut Context<Self>) {
        self.deleting_account = false;
        self.deletion_status = None;
        self.deletion_preview = None;
        self.blocking_members.clear();
        cx.notify();
    }

    fn load_deletion_preview(&mut self, cx: &mut Context<Self>) {
        self.deletion_loading = true;
        cx.notify();
        let reply = self.backend.account_deletion_preview();
        settle(self, cx, reply, |this, result, cx| {
            this.deletion_loading = false;
            match result {
                Ok(preview) => {
                    if !preview.has_password {
                        this.deletion_use_code = true;
                    }
                    let blocking: Vec<ItemId> = preview
                        .blocking_shared_workspaces
                        .iter()
                        .filter_map(|encoded| refmd_web_api::decode_id(encoded).map(ItemId))
                        .collect();
                    this.deletion_preview = Some(preview);
                    this.blocking_members.clear();
                    for ws in blocking {
                        let members_reply = this.backend.members(ws);
                        settle(this, cx, members_reply, move |this, members, cx| {
                            if let Ok(members) = members {
                                let demote = members
                                    .roles
                                    .iter()
                                    .find(|role| role.name == "Admin")
                                    .or_else(|| {
                                        members
                                            .roles
                                            .iter()
                                            .max_by_key(|role| role.permissions.count_ones())
                                    })
                                    .map(|role| role.role);
                                let others: Vec<MemberItem> =
                                    members.members.into_iter().filter(|m| !m.you).collect();
                                this.blocking_members.insert(ws, (others, demote));
                                cx.notify();
                            }
                        });
                    }
                }
                Err(error) => {
                    this.deletion_status = Some((error.into(), true));
                }
            }
            cx.notify();
        });
    }

    pub(super) fn workspace_label(&self, encoded: &str) -> String {
        if let Some(bytes) = refmd_web_api::decode_id(encoded) {
            let id = ItemId(bytes);
            if let Some(ws) = self.workspaces.iter().find(|w| w.workspace == id)
                && let Some(name) = ws.name.as_deref()
                && !name.trim().is_empty()
            {
                return name.trim().to_owned();
            }
            return crate::shared::text::short_id(&bytes);
        }
        encoded.to_owned()
    }

    fn resolve_blocking_transfer(
        &mut self,
        workspace: ItemId,
        account: ItemId,
        demote_to: ItemId,
        cx: &mut Context<Self>,
    ) {
        self.deletion_busy = true;
        self.deletion_status = None;
        cx.notify();
        let reply = self
            .backend
            .transfer_ownership(workspace, account, demote_to);
        settle(self, cx, reply, |this, result, cx| {
            this.deletion_busy = false;
            match result {
                Ok(()) => {
                    this.deletion_status = Some((tr("members.ownership_transferred"), false));
                    this.load_deletion_preview(cx);
                }
                Err(error) => {
                    this.deletion_status = Some((error.into(), true));
                    cx.notify();
                }
            }
        });
    }

    fn confirm_resolve_blocking_delete(
        &mut self,
        workspace: ItemId,
        ws_name: String,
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
                        "account_delete.delete_ws_title",
                        &[("name", &ws_name)],
                    ))
                    .description(tr("workspace_general.delete_hint"))
                    .confirm()
                    .ok_text(tr_with(
                        "workspace_general.delete_named_action",
                        &[("name", &ws_name)],
                    ))
                    .ok_variant(ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            this.deletion_busy = true;
                            this.deletion_status = None;
                            cx.notify();
                            let reply = this.backend.delete_workspace(workspace);
                            settle(this, cx, reply, |this, result, cx| {
                                this.deletion_busy = false;
                                match result {
                                    Ok(()) => this.load_deletion_preview(cx),
                                    Err(error) => {
                                        this.deletion_status = Some((error.into(), true));
                                        cx.notify();
                                    }
                                }
                            });
                        })
                        .ok();
                        true
                    })
            }),
        );
    }

    fn send_delete_code(&mut self, cx: &mut Context<Self>) {
        self.deletion_busy = true;
        self.deletion_status = None;
        cx.notify();
        let reply = self.backend.send_delete_account_code();
        settle(self, cx, reply, |this, result, cx| {
            this.deletion_busy = false;
            match result {
                Ok(()) => {
                    this.deletion_code_sent = true;
                    this.deletion_status = Some((tr("account_delete.code_sent"), false));
                }
                Err(error) => {
                    this.deletion_status = Some((error.into(), true));
                }
            }
            cx.notify();
        });
    }

    fn delete_account_ready(&self, cx: &App) -> bool {
        let Some(preview) = &self.deletion_preview else {
            return false;
        };
        if !preview.blocking_shared_workspaces.is_empty() || self.deletion_busy {
            return false;
        }
        let confirm = self.deletion_confirm.read(cx).value();
        if !confirm.trim().eq_ignore_ascii_case(preview.email.trim()) {
            return false;
        }
        if preview.has_password && !self.deletion_use_code {
            !self.deletion_password.read(cx).value().is_empty()
        } else {
            !self.deletion_code.read(cx).value().trim().is_empty()
        }
    }

    fn submit_delete_account(&mut self, cx: &mut Context<Self>) {
        if !self.delete_account_ready(cx) {
            return;
        }
        let Some(preview) = &self.deletion_preview else {
            return;
        };
        let (password, code) = if preview.has_password && !self.deletion_use_code {
            (
                Some(self.deletion_password.read(cx).value().to_string()),
                None,
            )
        } else {
            (
                None,
                Some(self.deletion_code.read(cx).value().trim().to_owned()),
            )
        };
        self.deletion_busy = true;
        self.deletion_status = None;
        cx.notify();
        let reply = self.backend.delete_account(password, code);
        settle(self, cx, reply, |this, result, cx| {
            this.deletion_busy = false;
            match result {
                Ok(()) => cx.emit(AccountEvent::SignedOutEverywhere),
                Err(code) => {
                    let message = match code.as_str() {
                        "invalid_credentials" => tr("account_delete.invalid_credentials"),
                        "reauth_required" => tr("account_delete.reauth_required"),
                        "blocking_workspaces" => {
                            this.load_deletion_preview(cx);
                            tr("account_delete.blocking_hint")
                        }
                        _ => code.into(),
                    };
                    this.deletion_status = Some((message, true));
                    cx.notify();
                }
            }
        });
    }


    pub(super) fn render_delete_account(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let ready = self.delete_account_ready(cx);
        protected_surface(true, cx)
            .id("account-danger-zone")
            .test_support()
            .w_full()
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().danger.opacity(0.45))
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        safe_text(tr("account_delete.section"), SafeTone::Danger, cx)
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        safe_text(tr("account_delete.hint"), SafeTone::Normal, cx).text_sm(),
                    )
                    .when(!self.deleting_account, |this| {
                        this.child(
                            h_flex().justify_end().child(
                                Button::new("delete-account")
                                    .danger()
                                    .label(tr("account_delete.button"))
                                    .disabled(!self.backend.connected())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.start_delete_account(window, cx)
                                    })),
                            ),
                        )
                    })
                    .when(self.deleting_account, |this| {
                        this.child(
                            v_flex()
                                .gap_3()
                                .when(self.deletion_loading, |this| {
                                    this.child(
                                        Label::new(tr("account_delete.loading"))
                                            .text_sm()
                                            .text_color(muted),
                                    )
                                })
                                .when_some(self.deletion_preview.clone(), |this, preview| {
                                    let personal_names: Vec<String> = preview
                                        .personal_workspaces
                                        .iter()
                                        .map(|id| self.workspace_label(id))
                                        .collect();
                                    let has_blocking =
                                        !preview.blocking_shared_workspaces.is_empty();
                                    let use_password =
                                        preview.has_password && !self.deletion_use_code;
                                    this.when(!personal_names.is_empty(), |this| {
                                        this.child(
                                            v_flex()
                                                .gap_1()
                                                .child(
                                                    Label::new(tr(
                                                        "account_delete.personal_workspaces",
                                                    ))
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(muted),
                                                )
                                                .child(
                                                    Label::new(personal_names.join(", "))
                                                        .text_sm(),
                                                ),
                                        )
                                    })
                                    .when(has_blocking, |this| {
                                        let items: Vec<AnyElement> = preview
                                            .blocking_shared_workspaces
                                            .iter()
                                            .enumerate()
                                            .map(|(ws_idx, encoded)| {
                                                let ws_name = self.workspace_label(encoded);
                                                let ws_id = refmd_web_api::decode_id(encoded)
                                                    .map(ItemId);
                                                let members_entry = ws_id.and_then(|id| {
                                                    self.blocking_members.get(&id).cloned()
                                                });
                                                let ws_name_for_del = ws_name.clone();
                                                v_flex()
                                                    .id(("blocking-workspace", ws_idx))
                                                    .p_3()
                                                    .gap_2()
                                                    .rounded(cx.theme().radius)
                                                    .border_1()
                                                    .border_color(cx.theme().border)
                                                    .child(
                                                        Label::new(ws_name)
                                                            .text_sm()
                                                            .font_weight(FontWeight::SEMIBOLD),
                                                    )
                                                    .when_some(
                                                        ws_id.zip(members_entry),
                                                        |this, (ws, (others, demote))| {
                                                            let transfer_buttons: Vec<AnyElement> =
                                                                match demote {
                                                                    Some(demote_role) => others
                                                                        .into_iter()
                                                                        .enumerate()
                                                                        .map(|(m_idx, member)| {
                                                                            let m_name = member
                                                                                .name
                                                                                .clone()
                                                                                .or_else(|| {
                                                                                    member
                                                                                        .email
                                                                                        .clone()
                                                                                })
                                                                                .unwrap_or_else(
                                                                                    || {
                                                                                        crate::shared::text::short_id(
                                                                                            &member.account.0,
                                                                                        )
                                                                                    },
                                                                                );
                                                                            let target =
                                                                                member.account;
                                                                            Button::new((
                                                                                "transfer-blocking-ws",
                                                                                ws_idx * 1000
                                                                                    + m_idx,
                                                                            ))
                                                                            .small()
                                                                            .outline()
                                                                            .label(tr_with(
                                                                                "account_delete.transfer_to",
                                                                                &[("name", &m_name)],
                                                                            ))
                                                                            .disabled(
                                                                                self.deletion_busy,
                                                                            )
                                                                            .on_click(cx.listener(
                                                                                move |this,
                                                                                      _,
                                                                                      _,
                                                                                      cx| {
                                                                                    this.resolve_blocking_transfer(
                                                                                        ws,
                                                                                        target,
                                                                                        demote_role,
                                                                                        cx,
                                                                                    )
                                                                                },
                                                                            ))
                                                                            .into_any_element()
                                                                        })
                                                                        .collect(),
                                                                    None => Vec::new(),
                                                                };
                                                            this.child(
                                                                h_flex()
                                                                    .gap_2()
                                                                    .flex_wrap()
                                                                    .children(transfer_buttons)
                                                                    .child(
                                                                        Button::new((
                                                                            "delete-blocking-ws",
                                                                            ws_idx,
                                                                        ))
                                                                        .small()
                                                                        .danger()
                                                                        .label(tr(
                                                                            "workspace_general.delete_action",
                                                                        ))
                                                                        .disabled(self.deletion_busy)
                                                                        .on_click(cx.listener(
                                                                            move |this,
                                                                                  _,
                                                                                  window,
                                                                                  cx| {
                                                                                this.confirm_resolve_blocking_delete(
                                                                                    ws,
                                                                                    ws_name_for_del
                                                                                        .clone(),
                                                                                    window,
                                                                                    cx,
                                                                                )
                                                                            },
                                                                        )),
                                                                    ),
                                                            )
                                                        },
                                                    )
                                                    .into_any_element()
                                            })
                                            .collect();
                                        this.child(
                                            v_flex()
                                                .gap_2()
                                                .child(
                                                    safe_text(
                                                        tr("account_delete.blocking_hint"),
                                                        SafeTone::Danger,
                                                        cx,
                                                    )
                                                    .text_sm(),
                                                )
                                                .children(items),
                                        )
                                    })
                                    .when(!has_blocking, |this| {
                                        let confirm_prompt = tr_with(
                                            "account_delete.type_email",
                                            &[("email", &preview.email)],
                                        );
                                        this.child(
                                            v_flex()
                                                .gap_2()
                                                .when(use_password, |this| {
                                                    this.child(
                                                        v_flex()
                                                            .gap_1()
                                                            .child(
                                                                Label::new(tr(
                                                                    "account.current_password",
                                                                ))
                                                                .text_xs()
                                                                .text_color(muted),
                                                            )
                                                            .child(
                                                                Input::new(&self.deletion_password)
                                                                    .id("delete-account-password")
                                                                    .aria_label(tr(
                                                                        "account.current_password",
                                                                    )),
                                                            ),
                                                    )
                                                    .child(
                                                        h_flex().child(
                                                            Button::new("delete-use-code")
                                                                .ghost()
                                                                .small()
                                                                .label(tr(
                                                                    "account_delete.use_code_instead",
                                                                ))
                                                                .on_click(cx.listener(
                                                                    |this, _, _, cx| {
                                                                        this.deletion_use_code =
                                                                            true;
                                                                        cx.notify();
                                                                    },
                                                                )),
                                                        ),
                                                    )
                                                })
                                                .when(!use_password, |this| {
                                                    this.child(
                                                        h_flex()
                                                            .gap_2()
                                                            .items_center()
                                                            .child(
                                                                Button::new(
                                                                    "send-delete-account-code",
                                                                )
                                                                .outline()
                                                                .small()
                                                                .label(if self.deletion_code_sent {
                                                                    tr("account_delete.resend_code")
                                                                } else {
                                                                    tr("account_delete.send_code")
                                                                })
                                                                .disabled(self.deletion_busy)
                                                                .on_click(cx.listener(
                                                                    |this, _, _, cx| {
                                                                        this.send_delete_code(cx)
                                                                    },
                                                                )),
                                                            )
                                                            .when(preview.has_password, |this| {
                                                                this.child(
                                                                    Button::new(
                                                                        "delete-use-password",
                                                                    )
                                                                    .ghost()
                                                                    .small()
                                                                    .label(tr(
                                                                        "account_delete.use_password_instead",
                                                                    ))
                                                                    .on_click(cx.listener(
                                                                        |this, _, _, cx| {
                                                                            this.deletion_use_code =
                                                                                false;
                                                                            cx.notify();
                                                                        },
                                                                    )),
                                                                )
                                                            }),
                                                    )
                                                    .child(
                                                        Input::new(&self.deletion_code)
                                                            .id("delete-account-code")
                                                            .aria_label(tr(
                                                                "account_delete.code_placeholder",
                                                            )),
                                                    )
                                                })
                                                .child(
                                                    v_flex()
                                                        .gap_1()
                                                        .child(
                                                            Label::new(confirm_prompt.clone())
                                                                .text_xs()
                                                                .text_color(muted),
                                                        )
                                                        .child(
                                                            Input::new(&self.deletion_confirm)
                                                                .id("delete-account-confirm")
                                                                .aria_label(confirm_prompt),
                                                        ),
                                                ),
                                        )
                                    })
                                })
                                .when_some(
                                    self.deletion_status.clone(),
                                    |this, (message, error)| {
                                        this.child(
                                            div()
                                                .id("delete-account-status")
                                                .role(Role::Status)
                                                .test_support()
                                                .text_sm()
                                                .text_color(if error {
                                                    cx.theme().danger
                                                } else {
                                                    muted
                                                })
                                                .child(message),
                                        )
                                    },
                                )
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .justify_end()
                                        .child(
                                            Button::new("cancel-delete-account")
                                                .outline()
                                                .label(tr("common.cancel"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.cancel_delete_account(cx)
                                                })),
                                        )
                                        .child(
                                            Button::new("confirm-delete-account")
                                                .danger()
                                                .label(tr("account_delete.confirm_button"))
                                                .disabled(!ready || !self.backend.connected())
                                                .loading(self.deletion_busy)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.submit_delete_account(cx)
                                                })),
                                        ),
                                ),
                        )
                    }),
            )
            .into_any_element()
    }
}
