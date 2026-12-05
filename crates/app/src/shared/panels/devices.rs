//! The devices of the account, and adding another device from this one after
//! both show the same code (key hierarchy, section 2.5).

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::backend::settle;
use crate::shared::manage::{AddingDevice, DeviceItem, Manage};

/// How often the progress of adding a device is read while it waits.
const POLL: Duration = Duration::from_secs(2);

pub struct DevicesPanel<B: Manage> {
    backend: Rc<B>,
    devices: Vec<DeviceItem>,
    adding: AddingDevice,
    message: Option<(SharedString, bool)>,
    _poll: Option<Task<()>>,
}

impl<B: Manage> DevicesPanel<B> {
    pub fn new(backend: Rc<B>, cx: &mut Context<Self>) -> Self {
        let mut panel = Self {
            backend,
            devices: Vec::new(),
            adding: AddingDevice::Idle,
            message: None,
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

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.devices();
        settle(self, cx, reply, |this, result, cx| {
            match result {
                Ok(devices) => this.devices = devices,
                Err(error) => this.message = Some((error.into(), true)),
            }
            cx.notify();
        });
        let reply = self.backend.adding_device_progress();
        settle(self, cx, reply, |this, result, cx| {
            if let Ok(progress) = result {
                this.set_adding(progress, cx);
            }
        });
    }

    fn set_adding(&mut self, progress: AddingDevice, cx: &mut Context<Self>) {
        self.adding = progress;
        // While another device is being added, its request and the reveal
        // arrive through the session; the progress is read again until the
        // user confirms the code.
        self._poll = (self.adding != AddingDevice::Idle).then(|| {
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
        settle(self, cx, reply, |this, result, cx| match result {
            Ok(()) => this.set_adding(AddingDevice::Waiting, cx),
            Err(error) => {
                this.message = Some((error.into(), true));
                cx.notify();
            }
        });
    }

    fn approve(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.approve_device();
        settle(self, cx, reply, |this, result, cx| {
            if let Err(error) = result {
                this.message = Some((error.into(), true));
            }
            this.set_adding(AddingDevice::Idle, cx);
            this.refresh(cx);
        });
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.cancel_adding_device();
        settle(self, cx, reply, |this, _, cx| {
            this.set_adding(AddingDevice::Idle, cx)
        });
    }

    fn device_name(device: &DeviceItem) -> SharedString {
        if device.this_device {
            return tr("account.this_device");
        }
        let short: String = device.device.0[..3]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        tr_with("account.device_named", &[("short", &short)])
    }
}

impl<B: Manage> Render for DevicesPanel<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let adding: AnyElement = match &self.adding {
            AddingDevice::Idle => h_flex()
                .justify_end()
                .child(
                    Button::new("add-device")
                        .primary()
                        .label(tr("account.add_device"))
                        .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                )
                .into_any_element(),
            AddingDevice::Waiting => v_flex()
                .gap_2()
                .child(Label::new(tr("account.adding_hint")).text_color(muted))
                .child(
                    h_flex().justify_end().child(
                        Button::new("cancel-adding")
                            .ghost()
                            .label(tr("common.cancel"))
                            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    ),
                )
                .into_any_element(),
            AddingDevice::Confirm { code } => v_flex()
                .gap_2()
                .child(Label::new(tr("account.check_code")))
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
                .child(
                    Label::new(tr("account.full_hint"))
                        .text_sm()
                        .text_color(muted),
                )
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("cancel-adding")
                                .ghost()
                                .label(tr("common.cancel"))
                                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                        )
                        .child(
                            Button::new("approve-device")
                                .primary()
                                .label(tr("account.codes_match"))
                                .on_click(cx.listener(|this, _, _, cx| this.approve(cx))),
                        ),
                )
                .into_any_element(),
        };
        v_flex()
            .id("devices-panel")
            .test_support()
            .w_full()
            .gap_4()
            .child(
                v_flex()
                    .gap_1()
                    .child(Label::new(tr("account.devices")).font_weight(FontWeight::SEMIBOLD))
                    .children(self.devices.iter().enumerate().map(|(index, device)| {
                        let status = if device.revoked {
                            tr("account.removed")
                        } else if device.full {
                            tr("account.full_access")
                        } else {
                            tr("account.limited_access")
                        };
                        h_flex()
                            .id(("device", index))
                            .gap_2()
                            .child(div().flex_1().child(Self::device_name(device)))
                            .child(Label::new(status).text_sm().text_color(muted))
                    })),
            )
            .child(adding)
            .when_some(self.message.clone(), |this, (message, error)| {
                this.child(
                    div()
                        .id("devices-message")
                        .role(Role::Status)
                        .aria_label(message.clone())
                        .test_support()
                        .text_color(if error { cx.theme().danger } else { muted })
                        .child(message),
                )
            })
    }
}
