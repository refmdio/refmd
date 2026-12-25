//! Synced account settings, bookmarks, workspace presets, and enrollment prompts.

use std::rc::Rc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::*;

use super::{Hooks, Workbench, WorkbenchEvent, notify};
use crate::i18n::{tr, tr_with};
use crate::shared::model::ItemId;
use crate::shared::theme_parts::dialog_part;

impl<B: Hooks> Workbench<B> {
    /// Shows the first request to join the account in a dialog, as soon as
    /// it arrives and without any action of the user, and closes the dialog
    /// once its request is no longer open (sync, section 11.2). A window in
    /// the background is brought forward, since GPUI has no system
    /// notifications.
    pub(super) fn enrollment_prompts(
        &mut self,
        prompts: Vec<crate::shared::model::EnrollmentPromptItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::shared::enrollment::{EnrollmentPromptView, PromptEvent};
        use crate::shared::theme_parts::protected_dialog;
        // The newest request is the one a person is asking with now: an
        // older one may be left by a new device that gave up and asked
        // again, and stays open until it expires (sync, section 11.2).
        let newest = prompts.into_iter().last();
        // The prompt still shown: its dialog holds its view, so a dialog the
        // user closed has let it go.
        let shown = match self.enrollment_prompt.take() {
            Some((request, view)) => match view.upgrade() {
                Some(view) => Some((request, view)),
                None => {
                    self.dismissed_prompt = Some(request);
                    None
                }
            },
            None => None,
        };
        if let Some((request, view)) = shown {
            match &newest {
                // A denial stays, with its offer to sign out everywhere.
                // Remember any newer retry request so it opens once closed.
                _ if view.read(cx).denied() => {
                    self.deferred_enrollment_prompt = newest
                        .as_ref()
                        .filter(|candidate| candidate.request != request)
                        .cloned();
                }
                Some(newest) if newest.request == request => {}
                // A newer request takes the place of the one shown.
                Some(newest) => {
                    let newest = newest.clone();
                    let request = newest.request.clone();
                    view.update(cx, |view, cx| view.show(newest, cx));
                    // The emoji of the newer request are read out.
                    let focus = view.read(cx).emoji_focus.clone();
                    window.defer(cx, move |window, cx| window.focus(&focus, cx));
                    self.enrollment_prompt = Some((request, view.downgrade()));
                    if !window.is_window_active() {
                        window.activate_window();
                    }
                    return;
                }
                // Nothing is open any more.
                None => {
                    window.close_dialog(cx);
                    return;
                }
            }
            self.enrollment_prompt = Some((request, view.downgrade()));
            return;
        }
        let Some(prompt) = newest else {
            return;
        };
        if self.dismissed_prompt.as_deref() == Some(prompt.request.as_str()) {
            return;
        }
        let backend = self.backend.clone();
        let workspaces = self.workspaces.clone();
        let emoji_focus = cx.focus_handle().tab_stop(true);
        let view =
            cx.new(|_| EnrollmentPromptView::new(backend, prompt, workspaces, emoji_focus.clone()));
        let subscription = cx.subscribe_in(&view, window, |this, _, event, window, cx| {
            this.enrollment_prompt = None;
            window.close_dialog(cx);
            if let PromptEvent::SignedOutEverywhere = event {
                cx.emit(WorkbenchEvent::SignedOut);
            } else if let Some(next) = this.deferred_enrollment_prompt.take() {
                this.enrollment_prompts(vec![next], window, cx);
            }
        });
        self.replace_subscription("enrollment_prompt", subscription);
        self.enrollment_prompt = Some((view.read(cx).request().to_owned(), view.downgrade()));
        window.open_dialog(
            cx,
            protected_dialog(move |dialog, window, _| {
                dialog
                    .title(tr("enrollment.title"))
                    .w(crate::shared::settings_view::clamp_dialog_width(
                        px(560.),
                        window,
                    ))
                    .child(view.clone())
            }),
        );
        // Focus goes to the emoji, which a screen reader then reads out with
        // what to do with them.
        window.defer(cx, move |window, cx| window.focus(&emoji_focus, cx));
        if !window.is_window_active() {
            window.activate_window();
        }
    }

    /// Loads device-local saved workspace tab layout presets.
    pub(super) fn load_workspace_presets_setting(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let presets_reply = self.backend.setting("workspace_presets");
        crate::shared::backend::settle_in(
            self,
            window,
            cx,
            presets_reply,
            |this, result, _window, cx| {
                if let Ok(Some(json)) = result
                    && let Ok(parsed) = serde_json::from_str::<
                        Vec<crate::shared::features::WorkspaceLayoutPreset>,
                    >(&json)
                {
                    this.workspace_presets = parsed;
                    cx.notify();
                }
            },
        );
    }

    /// Loads local feature toggles, synced feature configuration, bookmarks,
    /// appearance, language, open mode, keymap, personal plugin catalog, and
    /// Neovim configuration.
    pub(super) fn load_synced_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reply = self.backend.setting("features");
        crate::shared::backend::settle_in(self, window, cx, reply, |this, result, window, cx| {
            let apply_synced_config =
                |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    let cfg_reply = this.backend.setting("features_config");
                    crate::shared::backend::settle_in(
                        this,
                        window,
                        cx,
                        cfg_reply,
                        |this, result, _window, cx| {
                            if let Ok(Some(ref json)) = result
                                && let Ok(cfg) = serde_json::from_str::<
                                    crate::shared::features::FeaturesConfig,
                                >(json)
                            {
                                this.features.daily_notes_config = cfg.daily_notes_config;
                                this.features.templates_config = cfg.templates_config;
                                cx.notify();
                            } else if matches!(result, Ok(None))
                                && (this.features.daily_notes_config
                                    != crate::shared::features::DailyNotesConfig::default()
                                    || this.features.templates_config
                                        != crate::shared::features::TemplatesConfig::default())
                            {
                                // One-time migration from legacy `"features"` JSON.
                                this.save_features_config(cx);
                            }
                        },
                    );
                };
            if let Ok(Some(json)) = result
                && let Ok(parsed) = serde_json::from_str::<crate::shared::features::Features>(&json)
            {
                let synced_daily = this.features.daily_notes_config.clone();
                let synced_templates = this.features.templates_config.clone();
                this.features = parsed;
                if this.features.daily_notes_config
                    == crate::shared::features::DailyNotesConfig::default()
                {
                    this.features.daily_notes_config = synced_daily;
                }
                if this.features.templates_config
                    == crate::shared::features::TemplatesConfig::default()
                {
                    this.features.templates_config = synced_templates;
                }
                this.features_loaded = true;
                crate::shared::properties::set_enabled(this.features.properties, cx);
                apply_synced_config(this, window, cx);
                cx.notify();
                return;
            }
            // Fall back to legacy `"core_plugins"` key for existing accounts.
            let legacy = this.backend.setting("core_plugins");
            crate::shared::backend::settle_in(
                this,
                window,
                cx,
                legacy,
                move |this, result, window, cx| {
                    this.features_loaded = true;
                    if let Ok(Some(json)) = result
                        && let Ok(parsed) =
                            serde_json::from_str::<crate::shared::features::Features>(&json)
                    {
                        this.features = parsed;
                    }
                    crate::shared::properties::set_enabled(this.features.properties, cx);
                    apply_synced_config(this, window, cx);
                    cx.notify();
                },
            );
        });
        let bookmarks_reply = self.backend.setting("bookmarks");
        crate::shared::backend::settle_in(
            self,
            window,
            cx,
            bookmarks_reply,
            |this, result, _window, cx| {
                if let Ok(Some(json)) = result
                    && let Ok(parsed) =
                        serde_json::from_str::<Vec<crate::shared::features::Bookmark>>(&json)
                {
                    this.bookmarks = parsed;
                    cx.notify();
                }
            },
        );
        let keymap_reply = self.backend.setting(crate::shared::commands::SETTING);
        crate::shared::backend::settle_in(
            self,
            window,
            cx,
            keymap_reply,
            |this, result, _window, cx| {
                if let Ok(Some(text)) = result
                    && let Some(keymap) = crate::shared::commands::Keymap::from_json(&text)
                    && this.editing.keymap != keymap
                {
                    this.editing.keymap = keymap;
                    cx.notify();
                }
            },
        );
        self.load_nvim_setting(window, cx);
        self.load_personal_plugins_setting(window, cx);
        if !self.is_guest() {
            let open_mode_reply = self
                .backend
                .setting(crate::shared::layout::OPEN_MODE_SETTING);
            crate::shared::backend::settle_in(
                self,
                window,
                cx,
                open_mode_reply,
                |this, result, _window, cx| {
                    if let Ok(Some(tag)) = result
                        && let Some(mode) = crate::shared::layout::OpenMode::from_tag(&tag)
                        && this.editing.open_mode != mode
                    {
                        this.editing.open_mode = mode;
                        cx.notify();
                    }
                },
            );
            let pending_handle_reply = self
                .backend
                .setting(crate::shared::layout::PENDING_HANDLE_SETTING);
            crate::shared::backend::settle_in(
                self,
                window,
                cx,
                pending_handle_reply,
                |this, result, window, cx| {
                    if let Ok(Some(raw)) = result {
                        let localpart = raw.trim().to_ascii_lowercase();
                        if !localpart.is_empty() && this.pending_handle.is_none() {
                            this.pending_handle = Some(localpart);
                            this.try_claim_pending_handle(window, cx);
                        }
                    }
                },
            );
            self.load_appearance_setting(window, cx);
            let language_reply = self.backend.setting("language");
            crate::shared::backend::settle_in(
                self,
                window,
                cx,
                language_reply,
                |this, result, _window, cx| {
                    if let Ok(Some(tag)) = result {
                        let choice = if tag == "auto" {
                            Some(None)
                        } else {
                            crate::i18n::Language::from_tag(&tag).map(Some)
                        };
                        if let Some(choice) = choice {
                            let before = crate::i18n::current();
                            this.backend.apply_synced_language(choice, cx);
                            if crate::i18n::current() != before {
                                cx.refresh_windows();
                            }
                        }
                    }
                },
            );
        }
    }

    /// Whether `(workspace, resource)` is bookmarked.
    pub fn is_bookmarked(&self, workspace: ItemId, resource: ItemId) -> bool {
        self.bookmarks
            .iter()
            .any(|b| b.workspace == workspace && b.resource == resource)
    }

    /// Toggles the bookmark of the currently open document.
    pub fn toggle_bookmark_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.features.bookmarks {
            return;
        }
        let Some((workspace, resource, title)) = self.editor.as_ref().map(|ed| {
            let ed = ed.read(cx);
            let title = self
                .documents
                .iter()
                .find(|d| d.resource == ed.resource())
                .map(|d| d.title.clone())
                .unwrap_or_else(|| tr("workbench.untitled").to_string());
            (ed.workspace(), ed.resource(), title)
        }) else {
            return;
        };
        if let Some(pos) = self
            .bookmarks
            .iter()
            .position(|b| b.workspace == workspace && b.resource == resource)
        {
            self.bookmarks.remove(pos);
            notify(window, tr("bookmarks.removed"), cx);
        } else {
            self.bookmarks.push(crate::shared::features::Bookmark {
                workspace,
                resource,
                title,
            });
            notify(window, tr("bookmarks.added"), cx);
        }
        self.persist_bookmarks(cx);
        cx.notify();
    }

    /// Removes a specific bookmark.
    pub fn remove_bookmark(&mut self, workspace: ItemId, resource: ItemId, cx: &mut Context<Self>) {
        let before = self.bookmarks.len();
        self.bookmarks
            .retain(|b| !(b.workspace == workspace && b.resource == resource));
        if self.bookmarks.len() != before {
            self.persist_bookmarks(cx);
            cx.notify();
        }
    }

    pub(super) fn persist_bookmarks(&mut self, cx: &mut Context<Self>) {
        if let Ok(json) = serde_json::to_string(&self.bookmarks) {
            let reply = self.backend.set_setting("bookmarks", json);
            crate::shared::backend::settle(self, cx, reply, |_, _, _| {});
        }
    }

    /// Saves the currently open tabs under `name`.
    pub fn save_workspace_preset(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = name.trim().to_owned();
        if name.is_empty() {
            return;
        }
        let mut documents = Vec::new();
        for pane in self.editing.layout.panes() {
            for tab in &pane.tabs {
                if let Some(doc) = tab.document()
                    && !documents.contains(&doc)
                {
                    documents.push(doc);
                }
            }
        }
        let active = self
            .editing
            .layout
            .active_tab()
            .and_then(|tab| tab.document());
        let preset = crate::shared::features::WorkspaceLayoutPreset {
            name: name.clone(),
            documents,
            active,
        };
        if let Some(existing) = self.workspace_presets.iter_mut().find(|p| p.name == name) {
            *existing = preset;
        } else {
            self.workspace_presets.push(preset);
            self.workspace_presets.sort_by(|a, b| a.name.cmp(&b.name));
        }
        self.persist_workspace_presets(cx);
        notify(
            window,
            tr_with("workspaces_preset.saved", &[("name", &name)]),
            cx,
        );
        cx.notify();
    }

    /// Restores the saved layout preset named `name`.
    pub fn load_workspace_preset(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(preset) = self
            .workspace_presets
            .iter()
            .find(|p| p.name == name)
            .cloned()
        else {
            return;
        };
        for (workspace, resource) in &preset.documents {
            if self.workspace == Some(*workspace) {
                self.open_document(*resource, window, cx);
            } else {
                self.open_item(*workspace, *resource, window, cx);
            }
        }
        if let Some((workspace, resource)) = preset.active {
            if self.workspace == Some(workspace) {
                self.open_document(resource, window, cx);
            } else {
                self.open_item(workspace, resource, window, cx);
            }
        }
        notify(
            window,
            tr_with("workspaces_preset.loaded", &[("name", &preset.name)]),
            cx,
        );
    }

    /// Prompts for a preset name and saves the current tab layout.
    pub fn prompt_save_workspace_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.features.workspaces {
            return;
        }
        let input = cx.new(|cx| {
            let state =
                InputState::new(window, cx).placeholder(tr("workspaces_preset.name_placeholder"));
            state.focus(window, cx);
            state
        });
        let this = cx.entity().downgrade();
        window.open_dialog(
            cx,
            dialog_part(move |dialog, _, _| {
                let this = this.clone();
                let input_ok = input.clone();
                dialog
                    .title(tr("workspaces_preset.save_title"))
                    .w(px(360.))
                    .on_ok(move |_, window, cx| {
                        let name = input_ok.read(cx).value().to_string();
                        if name.trim().is_empty() {
                            return false;
                        }
                        this.update(cx, |wb, cx| wb.save_workspace_preset(name, window, cx))
                            .ok();
                        true
                    })
                    .child(
                        Input::new(&input)
                            .id("workspace-preset-name")
                            .aria_label(tr("workspaces_preset.name_placeholder")),
                    )
                    .footer(
                        DialogFooter::new()
                            .child(
                                DialogClose::new()
                                    .trigger(|button| button.label(tr("common.cancel"))),
                            )
                            .child(
                                DialogAction::new().child(
                                    Button::new("save-workspace-preset")
                                        .primary()
                                        .label(tr("common.save")),
                                ),
                            ),
                    )
            }),
        );
    }

    /// Opens a picker to switch to any saved workspace layout preset.
    pub fn open_workspace_presets_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.features.workspaces {
            return;
        }
        if self.workspace_presets.is_empty() {
            notify(window, tr("workspaces_preset.none"), cx);
            return;
        }
        let entries = self
            .workspace_presets
            .iter()
            .map(|p| {
                (
                    SharedString::from(p.name.clone()),
                    SharedString::from(format!("{} docs", p.documents.len())),
                    p.name.clone(),
                )
            })
            .collect();
        self.show_choice_picker(
            tr("workspaces_preset.load_title"),
            tr("workspaces_preset.load_placeholder"),
            entries,
            Rc::new(|this, name, window, cx| this.load_workspace_preset(&name, window, cx)),
            window,
            cx,
        );
    }

    pub(super) fn persist_workspace_presets(&mut self, cx: &mut Context<Self>) {
        if let Ok(json) = serde_json::to_string(&self.workspace_presets) {
            let reply = self.backend.set_setting("workspace_presets", json);
            crate::shared::backend::settle(self, cx, reply, |_, _, _| {});
        }
    }

    fn save_features(&mut self, cx: &mut Context<Self>) {
        if let Ok(json) = serde_json::to_string(&self.features) {
            let reply = self.backend.set_setting("features", json);
            crate::shared::backend::settle(self, cx, reply, |_, _, _| {});
        }
    }

    fn save_features_config(&mut self, cx: &mut Context<Self>) {
        let cfg = crate::shared::features::FeaturesConfig {
            daily_notes_config: self.features.daily_notes_config.clone(),
            templates_config: self.features.templates_config.clone(),
        };
        if let Ok(json) = serde_json::to_string(&cfg) {
            let reply = self.backend.set_setting("features_config", json);
            crate::shared::backend::settle(self, cx, reply, |_, _, _| {});
        }
    }

    /// Enables or disables a built-in feature and persists the setting on
    /// this device.
    pub fn set_feature(
        &mut self,
        id: crate::shared::features::FeatureId,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if id == crate::shared::features::FeatureId::Neovim {
            self.set_nvim_mode(enabled, window, cx);
            return;
        }
        if self.features.is_enabled(id) == enabled {
            return;
        }
        self.features.set_enabled(id, enabled);
        self.save_features(cx);
        if id == crate::shared::features::FeatureId::Properties {
            crate::shared::properties::set_enabled(enabled, cx);
            cx.refresh_windows();
        }
        if id == crate::shared::features::FeatureId::PagePreview && !enabled {
            self.link_preview = None;
        }
        cx.notify();
    }

    /// Updates Daily notes configuration and persists it to synced `"features_config"`.
    pub fn update_daily_notes_config(
        &mut self,
        update: impl FnOnce(&mut crate::shared::features::DailyNotesConfig),
        cx: &mut Context<Self>,
    ) {
        let before = self.features.daily_notes_config.clone();
        update(&mut self.features.daily_notes_config);
        if self.features.daily_notes_config != before {
            self.save_features_config(cx);
            cx.notify();
        }
    }

    /// Updates Templates configuration and persists it to synced `"features_config"`.
    pub fn update_templates_config(
        &mut self,
        update: impl FnOnce(&mut crate::shared::features::TemplatesConfig),
        cx: &mut Context<Self>,
    ) {
        let before = self.features.templates_config.clone();
        update(&mut self.features.templates_config);
        if self.features.templates_config != before {
            self.save_features_config(cx);
            cx.notify();
        }
    }

    /// Records a federated handle localpart chosen during onboarding and claims
    /// it once the session is online and the account is bound on the server.
    #[cfg(target_arch = "wasm32")]
    pub fn set_pending_handle(
        &mut self,
        handle: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let localpart = handle.trim().to_ascii_lowercase();
        if localpart.is_empty() || self.is_guest() {
            return;
        }
        drop(self.backend.set_setting(
            crate::shared::layout::PENDING_HANDLE_SETTING,
            localpart.clone(),
        ));
        self.pending_handle = Some(localpart);
        self.pending_handle_retries = 0;
        self.try_claim_pending_handle(window, cx);
    }

    /// Attempts to claim any pending onboarding federated handle when online.
    pub(crate) fn try_claim_pending_handle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_guest() || self.pending_handle_in_flight {
            return;
        }
        if self.status != crate::shared::Status::Online && !self.backend.connected() {
            return;
        }
        let Some(localpart) = self.pending_handle.clone() else {
            return;
        };
        self.pending_handle_in_flight = true;
        self.pending_handle_retry_task = None;
        let reply = self.backend.claim_handle(localpart.clone());
        crate::shared::backend::settle_in(
            self,
            window,
            cx,
            reply,
            move |this, result, window, cx| {
                this.pending_handle_in_flight = false;
                match result {
                    Ok(full_handle) => {
                        this.pending_handle = None;
                        this.pending_handle_retries = 0;
                        drop(this.backend.set_setting(
                            crate::shared::layout::PENDING_HANDLE_SETTING,
                            String::new(),
                        ));
                        notify(
                            window,
                            tr_with("federation.handle_saved", &[("handle", &full_handle)]),
                            cx,
                        );
                    }
                    Err(error)
                        if error.contains("account_not_initialized")
                            && this.pending_handle_retries < 8 =>
                    {
                        this.pending_handle_retries += 1;
                        this.pending_handle_retry_task =
                            Some(cx.spawn_in(window, async move |this, cx| {
                                cx.background_executor()
                                    .timer(std::time::Duration::from_millis(500))
                                    .await;
                                let _ = this.update_in(cx, |this, window, cx| {
                                    this.try_claim_pending_handle(window, cx);
                                });
                            }));
                    }
                    Err(error) => {
                        this.pending_handle = None;
                        this.pending_handle_retries = 0;
                        drop(this.backend.set_setting(
                            crate::shared::layout::PENDING_HANDLE_SETTING,
                            String::new(),
                        ));
                        let reason = if error.contains("handle_taken") {
                            tr("federation.handle_taken").to_string()
                        } else {
                            error
                        };
                        notify(
                            window,
                            tr_with(
                                "sign_in.setup_handle_failed",
                                &[("handle", &localpart), ("error", &reason)],
                            ),
                            cx,
                        );
                    }
                }
                cx.notify();
            },
        );
    }

    /// Loads the saved Neovim configuration (`init.lua`, Pure Lua plugins, and
    /// enabled toggle) for this device in order so the first boot uses them.
    pub(super) fn load_appearance_setting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_guest() {
            return;
        }
        let pkg_reply = self.backend.setting("theme_package");
        let appearance_reply = self.backend.setting("appearance");
        let handle = window.window_handle();
        #[cfg(feature = "perf-harness")]
        let perf_guard = crate::perf::track::begin_async();
        cx.spawn(async move |_, cx| {
            #[cfg(feature = "perf-harness")]
            let _perf_guard = perf_guard;
            let pkg = pkg_reply.await.ok().flatten();
            let appearance = appearance_reply.await.ok().flatten();
            crate::shared::appearance::Appearance::apply_synced_package_and_json(
                pkg, appearance, handle, cx,
            )
            .await;
        })
        .detach();
    }
}
