//! The account panel: this account's devices, the workspaces of a device
//! with limited access, and removing a device (key hierarchy, sections 2.5
//! and 2.6). A new device asks to join the account itself; every full device
//! shows its request (see `shared::enrollment`).

mod auth_methods;
mod deletion;
mod sessions;

use crate::shared::theme_parts::{
    SafeTone, Themed as _, alert_part, panel_chain, protected_surface, safe_text,
};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::backend::settle;
use crate::shared::manage::{
    AccountDeletionPreview, AccountUsage, AuthMethods, DeviceItem, Manage, MemberItem,
    ReceivedInvitationItem, SessionItem, WRONG_RECOVERY_KEY,
};
use crate::shared::model::{ItemId, WorkspaceItem};

pub enum AccountEvent {
    /// Every device was signed out; this one must sign in again.
    SignedOutEverywhere,
    /// The user confirmed resetting their cryptographic identity from an
    /// enrolled full device, with a display name for the new identity.
    ResetAccount(String),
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
    password_use_reset_code: bool,
    password_reset_code_sent: bool,
    saving_password: bool,
    current_password: Entity<InputState>,
    password_reset_code: Entity<InputState>,
    new_password: Entity<InputState>,
    confirm_password: Entity<InputState>,
    password_status: Option<(SharedString, bool)>,
    /// Passkey rename inline state.
    renaming_passkey: Option<String>,
    passkey_label_input: Entity<InputState>,
    /// Email change inline form state.
    editing_email: bool,
    email_change_code_sent: bool,
    email_change_busy: bool,
    new_email_input: Entity<InputState>,
    email_change_code_input: Entity<InputState>,
    email_change_password_input: Entity<InputState>,
    email_change_status: Option<(SharedString, bool)>,
    /// Provider unlink status.
    provider_status: Option<(SharedString, bool)>,
    /// Account storage usage and limits.
    usage: Option<AccountUsage>,
    /// Active browser sessions and authorized OAuth grants.
    sessions: Vec<SessionItem>,
    session_status: Option<(SharedString, bool)>,
    /// Workspace invitations received by this user's email.
    received_invitations: Vec<ReceivedInvitationItem>,
    /// How many objects from the server this device could not read.
    skipped: u64,
    /// Cryptographic identity reset inline form state (full devices only).
    resetting_identity: bool,
    reset_name_input: Entity<InputState>,
    reset_confirm_input: Entity<InputState>,
    /// Account deletion wizard state.
    deleting_account: bool,
    deletion_loading: bool,
    deletion_preview: Option<AccountDeletionPreview>,
    /// For each blocking shared workspace: other members + default demote role.
    blocking_members: BTreeMap<ItemId, (Vec<MemberItem>, Option<ItemId>)>,
    deletion_use_code: bool,
    deletion_code_sent: bool,
    deletion_password: Entity<InputState>,
    deletion_code: Entity<InputState>,
    deletion_confirm: Entity<InputState>,
    deletion_status: Option<(SharedString, bool)>,
    deletion_busy: bool,
    _subscriptions: Vec<Subscription>,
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
        let password_reset_code = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("account_delete.code_placeholder"))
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
        let passkey_label_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("passkey.label_placeholder")));
        let new_email_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("email_change.new_email_placeholder"))
        });
        let email_change_code_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("account_delete.code_placeholder"))
        });
        let email_change_password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr("account.current_password"))
        });
        let deletion_password = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr("account.current_password"))
        });
        let deletion_code = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("account_delete.code_placeholder"))
        });
        let deletion_confirm = cx.new(|cx| InputState::new(window, cx));
        let reset_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("account.your_name")));
        let reset_confirm_input = cx.new(|cx| InputState::new(window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&reset_name_input, window, |_, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe_in(&reset_confirm_input, window, |_, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe_in(&deletion_password, window, |_, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe_in(&deletion_code, window, |_, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe_in(&deletion_confirm, window, |_, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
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
            password_use_reset_code: false,
            password_reset_code_sent: false,
            saving_password: false,
            current_password,
            password_reset_code,
            new_password,
            confirm_password,
            password_status: None,
            renaming_passkey: None,
            passkey_label_input,
            editing_email: false,
            email_change_code_sent: false,
            email_change_busy: false,
            new_email_input,
            email_change_code_input,
            email_change_password_input,
            email_change_status: None,
            provider_status: None,
            usage: None,
            sessions: Vec::new(),
            session_status: None,
            received_invitations: Vec::new(),
            skipped: 0,
            resetting_identity: false,
            reset_name_input,
            reset_confirm_input,
            deleting_account: false,
            deletion_loading: false,
            deletion_preview: None,
            blocking_members: BTreeMap::new(),
            deletion_use_code: false,
            deletion_code_sent: false,
            deletion_password,
            deletion_code,
            deletion_confirm,
            deletion_status: None,
            deletion_busy: false,
            _subscriptions: subscriptions,
        };
        panel.refresh(cx);
        panel
    }

    #[cfg(test)]
    pub fn devices(&self) -> &[DeviceItem] {
        &self.devices
    }

    #[cfg(test)]
    pub fn removing(&self) -> Option<ItemId> {
        self.removing.as_ref().map(|device| device.device)
    }

    /// The device with limited access whose workspaces are being changed.
    #[cfg(test)]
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
        let reply = self.backend.account_usage();
        settle(self, cx, reply, |this, result, cx| {
            if let Ok(usage) = result {
                this.usage = usage;
            }
            cx.notify();
        });
        let reply = self.backend.sessions();
        settle(self, cx, reply, |this, result, cx| {
            if let Ok(sessions) = result {
                this.sessions = sessions;
            }
            cx.notify();
        });
        let reply = self.backend.received_invitations();
        settle(self, cx, reply, |this, result, cx| {
            if let Ok(invitations) = result {
                this.received_invitations = invitations;
            }
            cx.notify();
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

use crate::shared::workbench::workspace_name;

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

impl<B: Manage> AccountPanel<B> {
    fn is_this_full_device(&self) -> bool {
        self.devices
            .iter()
            .any(|device| device.this_device && device.full && !device.revoked)
    }

    fn reset_identity_ready(&self, cx: &App) -> bool {
        let name = self.reset_name_input.read(cx).value();
        if name.trim().is_empty() {
            return false;
        }
        let typed = self.reset_confirm_input.read(cx).value();
        let typed = typed.trim();
        let word = tr("account.reset_identity_word");
        typed.eq_ignore_ascii_case("reset") || typed.eq_ignore_ascii_case(word.as_ref())
    }

    fn start_reset_identity(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current_name = self.name.read(cx).value().trim().to_owned();
        self.resetting_identity = true;
        self.reset_name_input
            .update(cx, |input, cx| input.set_value(current_name, window, cx));
        self.reset_confirm_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn submit_reset_identity(&mut self, cx: &mut Context<Self>) {
        if !self.reset_identity_ready(cx) || !self.backend.connected() {
            return;
        }
        let name = self.reset_name_input.read(cx).value().trim().to_owned();
        self.resetting_identity = false;
        cx.emit(AccountEvent::ResetAccount(name));
    }

    fn render_recovery_key_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let can_reset = self.is_this_full_device();
        let ready = self.reset_identity_ready(cx);
        let word = tr("account.reset_identity_word");
        let confirm_prompt = tr_with("account.reset_identity_type_word", &[("word", &word)]);

        v_flex()
            .id("recovery-key-section")
            .w_full()
            .p_4()
            .gap_3()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .child(crate::shared::workbench::section_heading(
                "heading-recovery-key-guidance",
                tr("account.recovery_key_section"),
            ))
            .child(
                Label::new(tr("account.recovery_key_lost_hint"))
                    .text_sm()
                    .text_color(muted),
            )
            .when(can_reset && !self.resetting_identity, |this| {
                this.child(
                    h_flex().justify_end().child(
                        Button::new("start-reset-identity")
                            .outline()
                            .label(tr("account.reset_identity_button"))
                            .disabled(!self.backend.connected())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.start_reset_identity(window, cx)
                            })),
                    ),
                )
            })
            .when(can_reset && self.resetting_identity, |this| {
                this.child(
                    protected_surface(true, cx)
                        .id("reset-identity-form")
                        .w_full()
                        .p_3()
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(theme.danger.opacity(0.45))
                        .child(
                            v_flex()
                                .gap_2()
                                .child(
                                    safe_text(
                                        tr("account.reset_identity_warning"),
                                        SafeTone::Danger,
                                        cx,
                                    )
                                    .text_sm(),
                                )
                                .child(
                                    v_flex()
                                        .gap_1()
                                        .child(
                                            Label::new(tr("account.reset_identity_name_label"))
                                                .text_xs()
                                                .text_color(muted),
                                        )
                                        .child(
                                            Input::new(&self.reset_name_input)
                                                .id("reset-identity-name")
                                                .aria_label(tr(
                                                    "account.reset_identity_name_label",
                                                )),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .gap_1()
                                        .child(Label::new(confirm_prompt.clone()).text_xs())
                                        .child(
                                            Input::new(&self.reset_confirm_input)
                                                .id("reset-identity-confirm")
                                                .aria_label(confirm_prompt),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .justify_end()
                                        .gap_2()
                                        .child(
                                            Button::new("cancel-reset-identity")
                                                .outline()
                                                .label(tr("common.cancel"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.resetting_identity = false;
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new("confirm-reset-identity")
                                                .danger()
                                                .label(tr("account.reset_identity_confirm"))
                                                .disabled(!ready || !self.backend.connected())
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.submit_reset_identity(cx)
                                                })),
                                        ),
                                ),
                        ),
                )
            })
            .into_any_element()
    }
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
            .when_some(self.usage.clone(), |this, usage| {
                this.child(self.render_usage(&usage, cx))
            })
            .when(!self.sessions.is_empty(), |this| {
                this.child(self.render_sessions(cx))
            })
            .when(!self.received_invitations.is_empty(), |this| {
                this.child(self.render_received_invitations(cx))
            })
            .when(
                self.auth_methods.is_none() && self.backend.can_add_passkey(),
                |this| this.child(self.render_passkeys(cx)),
            )
            .when(self.backend.can_sign_out_everywhere(), |this| {
                this.child(self.render_recovery_key_section(cx))
            })
            .when(self.backend.can_sign_out_everywhere(), |this| {
                this.child(self.render_delete_account(cx))
            })
            .when_some(self.error.clone(), |this, error| {
                this.child(Label::new(error).text_color(cx.theme().danger))
            })
    }
}
