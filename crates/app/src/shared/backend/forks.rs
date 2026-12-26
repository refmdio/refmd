//! Forks the engine detected (threat model, C4): a banner over the workbench
//! while any is not dismissed, and a dialog that says what the server served,
//! what the device holds back because of it, and lets the user dismiss a fork
//! after an explicit confirmation, which means trusting the history the
//! server shows now.

use crate::shared::theme_parts::{
    SafeButton, SafeTone, protected_alert, protected_dialog, protected_surface, safe_button,
    safe_colors, safe_text,
};
use std::collections::BTreeMap;
use std::rc::Rc;

use gpui_kit::component::button::Button;
use gpui_kit::component::label::Label;
use gpui_kit::component::{Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::backend::{Backend, settle, settle_in};
use crate::shared::model::ItemId;

/// Where a fork was detected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForkScope {
    Workspace(ItemId),
    Account {
        account: ItemId,
        /// The account of this device's user.
        own: bool,
    },
}

/// What the server served that shows the fork.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForkEvidence {
    /// A second membership change at an accepted position of the
    /// workspace's history.
    SecondEntry(u64),
    /// A membership change that continues another history.
    OtherHistory(u64),
    /// A change signed against another state of the workspace, or keys that
    /// contradict accepted ones.
    ConflictingObject,
    /// A second record at an accepted position of an account's history.
    SecondRecord(u64),
}

/// A fork the engine detected and the user has not dismissed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForkItem {
    pub scope: ForkScope,
    pub evidence: ForkEvidence,
}

/// A persisted federation security warning (for example, changes received from
/// a stale branch that predates a member removal or device revocation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FederationWarningItem {
    pub workspace: ItemId,
    pub warning_kind: String,
    pub detail: String,
    pub recorded_at: u64,
}

impl FederationWarningItem {
    /// A federation warning as the web client's worker reports it.
    #[cfg(any(target_arch = "wasm32", test))]
    pub fn from_web(warning: &refmd_model::FederationWarning) -> Option<Self> {
        Some(Self {
            workspace: ItemId::decode(&warning.workspace)?,
            warning_kind: warning.warning_kind.clone(),
            detail: warning.detail.clone(),
            recorded_at: warning.recorded_at,
        })
    }
}

impl ForkItem {
    /// A fork as the web client's worker reports it.
    #[cfg(any(target_arch = "wasm32", test))]
    pub fn from_web(fork: &refmd_model::Fork) -> Option<Self> {
        let scope = match &fork.scope {
            refmd_model::ForkScope::Workspace { id } => ForkScope::Workspace(ItemId::decode(id)?),
            refmd_model::ForkScope::Account { id, own } => ForkScope::Account {
                account: ItemId::decode(id)?,
                own: *own,
            },
        };
        let evidence = match fork.evidence {
            refmd_model::ForkEvidence::SecondEntry => ForkEvidence::SecondEntry(fork.sequence),
            refmd_model::ForkEvidence::OtherHistory => ForkEvidence::OtherHistory(fork.sequence),
            refmd_model::ForkEvidence::ConflictingObject => ForkEvidence::ConflictingObject,
            refmd_model::ForkEvidence::SecondRecord => ForkEvidence::SecondRecord(fork.sequence),
        };
        Some(Self { scope, evidence })
    }
}

impl ForkScope {
    /// The scope as the web client's worker names it.
    #[cfg(any(target_arch = "wasm32", test))]
    pub fn to_web(self) -> refmd_model::ForkScope {
        match self {
            Self::Workspace(workspace) => refmd_model::ForkScope::Workspace {
                id: workspace.encode(),
            },
            Self::Account { account, own } => refmd_model::ForkScope::Account {
                id: account.encode(),
                own,
            },
        }
    }
}

/// What the user reads about a fork: where, what was observed, and what is
/// held back until it is dismissed.
pub fn describe(fork: &ForkItem, names: &BTreeMap<ItemId, SharedString>) -> [SharedString; 3] {
    let place = match fork.scope {
        ForkScope::Workspace(workspace) => match names.get(&workspace) {
            Some(name) => tr_with("forks.workspace", &[("name", name)]),
            None => tr("forks.unknown_workspace"),
        },
        ForkScope::Account { own: true, .. } => tr("forks.own_account"),
        ForkScope::Account { own: false, .. } => tr("forks.other_account"),
    };
    let observed = match fork.evidence {
        ForkEvidence::SecondEntry(sequence) => tr_with(
            "forks.evidence.second_entry",
            &[("sequence", &sequence.to_string())],
        ),
        ForkEvidence::OtherHistory(sequence) => tr_with(
            "forks.evidence.other_history",
            &[("sequence", &sequence.to_string())],
        ),
        ForkEvidence::ConflictingObject => tr("forks.evidence.conflicting_object"),
        ForkEvidence::SecondRecord(sequence) => tr_with(
            "forks.evidence.second_record",
            &[("sequence", &sequence.to_string())],
        ),
    };
    let held = match fork.scope {
        ForkScope::Workspace(_) => tr("forks.held.workspace"),
        ForkScope::Account { own: true, .. } => tr("forks.held.own_account"),
        ForkScope::Account { own: false, .. } => tr("forks.held.other_account"),
    };
    [place, observed, held]
}

/// The banner shown over the workbench while forks or federation warnings are
/// active.
pub struct ForkBanner<B: Backend> {
    backend: Rc<B>,
    forks: Vec<ForkItem>,
    warnings: Vec<FederationWarningItem>,
    /// Workspace names, for saying where a fork or warning is.
    names: BTreeMap<ItemId, SharedString>,
}

impl<B: Backend> ForkBanner<B> {
    pub fn new(backend: Rc<B>, cx: &mut Context<Self>) -> Self {
        let mut banner = Self {
            backend,
            forks: Vec::new(),
            warnings: Vec::new(),
            names: BTreeMap::new(),
        };
        banner.refresh(cx);
        banner
    }

    /// The forks shown.
    #[cfg(test)]
    pub fn forks(&self) -> &[ForkItem] {
        &self.forks
    }

    /// Reads the forks, federation warnings, and workspace names again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.forks();
        settle(self, cx, reply, |this, result, cx| {
            if let Ok(forks) = result {
                this.forks = forks;
                cx.notify();
            }
        });
        let reply = self.backend.federation_warnings();
        settle(self, cx, reply, |this, result, cx| {
            if let Ok(warnings) = result {
                this.warnings = warnings;
                cx.notify();
            }
        });
        let reply = self.backend.workspaces();
        settle(self, cx, reply, |this, result, cx| {
            if let Ok(workspaces) = result {
                this.names = workspaces
                    .iter()
                    .map(|workspace| {
                        (
                            workspace.workspace,
                            crate::shared::workbench::workspace_display_name(
                                workspace,
                                &workspaces,
                            ),
                        )
                    })
                    .collect();
                cx.notify();
            }
        });
    }

    /// Opens the dialog that explains each fork and offers to dismiss it.
    pub fn review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let forks = self.forks.clone();
        let names = self.names.clone();
        window.open_dialog(
            cx,
            protected_dialog(move |dialog, _, cx| {
                let muted = safe_colors(cx).muted_foreground;
                let items = forks.iter().enumerate().map(|(index, fork)| {
                    let [place, observed, held] = describe(fork, &names);
                    let this = this.clone();
                    let scope = fork.scope;
                    v_flex()
                        .gap_1()
                        .child(Label::new(place).font_weight(FontWeight::SEMIBOLD))
                        .child(Label::new(observed).text_sm())
                        .child(Label::new(held).text_sm().text_color(muted))
                        .child(
                            h_flex().justify_end().child(
                                safe_button(
                                    Button::new(SharedString::from(format!(
                                        "fork-dismiss-{index}"
                                    ))),
                                    SafeButton::Danger,
                                    cx,
                                )
                                .small()
                                .label(tr("forks.dismiss"))
                                .on_click(move |_, window, cx| {
                                    this.update(cx, |banner, cx| {
                                        banner.confirm_dismiss(scope, window, cx)
                                    })
                                    .ok();
                                }),
                            ),
                        )
                });
                dialog.title(tr("forks.dialog_title")).child(
                    protected_surface(true, cx).child(
                        v_flex()
                            .gap_4()
                            .child(Label::new(tr("forks.dialog_text")).text_sm())
                            .children(items),
                    ),
                )
            }),
        );
    }

    /// Asks before dismissing a fork, which means trusting the history the
    /// server shows now.
    fn confirm_dismiss(&mut self, scope: ForkScope, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        window.close_dialog(cx);
        window.open_alert_dialog(
            cx,
            protected_alert(true, move |alert, _, cx| {
                let this = this.clone();
                alert
                    .title(tr("forks.confirm_title"))
                    .description(safe_text(tr("forks.confirm_text"), SafeTone::Muted, cx))
                    .confirm()
                    .ok_text(tr("forks.confirm_ok"))
                    .cancel_text(tr("common.cancel"))
                    .on_ok(move |_, window, cx| {
                        this.update(cx, |banner, cx| banner.dismiss(scope, window, cx))
                            .ok();
                        true
                    })
            }),
        );
    }

    fn dismiss(&mut self, scope: ForkScope, window: &mut Window, cx: &mut Context<Self>) {
        let reply = self.backend.dismiss_fork(scope);
        settle_in(self, window, cx, reply, |this, result, window, cx| {
            if let Err(error) = result {
                window.push_notification(error, cx);
            }
            this.refresh(cx);
        });
    }

    fn review_warnings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let warnings = self.warnings.clone();
        let names = self.names.clone();
        window.open_dialog(
            cx,
            protected_dialog(move |dialog, _, cx| {
                let muted = safe_colors(cx).muted_foreground;
                let items = warnings.iter().enumerate().map(|(index, warning)| {
                    let place = match names.get(&warning.workspace) {
                        Some(name) => tr_with("forks.workspace", &[("name", name)]),
                        None => tr("forks.unknown_workspace"),
                    };
                    let detail = if warning.warning_kind == "stale_branch" {
                        tr("federation_warnings.stale_branch_detail")
                    } else {
                        SharedString::from(warning.detail.clone())
                    };
                    let this = this.clone();
                    let ws = warning.workspace;
                    let kind = warning.warning_kind.clone();
                    v_flex()
                        .gap_1()
                        .child(Label::new(place).font_weight(FontWeight::SEMIBOLD))
                        .child(Label::new(detail).text_sm().text_color(muted))
                        .child(
                            h_flex().justify_end().child(
                                safe_button(
                                    Button::new(SharedString::from(format!(
                                        "federation-warning-dismiss-{index}"
                                    ))),
                                    SafeButton::Secondary,
                                    cx,
                                )
                                .small()
                                .label(tr("federation_warnings.dismiss"))
                                .on_click(move |_, window, cx| {
                                    let kind = kind.clone();
                                    this.update(cx, |banner, cx| {
                                        banner.dismiss_warning(ws, &kind, window, cx)
                                    })
                                    .ok();
                                }),
                            ),
                        )
                });
                dialog.title(tr("federation_warnings.dialog_title")).child(
                    protected_surface(true, cx).child(
                        v_flex()
                            .gap_4()
                            .child(Label::new(tr("federation_warnings.dialog_text")).text_sm())
                            .children(items),
                    ),
                )
            }),
        );
    }

    fn dismiss_warning(
        &mut self,
        workspace: ItemId,
        warning_kind: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.close_dialog(cx);
        let reply = self
            .backend
            .dismiss_federation_warning(workspace, warning_kind);
        settle_in(self, window, cx, reply, |this, result, window, cx| {
            if let Err(error) = result {
                window.push_notification(error, cx);
            }
            this.refresh(cx);
        });
    }
}

impl<B: Backend> Render for ForkBanner<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.forks.is_empty() && self.warnings.is_empty() {
            return div().id("forks").into_any_element();
        }
        // A protected part (themes section 8): drawn in colors and a face
        // that themes cannot change, and painted after everything around it,
        // so that no part a theme positions can cover it.
        let colors = safe_colors(cx);
        let mut stack = v_flex().id("forks").test_support().w_full();
        if !self.forks.is_empty() {
            stack = stack.child(
                protected_surface(false, cx)
                    .w_full()
                    .p_2()
                    .gap_2()
                    .flex()
                    .flex_row()
                    .items_center()
                    .border_1()
                    .border_color(colors.danger)
                    .child(
                        gpui_kit::component::Icon::new(
                            gpui_kit::component::IconName::TriangleAlert,
                        )
                        .text_color(colors.danger),
                    )
                    .child(
                        div()
                            .id("fork-alert")
                            .role(Role::Alert)
                            .flex_1()
                            .min_w_0()
                            .child(
                                v_flex()
                                    .child(
                                        safe_text(tr("forks.banner_title"), SafeTone::Danger, cx)
                                            .font_weight(FontWeight::SEMIBOLD),
                                    )
                                    .child(safe_text(
                                        tr("forks.banner_text"),
                                        SafeTone::Normal,
                                        cx,
                                    )),
                            ),
                    )
                    .child(
                        safe_button(Button::new("fork-review"), SafeButton::Primary, cx)
                            .label(tr("forks.review"))
                            .on_click(cx.listener(|this, _, window, cx| this.review(window, cx))),
                    ),
            );
        }
        if !self.warnings.is_empty() {
            stack = stack.child(
                protected_surface(false, cx)
                    .w_full()
                    .p_2()
                    .gap_2()
                    .flex()
                    .flex_row()
                    .items_center()
                    .border_1()
                    .border_color(colors.warning)
                    .child(
                        gpui_kit::component::Icon::new(
                            gpui_kit::component::IconName::TriangleAlert,
                        )
                        .text_color(colors.warning),
                    )
                    .child(
                        div()
                            .id("federation-warning-alert")
                            .role(Role::Alert)
                            .flex_1()
                            .min_w_0()
                            .child(
                                v_flex()
                                    .child(
                                        safe_text(
                                            tr("federation_warnings.banner_title"),
                                            SafeTone::Normal,
                                            cx,
                                        )
                                        .font_weight(FontWeight::SEMIBOLD),
                                    )
                                    .child(safe_text(
                                        tr("federation_warnings.banner_text"),
                                        SafeTone::Muted,
                                        cx,
                                    )),
                            ),
                    )
                    .child(
                        safe_button(
                            Button::new("federation-warning-review"),
                            SafeButton::Secondary,
                            cx,
                        )
                        .label(tr("forks.review"))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.review_warnings(window, cx)),
                        ),
                    ),
            );
        }
        deferred(stack).with_priority(1).into_any_element()
    }
}
