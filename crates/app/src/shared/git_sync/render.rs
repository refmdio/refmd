//! GPUI rendering for [`GitSyncSettingsView`].

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_git_sync::merge::ConflictSide;
use refmd_git_sync::sync::SyncMode;

use super::settings::GitSyncSettingsView;
use super::{MAX_SHOWN_CHANGES, MAX_SHOWN_HISTORY, format_timestamp};
use crate::i18n::tr;
use crate::shared::git_sync_targets::tree_button_icon;
use crate::shared::workbench::{Hooks, notify};

fn field_row(label: impl Into<SharedString>, input: Entity<InputState>, cx: &App) -> AnyElement {
    v_flex()
        .gap_1()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().muted_foreground)
                .child(label.into()),
        )
        .child(Input::new(&input).small())
        .into_any_element()
}

impl<B: Hooks> Render for GitSyncSettingsView<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        if self.workspace.is_none() {
            return div()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(tr("git_sync.open_workspace_hint"))
                .into_any_element();
        }

        let is_ssh = self.is_ssh(cx);
        let state_badge = if !self.conflicts.is_empty() {
            (tr("git_sync.state_conflicts"), theme.danger)
        } else if self.configured && self.commit_short.is_some() {
            (tr("git_sync.state_connected"), theme.success)
        } else if self.configured {
            (tr("git_sync.state_configured"), theme.accent_foreground)
        } else {
            (tr("git_sync.state_unconfigured"), theme.muted_foreground)
        };

        let mut root = v_flex().gap_4().child(
            v_flex()
                .gap_1()
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(tr("git_sync.title")),
                        )
                        .child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded(rems(0.375))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .bg(theme.secondary)
                                .text_color(state_badge.1)
                                .child(state_badge.0),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(tr("git_sync.intro")),
                ),
        );

        // Status banner
        if let Some((msg, is_error)) = &self.status {
            root = root.child(
                div()
                    .px_3()
                    .py_2()
                    .rounded(rems(0.375))
                    .border_1()
                    .border_color(if *is_error {
                        theme.danger
                    } else {
                        theme.border
                    })
                    .bg(if *is_error {
                        theme.danger.opacity(0.08)
                    } else {
                        theme.secondary
                    })
                    .text_xs()
                    .text_color(if *is_error {
                        theme.danger
                    } else {
                        theme.foreground
                    })
                    .child(msg.clone()),
            );
        }

        // Summary metrics bar
        if self.configured {
            let mut summary = h_flex()
                .flex_wrap()
                .gap_4()
                .text_xs()
                .text_color(theme.muted_foreground);
            if let Some(commit) = &self.commit_short {
                summary = summary.child(format!("HEAD {commit}"));
            }
            if let Some(last) = &self.last_synced {
                summary = summary.child(format!("{}: {last}", tr("git_sync.last_synced")));
            }
            summary = summary
                .child(format!(
                    "{}: {}",
                    tr("git_sync.tracked"),
                    self.tracked_count
                ))
                .child(format!(
                    "{}: {}",
                    tr("git_sync.pending"),
                    self.pending_changes.len()
                ));
            if self.excluded_count > 0 {
                summary = summary.child(format!(
                    "{}: {}",
                    tr("git_sync.excluded"),
                    self.excluded_count
                ));
            }
            root = root.child(summary);
        }

        // Quick sync controls
        root = root.child(
            v_flex()
                .gap_2()
                .child(field_row(
                    tr("git_sync.commit_message"),
                    self.commit_message.clone(),
                    cx,
                ))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Button::new("git-sync-now")
                                .primary()
                                .small()
                                .disabled(self.busy)
                                .label(tr("git_sync.sync_now"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.run_sync(SyncMode::Both, window, cx)
                                })),
                        )
                        .child(
                            Button::new("git-sync-pull")
                                .outline()
                                .small()
                                .disabled(self.busy)
                                .label(tr("git_sync.pull_only"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.run_sync(SyncMode::PullOnly, window, cx)
                                })),
                        )
                        .child(
                            Button::new("git-sync-push")
                                .outline()
                                .small()
                                .disabled(self.busy)
                                .label(tr("git_sync.push_only"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.run_sync(SyncMode::PushOnly, window, cx)
                                })),
                        )
                        .child(
                            Button::new("git-sync-test")
                                .ghost()
                                .small()
                                .disabled(self.busy)
                                .label(tr("git_sync.test_connection"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.test_connection(window, cx)
                                })),
                        ),
                ),
        );

        // TOFU pending SSH host key approval
        if let Some(pending) = &self.pending_host_key {
            let mut card = v_flex()
                .gap_2()
                .p_3()
                .rounded(rems(0.5))
                .border_1()
                .border_color(theme.warning)
                .bg(theme.warning.opacity(0.08))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr("git_sync.host_verify_title")),
                )
                .child(
                    div()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .child(format!("{} {}", pending.algorithm, pending.fingerprint)),
                );
            if let Some(host_label) = &pending.well_known_host {
                card = card.child(
                    div()
                        .text_xs()
                        .text_color(theme.success)
                        .child(format!("{}: {host_label}", tr("git_sync.host_well_known"))),
                );
            }
            card = card.child(
                Button::new("git-trust-host")
                    .primary()
                    .small()
                    .disabled(self.busy)
                    .label(tr("git_sync.trust_host"))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.trust_pending_host_key(window, cx)),
                    ),
            );
            root = root.child(card);
        }

        // Unresolved conflicts
        if !self.conflicts.is_empty() {
            let mut list = v_flex()
                .gap_2()
                .p_3()
                .rounded(rems(0.5))
                .border_1()
                .border_color(theme.danger)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.danger)
                        .child(tr("git_sync.section_conflicts")),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(tr("git_sync.conflicts_hint")),
                );
            for (idx, conflict) in self.conflicts.iter().enumerate() {
                let doc_ours = conflict.document.clone();
                let title_ours = conflict.title.clone();
                let doc_theirs = conflict.document.clone();
                let title_theirs = conflict.title.clone();
                let doc_open = conflict.document.clone();
                list = list.child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .child(conflict.path.clone()),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new(("git-ours", idx))
                                        .outline()
                                        .xsmall()
                                        .disabled(self.busy)
                                        .label(tr("git_sync.keep_refmd"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.resolve_conflict(
                                                doc_ours.clone(),
                                                title_ours.clone(),
                                                ConflictSide::Ours,
                                                window,
                                                cx,
                                            )
                                        })),
                                )
                                .child(
                                    Button::new(("git-theirs", idx))
                                        .outline()
                                        .xsmall()
                                        .disabled(self.busy)
                                        .label(tr("git_sync.keep_git"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.resolve_conflict(
                                                doc_theirs.clone(),
                                                title_theirs.clone(),
                                                ConflictSide::Theirs,
                                                window,
                                                cx,
                                            )
                                        })),
                                )
                                .child(
                                    Button::new(("git-open-conflict", idx))
                                        .ghost()
                                        .xsmall()
                                        .label(tr("git_sync.open_note"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_doc(&doc_open, window, cx)
                                        })),
                                ),
                        ),
                );
            }
            root = root.child(list);
        }

        // Repository settings form
        let secret_label = if is_ssh {
            if self.has_secret {
                tr("git_sync.ssh_key_kept")
            } else {
                tr("git_sync.ssh_key")
            }
        } else if self.has_secret {
            tr("git_sync.secret_kept")
        } else {
            tr("git_sync.secret")
        };
        let username_label = if is_ssh {
            tr("git_sync.ssh_username")
        } else {
            tr("git_sync.username")
        };

        let target_summary = self.target_tree(cx).summary(&self.selection);

        let mut repo_section = v_flex()
            .gap_3()
            .pt_3()
            .border_t_1()
            .border_color(theme.border)
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(tr("git_sync.section_repo")),
            )
            .child(field_row(tr("git_sync.url"), self.url.clone(), cx))
            .child(field_row(tr("git_sync.branch"), self.branch.clone(), cx))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child(tr("git_sync.targets")),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_2p5()
                            .py_1p5()
                            .rounded(rems(0.375))
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(theme.foreground)
                                    .child(target_summary),
                            )
                            .child(
                                Button::new("git-choose-targets")
                                    .outline()
                                    .xsmall()
                                    .disabled(self.busy)
                                    .icon(tree_button_icon())
                                    .label(tr("git_sync.choose_targets"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_target_picker(window, cx)
                                    })),
                            ),
                    ),
            )
            .child(field_row(username_label, self.username.clone(), cx))
            .child(field_row(secret_label, self.secret.clone(), cx));

        if is_ssh {
            repo_section = repo_section
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Button::new("git-keygen-p384")
                                .outline()
                                .small()
                                .disabled(self.busy)
                                .label(tr("git_sync.ssh_keygen_p384"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.generate_ssh_key("p384", window, cx)
                                })),
                        )
                        .child(
                            Button::new("git-keygen-ed25519")
                                .ghost()
                                .small()
                                .disabled(self.busy)
                                .label(tr("git_sync.ssh_keygen_ed25519"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.generate_ssh_key("ed25519", window, cx)
                                })),
                        ),
                )
                .when_some(self.ssh_public_key.clone(), |section, pubkey| {
                    let pubkey_copy = pubkey.clone();
                    section.child(
                        v_flex()
                            .gap_1()
                            .p_2()
                            .rounded(rems(0.375))
                            .bg(theme.secondary)
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(tr("git_sync.ssh_pubkey_title")),
                                    )
                                    .child(
                                        Button::new("git-copy-pubkey")
                                            .ghost()
                                            .xsmall()
                                            .label(tr("git_sync.copy"))
                                            .on_click(move |_, window, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    pubkey_copy.clone(),
                                                ));
                                                notify(window, tr("git_sync.copied"), cx);
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(theme.mono_font_family.clone())
                                    .child(pubkey),
                            ),
                    )
                })
                .child(field_row(
                    tr("git_sync.host_key_fp"),
                    self.host_key_fingerprint.clone(),
                    cx,
                ));
        }

        let mut footer_buttons = h_flex().flex_wrap().gap_2().child(
            Button::new("git-save")
                .primary()
                .small()
                .disabled(self.busy)
                .label(tr("git_sync.save"))
                .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
        );
        if self.has_secret {
            footer_buttons = footer_buttons.child(
                Button::new("git-forget")
                    .ghost()
                    .small()
                    .disabled(self.busy)
                    .label(tr("git_sync.forget"))
                    .on_click(cx.listener(|this, _, window, cx| this.forget_secret(window, cx))),
            );
        }
        if self.excluded_count > 0 {
            footer_buttons = footer_buttons.child(
                Button::new("git-reexport")
                    .ghost()
                    .small()
                    .disabled(self.busy)
                    .label(tr("git_sync.include"))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.reexport_excluded(window, cx)),
                    ),
            );
        }
        repo_section = repo_section.child(footer_buttons);
        root = root.child(repo_section);

        // Pending local changes
        if !self.pending_changes.is_empty() {
            let mut changes = v_flex()
                .gap_1()
                .pt_3()
                .border_t_1()
                .border_color(theme.border)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr("git_sync.section_changes")),
                );
            for (idx, ch) in self
                .pending_changes
                .iter()
                .take(MAX_SHOWN_CHANGES)
                .enumerate()
            {
                let doc_opt = ch.document.clone();
                changes = changes.child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .text_xs()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(format!("[{}] {}", ch.kind, ch.path)),
                        )
                        .when_some(doc_opt, |row, doc_id| {
                            row.child(
                                Button::new(("git-open-change", idx))
                                    .ghost()
                                    .xsmall()
                                    .label(tr("git_sync.open_note"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_doc(&doc_id, window, cx)
                                    })),
                            )
                        }),
                );
            }
            root = root.child(changes);
        }

        // Recent commit history
        if !self.history.is_empty() {
            let mut history = v_flex()
                .gap_1()
                .pt_3()
                .border_t_1()
                .border_color(theme.border)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr("git_sync.section_history")),
                );
            for entry in self.history.iter().take(MAX_SHOWN_HISTORY) {
                let short: String = entry.commit.chars().take(7).collect();
                let when = if entry.time > 0 {
                    format_timestamp(entry.time, self.tz_offset_minutes)
                } else {
                    String::new()
                };
                history = history.child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .child(
                            div()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .child(short),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(entry.subject.clone()),
                        )
                        .child(div().text_color(theme.muted_foreground).child(when)),
                );
            }
            root = root.child(history);
        }

        root.into_any_element()
    }
}
