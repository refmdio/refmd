//! State management and async operations for [`GitSyncSettingsView`].

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use refmd_git::GitError;
use refmd_git::config::{
    Config, Data, HistoryEntry, RemoteTarget, Settings, credential_name, parse_remote_target,
    ssh_pubkey_credential_name,
};
use refmd_git::host::Host;
use refmd_git::merge::ConflictSide;
use refmd_git::protocol::Remote;
use refmd_git::sync::{
    ConflictDoc, PendingChange, SyncMode, SyncOptions, resolve_document_conflict, synchronize_with,
    try_inspect_workspace,
};

use super::format_timestamp;
use crate::i18n::{tr, tr_with};
use crate::shared::git_sync_targets::{TargetSelection, TargetTree, open_target_picker_dialog};
use crate::shared::model::ItemId;
use crate::shared::workbench::{Hooks, Workbench};

#[derive(Clone, Debug)]
pub(super) struct PendingHostKey {
    pub(super) algorithm: String,
    pub(super) fingerprint: String,
    pub(super) well_known_host: Option<String>,
}

pub(super) struct LoadedState {
    config: Config,
    configured: bool,
    has_secret: bool,
    ssh_public_key: Option<String>,
    commit_short: Option<String>,
    last_synced: Option<String>,
    tracked_count: usize,
    excluded_count: usize,
    pending_changes: Vec<PendingChange>,
    conflicts: Vec<ConflictDoc>,
    history: Vec<HistoryEntry>,
    tz_offset_minutes: i64,
}

fn parse_stored_data(value: serde_json::Value) -> Result<Data, GitError> {
    if value.is_null() || value.as_object().is_some_and(|map| map.is_empty()) {
        return Ok(Data::default());
    }
    serde_json::from_value(value)
        .map_err(|e| GitError::Host(format!("invalid git sync state: {e}")))
}

async fn load_workspace_state(
    host: &mut dyn Host,
    workspace: &str,
) -> Result<LoadedState, GitError> {
    let raw = host.data_get(workspace).await?;
    let data = parse_stored_data(raw)?;
    let configured = data.config.is_some();
    let config = data.config.clone().unwrap_or_else(|| Config {
        branch: "main".into(),
        ..Config::default()
    });
    let tz_offset_minutes = host.time_offset_minutes();
    let (tracked_count, pending_changes, conflicts) = if configured {
        let inspection = try_inspect_workspace(host, Some(&config), &data.state, workspace).await?;
        (
            inspection.tracked_count,
            inspection.changes,
            inspection.conflicts,
        )
    } else {
        (0, Vec::new(), Vec::new())
    };
    let commit_short = data
        .state
        .commit
        .as_deref()
        .map(|c| c.chars().take(7).collect());
    let last_synced = data
        .state
        .synced_at
        .or((data.state.time > 0).then_some(data.state.time))
        .map(|ts| format_timestamp(ts, tz_offset_minutes));
    let excluded_count = data.state.excluded.len();
    let has_secret = host
        .credential(&credential_name(workspace))
        .await?
        .is_some();
    let ssh_public_key = host
        .credential(&ssh_pubkey_credential_name(workspace))
        .await
        .ok()
        .flatten()
        .filter(|s| !s.trim().is_empty());
    Ok(LoadedState {
        config,
        configured,
        has_secret,
        ssh_public_key,
        commit_short,
        last_synced,
        tracked_count,
        excluded_count,
        pending_changes,
        conflicts,
        history: data.state.history,
        tz_offset_minutes,
    })
}

/// Native GPUI configuration & sync view mounted under Settings → Features → Git sync.
pub struct GitSyncSettingsView<B: Hooks> {
    pub(super) workbench: WeakEntity<Workbench<B>>,
    pub(super) workspace: Option<ItemId>,
    pub(super) url: Entity<InputState>,
    pub(super) branch: Entity<InputState>,
    pub(super) repo_folder: String,
    pub(super) selection: TargetSelection,
    pub(super) username: Entity<InputState>,
    pub(super) secret: Entity<InputState>,
    pub(super) host_key_fingerprint: Entity<InputState>,
    pub(super) commit_message: Entity<InputState>,
    pub(super) configured: bool,
    pub(super) has_secret: bool,
    pub(super) ssh_public_key: Option<String>,
    pub(super) pending_host_key: Option<PendingHostKey>,
    pub(super) commit_short: Option<String>,
    pub(super) last_synced: Option<String>,
    pub(super) tracked_count: usize,
    pub(super) excluded_count: usize,
    pub(super) pending_changes: Vec<PendingChange>,
    pub(super) conflicts: Vec<ConflictDoc>,
    pub(super) history: Vec<HistoryEntry>,
    pub(super) tz_offset_minutes: i64,
    pub(super) status: Option<(String, bool)>,
    pub(super) busy: bool,
    pub(super) loaded: bool,
    pub(super) last_sync_revision: u64,
    pub(super) inputs_dirty: bool,
    pub(super) applying_inputs: bool,
    pub(super) _subs: Vec<Subscription>,
}

impl<B: Hooks> GitSyncSettingsView<B> {
    pub fn new(
        workbench: WeakEntity<Workbench<B>>,
        workspace: Option<ItemId>,
        initial_host: Option<Box<dyn Host>>,
        initial_sync_revision: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let url =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://github.com/org/repo.git"));
        let branch = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("main");
            s.set_value("main", window, cx);
            s
        });
        let username = cx.new(|cx| InputState::new(window, cx));
        let secret = cx.new(|cx| InputState::new(window, cx).masked(true));
        let host_key_fingerprint =
            cx.new(|cx| InputState::new(window, cx).placeholder("SHA256:..."));
        let commit_message = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("git_sync.commit_message_placeholder"))
        });

        let url_sub = cx.subscribe_in(&url, window, |this, _, event, _, cx| {
            if matches!(event, InputEvent::Change) && !this.applying_inputs {
                this.inputs_dirty = true;
                this.pending_host_key = None;
                cx.notify();
            }
        });
        let branch_sub = cx.subscribe_in(&branch, window, |this, _, event, _, _| {
            if matches!(event, InputEvent::Change) && !this.applying_inputs {
                this.inputs_dirty = true;
            }
        });
        let username_sub = cx.subscribe_in(&username, window, |this, _, event, _, _| {
            if matches!(event, InputEvent::Change) && !this.applying_inputs {
                this.inputs_dirty = true;
            }
        });
        let host_key_sub =
            cx.subscribe_in(&host_key_fingerprint, window, |this, _, event, _, _| {
                if matches!(event, InputEvent::Change) && !this.applying_inputs {
                    this.inputs_dirty = true;
                }
            });

        let mut subs = vec![url_sub, branch_sub, username_sub, host_key_sub];
        if let Some(wb) = workbench.upgrade() {
            let wb_sub = cx.observe_in(&wb, window, |this, wb, window, cx| {
                let (current_ws, rev) = {
                    let wb_ref = wb.read(cx);
                    (wb_ref.workspace, wb_ref.sync_revision)
                };
                let ws_changed = current_ws != this.workspace;
                let rev_changed = rev != this.last_sync_revision;
                if !ws_changed && !rev_changed {
                    return;
                }
                this.last_sync_revision = rev;
                if ws_changed {
                    this.workspace = current_ws;
                    this.inputs_dirty = false;
                    this.pending_host_key = None;
                    this.status = None;
                    if let Some((ws, host)) = this.host(cx) {
                        this.reload_with_host(ws, host, true, window, cx);
                    } else {
                        this.configured = false;
                        this.has_secret = false;
                        this.ssh_public_key = None;
                        this.loaded = true;
                        cx.notify();
                    }
                } else if !this.busy
                    && let Some((ws, host)) = this.host(cx)
                {
                    let populate = !this.inputs_dirty;
                    this.reload_with_host(ws, host, populate, window, cx);
                }
            });
            subs.push(wb_sub);
        }
        let last_sync_revision = initial_sync_revision;

        let mut view = Self {
            workbench,
            workspace,
            url,
            branch,
            repo_folder: String::new(),
            selection: TargetSelection::all(),
            username,
            secret,
            host_key_fingerprint,
            commit_message,
            configured: false,
            has_secret: false,
            ssh_public_key: None,
            pending_host_key: None,
            commit_short: None,
            last_synced: None,
            tracked_count: 0,
            excluded_count: 0,
            pending_changes: Vec::new(),
            conflicts: Vec::new(),
            history: Vec::new(),
            tz_offset_minutes: 0,
            status: None,
            busy: false,
            loaded: false,
            last_sync_revision,
            inputs_dirty: false,
            applying_inputs: false,
            _subs: subs,
        };
        if let (Some(ws), Some(host)) = (workspace, initial_host) {
            view.reload_with_host(ws, host, true, window, cx);
        } else {
            view.loaded = true;
        }
        view
    }

    pub(super) fn reload_with_host(
        &mut self,
        ws: ItemId,
        mut host: Box<dyn Host>,
        populate_inputs: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ws_id = ws.encode();
        #[cfg(feature = "perf-harness")]
        let guard = crate::perf::track::begin_async();
        cx.spawn_in(window, async move |this, cx| {
            #[cfg(feature = "perf-harness")]
            let _guard = guard;
            let loaded = load_workspace_state(host.as_mut(), &ws_id).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match loaded {
                    Ok(state) => this.apply_loaded(state, populate_inputs, window, cx),
                    Err(err) => {
                        this.loaded = true;
                        this.status = Some((err.to_string(), true));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn host(&self, cx: &App) -> Option<(ItemId, Box<dyn Host>)> {
        let ws = self.workspace?;
        let wb = self.workbench.upgrade()?;
        let host = wb.read(cx).backend.git_sync_host(ws)?;
        Some((ws, host))
    }

    pub(super) fn is_ssh(&self, cx: &App) -> bool {
        let url = self.url.read(cx).value().to_string();
        let user = self.username.read(cx).value().to_string();
        matches!(
            parse_remote_target(&url, Some(&user)),
            Ok(RemoteTarget::Ssh(_))
        ) || url.trim_start().starts_with("ssh://")
            || url.trim_start().starts_with("git@")
    }

    pub(super) fn current_config(&self, cx: &App) -> Result<Config, String> {
        Config {
            url: self.url.read(cx).value().to_string(),
            branch: self.branch.read(cx).value().to_string(),
            folder: self.repo_folder.clone(),
            username: Some(self.username.read(cx).value().to_string()),
            host_key_fingerprint: Some(self.host_key_fingerprint.read(cx).value().to_string()),
            included_documents: self.selection.included_documents.clone(),
            included_folders: self.selection.included_folders.clone(),
        }
        .validated()
    }

    pub(super) fn target_tree(&self, cx: &App) -> TargetTree {
        let Some(ws) = self.workspace else {
            return TargetTree::default();
        };
        let Some(wb) = self.workbench.upgrade() else {
            return TargetTree::default();
        };
        TargetTree::from_documents(ws, &wb.read(cx).documents)
    }

    pub(super) fn open_target_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let tree = self.target_tree(cx);
        let initial = self.selection.clone();
        let this = cx.entity().downgrade();
        open_target_picker_dialog(
            tree,
            initial,
            move |selection, window, cx| {
                this.update(cx, |this, cx| {
                    this.apply_target_selection(selection, window, cx)
                })
                .ok();
            },
            window,
            cx,
        );
    }

    pub(super) fn apply_target_selection(
        &mut self,
        selection: TargetSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selection = selection;
        let Some((ws, mut host)) = self.host(cx) else {
            cx.notify();
            return;
        };
        let ws_id = ws.encode();
        if let Ok(config) = self.current_config(cx) {
            if self.busy {
                cx.notify();
                return;
            }
            let secret = self.secret.read(cx).value().to_string();
            self.busy = true;
            self.status = None;
            cx.notify();
            cx.spawn_in(window, async move |this, cx| {
                let res = Self::persist_config(host.as_mut(), &ws_id, &config, &secret).await;
                let state = if res.is_ok() {
                    load_workspace_state(host.as_mut(), &ws_id).await.ok()
                } else {
                    None
                };
                let _ = this.update_in(cx, |this, window, cx| {
                    this.busy = false;
                    match res {
                        Ok(wrote_secret) => {
                            if wrote_secret {
                                this.secret.update(cx, |s, cx| s.set_value("", window, cx));
                            }
                            if let Some(state) = state {
                                this.apply_loaded(state, true, window, cx);
                            }
                            this.status =
                                Some((tr("git_sync.status_targets_updated").to_string(), false));
                        }
                        Err(msg) => this.status = Some((msg, true)),
                    }
                    cx.notify();
                });
            })
            .detach();
        } else if self.configured {
            let draft_config = Config {
                included_documents: self.selection.included_documents.clone(),
                included_folders: self.selection.included_folders.clone(),
                ..Config::default()
            };
            cx.notify();
            cx.spawn_in(window, async move |this, cx| {
                let inspected = async {
                    let raw = host.data_get(&ws_id).await?;
                    let data = parse_stored_data(raw)?;
                    try_inspect_workspace(host.as_mut(), Some(&draft_config), &data.state, &ws_id)
                        .await
                }
                .await;
                let _ = this.update_in(cx, |this, _, cx| {
                    match inspected {
                        Ok(inspection) => {
                            this.tracked_count = inspection.tracked_count;
                            this.pending_changes = inspection.changes;
                            this.conflicts = inspection.conflicts;
                        }
                        Err(err) => {
                            this.status = Some((err.to_string(), true));
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        } else {
            cx.notify();
        }
    }

    pub(super) fn apply_loaded(
        &mut self,
        state: LoadedState,
        populate_inputs: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if populate_inputs {
            self.applying_inputs = true;
            self.url.update(cx, |s, cx| {
                s.set_value(state.config.url.clone(), window, cx)
            });
            let branch = if state.config.branch.is_empty() {
                "main".to_owned()
            } else {
                state.config.branch.clone()
            };
            self.branch
                .update(cx, |s, cx| s.set_value(branch, window, cx));
            self.repo_folder = state.config.folder.clone();
            self.selection = TargetSelection::from_config(&state.config);
            self.username.update(cx, |s, cx| {
                s.set_value(
                    state.config.username.clone().unwrap_or_default(),
                    window,
                    cx,
                )
            });
            self.host_key_fingerprint.update(cx, |s, cx| {
                s.set_value(
                    state
                        .config
                        .host_key_fingerprint
                        .clone()
                        .unwrap_or_default(),
                    window,
                    cx,
                )
            });
            self.applying_inputs = false;
            self.inputs_dirty = false;
        }
        self.configured = state.configured;
        self.has_secret = state.has_secret;
        self.ssh_public_key = state.ssh_public_key;
        self.commit_short = state.commit_short;
        self.last_synced = state.last_synced;
        self.tracked_count = state.tracked_count;
        self.excluded_count = state.excluded_count;
        self.pending_changes = state.pending_changes;
        self.conflicts = state.conflicts;
        self.history = state.history;
        self.tz_offset_minutes = state.tz_offset_minutes;
        self.loaded = true;
    }

    async fn persist_config(
        host: &mut dyn Host,
        ws_id: &str,
        config: &Config,
        secret: &str,
    ) -> Result<bool, String> {
        let raw = host.data_get(ws_id).await.map_err(|e| e.to_string())?;
        let mut data = parse_stored_data(raw).map_err(|e| e.to_string())?;
        let same_target = data.config.as_ref().is_some_and(|old| {
            old.url == config.url && old.branch == config.branch && old.folder == config.folder
        });
        if !same_target {
            data.state = Default::default();
        }
        data.config = Some(config.clone());
        host.data_set(ws_id, &serde_json::to_value(&data).expect("JSON"))
            .await
            .map_err(|e| e.to_string())?;
        let mut wrote_secret = false;
        if !secret.is_empty() {
            host.set_credential(&credential_name(ws_id), Some(secret))
                .await
                .map_err(|e| e.to_string())?;
            let _ = host
                .set_credential(&ssh_pubkey_credential_name(ws_id), None)
                .await;
            wrote_secret = true;
        }
        Ok(wrote_secret)
    }

    pub(super) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let config = match self.current_config(cx) {
            Ok(c) => c,
            Err(msg) => {
                self.status = Some((msg, true));
                cx.notify();
                return;
            }
        };
        let Some((ws, mut host)) = self.host(cx) else {
            return;
        };
        let secret = self.secret.read(cx).value().to_string();
        let ws_id = ws.encode();
        self.busy = true;
        self.status = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let res = Self::persist_config(host.as_mut(), &ws_id, &config, &secret).await;
            let state = if res.is_ok() {
                load_workspace_state(host.as_mut(), &ws_id).await.ok()
            } else {
                None
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match res {
                    Ok(wrote_secret) => {
                        if wrote_secret {
                            this.secret.update(cx, |s, cx| s.set_value("", window, cx));
                        }
                        if let Some(state) = state {
                            this.apply_loaded(state, true, window, cx);
                        }
                        this.status = Some((tr("git_sync.status_saved").to_string(), false));
                    }
                    Err(msg) => {
                        this.status = Some((msg, true));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn test_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let config = match self.current_config(cx) {
            Ok(c) => c,
            Err(msg) => {
                self.status = Some((msg, true));
                cx.notify();
                return;
            }
        };
        let Some((ws, mut host)) = self.host(cx) else {
            return;
        };
        let typed_secret = self.secret.read(cx).value().to_string();
        let ws_id = ws.encode();
        self.busy = true;
        self.status = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let secret = if !typed_secret.is_empty() {
                Ok(Some(typed_secret))
            } else {
                host.credential(&credential_name(&ws_id)).await
            };
            let outcome = match secret {
                Ok(secret) => match Remote::from_config(&config, secret) {
                    Ok(mut remote) => remote.branch(host.as_mut(), &config.branch).await,
                    Err(err) => Err(err),
                },
                Err(err) => Err(err),
            };
            let _ = this.update_in(cx, |this, _, cx| {
                this.busy = false;
                match outcome {
                    Ok((Some(oid), _)) => {
                        this.pending_host_key = None;
                        let short: String = oid.to_hex().chars().take(7).collect();
                        this.status = Some((
                            tr_with(
                                "git_sync.status_connected_at",
                                &[("branch", &config.branch), ("commit", &short)],
                            )
                            .to_string(),
                            false,
                        ));
                    }
                    Ok((None, _)) => {
                        this.pending_host_key = None;
                        this.status = Some((
                            tr_with(
                                "git_sync.status_connected_new_branch",
                                &[("branch", &config.branch)],
                            )
                            .to_string(),
                            false,
                        ));
                    }
                    Err(GitError::UntrustedHostKey {
                        algorithm,
                        fingerprint,
                        well_known_host,
                    }) => {
                        let msg = GitError::UntrustedHostKey {
                            algorithm: algorithm.clone(),
                            fingerprint: fingerprint.clone(),
                            well_known_host: well_known_host.clone(),
                        }
                        .to_string();
                        this.pending_host_key = Some(PendingHostKey {
                            algorithm,
                            fingerprint,
                            well_known_host,
                        });
                        this.status = Some((msg, true));
                    }
                    Err(err) => {
                        this.status = Some((err.to_string(), true));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn run_sync(&mut self, mode: SyncMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let config = match self.current_config(cx) {
            Ok(c) => c,
            Err(msg) => {
                self.status = Some((msg, true));
                cx.notify();
                return;
            }
        };
        let Some((ws, mut host)) = self.host(cx) else {
            return;
        };
        let secret = self.secret.read(cx).value().to_string();
        let commit_msg = self.commit_message.read(cx).value().trim().to_owned();
        let ws_id = ws.encode();
        self.busy = true;
        self.status = Some((tr("git_sync.syncing").to_string(), false));
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let saved = Self::persist_config(host.as_mut(), &ws_id, &config, &secret).await;
            let outcome = match saved {
                Ok(wrote_secret) => {
                    let opts = SyncOptions {
                        mode,
                        commit_message: (!commit_msg.is_empty()).then_some(commit_msg),
                    };
                    let settings = Settings::default();
                    let sync_res = synchronize_with(host.as_mut(), &settings, &ws_id, opts).await;
                    let state = load_workspace_state(host.as_mut(), &ws_id).await.ok();
                    Ok((wrote_secret, sync_res, state))
                }
                Err(msg) => Err(msg),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match outcome {
                    Err(msg) => this.status = Some((msg, true)),
                    Ok((wrote_secret, sync_res, state)) => {
                        if wrote_secret {
                            this.secret.update(cx, |s, cx| s.set_value("", window, cx));
                        }
                        this.inputs_dirty = false;
                        if let Some(state) = state {
                            this.apply_loaded(state, false, window, cx);
                        }
                        match sync_res {
                            Ok(done) => {
                                this.pending_host_key = None;
                                if done.pushed.is_some() {
                                    this.commit_message
                                        .update(cx, |s, cx| s.set_value("", window, cx));
                                }
                                let is_warn =
                                    !done.conflicts.is_empty() || done.push_held_for_conflicts;
                                this.status = Some((done.summary(), is_warn));
                            }
                            Err(GitError::UntrustedHostKey {
                                algorithm,
                                fingerprint,
                                well_known_host,
                            }) => {
                                let msg = GitError::UntrustedHostKey {
                                    algorithm: algorithm.clone(),
                                    fingerprint: fingerprint.clone(),
                                    well_known_host: well_known_host.clone(),
                                }
                                .to_string();
                                this.pending_host_key = Some(PendingHostKey {
                                    algorithm,
                                    fingerprint,
                                    well_known_host,
                                });
                                this.status = Some((msg, true));
                            }
                            Err(err) => {
                                this.status = Some((err.to_string(), true));
                            }
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn generate_ssh_key(
        &mut self,
        algorithm: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let Some((ws, mut host)) = self.host(cx) else {
            return;
        };
        let ws_id = ws.encode();
        self.busy = true;
        self.status = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let res = async {
                let generated = host.ssh_keygen(algorithm, "refmd").await?;
                host.set_credential(&credential_name(&ws_id), Some(&generated.private_key))
                    .await?;
                host.set_credential(
                    &ssh_pubkey_credential_name(&ws_id),
                    Some(&generated.public_key),
                )
                .await?;
                Ok::<_, GitError>(generated)
            }
            .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match res {
                    Ok(gen_key) => {
                        this.secret.update(cx, |s, cx| s.set_value("", window, cx));
                        this.has_secret = true;
                        this.ssh_public_key = Some(gen_key.public_key);
                        this.status = Some((
                            tr_with(
                                "git_sync.status_ssh_key_generated",
                                &[
                                    ("algorithm", &gen_key.algorithm),
                                    ("fingerprint", &gen_key.fingerprint),
                                ],
                            )
                            .to_string(),
                            false,
                        ));
                    }
                    Err(err) => this.status = Some((err.to_string(), true)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn trust_pending_host_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_host_key.take() else {
            return;
        };
        let fp = pending.fingerprint.clone();
        self.host_key_fingerprint
            .update(cx, |s, cx| s.set_value(fp.clone(), window, cx));
        self.save(window, cx);
        self.status = Some((
            tr_with("git_sync.status_host_trusted", &[("fingerprint", &fp)]).to_string(),
            false,
        ));
        cx.notify();
    }

    pub(super) fn resolve_conflict(
        &mut self,
        doc_id: String,
        title: String,
        side: ConflictSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let Some((ws, mut host)) = self.host(cx) else {
            return;
        };
        let ws_id = ws.encode();
        self.busy = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let res = resolve_document_conflict(host.as_mut(), &doc_id, side).await;
            let state = load_workspace_state(host.as_mut(), &ws_id).await.ok();
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                if let Some(state) = state {
                    this.apply_loaded(state, false, window, cx);
                }
                match res {
                    Ok(_) => {
                        let chosen = match side {
                            ConflictSide::Ours => "RefMD",
                            ConflictSide::Theirs => "Git",
                        };
                        this.status = Some((
                            tr_with(
                                "git_sync.status_conflict_resolved",
                                &[("title", &title), ("side", chosen)],
                            )
                            .to_string(),
                            false,
                        ));
                    }
                    Err(err) => this.status = Some((err.to_string(), true)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn forget_secret(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some((ws, mut host)) = self.host(cx) else {
            return;
        };
        let ws_id = ws.encode();
        self.busy = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let res = async {
                host.set_credential(&credential_name(&ws_id), None).await?;
                let _ = host
                    .set_credential(&ssh_pubkey_credential_name(&ws_id), None)
                    .await;
                Ok::<_, GitError>(())
            }
            .await;
            let _ = this.update_in(cx, |this, _, cx| {
                this.busy = false;
                match res {
                    Ok(()) => {
                        this.has_secret = false;
                        this.ssh_public_key = None;
                        this.status =
                            Some((tr("git_sync.status_secret_deleted").to_string(), false));
                    }
                    Err(err) => this.status = Some((err.to_string(), true)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn reexport_excluded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some((ws, mut host)) = self.host(cx) else {
            return;
        };
        let ws_id = ws.encode();
        self.busy = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let res = async {
                let raw = host.data_get(&ws_id).await?;
                let mut data = parse_stored_data(raw)?;
                let count = data.state.excluded.len();
                data.state.excluded.clear();
                host.data_set(&ws_id, &serde_json::to_value(&data).expect("JSON"))
                    .await?;
                Ok::<_, GitError>(count)
            }
            .await;
            let state = load_workspace_state(host.as_mut(), &ws_id).await.ok();
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                if let Some(state) = state {
                    this.apply_loaded(state, false, window, cx);
                }
                match res {
                    Ok(count) => {
                        let count_s = count.to_string();
                        this.status = Some((
                            tr_with("git_sync.status_reexported", &[("count", &count_s)])
                                .to_string(),
                            false,
                        ));
                    }
                    Err(err) => this.status = Some((err.to_string(), true)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn open_doc(&self, doc_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, res_s)) = doc_id.split_once('.')
            && let Some(res_id) = ItemId::decode(res_s)
        {
            window.close_all_dialogs(cx);
            self.workbench
                .update(cx, |wb, cx| wb.open_document(res_id, window, cx))
                .ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use refmd_git::GitError;
    use refmd_git::config::Config;
    use refmd_git::host::{
        HostFuture, HttpRequest, HttpResponse, SshExecRequest, SshExecResponse, SshKeygenResult,
    };
    use serde_json::{Value, json};

    use super::GitSyncSettingsView;
    use crate::shared::panels::git_sync::{AppGitHost, GitSyncTransport};
    use crate::testing::TestBackend;

    struct FakeGitTransport {
        data_get_result: Result<Value, String>,
        data_set_calls: usize,
    }

    impl GitSyncTransport for FakeGitTransport {
        fn engine_call<'a>(
            &'a mut self,
            method: &'static str,
            _params: Value,
        ) -> HostFuture<'a, Value> {
            match method {
                "data.get" => {
                    let res = self.data_get_result.clone().map_err(GitError::Host);
                    Box::pin(async move { res })
                }
                "data.set" => {
                    self.data_set_calls += 1;
                    Box::pin(async { Ok(Value::Null) })
                }
                _ => Box::pin(async { Ok(Value::Null) }),
            }
        }

        fn fetch<'a>(&'a mut self, _: &'a HttpRequest) -> HostFuture<'a, HttpResponse> {
            Box::pin(async { Err(GitError::Unsupported("fetch".into())) })
        }

        fn ssh_exec<'a>(&'a mut self, _: &'a SshExecRequest) -> HostFuture<'a, SshExecResponse> {
            Box::pin(async { Err(GitError::Unsupported("ssh".into())) })
        }

        fn ssh_keygen<'a>(&'a mut self, _: &'a str, _: &'a str) -> HostFuture<'a, SshKeygenResult> {
            Box::pin(async { Err(GitError::Unsupported("keygen".into())) })
        }
    }

    #[test]
    fn persist_config_refuses_to_overwrite_baseline_when_data_get_fails_or_is_corrupt() {
        let cfg = Config {
            url: "https://example.com/repo.git".into(),
            branch: "main".into(),
            ..Config::default()
        };

        // 1. data_get returns Err -> must return Err and NOT call data_set.
        let mut host = AppGitHost(FakeGitTransport {
            data_get_result: Err("storage unavailable".into()),
            data_set_calls: 0,
        });
        let res = futures::executor::block_on(GitSyncSettingsView::<TestBackend>::persist_config(
            &mut host, "ws1", &cfg, "",
        ));
        assert!(res.is_err(), "persist_config must propagate data_get error");
        assert_eq!(
            host.0.data_set_calls, 0,
            "persist_config must not overwrite baseline state when data_get fails"
        );

        // 2. data_get returns corrupt/non-object JSON -> must return Err and NOT call data_set.
        let mut host = AppGitHost(FakeGitTransport {
            data_get_result: Ok(json!({"state": "not-an-object"})),
            data_set_calls: 0,
        });
        let res = futures::executor::block_on(GitSyncSettingsView::<TestBackend>::persist_config(
            &mut host, "ws1", &cfg, "",
        ));
        assert!(res.is_err(), "persist_config must reject corrupt data");
        assert_eq!(
            host.0.data_set_calls, 0,
            "persist_config must not overwrite baseline state when stored data is corrupt"
        );

        // 3. data_get returns Value::Null (uninitialized) -> succeeds and writes config.
        let mut host = AppGitHost(FakeGitTransport {
            data_get_result: Ok(Value::Null),
            data_set_calls: 0,
        });
        let res = futures::executor::block_on(GitSyncSettingsView::<TestBackend>::persist_config(
            &mut host, "ws1", &cfg, "",
        ));
        assert!(
            res.is_ok(),
            "persist_config should initialize from Null: {res:?}"
        );
        assert_eq!(host.0.data_set_calls, 1);
    }
}
