//! General settings of a workspace: its name, retention periods, and permanent
//! deletion (Danger Zone) for owners on a full device.

use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::backend::{settle, settle_in};
use crate::shared::manage::{Manage, Retention, WorkspaceAttachmentItem, WorkspaceSettings};
use crate::shared::model::ItemId;
use crate::shared::theme_parts::{
    SafeTone, Themed as _, panel_chain, protected_surface, safe_text,
};

pub enum WorkspaceGeneralEvent {
    /// The owner deleted the workspace; close the dialog and refresh lists.
    Deleted,
}

pub struct WorkspaceGeneralPanel<B: Manage> {
    backend: Rc<B>,
    workspace: ItemId,
    workspace_name: String,
    can_configure: bool,
    is_owner: bool,
    can_delete_workspace: bool,
    settings_name: Entity<InputState>,
    trash_days: Entity<InputState>,
    history_days: Entity<InputState>,
    retention: Retention,
    usage: Option<(u64, Option<u64>, bool)>,
    attachments: Vec<WorkspaceAttachmentItem>,
    confirming_delete: bool,
    delete_confirm: Entity<InputState>,
    message: Option<(SharedString, bool)>,
    busy: bool,
    _subscriptions: Vec<Subscription>,
}

impl<B: Manage> EventEmitter<WorkspaceGeneralEvent> for WorkspaceGeneralPanel<B> {}

impl<B: Manage> WorkspaceGeneralPanel<B> {
    pub fn new(
        backend: Rc<B>,
        workspace: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings_name = cx.new(|cx| InputState::new(window, cx));
        let trash_days = cx.new(|cx| InputState::new(window, cx));
        let history_days = cx.new(|cx| InputState::new(window, cx));
        let delete_confirm = cx.new(|cx| InputState::new(window, cx));
        let sub = cx.subscribe_in(
            &delete_confirm,
            window,
            |this, _, event, _, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } if this.delete_confirmed(cx) => {
                    this.delete_workspace(cx);
                }
                _ => {}
            },
        );
        let mut panel = Self {
            backend,
            workspace,
            workspace_name: String::new(),
            can_configure: false,
            is_owner: false,
            can_delete_workspace: false,
            settings_name,
            trash_days,
            history_days,
            retention: Retention::default(),
            usage: None,
            attachments: Vec::new(),
            confirming_delete: false,
            delete_confirm,
            message: None,
            busy: false,
            _subscriptions: vec![sub],
        };
        panel.refresh(window, cx);
        panel
    }

    pub fn workspace(&self) -> ItemId {
        self.workspace
    }

    #[cfg(test)]
    pub fn message(&self) -> Option<&str> {
        self.message.as_ref().map(|(text, _)| text.as_ref())
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace;
        let members_reply = self.backend.members(workspace);
        settle(self, cx, members_reply, |this, result, cx| {
            if let Ok(members) = result {
                this.can_configure = members.can_configure;
                this.is_owner = members.is_owner;
                this.can_delete_workspace = members.can_delete_workspace;
            }
            cx.notify();
        });

        let retention_reply = self.backend.retention();
        settle(self, cx, retention_reply, |this, result, cx| {
            if let Ok(retention) = result {
                this.retention = retention;
            }
            cx.notify();
        });

        let usage_reply = self.backend.account_usage();
        settle(self, cx, usage_reply, move |this, result, cx| {
            if let Ok(Some(summary)) = result {
                let encoded = workspace.encode();
                if let Some(ws) = summary
                    .workspaces
                    .iter()
                    .find(|item| item.workspace == encoded)
                {
                    this.usage = Some((
                        ws.bytes_used,
                        summary.workspace_bytes_limit,
                        ws.attributed_to_you,
                    ));
                }
            }
            cx.notify();
        });

        let attachments_reply = self.backend.workspace_attachments(workspace);
        settle(self, cx, attachments_reply, |this, result, cx| {
            if let Ok(attachments) = result {
                this.attachments = attachments;
            }
            cx.notify();
        });

        let settings_reply = self.backend.workspace_settings(workspace);
        settle_in(
            self,
            window,
            cx,
            settings_reply,
            |this, result, window, cx| {
                if let Ok(Some(settings)) = result {
                    this.workspace_name = settings.name.clone();
                    this.settings_name
                        .update(cx, |input, cx| input.set_value(settings.name, window, cx));
                    this.trash_days.update(cx, |input, cx| {
                        input.set_value(settings.trash_days.to_string(), window, cx)
                    });
                    this.history_days.update(cx, |input, cx| {
                        input.set_value(settings.history_days.to_string(), window, cx)
                    });
                }
                cx.notify();
            },
        );
    }

    fn save_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        let saved_name = settings.name.clone();
        let reply = self
            .backend
            .save_workspace_settings(self.workspace, settings);
        settle_in(self, window, cx, reply, move |this, result, window, cx| {
            match result {
                Ok(()) => {
                    this.workspace_name = saved_name;
                    this.message = Some((tr("members.settings_saved"), false));
                    this.refresh(window, cx);
                }
                Err(error) => {
                    this.message = Some((error.into(), true));
                }
            }
            cx.notify();
        });
    }

    fn delete_target(&self) -> String {
        let trimmed = self.workspace_name.trim();
        if trimmed.is_empty() {
            tr("workspace_general.delete_word").to_string()
        } else {
            trimmed.to_owned()
        }
    }

    fn delete_confirmed(&self, cx: &App) -> bool {
        let typed = self.delete_confirm.read(cx).value();
        let typed = typed.trim();
        let target = self.delete_target();
        !typed.is_empty()
            && (typed == target
                || (self.workspace_name.trim().is_empty() && typed.eq_ignore_ascii_case("delete")))
    }

    fn start_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirming_delete = true;
        self.delete_confirm.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn cancel_delete(&mut self, cx: &mut Context<Self>) {
        self.confirming_delete = false;
        cx.notify();
    }

    fn delete_workspace(&mut self, cx: &mut Context<Self>) {
        if self.busy || !self.delete_confirmed(cx) {
            return;
        }
        self.busy = true;
        cx.notify();
        let reply = self.backend.delete_workspace(self.workspace);
        settle(self, cx, reply, |this, result, cx| {
            this.busy = false;
            match result {
                Ok(()) => cx.emit(WorkspaceGeneralEvent::Deleted),
                Err(error) => {
                    this.message = Some((error.into(), true));
                    cx.notify();
                }
            }
        });
    }

    fn render_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let retention = self.retention;
        let theme = cx.theme();
        let can_configure = self.can_configure;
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
                    .child(
                        Input::new(input)
                            .id(id)
                            .aria_label(label)
                            .disabled(!can_configure),
                    )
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
                "heading-workspace-general-settings",
                tr("members.settings"),
            ))
            .when(!can_configure, |this| {
                this.child(
                    Label::new(tr("workspace_general.read_only_hint"))
                        .text_xs()
                        .text_color(theme.muted_foreground),
                )
            })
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
                            .aria_label(tr("members.name"))
                            .disabled(!can_configure),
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
            .when(can_configure, |this| {
                this.child(
                    h_flex().pt_1().justify_end().child(
                        Button::new("save-settings")
                            .primary()
                            .label(tr("members.save_settings"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save_settings(window, cx)),
                            ),
                    ),
                )
            })
            .into_any_element()
    }

    fn delete_attachment(
        &mut self,
        resource: crate::shared::model::ItemId,
        attachment: crate::shared::model::ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace;
        let reply = self
            .backend
            .delete_attachment(workspace, resource, attachment);
        settle_in(
            self,
            window,
            cx,
            reply,
            |this, result, window, cx| match result {
                Ok(()) => {
                    window.push_notification(tr("workspace_general.attachment_deleted"), cx);
                    let list_reply = this.backend.workspace_attachments(this.workspace);
                    settle(this, cx, list_reply, |this, result, cx| {
                        if let Ok(attachments) = result {
                            this.attachments = attachments;
                        }
                        cx.notify();
                    });
                }
                Err(error) => window.push_notification(error, cx),
            },
        );
    }

    fn gc_attachment_cache(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reply = self.backend.gc_attachment_cache(self.workspace);
        settle_in(
            self,
            window,
            cx,
            reply,
            |_, result, window, cx| match result {
                Ok(0) => {
                    window.push_notification(tr("workspace_general.attachment_gc_none"), cx);
                }
                Ok(bytes) => {
                    window.push_notification(
                        tr_with(
                            "workspace_general.attachment_gc_done",
                            &[("size", &super::format_bytes(bytes))],
                        ),
                        cx,
                    );
                }
                Err(error) => window.push_notification(error, cx),
            },
        );
    }

    fn render_attachments(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let can_manage = self.can_configure || self.is_owner;
        let total_size: u64 = self.attachments.iter().filter_map(|item| item.size).sum();
        let summary = if self.attachments.is_empty() {
            tr("workspace_general.attachments_empty")
        } else if total_size > 0 {
            tr_with(
                "workspace_general.attachments_summary_sized",
                &[
                    ("count", &self.attachments.len().to_string()),
                    ("size", &super::format_bytes(total_size)),
                ],
            )
        } else {
            tr_with(
                "workspace_general.attachments_summary",
                &[("count", &self.attachments.len().to_string())],
            )
        };
        v_flex()
            .id("workspace-attachments-section")
            .w_full()
            .p_4()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(crate::shared::workbench::section_heading(
                        "heading-workspace-attachments",
                        tr("workspace_general.attachments_section"),
                    ))
                    .child(
                        Button::new("gc-attachment-cache")
                            .ghost()
                            .xsmall()
                            .label(tr("workspace_general.attachment_gc_action"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.gc_attachment_cache(window, cx);
                            })),
                    ),
            )
            .child(
                Label::new(summary)
                    .text_xs()
                    .text_color(theme.muted_foreground),
            )
            .when(!self.attachments.is_empty(), |this| {
                this.child(v_flex().w_full().gap_1().children(
                    self.attachments.iter().enumerate().map(|(index, item)| {
                        let doc = if item.document_title.trim().is_empty() {
                            tr("common.untitled").to_string()
                        } else {
                            item.document_title.clone()
                        };
                        let meta = match item.size {
                            Some(bytes) => format!("{doc} · {}", super::format_bytes(bytes)),
                            None => format!(
                                "{doc} · {}",
                                tr_with(
                                    "workspace_general.attachment_chunks",
                                    &[("count", &item.chunks.to_string())],
                                )
                            ),
                        };
                        let ids = crate::shared::model::ItemId::decode(&item.resource)
                            .zip(crate::shared::model::ItemId::decode(&item.attachment));
                        h_flex()
                            .id(("workspace-attachment", index))
                            .w_full()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(theme.secondary.opacity(0.2))
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                Label::new(item.path.clone())
                                    .text_sm()
                                    .text_color(theme.foreground),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Label::new(meta)
                                            .text_xs()
                                            .text_color(theme.muted_foreground),
                                    )
                                    .when(can_manage && ids.is_some(), |row| {
                                        let (resource, attachment) = ids.expect("checked above");
                                        row.child(
                                            Button::new(("delete-attachment", index))
                                                .ghost()
                                                .xsmall()
                                                .icon(gpui_kit::assets::IconName::Trash)
                                                .tooltip(tr("common.delete"))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.delete_attachment(
                                                            resource, attachment, window, cx,
                                                        );
                                                    },
                                                )),
                                        )
                                    }),
                            )
                    }),
                ))
            })
            .into_any_element()
    }

    fn render_danger_zone(&self, cx: &mut Context<Self>) -> AnyElement {
        let target = self.delete_target();
        let confirmed = self.delete_confirmed(cx);
        let action_label = if self.workspace_name.trim().is_empty() {
            tr("workspace_general.delete_action")
        } else {
            tr_with(
                "workspace_general.delete_named_action",
                &[("name", self.workspace_name.trim())],
            )
        };
        let prompt = tr_with("workspace_general.delete_type_name", &[("name", &target)]);

        protected_surface(true, cx)
            .id("workspace-danger-zone")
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
                        safe_text(tr("workspace_general.danger_zone"), SafeTone::Danger, cx)
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        safe_text(tr("workspace_general.delete_hint"), SafeTone::Normal, cx)
                            .text_sm(),
                    )
                    .when(!self.can_delete_workspace, |this| {
                        this.child(
                            Label::new(tr("workspace_general.delete_requires_full_device"))
                                .text_xs()
                                .text_color(cx.theme().muted_foreground),
                        )
                    })
                    .when(
                        self.can_delete_workspace && !self.confirming_delete,
                        |this| {
                            this.child(
                                h_flex().justify_end().child(
                                    Button::new("delete-workspace")
                                        .danger()
                                        .label(tr("workspace_general.delete_button"))
                                        .disabled(!self.backend.connected())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.start_delete(window, cx)
                                        })),
                                ),
                            )
                        },
                    )
                    .when(
                        self.can_delete_workspace && self.confirming_delete,
                        |this| {
                            this.child(
                                v_flex()
                                    .gap_2()
                                    .child(Label::new(prompt.clone()).text_sm())
                                    .child(
                                        Input::new(&self.delete_confirm)
                                            .id("delete-workspace-confirm")
                                            .aria_label(prompt),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .justify_end()
                                            .child(
                                                Button::new("cancel-delete-workspace")
                                                    .outline()
                                                    .label(tr("common.cancel"))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.cancel_delete(cx)
                                                    })),
                                            )
                                            .child(
                                                Button::new("confirm-delete-workspace")
                                                    .danger()
                                                    .label(action_label)
                                                    .disabled(
                                                        !confirmed
                                                            || self.busy
                                                            || !self.backend.connected(),
                                                    )
                                                    .loading(self.busy)
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.delete_workspace(cx)
                                                    })),
                                            ),
                                    ),
                            )
                        },
                    ),
            )
            .into_any_element()
    }
}

impl<B: Manage> Render for WorkspaceGeneralPanel<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .id("workspace-general-panel")
            .themed(&panel_chain(true), cx)
            .test_support()
            .children(super::offline_notice(self.backend.connected(), cx))
            .w_full()
            .min_w_0()
            .gap_6()
            .when_some(self.message.clone(), |this, (message, error)| {
                this.child(
                    div()
                        .id("workspace-general-message")
                        .role(Role::Status)
                        .aria_label(message.clone())
                        .test_support()
                        .text_color(if error { cx.theme().danger } else { muted })
                        .child(message),
                )
            })
            .child(self.render_settings(cx))
            .when_some(self.usage, |this, (used, limit, attributed)| {
                let theme = cx.theme().clone();
                this.child(
                    v_flex()
                        .w_full()
                        .p_4()
                        .gap_2()
                        .rounded_lg()
                        .border_1()
                        .border_color(theme.border)
                        .child(crate::shared::workbench::section_heading(
                            "heading-workspace-storage",
                            tr("storage.workspace_section"),
                        ))
                        .child(super::usage_bar(used, limit, cx))
                        .child(
                            Label::new(if attributed {
                                tr("storage.attributed_to_you")
                            } else {
                                tr("storage.attributed_to_owner")
                            })
                            .text_xs()
                            .text_color(theme.muted_foreground),
                        ),
                )
            })
            .child(self.render_attachments(cx))
            .when(self.is_owner, |this| {
                this.child(self.render_danger_zone(cx))
            })
    }
}
