//! The account panel: this account's devices, the workspaces of a device
//! with limited access, and removing a device (key hierarchy, sections 2.5
//! and 2.6). A new device asks to join the account itself; every full device
//! shows its request (see `shared::enrollment`).

use crate::shared::theme_parts::alert_part;
use crate::shared::theme_parts::{Themed as _, panel_chain};
use std::collections::BTreeSet;
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::backend::settle;
use crate::shared::manage::{AuthMethods, DeviceItem, Manage, WRONG_RECOVERY_KEY};
use crate::shared::model::{ItemId, WorkspaceItem};

pub enum AccountEvent {
    /// Every device was signed out; this one must sign in again.
    SignedOutEverywhere,
}

pub struct AccountPanel<B: Manage> {
    backend: Rc<B>,
    devices: Vec<DeviceItem>,
    workspaces: Vec<WorkspaceItem>,
    error: Option<SharedString>,
    /// The device being removed, waiting for the recovery key.
    removing: Option<DeviceItem>,
    recovery: Entity<InputState>,
    /// The name this account publishes to its workspaces, and what saving it
    /// said.
    name: Entity<InputState>,
    name_saved: Option<(SharedString, bool)>,
    /// The published name read from the backend, to put in the field.
    loaded_name: Option<String>,
    /// A device was just removed: signing out every device is offered.
    removed: Option<String>,
    /// A device with limited access whose workspaces are being changed, and
    /// the workspaces and editing chosen for it.
    changing: Option<DeviceItem>,
    changing_workspaces: BTreeSet<ItemId>,
    changing_edit: bool,
    signing_out: bool,
    /// The outcome of adding a passkey, and whether it failed.
    passkey: Option<(SharedString, bool)>,
    adding_passkey: bool,
    /// Server-reported sign-in methods for the signed-in user.
    auth_methods: Option<AuthMethods>,
    /// Whether the password add/change form is open.
    editing_password: bool,
    saving_password: bool,
    current_password: Entity<InputState>,
    new_password: Entity<InputState>,
    confirm_password: Entity<InputState>,
    password_status: Option<(SharedString, bool)>,
    /// How many objects from the server this device could not read.
    skipped: u64,
}

impl<B: Manage> EventEmitter<AccountEvent> for AccountPanel<B> {}

impl<B: Manage> AccountPanel<B> {
    pub fn new(backend: Rc<B>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let recovery =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("common.recovery_key")));
        let name = cx.new(|cx| InputState::new(window, cx).placeholder(tr("account.your_name")));
        let current_password = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr("account.current_password"))
        });
        let new_password = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr("account.new_password"))
        });
        let confirm_password = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr("account.confirm_password"))
        });
        let mut panel = Self {
            backend,
            devices: Vec::new(),
            workspaces: Vec::new(),
            error: None,
            removing: None,
            recovery,
            name,
            name_saved: None,
            loaded_name: None,
            removed: None,
            changing: None,
            changing_workspaces: BTreeSet::new(),
            changing_edit: false,
            signing_out: false,
            passkey: None,
            adding_passkey: false,
            auth_methods: None,
            editing_password: false,
            saving_password: false,
            current_password,
            new_password,
            confirm_password,
            password_status: None,
            skipped: 0,
        };
        panel.refresh(cx);
        panel
    }

    pub fn devices(&self) -> &[DeviceItem] {
        &self.devices
    }

    /// The problem shown in the panel, if any.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn removing(&self) -> Option<ItemId> {
        self.removing.as_ref().map(|device| device.device)
    }

    /// The device with limited access whose workspaces are being changed.
    pub fn changing(&self) -> Option<ItemId> {
        self.changing.as_ref().map(|device| device.device)
    }

    /// Whether this device is a full device, which certifies others.
    fn is_full(&self) -> bool {
        self.devices
            .iter()
            .any(|device| device.this_device && device.full)
    }

    /// Starts changing the workspaces of a device with limited access.
    pub fn start_changing(&mut self, device: ItemId, cx: &mut Context<Self>) {
        let Some(device) = self.devices.iter().find(|item| item.device == device) else {
            return;
        };
        self.changing_workspaces = device.scope.iter().copied().collect();
        self.changing_edit = device.edit;
        self.changing = Some(device.clone());
        self.removing = None;
        self.error = None;
        cx.notify();
    }

    /// Chooses whether the device being changed may use `workspace`.
    pub fn choose_workspace(&mut self, workspace: ItemId, chosen: bool, cx: &mut Context<Self>) {
        if chosen {
            self.changing_workspaces.insert(workspace);
        } else {
            self.changing_workspaces.remove(&workspace);
        }
        cx.notify();
    }

    /// Certifies the device being changed again for the chosen workspaces.
    pub fn save_workspaces(&mut self, cx: &mut Context<Self>) {
        let Some(device) = self.changing.clone() else {
            return;
        };
        if self.changing_workspaces.is_empty() {
            self.error = Some(tr("account.choose_workspaces"));
            cx.notify();
            return;
        }
        let reply = self.backend.change_device_workspaces(
            device.device,
            self.changing_workspaces.iter().copied().collect(),
            self.changing_edit,
        );
        settle(self, cx, reply, |this, result, cx| {
            match result {
                Ok(()) => {
                    this.changing = None;
                    this.error = None;
                }
                Err(error) => this.error = Some(error.into()),
            }
            this.refresh(cx);
        });
    }

    /// Whether signing out every device is offered.
    pub fn offers_sign_out_everywhere(&self) -> bool {
        self.removed.is_some() && self.backend.can_sign_out_everywhere()
    }

    /// Publishes the name in the field to the account's workspaces.
    fn save_name(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.name_saved = Some((tr("account.name_required"), true));
            cx.notify();
            return;
        }
        let reply = self.backend.set_display_name(name);
        settle(self, cx, reply, |this, result, cx| {
            this.name_saved = Some(match result {
                Ok(()) => (tr("account.name_saved"), false),
                Err(error) => (error.into(), true),
            });
            cx.notify();
        });
    }

    /// Reads the devices and the workspaces again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.display_name();
        settle(self, cx, reply, |this, result, cx| {
            if let Ok(Some(name)) = result {
                this.loaded_name = Some(name);
            }
            cx.notify();
        });
        let reply = self.backend.devices();
        settle(self, cx, reply, |this, result, cx| {
            if let Ok(devices) = result {
                this.devices = devices;
            }
            cx.notify();
        });
        let reply = self.backend.skipped_objects();
        settle(self, cx, reply, |this, result, cx| {
            this.skipped = result.unwrap_or(0);
            cx.notify();
        });
        let reply = self.backend.workspaces();
        settle(self, cx, reply, |this, result, cx| {
            this.workspaces = result.unwrap_or_default();
            cx.notify();
        });
        let reply = self.backend.auth_methods();
        settle(self, cx, reply, |this, result, cx| {
            if let Ok(methods) = result {
                this.auth_methods = methods;
            }
            cx.notify();
        });
    }

    fn save_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving_password {
            return;
        }
        let has_password = self
            .auth_methods
            .as_ref()
            .is_some_and(|info| info.has_password);
        let current = if has_password {
            Some(self.current_password.read(cx).value().to_string())
        } else {
            None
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
        if has_password && current.as_deref().unwrap_or_default().is_empty() {
            self.password_status = Some((tr("account.current_password_invalid"), true));
            cx.notify();
            return;
        }

        self.saving_password = true;
        self.password_status = None;
        cx.notify();
        let reply = self.backend.set_password(current, password, confirm);
        let current_input = self.current_password.clone();
        let new_input = self.new_password.clone();
        let confirm_input = self.confirm_password.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = reply.await;
            this.update_in(cx, |this, window, cx| {
                this.saving_password = false;
                match result {
                    Ok(()) => {
                        this.editing_password = false;
                        this.password_status = Some((tr("account.password_saved"), false));
                        current_input.update(cx, |i, cx| i.set_value("", window, cx));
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

    fn render_sign_in_methods(&self, info: &AuthMethods, cx: &mut Context<Self>) -> AnyElement {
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
                Label::new(tr_with(
                    "account.sign_in_methods_hint",
                    &[("email", &info.email)],
                ))
                .text_sm()
                .text_color(muted),
            )
            .child(h_flex().flex_wrap().gap_2().children(badges));

        if password_enabled {
            if !self.editing_password {
                card = card.child(
                    h_flex().gap_2().child(
                        Button::new("toggle-password-form")
                            .label(if info.has_password {
                                tr("account.change_password")
                            } else {
                                tr("account.set_password")
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.editing_password = true;
                                this.password_status = None;
                                cx.notify();
                            })),
                    ),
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
                        .when(info.has_password, |this| {
                            this.child(
                                Input::new(&self.current_password)
                                    .id("account-current-password")
                                    .aria_label(tr("account.current_password")),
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

        if passkey_enabled && self.backend.can_add_passkey() {
            card = card.child(self.render_passkeys(cx));
        }

        card.into_any_element()
    }

    fn remove(&mut self, cx: &mut Context<Self>) {
        let Some(device) = self.removing.clone() else {
            return;
        };
        let key = self.recovery.read(cx).value().trim().to_owned();
        let key = (!key.is_empty()).then_some(key);
        if device.full && key.is_none() {
            self.error = Some(tr("enroll.enter_recovery_key"));
            cx.notify();
            return;
        }
        let reply = self.backend.remove_device(device.device, key);
        settle(self, cx, reply, move |this, result, cx| {
            match result {
                Ok(()) => {
                    this.removing = None;
                    this.error = None;
                    this.removed = Some(device_label(&device));
                }
                Err(error) if error == WRONG_RECOVERY_KEY => {
                    this.error = Some(tr("account.wrong_recovery_key"))
                }
                Err(error) => this.error = Some(error.into()),
            }
            this.refresh(cx);
        });
    }

    fn confirm_sign_out_everywhere(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                alert
                    .title(tr("account.sign_out_all_title"))
                    .description(tr("account.sign_out_all_hint"))
                    .confirm()
                    .ok_text(tr("account.sign_out_all"))
                    .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |this, cx| this.sign_out_everywhere(cx))
                            .ok();
                        true
                    })
            }),
        );
    }

    fn sign_out_everywhere(&mut self, cx: &mut Context<Self>) {
        self.signing_out = true;
        cx.notify();
        let reply = self.backend.sign_out_everywhere();
        settle(self, cx, reply, |this, result, cx| {
            this.signing_out = false;
            match result {
                Ok(()) => {
                    this.removed = None;
                    cx.emit(AccountEvent::SignedOutEverywhere);
                }
                Err(error) => this.error = Some(error.into()),
            }
            cx.notify();
        });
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

    fn render_passkeys(&self, cx: &mut Context<Self>) -> AnyElement {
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

    fn render_removed(&self, name: &str, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .w_full()
            .gap_2()
            .p_3()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .child(
                Label::new(tr_with("account.removed_device", &[("name", name)]))
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                Label::new(tr("account.removed_hint"))
                    .text_sm()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("dismiss-removed")
                            .ghost()
                            .label(tr("common.not_now"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.removed = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("sign-out-everywhere")
                            .danger()
                            .label(tr("account.sign_out_all_ellipsis"))
                            .loading(self.signing_out)
                            .disabled(self.signing_out)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm_sign_out_everywhere(window, cx)
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_removing(&self, device: &DeviceItem, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .w_full()
            .gap_2()
            .p_3()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .child(
                Label::new(tr_with(
                    "account.remove_title",
                    &[("name", &device_label(device))],
                ))
                .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                Label::new(if device.full {
                    tr("account.remove_full_hint")
                } else {
                    tr("account.remove_limited_hint")
                })
                .text_sm()
                .text_color(muted),
            )
            .when(device.full, |this| {
                this.child(
                    Input::new(&self.recovery)
                        .id("revoke-recovery-key")
                        .aria_label(tr("common.recovery_key")),
                )
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel-remove-device")
                            .ghost()
                            .label(tr("common.cancel"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.removing = None;
                                this.error = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("confirm-remove-device")
                            .danger()
                            .label(tr("account.remove_device"))
                            .on_click(cx.listener(|this, _, _, cx| this.remove(cx))),
                    ),
            )
            .into_any_element()
    }

    /// The workspaces a device with limited access may use, and whether it
    /// may edit, while they are being changed.
    fn render_changing(&self, device: &DeviceItem, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .w_full()
            .gap_2()
            .p_3()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .child(
                Label::new(tr_with(
                    "account.change_workspaces_title",
                    &[("name", &device_label(device))],
                ))
                .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                Label::new(tr("account.change_workspaces_hint"))
                    .text_sm()
                    .text_color(muted),
            )
            .children(
                self.workspaces
                    .iter()
                    .enumerate()
                    .map(|(index, workspace)| {
                        let id = workspace.workspace;
                        Checkbox::new(("change-workspace", index))
                            .label(workspace_name(workspace))
                            .checked(self.changing_workspaces.contains(&id))
                            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                this.choose_workspace(id, *checked, cx)
                            }))
                    }),
            )
            .child(
                Checkbox::new("change-edit")
                    .label(tr("account.can_edit"))
                    .checked(self.changing_edit)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.changing_edit = *checked;
                        cx.notify();
                    })),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel-change-workspaces")
                            .ghost()
                            .label(tr("common.cancel"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.changing = None;
                                this.error = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("save-workspaces")
                            .primary()
                            .label(tr("account.save_workspaces"))
                            .on_click(cx.listener(|this, _, _, cx| this.save_workspaces(cx))),
                    ),
            )
            .into_any_element()
    }
}

/// A workspace's name, or a placeholder for one without.
fn workspace_name(workspace: &WorkspaceItem) -> SharedString {
    workspace
        .name
        .clone()
        .filter(|name| !name.is_empty())
        .map(SharedString::from)
        .unwrap_or_else(|| tr("common.unnamed_workspace"))
}

/// A device's name as it described itself, or a short, stable label.
fn device_title(device: &DeviceItem) -> String {
    device
        .name
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| device_label(device))
}

/// A short, stable label for a device without a name.
fn device_label(device: &DeviceItem) -> String {
    if device.this_device {
        return tr("account.this_device").to_string();
    }
    let short = crate::shared::text::short_id(&device.device.0);
    tr_with("account.device_named", &[("short", &short)]).to_string()
}

impl<B: Manage> Render for AccountPanel<B> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(name) = self.loaded_name.take()
            && self.name.read(cx).value().is_empty()
        {
            self.name
                .update(cx, |input, cx| input.set_value(name, window, cx));
        }
        let muted = cx.theme().muted_foreground;
        v_flex()
            .id("account-panel")
            // Holds codes, safety numbers, or permission prompts: a protected
            // part (themes section 8).
            .themed(&panel_chain(true), cx)
            .test_support()
            .children(super::offline_notice(self.backend.connected(), cx))
            // Objects from the server that this version could not read.
            .when(self.skipped > 0, |this| {
                let text = crate::i18n::count("account.skipped_objects", self.skipped as usize);
                this.child(
                    div()
                        .id("skipped-objects")
                        .role(Role::Note)
                        .aria_label(SharedString::from(text.clone()))
                        .test_support()
                        .text_sm()
                        .text_color(muted)
                        .child(text),
                )
            })
            .w_full()
            .min_w_0()
            // Each section's heading with what it heads, the sections set
            // apart further.
            .gap_6()
            .child(
                v_flex()
                    .gap_2()
                    .child(crate::shared::workbench::section_heading(
                        "heading-account-name",
                        tr("account.your_name"),
                    ))
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                Label::new(tr("account.name_hint"))
                                    .text_sm()
                                    .text_color(muted),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Input::new(&self.name)
                                                .id("display-name")
                                                .aria_label(tr("account.your_name")),
                                        ),
                                    )
                                    .child(
                                        Button::new("save-display-name")
                                            .label(tr("account.save_name"))
                                            .disabled(self.name.read(cx).value().trim().is_empty())
                                            .on_click(
                                                cx.listener(|this, _, _, cx| this.save_name(cx)),
                                            ),
                                    ),
                            )
                            .when_some(self.name_saved.clone(), |this, (message, failed)| {
                                this.child(
                                    div()
                                        .id("display-name-status")
                                        .role(Role::Status)
                                        .aria_label(message.clone())
                                        .test_support()
                                        .child(Label::new(message).text_sm().text_color(
                                            if failed { cx.theme().danger } else { muted },
                                        )),
                                )
                            }),
                    ),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(crate::shared::workbench::section_heading(
                        "heading-account-devices",
                        tr("account.devices"),
                    ))
                    .child(
                        v_flex()
                            .gap_1()
                            .children(self.devices.iter().enumerate().map(|(index, device)| {
                                let detail = match (device.revoked, device.full) {
                                    (true, _) => tr("account.removed"),
                                    (false, true) => tr("account.full_access"),
                                    (false, false) => tr("account.limited_access"),
                                };
                                let removable = !device.this_device && !device.revoked;
                                let changeable = removable && !device.full && self.is_full();
                                let target = device.clone();
                                let changed = device.device;
                                // The name on one line, with the short identifier and
                                // the access below it; the actions move to a line of
                                // their own when the panel is narrow.
                                let short = crate::shared::text::short_id(&device.device.0);
                                let secondary = if device.this_device {
                                    format!("{} · {short} · {detail}", tr("account.this_device"))
                                } else {
                                    format!("{short} · {detail}")
                                };
                                let actions = h_flex().gap_1().flex_none();
                                h_flex()
                                    .id(("device", index))
                                    .flex_wrap()
                                    .gap_2()
                                    .py_1()
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w(px(160.))
                                            .child(
                                                div()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .child(
                                                        Label::new(device_title(device)).text_sm(),
                                                    ),
                                            )
                                            .child(
                                                Label::new(secondary).text_sm().text_color(muted),
                                            ),
                                    )
                                    .child(
                                        actions
                                            .when(changeable, |this| {
                                                this.child(
                                                    Button::new((
                                                        "change-device-workspaces",
                                                        index,
                                                    ))
                                                    .ghost()
                                                    .small()
                                                    .label(tr("account.change_workspaces"))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.start_changing(changed, cx)
                                                    })),
                                                )
                                            })
                                            .when(removable, |this| {
                                                this.child(
                                                    Button::new(("remove-device", index))
                                                        .ghost()
                                                        .small()
                                                        .label(tr("common.remove"))
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.removing =
                                                                    Some(target.clone());
                                                                this.error = None;
                                                                cx.notify();
                                                            },
                                                        )),
                                                )
                                            }),
                                    )
                            })),
                    )
                    .when(self.backend.can_sign_out_everywhere(), |this| {
                        this.child(
                            h_flex().child(
                                Button::new("sign-out-all-devices")
                                    .label(tr("account.sign_out_all_ellipsis"))
                                    .loading(self.signing_out)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.confirm_sign_out_everywhere(window, cx)
                                    })),
                            ),
                        )
                    })
                    .when_some(self.removing.clone(), |this, device| {
                        this.child(self.render_removing(&device, cx))
                    })
                    .when_some(self.changing.clone(), |this, device| {
                        this.child(self.render_changing(&device, cx))
                    })
                    .when_some(
                        self.removed
                            .clone()
                            .filter(|_| self.backend.can_sign_out_everywhere()),
                        |this, name| this.child(self.render_removed(&name, cx)),
                    ),
            )
            .when_some(self.auth_methods.clone(), |this, info| {
                this.child(self.render_sign_in_methods(&info, cx))
            })
            .when(
                self.auth_methods.is_none() && self.backend.can_add_passkey(),
                |this| this.child(self.render_passkeys(cx)),
            )
            .when_some(self.error.clone(), |this, error| {
                this.child(Label::new(error).text_color(cx.theme().danger))
            })
    }
}
