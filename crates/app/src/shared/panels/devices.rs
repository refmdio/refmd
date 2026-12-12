//! The account panel: this account's devices, the workspaces of a device
//! with limited access, and removing a device (key hierarchy, sections 2.5
//! and 2.6). A new device asks to join the account itself; every full device
//! shows its request (see `shared::enrollment`).

use crate::shared::theme_parts::{
    SafeTone, Themed as _, alert_part, panel_chain, protected_surface, safe_text,
};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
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

    fn save_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving_password {
            return;
        }
        let has_password = self
            .auth_methods
            .as_ref()
            .is_some_and(|info| info.has_password);
        let (current, reset_code) = if has_password && self.password_use_reset_code {
            (
                None,
                Some(self.password_reset_code.read(cx).value().trim().to_owned()),
            )
        } else if has_password {
            (
                Some(self.current_password.read(cx).value().to_string()),
                None,
            )
        } else {
            (None, None)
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
        if has_password
            && !self.password_use_reset_code
            && current.as_deref().unwrap_or_default().is_empty()
        {
            self.password_status = Some((tr("account.current_password_invalid"), true));
            cx.notify();
            return;
        }
        if has_password
            && self.password_use_reset_code
            && reset_code.as_deref().unwrap_or_default().is_empty()
        {
            self.password_status = Some((tr("account.invalid_code"), true));
            cx.notify();
            return;
        }

        self.saving_password = true;
        self.password_status = None;
        cx.notify();
        let reply = self
            .backend
            .set_password(current, reset_code, password, confirm);
        let current_input = self.current_password.clone();
        let code_input = self.password_reset_code.clone();
        let new_input = self.new_password.clone();
        let confirm_input = self.confirm_password.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = reply.await;
            this.update_in(cx, |this, window, cx| {
                this.saving_password = false;
                match result {
                    Ok(()) => {
                        this.editing_password = false;
                        this.password_use_reset_code = false;
                        this.password_reset_code_sent = false;
                        this.password_status = Some((tr("account.password_saved"), false));
                        current_input.update(cx, |i, cx| i.set_value("", window, cx));
                        code_input.update(cx, |i, cx| i.set_value("", window, cx));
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
                            "invalid_code" => tr("account.invalid_code"),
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

    fn send_password_reset_code(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.request_password_reset_code();
        settle(self, cx, reply, |this, result, cx| {
            match result {
                Ok(()) => {
                    this.password_reset_code_sent = true;
                    this.password_status = Some((tr("account.reset_code_sent"), false));
                }
                Err(code) => this.password_status = Some((code.into(), true)),
            }
            cx.notify();
        });
    }

    fn confirm_remove_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                alert
                    .title(tr("account.remove_password_title"))
                    .description(tr("account.remove_password_hint"))
                    .confirm()
                    .ok_text(tr("account.remove_password"))
                    .ok_variant(ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            let reply = this.backend.remove_password();
                            settle(this, cx, reply, |this, result, cx| {
                                match result {
                                    Ok(()) => {
                                        this.editing_password = false;
                                        this.password_status =
                                            Some((tr("account.password_removed"), false));
                                        this.refresh(cx);
                                    }
                                    Err(code) if code == "last_method" => {
                                        this.password_status =
                                            Some((tr("account.last_method_error"), true));
                                    }
                                    Err(code) => {
                                        this.password_status = Some((code.into(), true));
                                    }
                                }
                                cx.notify();
                            });
                        })
                        .ok();
                        true
                    })
            }),
        );
    }

    fn start_rename_passkey(
        &mut self,
        id: String,
        current: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.renaming_passkey = Some(id);
        self.passkey_label_input.update(cx, |input, cx| {
            input.set_value(current, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn save_passkey_label(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.renaming_passkey.clone() else {
            return;
        };
        let label = self.passkey_label_input.read(cx).value().trim().to_owned();
        let reply = self.backend.rename_passkey(id, label);
        settle(self, cx, reply, |this, result, cx| {
            this.renaming_passkey = None;
            match result {
                Ok(()) => {
                    this.passkey = Some((tr("passkey.renamed"), false));
                    this.refresh(cx);
                }
                Err(error) => this.passkey = Some((error.into(), true)),
            }
            cx.notify();
        });
    }

    fn confirm_delete_passkey(
        &mut self,
        id: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                let id = id.clone();
                alert
                    .title(tr_with("passkey.delete_title", &[("name", &name)]))
                    .description(tr("passkey.delete_hint"))
                    .confirm()
                    .ok_text(tr("common.remove"))
                    .ok_variant(ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        let id = id.clone();
                        this.update(cx, |this, cx| {
                            let reply = this.backend.delete_passkey(id);
                            settle(this, cx, reply, |this, result, cx| {
                                match result {
                                    Ok(()) => {
                                        this.passkey = Some((tr("passkey.deleted"), false));
                                        this.refresh(cx);
                                    }
                                    Err(code) if code == "last_method" => {
                                        this.passkey =
                                            Some((tr("account.last_method_error"), true));
                                    }
                                    Err(error) => this.passkey = Some((error.into(), true)),
                                }
                                cx.notify();
                            });
                        })
                        .ok();
                        true
                    })
            }),
        );
    }

    fn confirm_unlink_provider(
        &mut self,
        provider: String,
        display_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                let provider = provider.clone();
                alert
                    .title(tr_with(
                        "account.unlink_provider_title",
                        &[("name", &display_name)],
                    ))
                    .description(tr("account.unlink_provider_hint"))
                    .confirm()
                    .ok_text(tr("account.unlink"))
                    .ok_variant(ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        let provider = provider.clone();
                        this.update(cx, |this, cx| {
                            let reply = this.backend.unlink_provider(provider);
                            settle(this, cx, reply, |this, result, cx| {
                                match result {
                                    Ok(()) => {
                                        this.provider_status =
                                            Some((tr("account.provider_unlinked"), false));
                                        this.refresh(cx);
                                    }
                                    Err(code) if code == "last_method" => {
                                        this.provider_status =
                                            Some((tr("account.last_method_error"), true));
                                    }
                                    Err(error) => this.provider_status = Some((error.into(), true)),
                                }
                                cx.notify();
                            });
                        })
                        .ok();
                        true
                    })
            }),
        );
    }

    fn request_email_change_code(&mut self, cx: &mut Context<Self>) {
        if self.email_change_busy {
            return;
        }
        let email = self.new_email_input.read(cx).value().trim().to_owned();
        if email.is_empty() {
            self.email_change_status = Some((tr("email_change.invalid_email"), true));
            cx.notify();
            return;
        }
        self.email_change_busy = true;
        self.email_change_status = None;
        cx.notify();
        let reply = self.backend.request_email_change(email);
        settle(self, cx, reply, |this, result, cx| {
            this.email_change_busy = false;
            match result {
                Ok(()) => {
                    this.email_change_code_sent = true;
                    this.email_change_status = Some((tr("email_change.code_sent"), false));
                }
                Err(code) => {
                    let msg = match code.as_str() {
                        "invalid_email" => tr("email_change.invalid_email"),
                        "same_email" => tr("email_change.same_email"),
                        "email_taken" => tr("email_change.email_taken"),
                        _ => SharedString::from(code),
                    };
                    this.email_change_status = Some((msg, true));
                }
            }
            cx.notify();
        });
    }

    fn submit_email_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.email_change_busy {
            return;
        }
        let has_password = self
            .auth_methods
            .as_ref()
            .is_some_and(|info| info.has_password);
        let email = self.new_email_input.read(cx).value().trim().to_owned();
        let code = self
            .email_change_code_input
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let current_password = if has_password {
            Some(
                self.email_change_password_input
                    .read(cx)
                    .value()
                    .to_string(),
            )
        } else {
            None
        };
        if email.is_empty() || code.is_empty() {
            self.email_change_status = Some((tr("account.invalid_code"), true));
            cx.notify();
            return;
        }
        self.email_change_busy = true;
        self.email_change_status = None;
        cx.notify();
        let reply = self
            .backend
            .confirm_email_change(email, code, current_password);
        let email_in = self.new_email_input.clone();
        let code_in = self.email_change_code_input.clone();
        let pw_in = self.email_change_password_input.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = reply.await;
            this.update_in(cx, |this, window, cx| {
                this.email_change_busy = false;
                match result {
                    Ok(()) => {
                        this.editing_email = false;
                        this.email_change_code_sent = false;
                        this.email_change_status = Some((tr("email_change.saved"), false));
                        email_in.update(cx, |i, cx| i.set_value("", window, cx));
                        code_in.update(cx, |i, cx| i.set_value("", window, cx));
                        pw_in.update(cx, |i, cx| i.set_value("", window, cx));
                        this.refresh(cx);
                    }
                    Err(code) => {
                        let msg = match code.as_str() {
                            "invalid_email" => tr("email_change.invalid_email"),
                            "same_email" => tr("email_change.same_email"),
                            "email_taken" => tr("email_change.email_taken"),
                            "invalid_code" => tr("account.invalid_code"),
                            "current_password_invalid" => tr("account.current_password_invalid"),
                            _ => SharedString::from(code),
                        };
                        this.email_change_status = Some((msg, true));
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
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        Label::new(tr_with(
                            "account.sign_in_methods_hint",
                            &[("email", &info.email)],
                        ))
                        .text_sm()
                        .text_color(muted),
                    )
                    .when(!self.editing_email, |this| {
                        this.child(
                            Button::new("toggle-email-change")
                                .outline()
                                .small()
                                .label(tr("email_change.button"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.editing_email = true;
                                    this.email_change_status = None;
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .when(self.editing_email, |this| {
                this.child(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .p_3()
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(theme.border)
                        .child(
                            Label::new(tr("email_change.hint"))
                                .text_xs()
                                .text_color(muted),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    div().flex_1().min_w_0().child(
                                        Input::new(&self.new_email_input)
                                            .id("new-email")
                                            .aria_label(tr("email_change.new_email_placeholder")),
                                    ),
                                )
                                .child(
                                    Button::new("send-email-change-code")
                                        .outline()
                                        .label(if self.email_change_code_sent {
                                            tr("account_delete.resend_code")
                                        } else {
                                            tr("account_delete.send_code")
                                        })
                                        .disabled(self.email_change_busy)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.request_email_change_code(cx)
                                        })),
                                ),
                        )
                        .when(self.email_change_code_sent, |this| {
                            this.child(
                                Input::new(&self.email_change_code_input)
                                    .id("email-change-code")
                                    .aria_label(tr("account_delete.code_placeholder")),
                            )
                            .when(info.has_password, |this| {
                                this.child(
                                    Input::new(&self.email_change_password_input)
                                        .id("email-change-password")
                                        .aria_label(tr("account.current_password")),
                                )
                            })
                        })
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("cancel-email-change")
                                        .ghost()
                                        .label(tr("common.cancel"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.editing_email = false;
                                            this.email_change_code_sent = false;
                                            this.email_change_status = None;
                                            cx.notify();
                                        })),
                                )
                                .when(self.email_change_code_sent, |this| {
                                    this.child(
                                        Button::new("confirm-email-change")
                                            .primary()
                                            .label(tr("email_change.confirm"))
                                            .loading(self.email_change_busy)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.submit_email_change(window, cx)
                                            })),
                                    )
                                }),
                        ),
                )
            })
            .when_some(self.email_change_status.clone(), |this, (msg, failed)| {
                this.child(
                    div()
                        .id("email-change-status")
                        .role(Role::Status)
                        .test_support()
                        .text_sm()
                        .text_color(if failed { theme.danger } else { muted })
                        .child(msg),
                )
            })
            .child(h_flex().flex_wrap().gap_2().children(badges));

        let external_providers: Vec<(&str, String)> = ["oidc", "github"]
            .into_iter()
            .filter(|provider| info.methods.iter().any(|m| m == provider))
            .map(|provider| {
                let label = match provider {
                    "github" => tr("account.method_github").to_string(),
                    "oidc" => info
                        .oidc_provider
                        .clone()
                        .unwrap_or_else(|| tr("account.method_oidc").to_string()),
                    other => other.to_owned(),
                };
                (provider, label)
            })
            .collect();

        if !info.linked_providers.is_empty() || !external_providers.is_empty() {
            let mut rows: Vec<AnyElement> = Vec::new();
            for (idx, provider) in info.linked_providers.iter().enumerate() {
                let provider_id = provider.clone();
                let label = match provider.as_str() {
                    "github" => tr("account.method_github").to_string(),
                    "oidc" => info
                        .oidc_provider
                        .clone()
                        .unwrap_or_else(|| tr("account.method_oidc").to_string()),
                    other => other.to_owned(),
                };
                let display = label.clone();
                rows.push(
                    h_flex()
                        .id(("linked-provider", idx))
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            Label::new(tr_with("account.provider_linked", &[("name", &label)]))
                                .text_sm(),
                        )
                        .child(
                            Button::new(("unlink-provider", idx))
                                .ghost()
                                .small()
                                .label(tr("account.unlink"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.confirm_unlink_provider(
                                        provider_id.clone(),
                                        display.clone(),
                                        window,
                                        cx,
                                    )
                                })),
                        )
                        .into_any_element(),
                );
            }
            for (idx, (provider, label)) in external_providers.iter().enumerate() {
                if info.linked_providers.iter().any(|p| p == provider) {
                    continue;
                }
                if let Some(url) = self.backend.link_provider_url(provider) {
                    rows.push(
                        h_flex()
                            .id(("linkable-provider", idx))
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .child(
                                Label::new(tr_with(
                                    "account.provider_not_linked",
                                    &[("name", label)],
                                ))
                                .text_sm()
                                .text_color(muted),
                            )
                            .child(
                                Button::new(("link-provider", idx))
                                    .outline()
                                    .small()
                                    .label(tr_with("account.link_provider", &[("name", label)]))
                                    .disabled(!self.backend.connected())
                                    .on_click(move |_, _, cx| cx.open_url(&url)),
                            )
                            .into_any_element(),
                    );
                }
            }
            if !rows.is_empty() || self.provider_status.is_some() {
                card = card.child(v_flex().gap_1().pt_1().children(rows).when_some(
                    self.provider_status.clone(),
                    |this, (msg, failed)| {
                        this.child(Label::new(msg).text_sm().text_color(if failed {
                            theme.danger
                        } else {
                            muted
                        }))
                    },
                ));
            }
        }

        if password_enabled {
            if !self.editing_password {
                card = card.child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            Button::new("toggle-password-form")
                                .label(if info.has_password {
                                    tr("account.change_password")
                                } else {
                                    tr("account.set_password")
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.editing_password = true;
                                    this.password_use_reset_code = false;
                                    this.password_reset_code_sent = false;
                                    this.password_status = None;
                                    cx.notify();
                                })),
                        )
                        .when(info.has_password, |this| {
                            this.child(
                                Button::new("remove-password")
                                    .ghost()
                                    .label(tr("account.remove_password"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.confirm_remove_password(window, cx)
                                    })),
                            )
                        }),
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
                        .when(info.has_password && !self.password_use_reset_code, |this| {
                            this.child(
                                Input::new(&self.current_password)
                                    .id("account-current-password")
                                    .aria_label(tr("account.current_password")),
                            )
                            .child(
                                h_flex().child(
                                    Button::new("password-forgot-use-code")
                                        .ghost()
                                        .small()
                                        .label(tr("account.forgot_password_use_code"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.password_use_reset_code = true;
                                            this.send_password_reset_code(cx);
                                        })),
                                ),
                            )
                        })
                        .when(info.has_password && self.password_use_reset_code, |this| {
                            this.child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        Button::new("resend-password-reset-code")
                                            .outline()
                                            .small()
                                            .label(if self.password_reset_code_sent {
                                                tr("account_delete.resend_code")
                                            } else {
                                                tr("account_delete.send_code")
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.send_password_reset_code(cx)
                                            })),
                                    )
                                    .child(
                                        Button::new("password-use-current")
                                            .ghost()
                                            .small()
                                            .label(tr("account.use_current_password_instead"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.password_use_reset_code = false;
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .child(
                                Input::new(&self.password_reset_code)
                                    .id("account-reset-code")
                                    .aria_label(tr("account_delete.code_placeholder")),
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
                                            this.password_use_reset_code = false;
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

        if passkey_enabled {
            let passkey_rows: Vec<AnyElement> = info
                .passkeys
                .iter()
                .enumerate()
                .map(|(idx, pk)| {
                    let id = pk.id.clone();
                    let label = pk
                        .label
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| {
                            tr_with("passkey.default_name", &[("n", &(idx + 1).to_string())])
                                .to_string()
                        });
                    let is_renaming = self.renaming_passkey.as_deref() == Some(pk.id.as_str());
                    let id_for_rename = id.clone();
                    let label_for_rename = label.clone();
                    let id_for_delete = id.clone();
                    let label_for_delete = label.clone();
                    let date = pk.inserted_at.get(..10).unwrap_or(&pk.inserted_at);
                    let meta = match pk.last_used_at.as_deref().and_then(|d| d.get(..10)) {
                        Some(used) => {
                            tr_with("passkey.meta_used", &[("added", date), ("used", used)])
                                .to_string()
                        }
                        None => tr_with("passkey.meta_added", &[("added", date)]).to_string(),
                    };
                    if is_renaming {
                        h_flex()
                            .id(("passkey-row", idx))
                            .gap_2()
                            .items_center()
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.passkey_label_input)
                                        .id("passkey-label-input")
                                        .aria_label(tr("passkey.label_placeholder")),
                                ),
                            )
                            .child(
                                Button::new("save-passkey-label")
                                    .primary()
                                    .small()
                                    .label(tr("common.save"))
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.save_passkey_label(cx)),
                                    ),
                            )
                            .child(
                                Button::new("cancel-passkey-label")
                                    .ghost()
                                    .small()
                                    .label(tr("common.cancel"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.renaming_passkey = None;
                                        cx.notify();
                                    })),
                            )
                            .into_any_element()
                    } else {
                        h_flex()
                            .id(("passkey-row", idx))
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Label::new(label).text_sm())
                                    .child(Label::new(meta).text_xs().text_color(muted)),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .child(
                                        Button::new(("rename-passkey", idx))
                                            .ghost()
                                            .small()
                                            .label(tr("common.rename"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.start_rename_passkey(
                                                    id_for_rename.clone(),
                                                    label_for_rename.clone(),
                                                    window,
                                                    cx,
                                                )
                                            })),
                                    )
                                    .child(
                                        Button::new(("delete-passkey", idx))
                                            .ghost()
                                            .small()
                                            .label(tr("common.remove"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.confirm_delete_passkey(
                                                    id_for_delete.clone(),
                                                    label_for_delete.clone(),
                                                    window,
                                                    cx,
                                                )
                                            })),
                                    ),
                            )
                            .into_any_element()
                    }
                })
                .collect();

            card = card.child(
                v_flex()
                    .gap_2()
                    .pt_2()
                    .child(crate::shared::workbench::section_heading(
                        "heading-passkeys",
                        tr("passkey.section"),
                    ))
                    .when(!passkey_rows.is_empty(), |this| this.children(passkey_rows))
                    .when(self.backend.can_add_passkey(), |this| {
                        this.child(
                            h_flex().child(
                                Button::new("add-passkey")
                                    .label(tr("passkey.add"))
                                    .loading(self.adding_passkey)
                                    .disabled(self.adding_passkey)
                                    .on_click(cx.listener(|this, _, _, cx| this.add_passkey(cx))),
                            ),
                        )
                    })
                    .when(!self.backend.can_add_passkey(), |this| {
                        this.child(
                            Label::new(tr("passkey.desktop_add_hint"))
                                .text_xs()
                                .text_color(muted),
                        )
                    })
                    .when_some(self.passkey.clone(), |this, (message, error)| {
                        this.child(
                            div()
                                .id("passkey-message")
                                .role(Role::Status)
                                .aria_label(message.clone())
                                .test_support()
                                .text_sm()
                                .text_color(if error { theme.danger } else { muted })
                                .child(message),
                        )
                    }),
            );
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

    fn start_delete_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.deleting_account = true;
        self.deletion_status = None;
        self.deletion_code_sent = false;
        self.deletion_password
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.deletion_code
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.deletion_confirm
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.load_deletion_preview(cx);
    }

    fn cancel_delete_account(&mut self, cx: &mut Context<Self>) {
        self.deleting_account = false;
        self.deletion_status = None;
        self.deletion_preview = None;
        self.blocking_members.clear();
        cx.notify();
    }

    fn load_deletion_preview(&mut self, cx: &mut Context<Self>) {
        self.deletion_loading = true;
        cx.notify();
        let reply = self.backend.account_deletion_preview();
        settle(self, cx, reply, |this, result, cx| {
            this.deletion_loading = false;
            match result {
                Ok(preview) => {
                    if !preview.has_password {
                        this.deletion_use_code = true;
                    }
                    let blocking: Vec<ItemId> = preview
                        .blocking_shared_workspaces
                        .iter()
                        .filter_map(|encoded| refmd_web_api::decode_id(encoded).map(ItemId))
                        .collect();
                    this.deletion_preview = Some(preview);
                    this.blocking_members.clear();
                    for ws in blocking {
                        let members_reply = this.backend.members(ws);
                        settle(this, cx, members_reply, move |this, members, cx| {
                            if let Ok(members) = members {
                                let demote = members
                                    .roles
                                    .iter()
                                    .find(|role| role.name == "Admin")
                                    .or_else(|| {
                                        members
                                            .roles
                                            .iter()
                                            .max_by_key(|role| role.permissions.count_ones())
                                    })
                                    .map(|role| role.role);
                                let others: Vec<MemberItem> =
                                    members.members.into_iter().filter(|m| !m.you).collect();
                                this.blocking_members.insert(ws, (others, demote));
                                cx.notify();
                            }
                        });
                    }
                }
                Err(error) => {
                    this.deletion_status = Some((error.into(), true));
                }
            }
            cx.notify();
        });
    }

    fn workspace_label(&self, encoded: &str) -> String {
        if let Some(bytes) = refmd_web_api::decode_id(encoded) {
            let id = ItemId(bytes);
            if let Some(ws) = self.workspaces.iter().find(|w| w.workspace == id)
                && let Some(name) = ws.name.as_deref()
                && !name.trim().is_empty()
            {
                return name.trim().to_owned();
            }
            return crate::shared::text::short_id(&bytes);
        }
        encoded.to_owned()
    }

    fn resolve_blocking_transfer(
        &mut self,
        workspace: ItemId,
        account: ItemId,
        demote_to: ItemId,
        cx: &mut Context<Self>,
    ) {
        self.deletion_busy = true;
        self.deletion_status = None;
        cx.notify();
        let reply = self
            .backend
            .transfer_ownership(workspace, account, demote_to);
        settle(self, cx, reply, |this, result, cx| {
            this.deletion_busy = false;
            match result {
                Ok(()) => {
                    this.deletion_status = Some((tr("members.ownership_transferred"), false));
                    this.load_deletion_preview(cx);
                }
                Err(error) => {
                    this.deletion_status = Some((error.into(), true));
                    cx.notify();
                }
            }
        });
    }

    fn confirm_resolve_blocking_delete(
        &mut self,
        workspace: ItemId,
        ws_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                alert
                    .title(tr_with(
                        "account_delete.delete_ws_title",
                        &[("name", &ws_name)],
                    ))
                    .description(tr("workspace_general.delete_hint"))
                    .confirm()
                    .ok_text(tr_with(
                        "workspace_general.delete_named_action",
                        &[("name", &ws_name)],
                    ))
                    .ok_variant(ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            this.deletion_busy = true;
                            this.deletion_status = None;
                            cx.notify();
                            let reply = this.backend.delete_workspace(workspace);
                            settle(this, cx, reply, |this, result, cx| {
                                this.deletion_busy = false;
                                match result {
                                    Ok(()) => this.load_deletion_preview(cx),
                                    Err(error) => {
                                        this.deletion_status = Some((error.into(), true));
                                        cx.notify();
                                    }
                                }
                            });
                        })
                        .ok();
                        true
                    })
            }),
        );
    }

    fn send_delete_code(&mut self, cx: &mut Context<Self>) {
        self.deletion_busy = true;
        self.deletion_status = None;
        cx.notify();
        let reply = self.backend.send_delete_account_code();
        settle(self, cx, reply, |this, result, cx| {
            this.deletion_busy = false;
            match result {
                Ok(()) => {
                    this.deletion_code_sent = true;
                    this.deletion_status = Some((tr("account_delete.code_sent"), false));
                }
                Err(error) => {
                    this.deletion_status = Some((error.into(), true));
                }
            }
            cx.notify();
        });
    }

    fn delete_account_ready(&self, cx: &App) -> bool {
        let Some(preview) = &self.deletion_preview else {
            return false;
        };
        if !preview.blocking_shared_workspaces.is_empty() || self.deletion_busy {
            return false;
        }
        let confirm = self.deletion_confirm.read(cx).value();
        if !confirm.trim().eq_ignore_ascii_case(preview.email.trim()) {
            return false;
        }
        if preview.has_password && !self.deletion_use_code {
            !self.deletion_password.read(cx).value().is_empty()
        } else {
            !self.deletion_code.read(cx).value().trim().is_empty()
        }
    }

    fn submit_delete_account(&mut self, cx: &mut Context<Self>) {
        if !self.delete_account_ready(cx) {
            return;
        }
        let Some(preview) = &self.deletion_preview else {
            return;
        };
        let (password, code) = if preview.has_password && !self.deletion_use_code {
            (
                Some(self.deletion_password.read(cx).value().to_string()),
                None,
            )
        } else {
            (
                None,
                Some(self.deletion_code.read(cx).value().trim().to_owned()),
            )
        };
        self.deletion_busy = true;
        self.deletion_status = None;
        cx.notify();
        let reply = self.backend.delete_account(password, code);
        settle(self, cx, reply, |this, result, cx| {
            this.deletion_busy = false;
            match result {
                Ok(()) => cx.emit(AccountEvent::SignedOutEverywhere),
                Err(code) => {
                    let message = match code.as_str() {
                        "invalid_credentials" => tr("account_delete.invalid_credentials"),
                        "reauth_required" => tr("account_delete.reauth_required"),
                        "blocking_workspaces" => {
                            this.load_deletion_preview(cx);
                            tr("account_delete.blocking_hint")
                        }
                        _ => code.into(),
                    };
                    this.deletion_status = Some((message, true));
                    cx.notify();
                }
            }
        });
    }

    fn revoke_session(&mut self, kind: String, id: String, cx: &mut Context<Self>) {
        let reply = self.backend.revoke_session(kind, id);
        settle(self, cx, reply, |this, result, cx| {
            this.session_status = Some(match result {
                Ok(()) => (tr("sessions.revoked"), false),
                Err(error) => (error.into(), true),
            });
            this.refresh(cx);
        });
    }

    fn decline_received_invitation(&mut self, id: String, cx: &mut Context<Self>) {
        let reply = self.backend.decline_invitation(id);
        settle(self, cx, reply, |this, result, cx| {
            if let Err(error) = result {
                this.error = Some(error.into());
            }
            this.refresh(cx);
        });
    }

    fn render_usage(&self, usage: &AccountUsage, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        v_flex()
            .id("account-storage-section")
            .w_full()
            .p_4()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .child(crate::shared::workbench::section_heading(
                "heading-account-storage",
                tr("storage.account_section"),
            ))
            .child(super::usage_bar(
                usage.account_bytes_used,
                usage.account_bytes_limit,
                cx,
            ))
            .when_some(usage.max_attachment_bytes, |this, max_att| {
                this.child(
                    Label::new(tr_with(
                        "storage.max_attachment",
                        &[("size", &super::format_bytes(max_att))],
                    ))
                    .text_xs()
                    .text_color(theme.muted_foreground),
                )
            })
            .into_any_element()
    }

    fn render_sessions(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let rows: Vec<AnyElement> =
            self.sessions
                .iter()
                .enumerate()
                .map(|(idx, session)| {
                    let kind = session.kind.clone();
                    let id = session.id.clone();
                    let title = match session.kind.as_str() {
                        "oauth" => tr_with("sessions.oauth_client", &[("client", &session.label)])
                            .to_string(),
                        _ => tr("sessions.browser_session").to_string(),
                    };
                    let created = session
                        .created_at
                        .as_deref()
                        .and_then(|s| s.get(..10))
                        .unwrap_or("-");
                    let detail = tr_with("sessions.created_at", &[("date", created)]).to_string();
                    h_flex()
                        .id(("session-row", idx))
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(Label::new(title).text_sm())
                                .child(Label::new(detail).text_xs().text_color(muted)),
                        )
                        .child(
                            Button::new(("revoke-session", idx))
                                .ghost()
                                .small()
                                .label(tr("sessions.revoke"))
                                .disabled(!self.backend.connected())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.revoke_session(kind.clone(), id.clone(), cx)
                                })),
                        )
                        .into_any_element()
                })
                .collect();

        v_flex()
            .id("account-sessions-section")
            .w_full()
            .p_4()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .child(crate::shared::workbench::section_heading(
                "heading-account-sessions",
                tr("sessions.section"),
            ))
            .children(rows)
            .when_some(self.session_status.clone(), |this, (msg, err)| {
                this.child(Label::new(msg).text_sm().text_color(if err {
                    theme.danger
                } else {
                    muted
                }))
            })
            .into_any_element()
    }

    fn render_received_invitations(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let rows: Vec<AnyElement> = self
            .received_invitations
            .iter()
            .enumerate()
            .map(|(idx, inv)| {
                let id = inv.id.clone();
                let ws_label = self.workspace_label(&inv.workspace);
                let date = inv.inserted_at.get(..10).unwrap_or(&inv.inserted_at);
                let status = if inv.accepted {
                    tr("invitations.waiting_for_member")
                } else {
                    tr("invitations.pending")
                };
                h_flex()
                    .id(("received-invitation", idx))
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .py_1()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(Label::new(ws_label).text_sm())
                            .child(
                                Label::new(format!("{status} · {date}"))
                                    .text_xs()
                                    .text_color(muted),
                            ),
                    )
                    .child(
                        Button::new(("decline-invitation", idx))
                            .ghost()
                            .small()
                            .label(tr("invitations.decline"))
                            .disabled(!self.backend.connected())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.decline_received_invitation(id.clone(), cx)
                            })),
                    )
                    .into_any_element()
            })
            .collect();

        v_flex()
            .id("received-invitations-section")
            .w_full()
            .p_4()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .child(crate::shared::workbench::section_heading(
                "heading-received-invitations",
                tr("invitations.received_section"),
            ))
            .children(rows)
            .into_any_element()
    }

    fn render_delete_account(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let ready = self.delete_account_ready(cx);
        protected_surface(true, cx)
            .id("account-danger-zone")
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
                        safe_text(tr("account_delete.section"), SafeTone::Danger, cx)
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        safe_text(tr("account_delete.hint"), SafeTone::Normal, cx).text_sm(),
                    )
                    .when(!self.deleting_account, |this| {
                        this.child(
                            h_flex().justify_end().child(
                                Button::new("delete-account")
                                    .danger()
                                    .label(tr("account_delete.button"))
                                    .disabled(!self.backend.connected())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.start_delete_account(window, cx)
                                    })),
                            ),
                        )
                    })
                    .when(self.deleting_account, |this| {
                        this.child(
                            v_flex()
                                .gap_3()
                                .when(self.deletion_loading, |this| {
                                    this.child(
                                        Label::new(tr("account_delete.loading"))
                                            .text_sm()
                                            .text_color(muted),
                                    )
                                })
                                .when_some(self.deletion_preview.clone(), |this, preview| {
                                    let personal_names: Vec<String> = preview
                                        .personal_workspaces
                                        .iter()
                                        .map(|id| self.workspace_label(id))
                                        .collect();
                                    let has_blocking =
                                        !preview.blocking_shared_workspaces.is_empty();
                                    let use_password =
                                        preview.has_password && !self.deletion_use_code;
                                    this.when(!personal_names.is_empty(), |this| {
                                        this.child(
                                            v_flex()
                                                .gap_1()
                                                .child(
                                                    Label::new(tr(
                                                        "account_delete.personal_workspaces",
                                                    ))
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(muted),
                                                )
                                                .child(
                                                    Label::new(personal_names.join(", "))
                                                        .text_sm(),
                                                ),
                                        )
                                    })
                                    .when(has_blocking, |this| {
                                        let items: Vec<AnyElement> = preview
                                            .blocking_shared_workspaces
                                            .iter()
                                            .enumerate()
                                            .map(|(ws_idx, encoded)| {
                                                let ws_name = self.workspace_label(encoded);
                                                let ws_id = refmd_web_api::decode_id(encoded)
                                                    .map(ItemId);
                                                let members_entry = ws_id.and_then(|id| {
                                                    self.blocking_members.get(&id).cloned()
                                                });
                                                let ws_name_for_del = ws_name.clone();
                                                v_flex()
                                                    .id(("blocking-workspace", ws_idx))
                                                    .p_3()
                                                    .gap_2()
                                                    .rounded(cx.theme().radius)
                                                    .border_1()
                                                    .border_color(cx.theme().border)
                                                    .child(
                                                        Label::new(ws_name)
                                                            .text_sm()
                                                            .font_weight(FontWeight::SEMIBOLD),
                                                    )
                                                    .when_some(
                                                        ws_id.zip(members_entry),
                                                        |this, (ws, (others, demote))| {
                                                            let transfer_buttons: Vec<AnyElement> =
                                                                match demote {
                                                                    Some(demote_role) => others
                                                                        .into_iter()
                                                                        .enumerate()
                                                                        .map(|(m_idx, member)| {
                                                                            let m_name = member
                                                                                .name
                                                                                .clone()
                                                                                .or_else(|| {
                                                                                    member
                                                                                        .email
                                                                                        .clone()
                                                                                })
                                                                                .unwrap_or_else(
                                                                                    || {
                                                                                        crate::shared::text::short_id(
                                                                                            &member.account.0,
                                                                                        )
                                                                                    },
                                                                                );
                                                                            let target =
                                                                                member.account;
                                                                            Button::new((
                                                                                "transfer-blocking-ws",
                                                                                ws_idx * 1000
                                                                                    + m_idx,
                                                                            ))
                                                                            .small()
                                                                            .outline()
                                                                            .label(tr_with(
                                                                                "account_delete.transfer_to",
                                                                                &[("name", &m_name)],
                                                                            ))
                                                                            .disabled(
                                                                                self.deletion_busy,
                                                                            )
                                                                            .on_click(cx.listener(
                                                                                move |this,
                                                                                      _,
                                                                                      _,
                                                                                      cx| {
                                                                                    this.resolve_blocking_transfer(
                                                                                        ws,
                                                                                        target,
                                                                                        demote_role,
                                                                                        cx,
                                                                                    )
                                                                                },
                                                                            ))
                                                                            .into_any_element()
                                                                        })
                                                                        .collect(),
                                                                    None => Vec::new(),
                                                                };
                                                            this.child(
                                                                h_flex()
                                                                    .gap_2()
                                                                    .flex_wrap()
                                                                    .children(transfer_buttons)
                                                                    .child(
                                                                        Button::new((
                                                                            "delete-blocking-ws",
                                                                            ws_idx,
                                                                        ))
                                                                        .small()
                                                                        .danger()
                                                                        .label(tr(
                                                                            "workspace_general.delete_action",
                                                                        ))
                                                                        .disabled(self.deletion_busy)
                                                                        .on_click(cx.listener(
                                                                            move |this,
                                                                                  _,
                                                                                  window,
                                                                                  cx| {
                                                                                this.confirm_resolve_blocking_delete(
                                                                                    ws,
                                                                                    ws_name_for_del
                                                                                        .clone(),
                                                                                    window,
                                                                                    cx,
                                                                                )
                                                                            },
                                                                        )),
                                                                    ),
                                                            )
                                                        },
                                                    )
                                                    .into_any_element()
                                            })
                                            .collect();
                                        this.child(
                                            v_flex()
                                                .gap_2()
                                                .child(
                                                    safe_text(
                                                        tr("account_delete.blocking_hint"),
                                                        SafeTone::Danger,
                                                        cx,
                                                    )
                                                    .text_sm(),
                                                )
                                                .children(items),
                                        )
                                    })
                                    .when(!has_blocking, |this| {
                                        let confirm_prompt = tr_with(
                                            "account_delete.type_email",
                                            &[("email", &preview.email)],
                                        );
                                        this.child(
                                            v_flex()
                                                .gap_2()
                                                .when(use_password, |this| {
                                                    this.child(
                                                        v_flex()
                                                            .gap_1()
                                                            .child(
                                                                Label::new(tr(
                                                                    "account.current_password",
                                                                ))
                                                                .text_xs()
                                                                .text_color(muted),
                                                            )
                                                            .child(
                                                                Input::new(&self.deletion_password)
                                                                    .id("delete-account-password")
                                                                    .aria_label(tr(
                                                                        "account.current_password",
                                                                    )),
                                                            ),
                                                    )
                                                    .child(
                                                        h_flex().child(
                                                            Button::new("delete-use-code")
                                                                .ghost()
                                                                .small()
                                                                .label(tr(
                                                                    "account_delete.use_code_instead",
                                                                ))
                                                                .on_click(cx.listener(
                                                                    |this, _, _, cx| {
                                                                        this.deletion_use_code =
                                                                            true;
                                                                        cx.notify();
                                                                    },
                                                                )),
                                                        ),
                                                    )
                                                })
                                                .when(!use_password, |this| {
                                                    this.child(
                                                        h_flex()
                                                            .gap_2()
                                                            .items_center()
                                                            .child(
                                                                Button::new(
                                                                    "send-delete-account-code",
                                                                )
                                                                .outline()
                                                                .small()
                                                                .label(if self.deletion_code_sent {
                                                                    tr("account_delete.resend_code")
                                                                } else {
                                                                    tr("account_delete.send_code")
                                                                })
                                                                .disabled(self.deletion_busy)
                                                                .on_click(cx.listener(
                                                                    |this, _, _, cx| {
                                                                        this.send_delete_code(cx)
                                                                    },
                                                                )),
                                                            )
                                                            .when(preview.has_password, |this| {
                                                                this.child(
                                                                    Button::new(
                                                                        "delete-use-password",
                                                                    )
                                                                    .ghost()
                                                                    .small()
                                                                    .label(tr(
                                                                        "account_delete.use_password_instead",
                                                                    ))
                                                                    .on_click(cx.listener(
                                                                        |this, _, _, cx| {
                                                                            this.deletion_use_code =
                                                                                false;
                                                                            cx.notify();
                                                                        },
                                                                    )),
                                                                )
                                                            }),
                                                    )
                                                    .child(
                                                        Input::new(&self.deletion_code)
                                                            .id("delete-account-code")
                                                            .aria_label(tr(
                                                                "account_delete.code_placeholder",
                                                            )),
                                                    )
                                                })
                                                .child(
                                                    v_flex()
                                                        .gap_1()
                                                        .child(
                                                            Label::new(confirm_prompt.clone())
                                                                .text_xs()
                                                                .text_color(muted),
                                                        )
                                                        .child(
                                                            Input::new(&self.deletion_confirm)
                                                                .id("delete-account-confirm")
                                                                .aria_label(confirm_prompt),
                                                        ),
                                                ),
                                        )
                                    })
                                })
                                .when_some(
                                    self.deletion_status.clone(),
                                    |this, (message, error)| {
                                        this.child(
                                            div()
                                                .id("delete-account-status")
                                                .role(Role::Status)
                                                .test_support()
                                                .text_sm()
                                                .text_color(if error {
                                                    cx.theme().danger
                                                } else {
                                                    muted
                                                })
                                                .child(message),
                                        )
                                    },
                                )
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .justify_end()
                                        .child(
                                            Button::new("cancel-delete-account")
                                                .outline()
                                                .label(tr("common.cancel"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.cancel_delete_account(cx)
                                                })),
                                        )
                                        .child(
                                            Button::new("confirm-delete-account")
                                                .danger()
                                                .label(tr("account_delete.confirm_button"))
                                                .disabled(!ready || !self.backend.connected())
                                                .loading(self.deletion_busy)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.submit_delete_account(cx)
                                                })),
                                        ),
                                ),
                        )
                    }),
            )
            .into_any_element()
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
