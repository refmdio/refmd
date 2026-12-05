//! The account panel: this account's devices, adding a device from this one
//! by comparing codes, with full or limited access, and removing a device
//! (key hierarchy, sections 2.5 and 2.6).

use crate::shared::theme_parts::alert_part;
use crate::shared::theme_parts::{
    PINNED_MONO, SafeButton, SafeTone, Themed as _, panel_chain, protected_surface, safe_button,
    safe_text,
};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::Selectable as _;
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
use crate::shared::manage::{AddingDevice, DeviceItem, Manage, WRONG_RECOVERY_KEY};
use crate::shared::model::{ItemId, WorkspaceItem};

/// How often the progress of adding a device is read while it waits.
const POLL: Duration = Duration::from_secs(2);

pub enum AccountEvent {
    /// Every device was signed out; this one must sign in again.
    SignedOutEverywhere,
}

pub struct AccountPanel<B: Manage> {
    backend: Rc<B>,
    devices: Vec<DeviceItem>,
    adding: AddingDevice,
    workspaces: Vec<WorkspaceItem>,
    error: Option<SharedString>,
    /// The device being removed, waiting for the recovery key.
    removing: Option<DeviceItem>,
    recovery: Entity<InputState>,
    /// A device was just removed: signing out every device is offered.
    removed: Option<String>,
    /// For a device being added: whether it gets limited access, to which
    /// workspaces, and whether it may edit there.
    limited: bool,
    limited_workspaces: BTreeSet<ItemId>,
    limited_edit: bool,
    signing_out: bool,
    /// The outcome of adding a passkey, and whether it failed.
    passkey: Option<(SharedString, bool)>,
    adding_passkey: bool,
    _poll: Option<Task<()>>,
}

impl<B: Manage> EventEmitter<AccountEvent> for AccountPanel<B> {}

impl<B: Manage> AccountPanel<B> {
    pub fn new(backend: Rc<B>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let recovery =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("common.recovery_key")));
        let mut panel = Self {
            backend,
            devices: Vec::new(),
            adding: AddingDevice::Idle,
            workspaces: Vec::new(),
            error: None,
            removing: None,
            recovery,
            removed: None,
            limited: false,
            limited_workspaces: BTreeSet::new(),
            limited_edit: false,
            signing_out: false,
            passkey: None,
            adding_passkey: false,
            _poll: None,
        };
        panel.refresh(cx);
        panel
    }

    pub fn devices(&self) -> &[DeviceItem] {
        &self.devices
    }

    pub fn adding(&self) -> &AddingDevice {
        &self.adding
    }

    /// The problem shown in the panel, if any.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn removing(&self) -> Option<ItemId> {
        self.removing.as_ref().map(|device| device.device)
    }

    /// Whether signing out every device is offered.
    pub fn offers_sign_out_everywhere(&self) -> bool {
        self.removed.is_some() && self.backend.can_sign_out_everywhere()
    }

    /// Reads the devices and the progress of adding one again; answers a
    /// new device's request with the reveal.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.devices();
        settle(self, cx, reply, |this, result, cx| {
            if let Ok(devices) = result {
                this.devices = devices;
            }
            cx.notify();
        });
        let reply = self.backend.adding_device_progress();
        settle(self, cx, reply, |this, result, cx| match result {
            Ok(progress) => this.set_adding(progress, cx),
            Err(error) => {
                this.error = Some(error.into());
                cx.notify();
            }
        });
        let reply = self.backend.workspaces();
        settle(self, cx, reply, |this, result, cx| {
            this.workspaces = result.unwrap_or_default();
            cx.notify();
        });
    }

    fn set_adding(&mut self, progress: AddingDevice, cx: &mut Context<Self>) {
        self.adding = progress;
        // While a device is being added, its request arrives through the
        // session; the progress is read again until the codes are compared.
        self._poll = (self.adding == AddingDevice::Waiting).then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(POLL).await;
                this.update(cx, |this, cx| {
                    let reply = this.backend.adding_device_progress();
                    settle(this, cx, reply, |this, result, cx| {
                        if let Ok(progress) = result {
                            this.set_adding(progress, cx);
                        }
                    });
                })
                .ok();
            })
        });
        cx.notify();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.start_adding_device();
        settle(self, cx, reply, |this, result, cx| {
            this.error = result.err().map(Into::into);
            this.refresh(cx);
        });
    }

    fn approve(&mut self, cx: &mut Context<Self>) {
        let AddingDevice::Confirm { code } = self.adding.clone() else {
            return;
        };
        let reply = if self.limited {
            if self.limited_workspaces.is_empty() {
                self.error = Some(tr("account.choose_workspaces"));
                cx.notify();
                return;
            }
            self.backend.approve_limited_device(
                self.limited_workspaces.iter().copied().collect(),
                self.limited_edit,
                code,
            )
        } else {
            self.backend.approve_device(code)
        };
        settle(self, cx, reply, |this, result, cx| {
            match result {
                Ok(()) => {
                    this.limited = false;
                    this.limited_workspaces.clear();
                    this.limited_edit = false;
                    this.error = None;
                }
                Err(error) => this.error = Some(error.into()),
            }
            this.refresh(cx);
        });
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

    fn cancel(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.cancel_adding_device();
        settle(self, cx, reply, |this, _, cx| this.refresh(cx));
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
            .child(Label::new(tr("passkey.section")).font_weight(FontWeight::SEMIBOLD))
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

    /// What the device being added may do: everything, or only some
    /// workspaces, as for an automation client.
    fn render_access(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("access-full")
                            .small()
                            .label(tr("account.full_access_choice"))
                            .selected(!self.limited)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.limited = false;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("access-limited")
                            .small()
                            .label(tr("account.limited_access_choice"))
                            .selected(self.limited)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.limited = true;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                Label::new(if self.limited {
                    tr("account.limited_hint")
                } else {
                    tr("account.full_hint")
                })
                .text_sm()
                .text_color(muted),
            )
            .when(self.limited, |this| {
                this.children(
                    self.workspaces
                        .iter()
                        .enumerate()
                        .map(|(index, workspace)| {
                            let id = workspace.workspace;
                            let name = workspace
                                .name
                                .clone()
                                .filter(|name| !name.is_empty())
                                .unwrap_or_else(|| tr("common.unnamed_workspace").into());
                            Checkbox::new(("limited-workspace", index))
                                .label(name)
                                .checked(self.limited_workspaces.contains(&id))
                                .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                    if *checked {
                                        this.limited_workspaces.insert(id);
                                    } else {
                                        this.limited_workspaces.remove(&id);
                                    }
                                    cx.notify();
                                }))
                        }),
                )
                .child(
                    Checkbox::new("limited-edit")
                        .label(tr("account.can_edit"))
                        .checked(self.limited_edit)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.limited_edit = *checked;
                            cx.notify();
                        })),
                )
            })
            .into_any_element()
    }

    fn render_adding(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let cancel = safe_button(Button::new("cancel-adding"), SafeButton::Secondary, cx)
            .label(tr("common.cancel"))
            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)));
        match &self.adding {
            AddingDevice::Idle => h_flex()
                .child(
                    Button::new("add-device")
                        .label(tr("account.add_device"))
                        .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                )
                .into_any_element(),
            AddingDevice::Waiting => v_flex()
                .w_full()
                .gap_2()
                .child(Label::new(tr("account.adding_hint")).text_color(muted))
                .child(h_flex().justify_end().child(cancel))
                .into_any_element(),
            AddingDevice::Confirm { code } => v_flex()
                .w_full()
                .gap_3()
                .child(safe_text(tr("account.check_code"), SafeTone::Normal, cx))
                .child(
                    // A code to compare: a protected part (themes section 8).
                    protected_surface(true, cx)
                        .id("adding-code")
                        .role(Role::Status)
                        .aria_label(SharedString::from(code.clone()))
                        .test_support()
                        .p_3()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .text_2xl()
                        .font_family(PINNED_MONO)
                        .child(code.clone()),
                )
                .child(self.render_access(cx))
                .child(
                    h_flex().justify_end().gap_2().child(cancel).child(
                        safe_button(Button::new("approve-device"), SafeButton::Primary, cx)
                            .label(tr("account.codes_match"))
                            .on_click(cx.listener(|this, _, _, cx| this.approve(cx))),
                    ),
                )
                .into_any_element(),
        }
    }
}

/// A short, stable label for a device without a name.
fn device_label(device: &DeviceItem) -> String {
    if device.this_device {
        return tr("account.this_device").to_string();
    }
    let short: String = device.device.0[..3]
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect();
    tr_with("account.device_named", &[("short", &short)]).to_string()
}

impl<B: Manage> Render for AccountPanel<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .id("account-panel")
            // Holds codes, safety numbers, or permission prompts: a protected
            // part (themes section 8).
            .themed(&panel_chain(true), cx)
            .test_support()
            .children(super::offline_notice(self.backend.connected(), cx))
            .w_full()
            .min_w_0()
            .gap_4()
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
                        let target = device.clone();
                        h_flex()
                            .id(("device", index))
                            .gap_2()
                            .py_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Label::new(device_label(device))),
                            )
                            .child(Label::new(detail).text_sm().text_color(muted))
                            .when(removable, |this| {
                                this.child(
                                    Button::new(("remove-device", index))
                                        .ghost()
                                        .small()
                                        .label(tr("common.remove"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.removing = Some(target.clone());
                                            this.error = None;
                                            cx.notify();
                                        })),
                                )
                            })
                    })),
            )
            .when_some(self.removing.clone(), |this, device| {
                this.child(self.render_removing(&device, cx))
            })
            .when_some(
                self.removed
                    .clone()
                    .filter(|_| self.backend.can_sign_out_everywhere()),
                |this, name| this.child(self.render_removed(&name, cx)),
            )
            .child(self.render_adding(cx))
            .when(self.backend.can_add_passkey(), |this| {
                this.child(self.render_passkeys(cx))
            })
            .when_some(self.error.clone(), |this, error| {
                this.child(Label::new(error).text_color(cx.theme().danger))
            })
    }
}
