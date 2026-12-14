//! Embedded Neovim lifecycle, Lua config/plugin management, and workbench actions.

use std::rc::Rc;

use gpui_kit::*;

use super::{Hooks, Workbench, notify};
use crate::i18n::{tr, tr_with};
use crate::shared::backend::settle_in;

/// Embedded Neovim configuration and runtime state owned by a [`Workbench`].
pub struct NvimWorkbenchState<B: Hooks> {
    /// Whether optional Neovim mode is enabled for this device.
    pub enabled: bool,
    /// Whether relative line numbers are shown in rendered editing when Neovim
    /// mode is enabled.
    pub relative_line_numbers: bool,
    /// User's `init.lua` stored on this device.
    pub init_lua: String,
    /// User's Pure Lua plugins stored on this device.
    pub plugins: Vec<crate::shared::nvim::NvimPlugin>,
    /// Shared Neovim WASI runtime while Neovim mode is enabled.
    pub runtime: Option<Rc<dyn crate::shared::nvim::NvimRuntime>>,
    /// Main-area Lua editor for `init.lua` or a Pure Lua plugin, when open.
    pub config_editor: Option<Entity<crate::shared::nvim_config_view::NvimConfigEditor<B>>>,
}

impl<B: Hooks> Default for NvimWorkbenchState<B> {
    fn default() -> Self {
        Self {
            enabled: false,
            relative_line_numbers: false,
            init_lua: String::new(),
            plugins: Vec::new(),
            runtime: None,
            config_editor: None,
        }
    }
}

impl<B: Hooks> Workbench<B> {
    pub(super) fn load_nvim_setting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let init_reply = self.backend.setting("nvim_init_lua");
        crate::shared::backend::settle_in(
            self,
            window,
            cx,
            init_reply,
            |this, result, window, cx| {
                let mut config_changed = false;
                if let Ok(Some(code)) = result
                    && this.nvim.init_lua != code
                {
                    this.nvim.init_lua = code;
                    config_changed = true;
                }
                let plugins_reply = this.backend.setting("nvim_plugins");
                crate::shared::backend::settle_in(
                    this,
                    window,
                    cx,
                    plugins_reply,
                    move |this, result, window, cx| {
                        let mut config_changed = config_changed;
                        if let Ok(Some(json)) = result
                            && let Ok(plugins) =
                                serde_json::from_str::<Vec<crate::shared::nvim::NvimPlugin>>(&json)
                            && this.nvim.plugins != plugins
                        {
                            this.nvim.plugins = plugins;
                            config_changed = true;
                        }
                        let rel_reply = this.backend.setting("nvim_relative_line_numbers");
                        crate::shared::backend::settle_in(
                            this,
                            window,
                            cx,
                            rel_reply,
                            move |this, result, window, cx| {
                                if let Ok(Some(val)) = result {
                                    let enabled = val == "true";
                                    if this.nvim.relative_line_numbers != enabled {
                                        this.apply_nvim_relative_line_numbers(enabled, cx);
                                    }
                                }
                                let mode_reply = this.backend.setting("nvim_mode");
                                crate::shared::backend::settle_in(
                                    this,
                                    window,
                                    cx,
                                    mode_reply,
                                    move |this, result, window, cx| {
                                        if let Ok(Some(val)) = result {
                                            let enabled = val == "true";
                                            if this.nvim.enabled != enabled {
                                                this.apply_nvim_mode(enabled, window, cx);
                                            } else if enabled && config_changed {
                                                this.restart_nvim(window, cx);
                                            }
                                        } else if this.nvim.enabled && config_changed {
                                            this.restart_nvim(window, cx);
                                        }
                                    },
                                );
                            },
                        );
                    },
                );
            },
        );
    }

    /// Current Neovim user configuration (`init.lua` + Pure Lua plugins).
    pub(super) fn nvim_config(&self) -> crate::shared::nvim::NvimConfig {
        crate::shared::nvim::NvimConfig {
            init_lua: self.nvim.init_lua.clone(),
            plugins: self.nvim.plugins.clone(),
        }
    }

    pub(super) fn apply_nvim_runtime(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let runtime = self.nvim.runtime.clone();
        let rel = self.nvim.relative_line_numbers;
        for view in self.editing.open.values() {
            let rt = runtime.clone();
            view.editor.update(cx, |editor, cx| {
                editor.set_nvim(rt, window, cx);
                editor.set_relative_line_numbers(rel, cx);
            });
        }
        cx.notify();
    }

    pub(super) fn launch_nvim(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reply = self.backend.start_nvim(self.nvim_config());
        settle_in(self, window, cx, reply, |this, result, window, cx| {
            if !this.nvim.enabled {
                return;
            }
            match result {
                Ok(rt) => {
                    this.nvim.runtime = Some(rt);
                }
                Err(err) => {
                    this.nvim.enabled = false;
                    let save = this.backend.set_setting("nvim_mode", "false".into());
                    crate::shared::backend::settle(this, cx, save, |_, _, _| {});
                    notify(window, err, cx);
                }
            }
            this.apply_nvim_runtime(window, cx);
        });
    }

    /// Restarts the Neovim runtime with the latest `init.lua` and Pure Lua
    /// plugins if Neovim mode is currently enabled.
    pub fn restart_nvim(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.nvim.enabled {
            return;
        }
        self.nvim.runtime = None;
        self.apply_nvim_runtime(window, cx);
        self.launch_nvim(window, cx);
    }

    /// Saves `init.lua` on this device and restarts Neovim when enabled.
    pub fn save_nvim_init_lua(
        &mut self,
        code: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.nvim.init_lua = code.clone();
        let reply = self.backend.set_setting("nvim_init_lua", code);
        crate::shared::backend::settle(self, cx, reply, |_, _, _| {});
        self.restart_nvim(window, cx);
        notify(window, tr("nvim.saved_init"), cx);
    }

    /// Adds or replaces a single-file Pure Lua plugin module on this device
    /// and restarts Neovim when enabled.
    pub fn add_nvim_plugin(
        &mut self,
        name: String,
        code: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let name = name.trim().to_owned();
        if name.is_empty() || code.trim().is_empty() {
            notify(window, tr("nvim.plugin_invalid"), cx);
            return false;
        }
        self.install_nvim_plugin(
            crate::shared::nvim::NvimPlugin::single(name, code),
            window,
            cx,
        );
        true
    }

    /// Installs or updates a Pure Lua plugin package (single-file or ZIP) on
    /// this device and restarts Neovim when enabled.
    pub fn install_nvim_plugin(
        &mut self,
        plugin: crate::shared::nvim::NvimPlugin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let label = plugin.name.clone();
        let module = plugin.module.clone();
        let count = plugin.modules.len();
        if let Some(existing) = self.nvim.plugins.iter_mut().find(|p| p.name == plugin.name) {
            *existing = plugin;
        } else {
            self.nvim.plugins.push(plugin);
            self.nvim.plugins.sort_by(|a, b| a.name.cmp(&b.name));
        }
        if let Ok(json) = serde_json::to_string(&self.nvim.plugins) {
            let reply = self.backend.set_setting("nvim_plugins", json);
            crate::shared::backend::settle(self, cx, reply, |_, _, _| {});
        }
        self.restart_nvim(window, cx);
        if count > 1 {
            notify(
                window,
                tr_with(
                    "nvim.plugin_imported",
                    &[
                        ("name", &label),
                        ("module", &module),
                        ("count", &count.to_string()),
                    ],
                ),
                cx,
            );
        } else {
            notify(window, tr("nvim.plugin_added"), cx);
        }
        cx.notify();
    }

    /// Opens a file picker for a `.zip` archive of a Pure Lua Neovim plugin
    /// (such as a GitHub "Download ZIP" archive) and installs all `lua/**/*.lua`
    /// modules it contains.
    pub fn import_nvim_plugin_zip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let file = B::open_file(self, vec!["zip".into()], window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let Some((name, bytes)) = file.await else {
                return;
            };
            let parsed = crate::shared::nvim::NvimPlugin::from_zip(&name, &bytes);
            this.update_in(cx, |this, window, cx| match parsed {
                Ok(plugin) => this.install_nvim_plugin(plugin, window, cx),
                Err(err) => notify(window, err, cx),
            })
            .ok();
        })
        .detach();
    }

    /// Removes a Pure Lua plugin module by name on this device and restarts
    /// Neovim when enabled.
    pub fn remove_nvim_plugin(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.nvim.plugins.len();
        self.nvim.plugins.retain(|p| p.name != name);
        if self.nvim.plugins.len() == before {
            return;
        }
        if let Ok(json) = serde_json::to_string(&self.nvim.plugins) {
            let reply = self.backend.set_setting("nvim_plugins", json);
            crate::shared::backend::settle(self, cx, reply, |_, _, _| {});
        }
        self.restart_nvim(window, cx);
        notify(window, tr("nvim.plugin_removed"), cx);
        cx.notify();
    }

    /// Opens `init.lua` in the main editor area.
    pub fn open_nvim_init_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let initial = self.nvim.init_lua.clone();
        let view = cx.new(|cx| {
            crate::shared::nvim_config_view::NvimConfigEditor::new(
                this,
                crate::shared::nvim_config_view::NvimConfigTarget::InitLua,
                initial,
                window,
                cx,
            )
        });
        self.nvim.config_editor = Some(view);
        cx.notify();
    }

    /// Opens a Pure Lua plugin module in the main editor area (creating it on save
    /// if it does not exist yet).
    pub fn open_nvim_plugin_editor(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let name = name.trim().to_owned();
        if name.is_empty() {
            notify(window, tr("nvim.plugin_name_required"), cx);
            return false;
        }
        let initial = self
            .nvim
            .plugins
            .iter()
            .find(|p| p.name == name)
            .and_then(|p| p.single_code())
            .map(str::to_owned)
            .unwrap_or_default();
        let this = cx.entity().downgrade();
        let view = cx.new(|cx| {
            crate::shared::nvim_config_view::NvimConfigEditor::new(
                this,
                crate::shared::nvim_config_view::NvimConfigTarget::Plugin(name),
                initial,
                window,
                cx,
            )
        });
        self.nvim.config_editor = Some(view);
        cx.notify();
        true
    }

    /// Closes the main-area Neovim Lua editor and returns focus to the active document.
    pub fn close_nvim_config_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.nvim.config_editor = None;
        self.focus_active(window, cx);
        cx.notify();
    }

    pub(crate) fn set_import_status(
        &mut self,
        status: crate::shared::transfer::ImportStatus,
        cx: &mut Context<Self>,
    ) {
        self.import_status = status;
        if let Some(view) = self.settings_view.as_ref().and_then(|v| v.upgrade()) {
            view.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// Toggles Neovim mode on or off and persists the choice.
    pub fn toggle_nvim_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_nvim_mode(!self.nvim.enabled, window, cx);
    }

    /// Enables or disables Neovim mode, starting or stopping the WASI runtime
    /// and updating all open document editors.
    pub(super) fn apply_nvim_mode(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.nvim.enabled = enabled;
        if enabled {
            if self.nvim.runtime.is_none() {
                self.launch_nvim(window, cx);
            } else {
                self.apply_nvim_runtime(window, cx);
            }
        } else {
            self.nvim.runtime = None;
            self.apply_nvim_runtime(window, cx);
        }
    }

    pub fn set_nvim_mode(&mut self, enabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        let reply = self
            .backend
            .set_setting("nvim_mode", if enabled { "true" } else { "false" }.into());
        crate::shared::backend::settle(self, cx, reply, |_, _, _| {});
        self.apply_nvim_mode(enabled, window, cx);
    }

    pub(super) fn apply_nvim_relative_line_numbers(
        &mut self,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        self.nvim.relative_line_numbers = enabled;
        for view in self.editing.open.values() {
            view.editor.update(cx, |editor, cx| {
                editor.set_relative_line_numbers(enabled, cx);
            });
        }
        cx.notify();
    }

    /// Enables or disables relative line numbers in rendered editing for Neovim
    /// mode, persisting the setting on this device.
    pub fn set_nvim_relative_line_numbers(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let reply = self.backend.set_setting(
            "nvim_relative_line_numbers",
            if enabled { "true" } else { "false" }.into(),
        );
        crate::shared::backend::settle(self, cx, reply, |_, _, _| {});
        self.apply_nvim_relative_line_numbers(enabled, cx);
    }

    /// Handles workbench-level actions emitted from Neovim (`:w`, `<C-w>v`, `gt`, etc.).
    pub(crate) fn handle_nvim_action(
        &mut self,
        action: &crate::shared::nvim::NvimWorkbenchAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::shared::nvim::NvimWorkbenchAction;
        match action {
            NvimWorkbenchAction::Save => {}
            NvimWorkbenchAction::SaveAndClose | NvimWorkbenchAction::ClosePane => {
                self.run_command(crate::shared::commands::Command::ClosePane, window, cx)
            }
            NvimWorkbenchAction::Vsplit => {
                self.run_command(crate::shared::commands::Command::SplitRight, window, cx)
            }
            NvimWorkbenchAction::Hsplit => {
                self.run_command(crate::shared::commands::Command::SplitDown, window, cx)
            }
            NvimWorkbenchAction::NextPane
            | NvimWorkbenchAction::FocusRight
            | NvimWorkbenchAction::FocusDown => {
                self.run_command(crate::shared::commands::Command::FocusNextPane, window, cx)
            }
            NvimWorkbenchAction::FocusLeft | NvimWorkbenchAction::FocusUp => self.run_command(
                crate::shared::commands::Command::FocusPreviousPane,
                window,
                cx,
            ),
            NvimWorkbenchAction::NextTab => {
                self.run_command(crate::shared::commands::Command::NextTab, window, cx)
            }
            NvimWorkbenchAction::PrevTab => {
                self.run_command(crate::shared::commands::Command::PreviousTab, window, cx)
            }
            NvimWorkbenchAction::QuickOpen => {
                self.run_command(crate::shared::commands::Command::ShowCommands, window, cx)
            }
            NvimWorkbenchAction::SearchAll => self.run_command(
                crate::shared::commands::Command::SearchDocuments,
                window,
                cx,
            ),
            NvimWorkbenchAction::ToggleSidebar => self.run_command(
                crate::shared::commands::Command::ToggleLeftSidebar,
                window,
                cx,
            ),
        }
    }
}
