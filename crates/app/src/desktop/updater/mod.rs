//! Desktop in-app updater panel (`UpdaterPanel`) over the headless
//! [`service`] updater module.

mod service;

pub use service::*;

use gpui_kit::base::StyledExt as _;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::settings_view::setting_row;

/// Settings page panel for checking and applying desktop updates.
pub struct UpdaterPanel {
    include_prerelease: bool,
    state: UpdateState,
}

impl UpdaterPanel {
    pub fn new(initial: Option<UpdateInfo>, _cx: &mut Context<Self>) -> Self {
        Self {
            include_prerelease: default_include_prerelease(),
            state: match initial {
                Some(info) => UpdateState::Available(info),
                None => UpdateState::Idle,
            },
        }
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.state,
            UpdateState::Checking | UpdateState::Downloading(_)
        ) {
            return;
        }
        self.state = UpdateState::Checking;
        cx.notify();
        let rx = check_async(self.include_prerelease);
        cx.spawn(async move |this, cx| {
            let result = rx
                .await
                .unwrap_or_else(|_| Err("Update check canceled".to_owned()));
            let _ = this.update(cx, |this, cx| {
                this.state = match result {
                    Ok(Some(info)) => UpdateState::Available(info),
                    Ok(None) => UpdateState::UpToDate,
                    Err(error) => UpdateState::Failed(error),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn apply(&mut self, info: UpdateInfo, cx: &mut Context<Self>) {
        if matches!(
            self.state,
            UpdateState::Checking | UpdateState::Downloading(_)
        ) {
            return;
        }
        self.state = UpdateState::Downloading(info.clone());
        cx.notify();
        let rx = download_and_apply_async(info);
        cx.spawn(async move |this, cx| {
            let result = rx
                .await
                .unwrap_or_else(|_| Err("Update download canceled".to_owned()));
            let _ = this.update(cx, |this, cx| {
                this.state = match result {
                    Ok(message) => UpdateState::Applied(message),
                    Err(error) => UpdateState::Failed(error),
                };
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for UpdaterPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let busy = matches!(
            self.state,
            UpdateState::Checking | UpdateState::Downloading(_)
        );
        let include_prerelease = self.include_prerelease;

        let status_card = match &self.state {
            UpdateState::Idle => None,
            UpdateState::Checking => Some(
                div()
                    .w_full()
                    .p_3()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted.opacity(0.3))
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(tr("updater.checking"))
                    .into_any_element(),
            ),
            UpdateState::UpToDate => Some(
                div()
                    .w_full()
                    .p_3()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted.opacity(0.25))
                    .text_sm()
                    .child(tr("updater.up_to_date"))
                    .into_any_element(),
            ),
            UpdateState::Available(info) => {
                let info_for_apply = info.clone();
                let release_url = info.release_url.clone();
                Some(
                    v_flex()
                        .w_full()
                        .p_3()
                        .gap_3()
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(theme.primary)
                        .bg(theme.muted.opacity(0.3))
                        .child(
                            v_flex()
                                .gap_1()
                                .child(div().text_sm().font_medium().child(tr_with(
                                    "updater.available_title",
                                    &[("version", &info.tag)],
                                )))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(info.asset_name.clone()),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("updater-install")
                                        .primary()
                                        .label(tr("updater.download_and_install"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.apply(info_for_apply.clone(), cx);
                                        })),
                                )
                                .when(!release_url.is_empty(), |this| {
                                    this.child(
                                        Button::new("updater-open-release")
                                            .outline()
                                            .label(tr("updater.view_release"))
                                            .on_click(move |_, _, cx| {
                                                cx.open_url(&release_url);
                                            }),
                                    )
                                }),
                        )
                        .into_any_element(),
                )
            }
            UpdateState::Downloading(info) => Some(
                v_flex()
                    .w_full()
                    .p_3()
                    .gap_1()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted.opacity(0.35))
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .child(tr_with("updater.downloading", &[("version", &info.tag)])),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(info.asset_name.clone()),
                    )
                    .into_any_element(),
            ),
            UpdateState::Applied(message) => Some(
                v_flex()
                    .w_full()
                    .p_3()
                    .gap_1()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted.opacity(0.25))
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .child(tr("updater.ready_title")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(message.clone()),
                    )
                    .into_any_element(),
            ),
            UpdateState::Failed(error) => Some(
                v_flex()
                    .w_full()
                    .p_3()
                    .gap_1()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.danger)
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .text_color(theme.danger)
                            .child(tr("updater.failed_title")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(error.clone()),
                    )
                    .into_any_element(),
            ),
        };

        v_flex()
            .w_full()
            .gap_4()
            .child(setting_row(
                tr("updater.current_version"),
                Some(SharedString::from(current_version_label())),
                Button::new("updater-check")
                    .label(tr("updater.check_now"))
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.check(cx))),
                cx,
            ))
            .child(setting_row(
                tr("updater.include_prerelease"),
                Some(tr("updater.include_prerelease_hint")),
                Switch::new("updater-prerelease")
                    .checked(include_prerelease)
                    .disabled(busy)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.include_prerelease = *checked;
                        cx.notify();
                    })),
                cx,
            ))
            .when_some(status_card, |this, card| this.child(card))
    }
}
