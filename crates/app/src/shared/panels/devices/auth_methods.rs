//! Sign-in methods (password, passkeys, email change, linked providers) for
//! [`AccountPanel`].

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::label::Label;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::AccountPanel;
use crate::i18n::{tr, tr_with};
use crate::shared::backend::settle;
use crate::shared::manage::{AuthMethods, Manage};
use crate::shared::theme_parts::alert_part;

impl<B: Manage> AccountPanel<B> {
    fn save_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving_password {
            return;
        }
        let has_password = self
            .auth_methods
            .as_ref()
            .is_some_and(|info| info.has_password);
        let (current, reset_code) = if has_password && self.password_use_reset_code {
            (
                None,
                Some(self.password_reset_code.read(cx).value().trim().to_owned()),
            )
        } else if has_password {
            (
                Some(self.current_password.read(cx).value().to_string()),
                None,
            )
        } else {
            (None, None)
        };
        let password = self.new_password.read(cx).value().to_string();
        let confirm = self.confirm_password.read(cx).value().to_string();

        if password.chars().count() < 12 {
            self.password_status = Some((tr("account.password_too_short"), true));
            cx.notify();
            return;
        }
        if password != confirm {
            self.password_status = Some((tr("account.password_mismatch"), true));
            cx.notify();
            return;
        }
        if has_password
            && !self.password_use_reset_code
            && current.as_deref().unwrap_or_default().is_empty()
        {
            self.password_status = Some((tr("account.current_password_invalid"), true));
            cx.notify();
            return;
        }
        if has_password
            && self.password_use_reset_code
            && reset_code.as_deref().unwrap_or_default().is_empty()
        {
            self.password_status = Some((tr("account.invalid_code"), true));
            cx.notify();
            return;
        }

        self.saving_password = true;
        self.password_status = None;
        cx.notify();
        let reply = self
            .backend
            .set_password(current, reset_code, password, confirm);
        let current_input = self.current_password.clone();
        let code_input = self.password_reset_code.clone();
        let new_input = self.new_password.clone();
        let confirm_input = self.confirm_password.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = reply.await;
            this.update_in(cx, |this, window, cx| {
                this.saving_password = false;
                match result {
                    Ok(()) => {
                        this.editing_password = false;
                        this.password_use_reset_code = false;
                        this.password_reset_code_sent = false;
                        this.password_status = Some((tr("account.password_saved"), false));
                        current_input.update(cx, |i, cx| i.set_value("", window, cx));
                        code_input.update(cx, |i, cx| i.set_value("", window, cx));
                        new_input.update(cx, |i, cx| i.set_value("", window, cx));
                        confirm_input.update(cx, |i, cx| i.set_value("", window, cx));
                        if let Some(info) = this.auth_methods.as_mut() {
                            info.has_password = true;
                        }
                        this.refresh(cx);
                    }
                    Err(code) => {
                        let message = match code.as_str() {
                            "password_too_short" => tr("account.password_too_short"),
                            "password_mismatch" => tr("account.password_mismatch"),
                            "current_password_invalid" => tr("account.current_password_invalid"),
                            "invalid_code" => tr("account.invalid_code"),
                            _ => SharedString::from(code),
                        };
                        this.password_status = Some((message, true));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn send_password_reset_code(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.request_password_reset_code();
        settle(self, cx, reply, |this, result, cx| {
            match result {
                Ok(()) => {
                    this.password_reset_code_sent = true;
                    this.password_status = Some((tr("account.reset_code_sent"), false));
                }
                Err(code) => this.password_status = Some((code.into(), true)),
            }
            cx.notify();
        });
    }

    fn confirm_remove_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                alert
                    .title(tr("account.remove_password_title"))
                    .description(tr("account.remove_password_hint"))
                    .confirm()
                    .ok_text(tr("account.remove_password"))
                    .ok_variant(ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            let reply = this.backend.remove_password();
                            settle(this, cx, reply, |this, result, cx| {
                                match result {
                                    Ok(()) => {
                                        this.editing_password = false;
                                        this.password_status =
                                            Some((tr("account.password_removed"), false));
                                        this.refresh(cx);
                                    }
                                    Err(code) if code == "last_method" => {
                                        this.password_status =
                                            Some((tr("account.last_method_error"), true));
                                    }
                                    Err(code) => {
                                        this.password_status = Some((code.into(), true));
                                    }
                                }
                                cx.notify();
                            });
                        })
                        .ok();
                        true
                    })
            }),
        );
    }

    fn start_rename_passkey(
        &mut self,
        id: String,
        current: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.renaming_passkey = Some(id);
        self.passkey_label_input.update(cx, |input, cx| {
            input.set_value(current, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn save_passkey_label(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.renaming_passkey.clone() else {
            return;
        };
        let label = self.passkey_label_input.read(cx).value().trim().to_owned();
        let reply = self.backend.rename_passkey(id, label);
        settle(self, cx, reply, |this, result, cx| {
            this.renaming_passkey = None;
            match result {
                Ok(()) => {
                    this.passkey = Some((tr("passkey.renamed"), false));
                    this.refresh(cx);
                }
                Err(error) => this.passkey = Some((error.into(), true)),
            }
            cx.notify();
        });
    }

    fn confirm_delete_passkey(
        &mut self,
        id: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                let id = id.clone();
                alert
                    .title(tr_with("passkey.delete_title", &[("name", &name)]))
                    .description(tr("passkey.delete_hint"))
                    .confirm()
                    .ok_text(tr("common.remove"))
                    .ok_variant(ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        let id = id.clone();
                        this.update(cx, |this, cx| {
                            let reply = this.backend.delete_passkey(id);
                            settle(this, cx, reply, |this, result, cx| {
                                match result {
                                    Ok(()) => {
                                        this.passkey = Some((tr("passkey.deleted"), false));
                                        this.refresh(cx);
                                    }
                                    Err(code) if code == "last_method" => {
                                        this.passkey =
                                            Some((tr("account.last_method_error"), true));
                                    }
                                    Err(error) => this.passkey = Some((error.into(), true)),
                                }
                                cx.notify();
                            });
                        })
                        .ok();
                        true
                    })
            }),
        );
    }

    fn confirm_unlink_provider(
        &mut self,
        provider: String,
        display_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                let provider = provider.clone();
                alert
                    .title(tr_with(
                        "account.unlink_provider_title",
                        &[("name", &display_name)],
                    ))
                    .description(tr("account.unlink_provider_hint"))
                    .confirm()
                    .ok_text(tr("account.unlink"))
                    .ok_variant(ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        let provider = provider.clone();
                        this.update(cx, |this, cx| {
                            let reply = this.backend.unlink_provider(provider);
                            settle(this, cx, reply, |this, result, cx| {
                                match result {
                                    Ok(()) => {
                                        this.provider_status =
                                            Some((tr("account.provider_unlinked"), false));
                                        this.refresh(cx);
                                    }
                                    Err(code) if code == "last_method" => {
                                        this.provider_status =
                                            Some((tr("account.last_method_error"), true));
                                    }
                                    Err(error) => this.provider_status = Some((error.into(), true)),
                                }
                                cx.notify();
                            });
                        })
                        .ok();
                        true
                    })
            }),
        );
    }

    fn request_email_change_code(&mut self, cx: &mut Context<Self>) {
        if self.email_change_busy {
            return;
        }
        let email = self.new_email_input.read(cx).value().trim().to_owned();
        if email.is_empty() {
            self.email_change_status = Some((tr("email_change.invalid_email"), true));
            cx.notify();
            return;
        }
        self.email_change_busy = true;
        self.email_change_status = None;
        cx.notify();
        let reply = self.backend.request_email_change(email);
        settle(self, cx, reply, |this, result, cx| {
            this.email_change_busy = false;
            match result {
                Ok(()) => {
                    this.email_change_code_sent = true;
                    this.email_change_status = Some((tr("email_change.code_sent"), false));
                }
                Err(code) => {
                    let msg = match code.as_str() {
                        "invalid_email" => tr("email_change.invalid_email"),
                        "same_email" => tr("email_change.same_email"),
                        "email_taken" => tr("email_change.email_taken"),
                        "rate_limited" => tr("account.rate_limited"),
                        _ => SharedString::from(code),
                    };
                    this.email_change_status = Some((msg, true));
                }
            }
            cx.notify();
        });
    }

    fn submit_email_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.email_change_busy {
            return;
        }
        let has_password = self
            .auth_methods
            .as_ref()
            .is_some_and(|info| info.has_password);
        let email = self.new_email_input.read(cx).value().trim().to_owned();
        let code = self
            .email_change_code_input
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let current_password = if has_password {
            Some(
                self.email_change_password_input
                    .read(cx)
                    .value()
                    .to_string(),
            )
        } else {
            None
        };
        if email.is_empty() || code.is_empty() {
            self.email_change_status = Some((tr("account.invalid_code"), true));
            cx.notify();
            return;
        }
        self.email_change_busy = true;
        self.email_change_status = None;
        cx.notify();
        let reply = self
            .backend
            .confirm_email_change(email, code, current_password);
        let email_in = self.new_email_input.clone();
        let code_in = self.email_change_code_input.clone();
        let pw_in = self.email_change_password_input.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = reply.await;
            this.update_in(cx, |this, window, cx| {
                this.email_change_busy = false;
                match result {
                    Ok(()) => {
                        this.editing_email = false;
                        this.email_change_code_sent = false;
                        this.email_change_status = Some((tr("email_change.saved"), false));
                        email_in.update(cx, |i, cx| i.set_value("", window, cx));
                        code_in.update(cx, |i, cx| i.set_value("", window, cx));
                        pw_in.update(cx, |i, cx| i.set_value("", window, cx));
                        this.refresh(cx);
                    }
                    Err(code) => {
                        let msg = match code.as_str() {
                            "invalid_email" => tr("email_change.invalid_email"),
                            "same_email" => tr("email_change.same_email"),
                            "email_taken" => tr("email_change.email_taken"),
                            "invalid_code" => tr("account.invalid_code"),
                            "current_password_invalid" => tr("account.current_password_invalid"),
                            "rate_limited" => tr("account.rate_limited"),
                            _ => SharedString::from(code),
                        };
                        this.email_change_status = Some((msg, true));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn render_sign_in_methods(
        &self,
        info: &AuthMethods,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let password_enabled = info.methods.iter().any(|m| m == "password");
        let passkey_enabled = info.methods.iter().any(|m| m == "passkey");

        let pill = |label: SharedString, active: bool| {
            div()
                .px_2()
                .py(px(2.))
                .rounded_md()
                .text_xs()
                .bg(if active { theme.secondary } else { theme.muted })
                .text_color(if active { theme.foreground } else { muted })
                .child(label)
        };

        let mut badges: Vec<AnyElement> = Vec::new();
        for method in &info.methods {
            let label = match method.as_str() {
                "password" => {
                    let status = if info.has_password {
                        tr("account.password_set_badge")
                    } else {
                        tr("account.password_unset_badge")
                    };
                    SharedString::from(format!("{} ({})", tr("account.method_password"), status))
                }
                "passkey" => {
                    if info.passkey_count > 0 {
                        SharedString::from(format!(
                            "{} ({})",
                            tr("account.method_passkey"),
                            tr_with(
                                "account.passkeys_count",
                                &[("count", &info.passkey_count.to_string())]
                            )
                        ))
                    } else {
                        tr("account.method_passkey")
                    }
                }
                "email_code" => tr("account.method_email_code"),
                "github" => tr("account.method_github"),
                "oidc" => info
                    .oidc_provider
                    .clone()
                    .map(SharedString::from)
                    .unwrap_or_else(|| tr("account.method_oidc")),
                other => SharedString::from(other.to_owned()),
            };
            let active = method != "password" || info.has_password;
            badges.push(pill(label, active).into_any_element());
        }

        let mut card = v_flex()
            .id("sign-in-methods-section")
            .w_full()
            .gap_3()
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .child(crate::shared::workbench::section_heading(
                "heading-sign-in-methods",
                tr("account.sign_in_methods"),
            ))
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        Label::new(tr_with(
                            "account.sign_in_methods_hint",
                            &[("email", &info.email)],
                        ))
                        .text_sm()
                        .text_color(muted),
                    )
                    .when(!self.editing_email, |this| {
                        this.child(
                            Button::new("toggle-email-change")
                                .outline()
                                .small()
                                .label(tr("email_change.button"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.editing_email = true;
                                    this.email_change_status = None;
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .when(self.editing_email, |this| {
                this.child(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .p_3()
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(theme.border)
                        .child(
                            Label::new(tr("email_change.hint"))
                                .text_xs()
                                .text_color(muted),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    div().flex_1().min_w_0().child(
                                        Input::new(&self.new_email_input)
                                            .id("new-email")
                                            .aria_label(tr("email_change.new_email_placeholder")),
                                    ),
                                )
                                .child(
                                    Button::new("send-email-change-code")
                                        .outline()
                                        .label(if self.email_change_code_sent {
                                            tr("account_delete.resend_code")
                                        } else {
                                            tr("account_delete.send_code")
                                        })
                                        .disabled(self.email_change_busy)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.request_email_change_code(cx)
                                        })),
                                ),
                        )
                        .when(self.email_change_code_sent, |this| {
                            this.child(
                                Input::new(&self.email_change_code_input)
                                    .id("email-change-code")
                                    .aria_label(tr("account_delete.code_placeholder")),
                            )
                            .when(info.has_password, |this| {
                                this.child(
                                    Input::new(&self.email_change_password_input)
                                        .id("email-change-password")
                                        .aria_label(tr("account.current_password")),
                                )
                            })
                        })
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("cancel-email-change")
                                        .ghost()
                                        .label(tr("common.cancel"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.editing_email = false;
                                            this.email_change_code_sent = false;
                                            this.email_change_status = None;
                                            cx.notify();
                                        })),
                                )
                                .when(self.email_change_code_sent, |this| {
                                    this.child(
                                        Button::new("confirm-email-change")
                                            .primary()
                                            .label(tr("email_change.confirm"))
                                            .loading(self.email_change_busy)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.submit_email_change(window, cx)
                                            })),
                                    )
                                }),
                        ),
                )
            })
            .when_some(self.email_change_status.clone(), |this, (msg, failed)| {
                this.child(
                    div()
                        .id("email-change-status")
                        .role(Role::Status)
                        .test_support()
                        .text_sm()
                        .text_color(if failed { theme.danger } else { muted })
                        .child(msg),
                )
            })
            .child(h_flex().flex_wrap().gap_2().children(badges));

        let external_providers: Vec<(&str, String)> = ["oidc", "github"]
            .into_iter()
            .filter(|provider| info.methods.iter().any(|m| m == provider))
            .map(|provider| {
                let label = match provider {
                    "github" => tr("account.method_github").to_string(),
                    "oidc" => info
                        .oidc_provider
                        .clone()
                        .unwrap_or_else(|| tr("account.method_oidc").to_string()),
                    other => other.to_owned(),
                };
                (provider, label)
            })
            .collect();

        if !info.linked_providers.is_empty() || !external_providers.is_empty() {
            let mut rows: Vec<AnyElement> = Vec::new();
            for (idx, provider) in info.linked_providers.iter().enumerate() {
                let provider_id = provider.clone();
                let label = match provider.as_str() {
                    "github" => tr("account.method_github").to_string(),
                    "oidc" => info
                        .oidc_provider
                        .clone()
                        .unwrap_or_else(|| tr("account.method_oidc").to_string()),
                    other => other.to_owned(),
                };
                let display = label.clone();
                rows.push(
                    h_flex()
                        .id(("linked-provider", idx))
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            Label::new(tr_with("account.provider_linked", &[("name", &label)]))
                                .text_sm(),
                        )
                        .child(
                            Button::new(("unlink-provider", idx))
                                .ghost()
                                .small()
                                .label(tr("account.unlink"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.confirm_unlink_provider(
                                        provider_id.clone(),
                                        display.clone(),
                                        window,
                                        cx,
                                    )
                                })),
                        )
                        .into_any_element(),
                );
            }
            for (idx, (provider, label)) in external_providers.iter().enumerate() {
                if info.linked_providers.iter().any(|p| p == provider) {
                    continue;
                }
                if let Some(url) = self.backend.link_provider_url(provider) {
                    rows.push(
                        h_flex()
                            .id(("linkable-provider", idx))
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .child(
                                Label::new(tr_with(
                                    "account.provider_not_linked",
                                    &[("name", label)],
                                ))
                                .text_sm()
                                .text_color(muted),
                            )
                            .child(
                                Button::new(("link-provider", idx))
                                    .outline()
                                    .small()
                                    .label(tr_with("account.link_provider", &[("name", label)]))
                                    .disabled(!self.backend.connected())
                                    .on_click(move |_, _, cx| cx.open_url(&url)),
                            )
                            .into_any_element(),
                    );
                }
            }
            if !rows.is_empty() || self.provider_status.is_some() {
                card = card.child(v_flex().gap_1().pt_1().children(rows).when_some(
                    self.provider_status.clone(),
                    |this, (msg, failed)| {
                        this.child(Label::new(msg).text_sm().text_color(if failed {
                            theme.danger
                        } else {
                            muted
                        }))
                    },
                ));
            }
        }

        if password_enabled {
            if !self.editing_password {
                card = card.child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            Button::new("toggle-password-form")
                                .label(if info.has_password {
                                    tr("account.change_password")
                                } else {
                                    tr("account.set_password")
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.editing_password = true;
                                    this.password_use_reset_code = false;
                                    this.password_reset_code_sent = false;
                                    this.password_status = None;
                                    cx.notify();
                                })),
                        )
                        .when(info.has_password, |this| {
                            this.child(
                                Button::new("remove-password")
                                    .ghost()
                                    .label(tr("account.remove_password"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.confirm_remove_password(window, cx)
                                    })),
                            )
                        }),
                );
            } else {
                card = card.child(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .p_3()
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(theme.border)
                        .child(
                            Label::new(if info.has_password {
                                tr("account.password_change_hint")
                            } else {
                                tr("account.password_set_hint")
                            })
                            .text_sm()
                            .text_color(muted),
                        )
                        .when(info.has_password && !self.password_use_reset_code, |this| {
                            this.child(
                                Input::new(&self.current_password)
                                    .id("account-current-password")
                                    .aria_label(tr("account.current_password")),
                            )
                            .child(
                                h_flex().child(
                                    Button::new("password-forgot-use-code")
                                        .ghost()
                                        .small()
                                        .label(tr("account.forgot_password_use_code"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.password_use_reset_code = true;
                                            this.send_password_reset_code(cx);
                                        })),
                                ),
                            )
                        })
                        .when(info.has_password && self.password_use_reset_code, |this| {
                            this.child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        Button::new("resend-password-reset-code")
                                            .outline()
                                            .small()
                                            .label(if self.password_reset_code_sent {
                                                tr("account_delete.resend_code")
                                            } else {
                                                tr("account_delete.send_code")
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.send_password_reset_code(cx)
                                            })),
                                    )
                                    .child(
                                        Button::new("password-use-current")
                                            .ghost()
                                            .small()
                                            .label(tr("account.use_current_password_instead"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.password_use_reset_code = false;
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .child(
                                Input::new(&self.password_reset_code)
                                    .id("account-reset-code")
                                    .aria_label(tr("account_delete.code_placeholder")),
                            )
                        })
                        .child(
                            Input::new(&self.new_password)
                                .id("account-new-password")
                                .aria_label(tr("account.new_password")),
                        )
                        .child(
                            Input::new(&self.confirm_password)
                                .id("account-confirm-password")
                                .aria_label(tr("account.confirm_password")),
                        )
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("cancel-password-form")
                                        .ghost()
                                        .label(tr("common.cancel"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.editing_password = false;
                                            this.password_use_reset_code = false;
                                            this.password_status = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("save-account-password")
                                        .primary()
                                        .label(tr("account.save_password"))
                                        .loading(self.saving_password)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.save_password(window, cx)
                                        })),
                                ),
                        ),
                );
            }
        }

        if let Some((message, failed)) = self.password_status.clone() {
            card = card.child(
                div()
                    .id("password-status")
                    .role(Role::Status)
                    .aria_label(message.clone())
                    .test_support()
                    .child(Label::new(message).text_sm().text_color(if failed {
                        theme.danger
                    } else {
                        muted
                    })),
            );
        }

        if passkey_enabled {
            let passkey_rows: Vec<AnyElement> = info
                .passkeys
                .iter()
                .enumerate()
                .map(|(idx, pk)| {
                    let id = pk.id.clone();
                    let label = pk
                        .label
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| {
                            tr_with("passkey.default_name", &[("n", &(idx + 1).to_string())])
                                .to_string()
                        });
                    let is_renaming = self.renaming_passkey.as_deref() == Some(pk.id.as_str());
                    let id_for_rename = id.clone();
                    let label_for_rename = label.clone();
                    let id_for_delete = id.clone();
                    let label_for_delete = label.clone();
                    let date = pk.inserted_at.get(..10).unwrap_or(&pk.inserted_at);
                    let meta = match pk.last_used_at.as_deref().and_then(|d| d.get(..10)) {
                        Some(used) => {
                            tr_with("passkey.meta_used", &[("added", date), ("used", used)])
                                .to_string()
                        }
                        None => tr_with("passkey.meta_added", &[("added", date)]).to_string(),
                    };
                    if is_renaming {
                        h_flex()
                            .id(("passkey-row", idx))
                            .gap_2()
                            .items_center()
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.passkey_label_input)
                                        .id("passkey-label-input")
                                        .aria_label(tr("passkey.label_placeholder")),
                                ),
                            )
                            .child(
                                Button::new("save-passkey-label")
                                    .primary()
                                    .small()
                                    .label(tr("common.save"))
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.save_passkey_label(cx)),
                                    ),
                            )
                            .child(
                                Button::new("cancel-passkey-label")
                                    .ghost()
                                    .small()
                                    .label(tr("common.cancel"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.renaming_passkey = None;
                                        cx.notify();
                                    })),
                            )
                            .into_any_element()
                    } else {
                        h_flex()
                            .id(("passkey-row", idx))
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Label::new(label).text_sm())
                                    .child(Label::new(meta).text_xs().text_color(muted)),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .child(
                                        Button::new(("rename-passkey", idx))
                                            .ghost()
                                            .small()
                                            .label(tr("common.rename"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.start_rename_passkey(
                                                    id_for_rename.clone(),
                                                    label_for_rename.clone(),
                                                    window,
                                                    cx,
                                                )
                                            })),
                                    )
                                    .child(
                                        Button::new(("delete-passkey", idx))
                                            .ghost()
                                            .small()
                                            .label(tr("common.remove"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.confirm_delete_passkey(
                                                    id_for_delete.clone(),
                                                    label_for_delete.clone(),
                                                    window,
                                                    cx,
                                                )
                                            })),
                                    ),
                            )
                            .into_any_element()
                    }
                })
                .collect();

            card = card.child(
                v_flex()
                    .gap_2()
                    .pt_2()
                    .child(crate::shared::workbench::section_heading(
                        "heading-passkeys",
                        tr("passkey.section"),
                    ))
                    .when(!passkey_rows.is_empty(), |this| this.children(passkey_rows))
                    .when(self.backend.can_add_passkey(), |this| {
                        this.child(
                            h_flex().child(
                                Button::new("add-passkey")
                                    .label(tr("passkey.add"))
                                    .loading(self.adding_passkey)
                                    .disabled(self.adding_passkey)
                                    .on_click(cx.listener(|this, _, _, cx| this.add_passkey(cx))),
                            ),
                        )
                    })
                    .when(!self.backend.can_add_passkey(), |this| {
                        this.child(
                            Label::new(tr("passkey.desktop_add_hint"))
                                .text_xs()
                                .text_color(muted),
                        )
                    })
                    .when_some(self.passkey.clone(), |this, (message, error)| {
                        this.child(
                            div()
                                .id("passkey-message")
                                .role(Role::Status)
                                .aria_label(message.clone())
                                .test_support()
                                .text_sm()
                                .text_color(if error { theme.danger } else { muted })
                                .child(message),
                        )
                    }),
            );
        }

        card.into_any_element()
    }

    fn add_passkey(&mut self, cx: &mut Context<Self>) {
        self.adding_passkey = true;
        self.passkey = None;
        cx.notify();
        let reply = self.backend.add_passkey();
        settle(self, cx, reply, |this, result, cx| {
            this.adding_passkey = false;
            this.passkey = Some(match result {
                Ok(()) => (tr("passkey.added"), false),
                Err(error) => (tr_with("passkey.add_failed", &[("error", &error)]), true),
            });
            cx.notify();
        });
    }

    pub(super) fn render_passkeys(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .gap_2()
            .child(crate::shared::workbench::section_heading(
                "heading-passkeys",
                tr("passkey.section"),
            ))
            .child(
                Label::new(tr("passkey.add_hint"))
                    .text_sm()
                    .text_color(muted),
            )
            .child(
                h_flex().child(
                    Button::new("add-passkey")
                        .label(tr("passkey.add"))
                        .loading(self.adding_passkey)
                        .disabled(self.adding_passkey)
                        .on_click(cx.listener(|this, _, _, cx| this.add_passkey(cx))),
                ),
            )
            .when_some(self.passkey.clone(), |this, (message, error)| {
                this.child(
                    div()
                        .id("passkey-message")
                        .role(Role::Status)
                        .aria_label(message.clone())
                        .test_support()
                        .text_sm()
                        .text_color(if error { cx.theme().danger } else { muted })
                        .child(message),
                )
            })
            .into_any_element()
    }
}
