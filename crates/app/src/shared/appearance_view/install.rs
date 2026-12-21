use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;

use super::{AppearancePanel, Status};
use crate::i18n::{tr, tr_with};
use crate::shared::appearance::{Appearance, InstallError, Installed};
use crate::shared::theme_parts::{SafeTone, protected_alert, safe_text};
use crate::shared::theme_store::{InstalledTheme, Source, theme_address};

impl AppearancePanel {
    fn report(&mut self, result: Result<Installed, InstallError>, cx: &mut Context<Self>) {
        self.status = match result {
            Ok(Installed::New(name)) => {
                Status::Done(tr_with("theme.installed", &[("name", &name)]))
            }
            Ok(Installed::Changed(name)) => {
                Status::Done(tr_with("theme.changed", &[("name", &name)]))
            }
            Ok(Installed::Unchanged(name)) => {
                Status::Done(tr_with("theme.unchanged", &[("name", &name)]))
            }
            Err(InstallError::Package(error)) => {
                let (key, value) = error.message_key();
                Status::Failed(tr_with(key, &[("path", value)]))
            }
            Err(InstallError::Replaces(name)) => {
                Status::Failed(tr_with("theme.replaces", &[("name", &name)]))
            }
            Err(InstallError::Failed(error)) => {
                Status::Failed(tr_with("theme.install_failed", &[("error", &error)]))
            }
        };
        cx.notify();
    }

    /// Installs a package, asking first when it would replace an installed
    /// theme from another source.
    fn install(
        &mut self,
        bytes: Vec<u8>,
        source: Source,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.status = Status::Working;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = Appearance::install(bytes.clone(), source.clone(), false, cx).await;
            match result {
                Err(InstallError::Replaces(name)) => {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.confirm_replace(name, bytes, source, window, cx)
                    });
                }
                result => {
                    let _ = this.update(cx, |this, cx| this.report(result, cx));
                }
            }
        })
        .detach();
    }

    fn confirm_replace(
        &mut self,
        name: String,
        bytes: Vec<u8>,
        source: Source,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.status = Status::None;
        cx.notify();
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            protected_alert(true, move |alert, _, cx| {
                let this = this.clone();
                let bytes = bytes.clone();
                let source = source.clone();
                alert
                    .title(tr_with("theme.replace_title", &[("name", &name)]))
                    .description(safe_text(tr("theme.replace_text"), SafeTone::Muted, cx))
                    .confirm()
                    .ok_text(tr("theme.replace_ok"))
                    .cancel_text(tr("common.cancel"))
                    .on_ok(move |_, window, cx| {
                        let bytes = bytes.clone();
                        let source = source.clone();
                        this.update(cx, |this, cx| {
                            this.status = Status::Working;
                            cx.notify();
                            cx.spawn_in(window, async move |this, cx| {
                                let result = Appearance::install(bytes, source, true, cx).await;
                                let _ = this.update(cx, |this, cx| this.report(result, cx));
                            })
                            .detach();
                        })
                        .ok();
                        true
                    })
            }),
        );
    }

    pub(super) fn install_from_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pick = Appearance::host(cx).pick_package(cx);
        cx.spawn_in(window, async move |this, cx| match pick.await {
            Ok(Some(bytes)) => {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.install(bytes, Source::File, window, cx)
                });
            }
            Ok(None) => {}
            Err(error) => {
                let _ = this.update(cx, |this, cx| {
                    this.report(Err(InstallError::Failed(error)), cx)
                });
            }
        })
        .detach();
    }

    /// The address field, made the first time it is needed, which installs
    /// from the address typed on Enter.
    pub(super) fn address_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(input) = &self.address {
            return input.clone();
        }
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("theme.address_placeholder")));
        let subscription = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.install_from_address(window, cx);
            }
        });
        self._subscriptions.push(subscription);
        self.address = Some(input.clone());
        input
    }

    pub(super) fn show_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.address_open = true;
        self.address_error = None;
        // After the menu that asked for it gives focus back to its button.
        let input = self.address_input(window, cx);
        window.defer(cx, move |window, cx| {
            input.update(cx, |input, cx| input.focus(window, cx));
        });
        cx.notify();
    }

    pub(super) fn close_address(&mut self, cx: &mut Context<Self>) {
        self.address_open = false;
        self.address_error = None;
        cx.notify();
    }

    pub(super) fn install_from_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.address.clone().filter(|_| self.address_open) else {
            return;
        };
        let text = input.read(cx).value().to_string();
        let Some(address) = theme_address(&text) else {
            self.address_error = Some(tr("theme.address_invalid"));
            cx.notify();
            return;
        };
        // The field closes as the download starts, and is empty when it
        // opens again; what follows is told beside the theme.
        self.address_open = false;
        self.address_error = None;
        input.update(cx, |input, cx| input.set_value("", window, cx));
        self.status = Status::Working;
        cx.notify();
        let download = Appearance::host(cx).download(&address, cx);
        cx.spawn_in(window, async move |this, cx| match download.await {
            Ok(bytes) => {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.install(bytes, Source::Address(address), window, cx)
                });
            }
            Err(error) => {
                let _ = this.update(cx, |this, cx| {
                    this.report(Err(InstallError::Failed(error)), cx)
                });
            }
        })
        .detach();
    }

    pub(super) fn check_for_update(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.status = Status::Working;
        self.update = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = Appearance::check_update(id.clone(), cx).await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(Some(update)) => {
                    this.status = Status::None;
                    this.update = Some((id, update));
                    cx.notify();
                }
                Ok(None) => {
                    this.status = Status::Done(tr("theme.up_to_date"));
                    cx.notify();
                }
                Err(error) => this.report(Err(error), cx),
            });
        })
        .detach();
    }

    pub(super) fn apply_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, update)) = self.update.take() else {
            return;
        };
        self.install(update.bytes, update.source, window, cx);
    }

    pub(super) fn confirm_uninstall(
        &mut self,
        theme: InstalledTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            protected_alert(true, move |alert, _, cx| {
                let this = this.clone();
                let id = theme.id.clone();
                alert
                    .title(tr_with("theme.uninstall_title", &[("name", &theme.name)]))
                    .description(safe_text(tr("theme.uninstall_text"), SafeTone::Muted, cx))
                    .confirm()
                    .ok_text(tr("theme.uninstall_ok"))
                    .cancel_text(tr("common.cancel"))
                    .on_ok(move |_, _, cx| {
                        Appearance::uninstall(&id, cx);
                        this.update(cx, |this, cx| {
                            this.status = Status::None;
                            cx.notify();
                        })
                        .ok();
                        true
                    })
            }),
        );
    }
}
