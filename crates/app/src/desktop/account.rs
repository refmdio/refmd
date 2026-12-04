//! The account panel: this account's devices, and adding a device from this
//! one by comparing codes.

use std::rc::Rc;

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
use refmd_engine::{AddingDevice, DeviceSummary, Id, Permission, Permissions};
use refmd_protocol::account::ScopeEntry;

use super::backend::{Backend, describe, now};

pub enum AccountEvent {
    /// Every device was signed out; this one must sign in again.
    SignedOutEverywhere,
}

pub struct AccountPanel {
    backend: Rc<Backend>,
    devices: Vec<DeviceSummary>,
    adding: AddingDevice,
    error: Option<SharedString>,
    /// The device being removed, waiting for the recovery key.
    removing: Option<DeviceSummary>,
    recovery: Entity<InputState>,
    /// A device was just removed: signing out every device is offered.
    removed: Option<String>,
    /// For a device being added: whether it gets limited access, to which
    /// workspaces, and whether it may edit there.
    limited: bool,
    limited_workspaces: std::collections::BTreeSet<Id>,
    limited_edit: bool,
    signing_out: bool,
    _task: Option<Task<()>>,
}

impl EventEmitter<AccountEvent> for AccountPanel {}

impl AccountPanel {
    pub fn new(backend: Rc<Backend>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let recovery = cx.new(|cx| InputState::new(window, cx).placeholder("Recovery key"));
        let mut panel = Self {
            backend,
            devices: Vec::new(),
            adding: AddingDevice::Idle,
            error: None,
            removing: None,
            recovery,
            removed: None,
            limited: false,
            limited_workspaces: std::collections::BTreeSet::new(),
            limited_edit: false,
            signing_out: false,
            _task: None,
        };
        panel.refresh(cx);
        panel
    }

    pub fn devices(&self) -> &[DeviceSummary] {
        &self.devices
    }

    pub fn adding(&self) -> &AddingDevice {
        &self.adding
    }

    /// Reads the devices and the progress of adding one again; answers a
    /// new device's request with the reveal.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let (devices, adding, queued) = {
            let mut engine = self.backend.engine();
            let before = engine.scopes_with_outbox().unwrap_or_default().len();
            let adding = engine.adding_device_progress(now());
            let after = engine.scopes_with_outbox().unwrap_or_default().len();
            (engine.devices().unwrap_or_default(), adding, after > before)
        };
        self.devices = devices;
        match adding {
            Ok(adding) => {
                if matches!(adding, AddingDevice::Confirm { .. }) || queued {
                    self.backend.changed();
                }
                self.adding = adding;
            }
            Err(error) => self.error = Some(describe(&error).into()),
        }
        cx.notify();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let result = self.backend.engine().start_adding_device(now());
        match result {
            Ok(()) => {
                self.error = None;
                self.backend.changed();
            }
            Err(error) => self.error = Some(describe(&error).into()),
        }
        self.refresh(cx);
    }

    fn approve(&mut self, cx: &mut Context<Self>) {
        let result = if self.limited {
            if self.limited_workspaces.is_empty() {
                self.error = Some("Choose the workspaces the device may use.".into());
                cx.notify();
                return;
            }
            let mut permissions = vec![Permission::Comment];
            if self.limited_edit {
                permissions.push(Permission::Edit);
            }
            let permissions = Permissions::of(&permissions);
            let scope = self
                .limited_workspaces
                .iter()
                .map(|workspace| ScopeEntry {
                    workspace: *workspace,
                    resource: None,
                    permissions,
                })
                .collect();
            self.backend
                .engine()
                .approve_restricted_device(scope, now())
        } else {
            self.backend.engine().approve_device(now())
        };
        if result.is_ok() {
            self.limited = false;
            self.limited_workspaces.clear();
            self.limited_edit = false;
        }
        match result {
            Ok(()) => {
                self.error = None;
                self.backend.changed();
            }
            Err(error) => self.error = Some(describe(&error).into()),
        }
        self.refresh(cx);
    }

    fn remove(&mut self, cx: &mut Context<Self>) {
        let Some(device) = self.removing.clone() else {
            return;
        };
        let key = self.recovery.read(cx).value().trim().to_owned();
        let key = (!key.is_empty()).then_some(key);
        if device.full && key.is_none() {
            self.error = Some("Enter your recovery key.".into());
            cx.notify();
            return;
        }
        let result = self
            .backend
            .engine()
            .revoke_device(device.device, key.as_deref(), now());
        match result {
            Ok(()) => {
                self.removing = None;
                self.error = None;
                self.removed = Some(device_label(&device));
                self.backend.changed();
            }
            Err(refmd_engine::Error::Refused("recovery key")) => {
                self.error = Some(
                    "That recovery key doesn't open this account's backup. Check it and try again."
                        .into(),
                )
            }
            Err(error) => self.error = Some(describe(&error).into()),
        }
        self.refresh(cx);
    }

    /// Whether signing out every device is offered.
    pub fn offers_sign_out_everywhere(&self) -> bool {
        self.removed.is_some() && self.backend.api().is_some()
    }

    fn confirm_sign_out_everywhere(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title("Sign out all devices?")
                .description(
                    "Every device of your account is signed out, this one included, and must sign in again. Your notes and keys stay on your devices.",
                )
                .confirm()
                .ok_text("Sign Out All Devices")
                .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    this.update(cx, |this, cx| this.sign_out_everywhere(cx)).ok();
                    true
                })
        });
    }

    fn sign_out_everywhere(&mut self, cx: &mut Context<Self>) {
        let Some(api) = self.backend.api() else {
            return;
        };
        self.signing_out = true;
        cx.notify();
        let task = cx.background_spawn(async move {
            refmd_engine::session::run_blocking(api.sign_out_everywhere())
                .and_then(|result| result)
                .map_err(|error| error.to_string())
        });
        self._task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.signing_out = false;
                match result {
                    Ok(()) => {
                        this.removed = None;
                        cx.emit(AccountEvent::SignedOutEverywhere);
                    }
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn render_removed(&self, name: &str, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .w_full()
            .gap_2()
            .p_3()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .child(Label::new(format!("Removed {name}")).font_weight(FontWeight::SEMIBOLD))
            .child(
                Label::new(
                    "If it may still be signed in, sign out all devices so it can't receive anything more. You'll sign in again here.",
                )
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
                            .label("Not Now")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.removed = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("sign-out-everywhere")
                            .danger()
                            .label("Sign Out All Devices…")
                            .loading(self.signing_out)
                            .disabled(self.signing_out)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm_sign_out_everywhere(window, cx)
                            })),
                    ),
            )
            .into_any_element()
    }

    /// The problem shown in the panel, if any.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn removing(&self) -> Option<Id> {
        self.removing.as_ref().map(|device| device.device)
    }

    fn render_removing(&self, device: &DeviceSummary, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .w_full()
            .gap_2()
            .p_3()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .child(
                Label::new(format!("Remove {}?", device_label(device)))
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                Label::new(if device.full {
                    "It loses access to your account. Your account's keys and the keys of every workspace are replaced, so it can't read what's written afterwards. Enter your recovery key to confirm."
                } else {
                    "It loses access to your account."
                })
                .text_sm()
                .text_color(muted),
            )
            .when(device.full, |this| {
                this.child(Input::new(&self.recovery).id("revoke-recovery-key").aria_label("Recovery key"))
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel-remove-device")
                            .ghost()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.removing = None;
                                this.error = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("confirm-remove-device")
                            .danger()
                            .label("Remove Device")
                            .on_click(cx.listener(|this, _, _, cx| this.remove(cx))),
                    ),
            )
            .into_any_element()
    }

    /// What the device being added may do: everything, or only some
    /// workspaces, as for an automation client.
    fn render_access(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let workspaces = self.backend.engine().workspaces().unwrap_or_default();
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("access-full")
                            .small()
                            .label("Full Access")
                            .selected(!self.limited)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.limited = false;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("access-limited")
                            .small()
                            .label("Limited Access")
                            .selected(self.limited)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.limited = true;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                Label::new(if self.limited {
                    "Approve only if the codes match. The device, such as a command-line tool, reads only the workspaces you choose and can't manage your account or members."
                } else {
                    "Approve only if the codes match. The device gets full access to your account."
                })
                .text_sm()
                .text_color(muted),
            )
            .when(self.limited, |this| {
                this.children(workspaces.into_iter().enumerate().map(|(index, workspace)| {
                    let id = workspace.workspace;
                    let name = workspace
                        .name
                        .filter(|name| !name.is_empty())
                        .unwrap_or_else(|| "Unnamed workspace".into());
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
                }))
                .child(
                    Checkbox::new("limited-edit")
                        .label("Can change documents")
                        .checked(self.limited_edit)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.limited_edit = *checked;
                            cx.notify();
                        })),
                )
            })
            .into_any_element()
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        let _ = self.backend.engine().cancel_adding_device();
        self.refresh(cx);
    }

    fn render_adding(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let cancel = Button::new("cancel-adding")
            .ghost()
            .label("Cancel")
            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)));
        match &self.adding {
            AddingDevice::Idle => h_flex()
                .child(
                    Button::new("add-device")
                        .label("Add a Device")
                        .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                )
                .into_any_element(),
            AddingDevice::Waiting => v_flex()
                .w_full()
                .gap_2()
                .child(Label::new(
                    "On the new device, sign in to this server with the same account. This device is waiting for it.",
                )
                .text_color(muted))
                .child(h_flex().justify_end().child(cancel))
                .into_any_element(),
            AddingDevice::Confirm { code, .. } => v_flex()
                .w_full()
                .gap_3()
                .child(Label::new("Check that the new device shows this code."))
                .child(
                    div()
                        .id("adding-code")
                        .role(Role::Status)
                        .aria_label(SharedString::from(code.clone()))
                        .test_support()
                        .p_3()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().border)
                        .text_2xl()
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(code.clone()),
                )
                .child(self.render_access(cx))
                .child(
                    h_flex().justify_end().gap_2().child(cancel).child(
                        Button::new("approve-device")
                            .primary()
                            .label("Codes Match")
                            .on_click(cx.listener(|this, _, _, cx| this.approve(cx))),
                    ),
                )
                .into_any_element(),
        }
    }
}

/// A short, stable label for a device without a name.
fn device_label(device: &DeviceSummary) -> String {
    if device.this_device {
        return "This device".to_owned();
    }
    let short: String = device.device.0[..3]
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect();
    format!("Device {short}")
}

impl Render for AccountPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .id("account-panel")
            .test_support()
            .w_full()
            .min_w_0()
            .gap_4()
            .child(Label::new("Devices").font_weight(FontWeight::SEMIBOLD))
            .child(
                v_flex()
                    .gap_1()
                    .children(self.devices.iter().enumerate().map(|(index, device)| {
                        let detail = match (device.revoked, device.full) {
                            (true, _) => "Removed",
                            (false, true) => "Full access",
                            (false, false) => "Limited access",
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
                                        .xsmall()
                                        .label("Remove")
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
                    .filter(|_| self.backend.api().is_some()),
                |this, name| this.child(self.render_removed(&name, cx)),
            )
            .child(self.render_adding(cx))
            .when_some(self.error.clone(), |this, error| {
                this.child(Label::new(error).text_color(cx.theme().danger))
            })
    }
}
