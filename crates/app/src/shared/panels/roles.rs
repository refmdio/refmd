//! Workspace roles and granular permissions editor (authorization, section 1):
//! lists built-in and custom roles, lets members with `ManageRoles` create,
//! edit, and delete roles, and toggles each of the 13 fine-grained permissions.

use std::collections::BTreeMap;
use std::rc::Rc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_model::Permission;

use crate::i18n::{tr, tr_with};
use crate::shared::backend::Reply;
use crate::shared::manage::{Manage, RoleItem};
use crate::shared::model::ItemId;
use crate::shared::theme_parts::{Themed as _, alert_part, panel_chain};

/// Logical groups of permissions displayed in the role editor.
const GROUPS: &[(&str, &[Permission])] = &[
    (
        "roles.group_documents",
        &[
            Permission::Edit,
            Permission::Delete,
            Permission::Purge,
            Permission::Export,
        ],
    ),
    (
        "roles.group_collaboration",
        &[
            Permission::Comment,
            Permission::ManageComments,
            Permission::Share,
            Permission::ManageSharing,
            Permission::Publish,
        ],
    ),
    (
        "roles.group_admin",
        &[
            Permission::ViewAudit,
            Permission::ManageMembers,
            Permission::ManageRoles,
            Permission::ManageWorkspace,
        ],
    ),
    (
        "roles.group_automation",
        &[Permission::PersonalPlugins, Permission::Automation],
    ),
];

fn permission_copy(permission: Permission) -> (SharedString, SharedString) {
    match permission {
        Permission::Edit => (tr("roles.perm.edit"), tr("roles.perm.edit_desc")),
        Permission::Delete => (tr("roles.perm.delete"), tr("roles.perm.delete_desc")),
        Permission::Purge => (tr("roles.perm.purge"), tr("roles.perm.purge_desc")),
        Permission::Comment => (tr("roles.perm.comment"), tr("roles.perm.comment_desc")),
        Permission::ManageComments => (
            tr("roles.perm.manage_comments"),
            tr("roles.perm.manage_comments_desc"),
        ),
        Permission::Share => (tr("roles.perm.share"), tr("roles.perm.share_desc")),
        Permission::ManageSharing => (
            tr("roles.perm.manage_sharing"),
            tr("roles.perm.manage_sharing_desc"),
        ),
        Permission::Publish => (tr("roles.perm.publish"), tr("roles.perm.publish_desc")),
        Permission::ViewAudit => (
            tr("roles.perm.view_audit"),
            tr("roles.perm.view_audit_desc"),
        ),
        Permission::ManageMembers => (
            tr("roles.perm.manage_members"),
            tr("roles.perm.manage_members_desc"),
        ),
        Permission::ManageRoles => (
            tr("roles.perm.manage_roles"),
            tr("roles.perm.manage_roles_desc"),
        ),
        Permission::ManageWorkspace => (
            tr("roles.perm.manage_workspace"),
            tr("roles.perm.manage_workspace_desc"),
        ),
        Permission::Automation => (
            tr("roles.perm.automation"),
            tr("roles.perm.automation_desc"),
        ),
        Permission::PersonalPlugins => (
            tr("roles.perm.personal_plugins"),
            tr("roles.perm.personal_plugins_desc"),
        ),
        Permission::Export => (tr("roles.perm.export"), tr("roles.perm.export_desc")),
    }
}

fn role_display_name(name: &str) -> SharedString {
    match name {
        "Owner" => tr("members.role_owner"),
        "Admin" => tr("members.role_admin"),
        "Editor" => tr("members.role_editor"),
        "Viewer" => tr("members.role_viewer"),
        _ => SharedString::from(name.to_owned()),
    }
}

fn bit_of(permission: Permission) -> u16 {
    permission.bit()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Selection {
    Existing(ItemId),
    New,
}

/// Manages custom roles and granular permission bitmasks for a workspace.
pub struct RolesPanel<B: Manage> {
    backend: Rc<B>,
    workspace: ItemId,
    roles: Vec<RoleItem>,
    /// Number of workspace members currently assigned to each role.
    usage: BTreeMap<ItemId, usize>,
    can_manage_roles: bool,
    selection: Option<Selection>,
    name_input: Entity<InputState>,
    draft_bits: u16,
    busy: bool,
    message: Option<(SharedString, bool)>,
}

impl<B: Manage> RolesPanel<B> {
    pub fn new(
        backend: Rc<B>,
        workspace: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("roles.name_placeholder")));
        let mut panel = Self {
            backend,
            workspace,
            roles: Vec::new(),
            usage: BTreeMap::new(),
            can_manage_roles: false,
            selection: None,
            name_input,
            draft_bits: 0,
            busy: false,
            message: None,
        };
        panel.refresh(window, cx);
        panel
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reply = self.backend.members(self.workspace);
        let window_handle = window.window_handle();
        #[cfg(feature = "perf-harness")]
        let perf_guard = crate::perf::track::begin_async();
        cx.spawn(async move |this, cx| {
            #[cfg(feature = "perf-harness")]
            let _perf_guard = perf_guard;
            let result = reply.await;
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| match result {
                    Ok(state) => {
                        let mut usage = BTreeMap::new();
                        for member in &state.members {
                            *usage.entry(member.role).or_insert(0) += 1;
                        }
                        this.usage = usage;
                        this.roles = state.roles;
                        this.can_manage_roles = state.can_manage_roles;
                        // Keep current selection if it still exists, otherwise pick first role.
                        let valid = match this.selection {
                            Some(Selection::Existing(id)) => {
                                this.roles.iter().any(|r| r.role == id)
                            }
                            Some(Selection::New) => true,
                            None => false,
                        };
                        if !valid {
                            if let Some(first) = this.roles.first().cloned() {
                                this.select_existing(&first, window, cx);
                            } else {
                                this.selection = None;
                            }
                        } else if let Some(Selection::Existing(id)) = this.selection
                            && let Some(role) = this.roles.iter().find(|r| r.role == id).cloned()
                        {
                            this.select_existing(&role, window, cx);
                        }
                        cx.notify();
                    }
                    Err(error) => {
                        this.message = Some((error.into(), true));
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    fn select_existing(&mut self, role: &RoleItem, window: &mut Window, cx: &mut Context<Self>) {
        self.selection = Some(Selection::Existing(role.role));
        self.draft_bits = role.permissions;
        let name = role.name.clone();
        self.name_input.update(cx, |input, cx| {
            input.set_value(name, window, cx);
        });
    }

    fn start_new_role(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selection = Some(Selection::New);
        self.draft_bits = Permission::bits_of(&[Permission::Edit, Permission::Comment]);
        self.message = None;
        self.name_input.update(cx, |input, cx| {
            input.set_value(String::new(), window, cx);
        });
        cx.notify();
    }

    fn toggle_permission(&mut self, permission: Permission, cx: &mut Context<Self>) {
        if !self.can_manage_roles {
            return;
        }
        self.draft_bits ^= bit_of(permission);
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || !self.can_manage_roles {
            return;
        }
        let name = self.name_input.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return;
        }
        let bits = self.draft_bits;
        self.busy = true;
        self.message = None;
        cx.notify();

        let window_handle = window.window_handle();
        match self.selection {
            Some(Selection::New) => {
                let reply: Reply<ItemId> = self.backend.define_role(self.workspace, name, bits);
                cx.spawn(async move |this, cx| {
                    let result = reply.await;
                    let _ = window_handle.update(cx, |_, window, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.busy = false;
                            match result {
                                Ok(new_id) => {
                                    this.selection = Some(Selection::Existing(new_id));
                                    this.message = Some((tr("roles.created"), false));
                                    this.refresh(window, cx);
                                }
                                Err(error) => {
                                    this.message = Some((error.into(), true));
                                    cx.notify();
                                }
                            }
                        });
                    });
                })
                .detach();
            }
            Some(Selection::Existing(role_id)) => {
                let reply = self
                    .backend
                    .change_role(self.workspace, role_id, name, bits);
                cx.spawn(async move |this, cx| {
                    let result = reply.await;
                    let _ = window_handle.update(cx, |_, window, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.busy = false;
                            match result {
                                Ok(()) => {
                                    this.message = Some((tr("roles.saved"), false));
                                    this.refresh(window, cx);
                                }
                                Err(error) => {
                                    this.message = Some((error.into(), true));
                                    cx.notify();
                                }
                            }
                        });
                    });
                })
                .detach();
            }
            None => {
                self.busy = false;
            }
        }
    }

    fn confirm_delete(&mut self, role: RoleItem, window: &mut Window, cx: &mut Context<Self>) {
        let name = role_display_name(&role.name);
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                let role_id = role.role;
                alert
                    .title(tr_with("roles.delete_title", &[("name", &name)]))
                    .description(tr("roles.delete_hint"))
                    .confirm()
                    .ok_text(tr("roles.delete"))
                    .ok_variant(ButtonVariant::Danger)
                    .on_ok(move |_, window, cx| {
                        this.update(cx, |this, cx| this.delete(role_id, window, cx))
                            .ok();
                        true
                    })
            }),
        );
    }

    fn delete(&mut self, role: ItemId, window: &mut Window, cx: &mut Context<Self>) {
        let reply = self.backend.delete_role(self.workspace, role);
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.selection = None;
                            this.message = Some((tr("roles.deleted"), false));
                        }
                        Err(error) => {
                            this.message = Some((error.into(), true));
                        }
                    }
                    this.refresh(window, cx);
                });
            });
        })
        .detach();
    }
}

impl<B: Manage> Render for RolesPanel<B> {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let total_perms = Permission::ALL.len();
        let selected_existing = match self.selection {
            Some(Selection::Existing(id)) => self.roles.iter().find(|r| r.role == id).cloned(),
            _ => None,
        };
        let selected_usage = selected_existing
            .as_ref()
            .and_then(|r| self.usage.get(&r.role).copied())
            .unwrap_or(0);

        v_flex()
            .id("roles-panel")
            .themed(&panel_chain(true), cx)
            .w_full()
            .min_w_0()
            .gap_5()
            .children(super::offline_notice(self.backend.connected(), cx))
            // Header + New role button
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        v_flex().flex_1().min_w_0().gap_0p5().child(
                            Label::new(tr("roles.subtitle"))
                                .text_xs()
                                .text_color(theme.muted_foreground),
                        ),
                    )
                    .when(self.can_manage_roles, |this| {
                        this.child(
                            Button::new("roles-new")
                                .outline()
                                .small()
                                .label(tr("roles.new_role"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.start_new_role(window, cx);
                                })),
                        )
                    }),
            )
            // Role selector: standard TabBar matching other settings panels
            .when(!self.roles.is_empty(), |this| {
                let selected_index = match self.selection {
                    Some(Selection::Existing(id)) => {
                        self.roles.iter().position(|r| r.role == id).unwrap_or(0)
                    }
                    _ => self.roles.len(),
                };
                let roles_for_click = self.roles.clone();
                let entity = cx.entity().downgrade();
                let mut bar = TabBar::new("roles-tabs")
                    .underline()
                    .selected_index(selected_index)
                    .on_click(move |index: &usize, window, cx| {
                        if let Some(role) = roles_for_click.get(*index).cloned() {
                            let _ = entity.update(cx, |this, cx| {
                                this.message = None;
                                this.select_existing(&role, window, cx);
                                cx.notify();
                            });
                        }
                    });
                for role in &self.roles {
                    bar = bar.child(Tab::new().label(role_display_name(&role.name)));
                }
                if self.selection == Some(Selection::New) {
                    bar = bar.child(Tab::new().label(tr("roles.new_role")));
                }
                this.child(bar)
            })
            // Status message
            .when_some(self.message.clone(), |this, (text, failed)| {
                this.child(
                    div()
                        .id("roles-message")
                        .role(Role::Status)
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(if failed {
                            theme.danger.opacity(0.1)
                        } else {
                            theme.secondary
                        })
                        .text_xs()
                        .text_color(if failed {
                            theme.danger
                        } else {
                            theme.foreground
                        })
                        .child(text),
                )
            })
            // Role editor (flat sections + standard Switch rows, matching settings_view)
            .when(self.selection.is_some(), |this| {
                let is_new = self.selection == Some(Selection::New);
                let can_edit = self.can_manage_roles;
                let delete_target = selected_existing.clone();
                let enabled_count = self.draft_bits.count_ones() as usize;
                let summary_text = if selected_usage > 0 {
                    format!(
                        "{} · {}",
                        tr_with(
                            "roles.permissions_count",
                            &[
                                ("enabled", &enabled_count.to_string()),
                                ("total", &total_perms.to_string()),
                            ],
                        ),
                        tr_with("roles.in_use", &[("count", &selected_usage.to_string())],)
                    )
                } else {
                    tr_with(
                        "roles.permissions_count",
                        &[
                            ("enabled", &enabled_count.to_string()),
                            ("total", &total_perms.to_string()),
                        ],
                    )
                    .to_string()
                };

                let mut editor = v_flex().w_full().gap_5().child(
                    v_flex()
                        .gap_1p5()
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    Label::new(tr("roles.name_label"))
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.muted_foreground),
                                )
                                .child(
                                    Label::new(summary_text)
                                        .text_xs()
                                        .text_color(theme.muted_foreground),
                                ),
                        )
                        .child(
                            Input::new(&self.name_input)
                                .id("role-name-input")
                                .disabled(!can_edit)
                                .aria_label(tr("roles.name_label")),
                        ),
                );

                if !can_edit {
                    editor = editor.child(
                        Label::new(tr("roles.read_only"))
                            .text_xs()
                            .text_color(theme.muted_foreground),
                    );
                }

                for (group_key, permissions) in GROUPS {
                    let mut group_box = v_flex().w_full().gap_1().child(
                        Label::new(tr(group_key))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground),
                    );
                    for (row_idx, &permission) in permissions.iter().enumerate() {
                        let checked = (self.draft_bits & bit_of(permission)) != 0;
                        let (label, desc) = permission_copy(permission);
                        let is_last = row_idx + 1 == permissions.len();
                        group_box = group_box.child(
                            h_flex()
                                .id(("perm-row", permission as usize))
                                .w_full()
                                .py_2p5()
                                .when(!is_last, |row| row.border_b_1().border_color(theme.border))
                                .items_center()
                                .justify_between()
                                .gap_4()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            Label::new(label)
                                                .text_sm()
                                                .font_weight(FontWeight::MEDIUM),
                                        )
                                        .child(
                                            Label::new(desc)
                                                .text_xs()
                                                .text_color(theme.muted_foreground),
                                        ),
                                )
                                .child(
                                    Switch::new(("perm-check", permission as usize))
                                        .checked(checked)
                                        .disabled(!can_edit)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.toggle_permission(permission, cx);
                                        })),
                                ),
                        );
                    }
                    editor = editor.child(group_box);
                }

                if can_edit {
                    editor = editor.child(
                        h_flex()
                            .w_full()
                            .pt_3()
                            .border_t_1()
                            .border_color(theme.border)
                            .justify_between()
                            .items_center()
                            .child(div().when_some(
                                delete_target.filter(|_| !is_new),
                                |this, role| {
                                    this.child(
                                        Button::new("role-delete")
                                            .danger()
                                            .outline()
                                            .small()
                                            .label(tr("roles.delete"))
                                            .disabled(selected_usage > 0 || self.busy)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.confirm_delete(role.clone(), window, cx);
                                            })),
                                    )
                                },
                            ))
                            .child(
                                Button::new("role-save")
                                    .primary()
                                    .label(if is_new {
                                        tr("roles.create")
                                    } else {
                                        tr("roles.save")
                                    })
                                    .loading(self.busy)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save(window, cx);
                                    })),
                            ),
                    );
                }

                this.child(editor)
            })
            .into_any_element()
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::Permission;

    #[test]
    fn permission_bits_match_protocol() {
        use refmd_protocol::authorization::Permission as ProtocolPermission;
        assert_eq!(Permission::ALL.len(), ProtocolPermission::ALL.len());
        for (ui, proto) in Permission::ALL.into_iter().zip(ProtocolPermission::ALL) {
            assert_eq!(ui as u8, proto as u8);
            assert_eq!(
                ui.bit(),
                refmd_protocol::authorization::Permissions::of(&[proto]).bits()
            );
        }
    }
}
