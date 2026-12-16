//! Protected pre-workbench screens and top-level `Render` implementation for [`WebShell`].

use super::*;

/// A centered screen with a title, a description, and actions. The screens
/// before the notes open, signing in, creating the account, and its recovery
/// key, are a protected part (themes section 8): their colors and face are
/// the client's own, legible whatever the theme.
fn panel(title: &str, description: &str, cx: &App) -> Div {
    protected_surface(false, cx)
        .flex()
        .flex_col()
        .size_full()
        .items_center()
        .justify_center()
        .gap_3()
        .px_6()
        .child(
            safe_text(title.to_owned(), SafeTone::Normal, cx)
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(div().max_w(px(520.)).text_center().child(safe_text(
            description.to_owned(),
            SafeTone::Muted,
            cx,
        )))
}

impl Render for WebShell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        appearance::sync_browser_theme_color(cx.theme().sidebar);
        if !self.fonts_ready {
            return div()
                .size_full()
                .bg(cx.theme().background)
                .into_any_element();
        }
        // The screens before the notes open are protected with their fields
        // (themes section 8); the workbench releases them once shown.
        if !matches!(self.screen, Screen::Workbench(..)) {
            crate::shared::theme_parts::protect_controls(cx);
        }
        // The screens before the notes open offer the choice of language.
        let choose = matches!(
            self.screen,
            Screen::Passkey { .. }
                | Screen::UnlockLink { .. }
                | Screen::NeedsAccount { .. }
                | Screen::OtherDevice
                | Screen::OpenElsewhere
                | Screen::Failed(_)
        );
        let screen = match &self.screen {
            // Signed out, the page is on its way to the server's sign-in
            // page, the one place where users sign in.
            Screen::Starting | Screen::SignedOut => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .bg(cx.theme().background)
                .child(Label::new(tr("app.opening")).text_color(cx.theme().muted_foreground))
                .into_any_element(),
            Screen::NeedsAccount {
                creating,
                recovery_key,
                saved,
                federation_enabled,
                server_name,
            } => {
                let empty = self.display_name.read(cx).value().trim().is_empty();
                let handle_raw = self.handle.read(cx).value().trim().to_ascii_lowercase();
                let federation_enabled = *federation_enabled;
                let server_label = server_name.to_string();
                let handle_invalid = federation_enabled
                    && !handle_raw.is_empty()
                    && !is_valid_handle_localpart(&handle_raw);
                let handle_checking = federation_enabled
                    && !handle_raw.is_empty()
                    && matches!(&self.handle_availability, HandleAvailability::Checking(v) if v == &handle_raw);
                let handle_available = federation_enabled
                    && !handle_raw.is_empty()
                    && matches!(&self.handle_availability, HandleAvailability::Available(v) if v == &handle_raw);
                let handle_taken = federation_enabled
                    && !handle_raw.is_empty()
                    && matches!(&self.handle_availability, HandleAvailability::Taken(v) if v == &handle_raw);
                let copy_key = recovery_key.to_string();
                let download_key = recovery_key.to_string();
                let display_key = recovery_key.clone();
                let saved = *saved;
                let creating = *creating;
                panel(&tr("sign_in.setup_title"), &tr("sign_in.setup_hint"), cx)
                    .child(
                        div().w(px(500.)).max_w_full().child(
                            Form::new()
                                .child(
                                    Field::new()
                                        .label(tr("sign_in.setup_name_label"))
                                        .description(tr("sign_in.setup_name_hint"))
                                        .child(
                                            Input::new(&self.display_name)
                                                .id("setup-display-name")
                                                .aria_label(tr("sign_in.setup_name_label")),
                                        ),
                                )
                                .when(federation_enabled, |form| {
                                    let description = if handle_raw.is_empty() {
                                        tr_with(
                                            "sign_in.setup_handle_hint",
                                            &[("server", &server_label)],
                                        )
                                    } else if handle_checking {
                                        tr("sign_in.setup_handle_checking")
                                    } else if handle_available {
                                        tr_with(
                                            "sign_in.setup_handle_available",
                                            &[
                                                ("handle", &handle_raw),
                                                ("server", &server_label),
                                            ],
                                        )
                                    } else {
                                        tr_with(
                                            "sign_in.setup_handle_preview",
                                            &[
                                                ("handle", &handle_raw),
                                                ("server", &server_label),
                                            ],
                                        )
                                    };
                                    let field_error = if handle_invalid {
                                        Some(tr("sign_in.setup_handle_invalid"))
                                    } else if handle_taken {
                                        Some(tr("federation.handle_taken"))
                                    } else {
                                        None
                                    };
                                    let field = Field::new()
                                        .label(tr("sign_in.setup_handle_label"))
                                        .description(description)
                                        .when_some(field_error, |field, error| field.error(error))
                                        .child(
                                            Input::new(&self.handle)
                                                .id("setup-handle")
                                                .aria_label(tr("sign_in.setup_handle_label")),
                                        );
                                    form.child(field)
                                })
                                .child(
                                    Field::new()
                                        .label(tr("sign_in.setup_mode_label"))
                                        .description(tr("sign_in.setup_mode_hint"))
                                        .child(crate::shared::open_mode_picker::open_mode_picker(
                                            self.open_mode,
                                            {
                                                let entity = cx.entity().downgrade();
                                                move |mode, _, cx| {
                                                    let _ = entity.update(cx, |this, cx| {
                                                        this.open_mode = mode;
                                                        cx.notify();
                                                    });
                                                }
                                            },
                                            cx,
                                        )),
                                )
                                .child(
                                    Field::new()
                                        .label(tr("common.recovery_key"))
                                        .description(tr("sign_in.setup_recovery_hint"))
                                        .child(
                                            v_flex()
                                                .gap_2()
                                                .child(
                                                    protected_surface(false, cx)
                                                        .id("recovery-key")
                                                        .role(Role::Label)
                                                        .aria_label(display_key.clone())
                                                        .aria_value(display_key.clone())
                                                        .aria_description(tr("common.recovery_key"))
                                                        .test_support()
                                                        .track_focus(&self.recovery_key_focus)
                                                        .p_3()
                                                        .rounded(cx.theme().radius)
                                                        .border_1()
                                                        .focus_visible(|style| {
                                                            style.border_color(cx.theme().ring)
                                                        })
                                                        .font_family(PINNED_MONO)
                                                        .text_sm()
                                                        .child(display_key),
                                                )
                                                .child(
                                                    h_flex()
                                                        .gap_2()
                                                        .items_center()
                                                        .flex_wrap()
                                                        .child(
                                                            Button::new("copy-recovery-key")
                                                                .label(tr("common.copy"))
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        cx.write_to_clipboard(
                                                                            ClipboardItem::new_string(
                                                                                copy_key.clone(),
                                                                            ),
                                                                        );
                                                                        this.mark_recovery_saved(
                                                                            cx,
                                                                        );
                                                                    },
                                                                )),
                                                        )
                                                        .child(
                                                            Button::new("download-recovery-key")
                                                                .label(tr("common.download"))
                                                                .on_click(cx.listener(
                                                                    move |this, _, window, cx| {
                                                                        let content = format!(
                                                                            "{download_key}\n"
                                                                        );
                                                                        match crate::web_backend::transfer::picker::download(
                                                                            "refmd-recovery-key.txt",
                                                                            content.as_bytes(),
                                                                            "text/plain",
                                                                        ) {
                                                                            Ok(()) => {
                                                                                this.mark_recovery_saved(cx);
                                                                            }
                                                                            Err(error) => {
                                                                                window.push_notification(
                                                                                    failure(&error),
                                                                                    cx,
                                                                                );
                                                                            }
                                                                        }
                                                                    },
                                                                )),
                                                        )
                                                        .children(saved.then(|| {
                                                            safe_text(
                                                                tr("sign_in.recovery_saved"),
                                                                SafeTone::Muted,
                                                                cx,
                                                            )
                                                            .text_sm()
                                                        })),
                                                ),
                                        ),
                                )
                                .footer(
                                    h_flex().child(
                                        Button::new("create-account")
                                            .primary()
                                            .label(if creating {
                                                tr("web.creating_account")
                                            } else {
                                                tr("common.done")
                                            })
                                            .loading(creating)
                                            .disabled(
                                                creating
                                                    || empty
                                                    || !saved
                                                    || handle_invalid
                                                    || handle_taken
                                                    || handle_checking,
                                            )
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.create_account(window, cx)
                                            })),
                                    ),
                                ),
                        ),
                    )
                    .into_any_element()
            }
            Screen::RecoveryKey(key) => {
                let confirmed = self.recovery_saved;
                panel(&tr("sign_in.recovery_title"), &tr("web.recovery_hint"), cx)
                    .child(
                        // The recovery key: a protected part (themes section 8).
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                protected_surface(false, cx)
                                    .id("recovery-key")
                                    .role(Role::Label)
                                    .aria_label(key.clone())
                                    .aria_value(key.clone())
                                    .aria_description(tr("common.recovery_key"))
                                    .test_support()
                                    .track_focus(&self.recovery_key_focus)
                                    .p_3()
                                    .rounded(cx.theme().radius)
                                    .border_1()
                                    .focus_visible(|style| style.border_color(cx.theme().ring))
                                    .font_family(PINNED_MONO)
                                    .child(key.clone()),
                            )
                            .child(Clipboard::new("copy-recovery-key").value(key.clone())),
                    )
                    .child(
                        gpui_kit::component::checkbox::Checkbox::new("recovery-key-confirm")
                            .checked(confirmed)
                            .label(tr("sign_in.recovery_stored"))
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.recovery_saved = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("recovery-key-saved")
                            .primary()
                            .label(tr("web.saved_it"))
                            .disabled(!confirmed)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.recovery_saved = false;
                                this.show_workbench(window, cx);
                            })),
                    )
                    .into_any_element()
            }
            Screen::OtherDevice => panel(&tr("web.add_title"), &tr("web.add_hint"), cx)
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("sign-out-other")
                                .label(tr("web.sign_out"))
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.sign_out(window, cx)),
                                ),
                        )
                        .child(
                            Button::new("add-this-browser")
                                .primary()
                                .label(tr("web.add_browser"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.add_this_device(window, cx)
                                })),
                        ),
                )
                .into_any_element(),
            Screen::Enrolling(view) => view.clone().into_any_element(),
            Screen::Incompatible(view) => view.clone().into_any_element(),
            Screen::OpenElsewhere => {
                panel(&tr("web.other_tab_title"), &tr("web.other_tab_hint"), cx)
                    .child(
                        Button::new("use-here")
                            .primary()
                            .label(tr("web.try_again"))
                            .on_click(cx.listener(|this, _, window, cx| this.start(window, cx))),
                    )
                    .into_any_element()
            }
            Screen::Failed(message) => panel(&tr("web.failed_title"), message, cx)
                .child(
                    Button::new("try-again")
                        .label(tr("web.try_again"))
                        .on_click(cx.listener(|this, _, window, cx| this.start(window, cx))),
                )
                .into_any_element(),
            Screen::Workbench(view, _) => view.clone().into_any_element(),
            Screen::Passkey { options, busy } => {
                let ready = options.is_some() && !*busy;
                panel(&tr("passkey.title"), &tr("passkey.hint"), cx)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("passkey-other-ways")
                                    .label(tr("passkey.other_ways"))
                                    .on_click(|_, _, _| bridge::sign_in()),
                            )
                            .child(
                                Button::new("passkey-sign-in")
                                    .primary()
                                    .label(tr("passkey.use"))
                                    .loading(!ready)
                                    .disabled(!ready)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.sign_in_with_passkey(window, cx)
                                    })),
                            ),
                    )
                    .into_any_element()
            }
            Screen::UnlockLink {
                password, error, ..
            } => {
                let mut content = panel(&tr("share.unlock_title"), &tr("share.unlock_body"), cx)
                    .child(
                        Input::new(password)
                            .id("share-unlock-password")
                            .aria_label(tr("share.password")),
                    );
                if let Some(message) = error {
                    content = content.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .child(message.clone()),
                    );
                }
                content
                    .child(
                        h_flex().justify_end().child(
                            Button::new("share-unlock-submit")
                                .primary()
                                .label(tr("share.unlock_action"))
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.unlock_link(window, cx)),
                                ),
                        ),
                    )
                    .into_any_element()
            }
        };
        if !choose {
            if self.file_dragging && matches!(self.screen, Screen::Workbench(..)) {
                let theme = cx.theme();
                return div()
                    .relative()
                    .size_full()
                    .child(screen)
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .p_6()
                            .bg(theme.background.opacity(0.75))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                v_flex()
                                    .w_full()
                                    .h_full()
                                    .items_center()
                                    .justify_center()
                                    .gap_3()
                                    .rounded_xl()
                                    .border_2()
                                    .border_dashed()
                                    .border_color(theme.primary)
                                    .bg(theme.popover.opacity(0.92))
                                    .child(
                                        gpui_kit::component::Icon::new(
                                            gpui_kit::assets::IconName::Plus,
                                        )
                                        .size(px(32.))
                                        .text_color(theme.primary),
                                    )
                                    .child(
                                        Label::new(tr("attach.drop_title"))
                                            .text_base()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.popover_foreground),
                                    )
                                    .child(
                                        Label::new(tr("attach.drop_hint"))
                                            .text_xs()
                                            .text_color(theme.muted_foreground),
                                    ),
                            ),
                    )
                    .into_any_element();
            }
            return screen;
        }
        protected_surface(false, cx)
            .flex()
            .flex_col()
            .size_full()
            .child(div().flex_1().min_h_0().child(screen))
            .child(
                h_flex()
                    .w_full()
                    .justify_end()
                    .p_3()
                    .child(language_choice()),
            )
            .into_any_element()
    }
}
