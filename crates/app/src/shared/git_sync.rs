//! Built-in Git synchronization feature (`FeatureId::GitSync`).
//!
//! Provides a unified [`AppGitHost`] adapter over [`GitSyncTransport`] (shared
//! across Desktop and Web), the native GPUI Settings → Features → Git sync view
//! ([`GitSyncSettingsView`]), and command-palette quick sync.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_git_sync::GitError;
use refmd_git_sync::config::{
    Config, Data, HistoryEntry, RemoteTarget, Settings, credential_name, parse_remote_target,
    ssh_pubkey_credential_name,
};
use refmd_git_sync::host::{
    DocumentInfo, FolderInfo, Host, HostFuture, HttpRequest, HttpResponse, SshExecRequest,
    SshExecResponse, SshKeygenResult,
};
use refmd_git_sync::merge::ConflictSide;
use refmd_git_sync::protocol::Remote;
use refmd_git_sync::sync::{
    ConflictDoc, PendingChange, SyncMode, SyncOptions, inspect_workspace,
    resolve_document_conflict, synchronize, synchronize_with,
};
use serde_json::{Value, json};

use crate::i18n::{tr, tr_with};
use crate::shared::git_sync_targets::{
    TargetSelection, TargetTree, open_target_picker_dialog, tree_button_icon,
};
use crate::shared::model::ItemId;
use crate::shared::workbench::{Hooks, Workbench, notify};

/// Workspace data & device credential namespace used by the built-in Git sync
/// feature. Kept as `"org.refmd.git"` so existing workspaces preserve their
/// saved Git repository configuration, sync state, and credentials.
pub const GIT_SYNC_DATA_KEY: &str = "org.refmd.git";

const MAX_SHOWN_CHANGES: usize = 20;
const MAX_SHOWN_HISTORY: usize = 10;

/// Platform transport backing [`AppGitHost`].
///
/// Desktop implements this directly over `Engine`, `refmd_engine::session::fetch`,
/// and `refmd_git_transport`; Web implements it over the engine worker bridge
/// and the on-demand `git-transport-worker` (zero-knowledge `/api/git-relay`).
pub trait GitSyncTransport: 'static {
    fn engine_call<'a>(&'a mut self, method: &'static str, params: Value) -> HostFuture<'a, Value>;

    fn fetch<'a>(&'a mut self, request: &'a HttpRequest) -> HostFuture<'a, HttpResponse>;

    fn ssh_exec<'a>(&'a mut self, request: &'a SshExecRequest) -> HostFuture<'a, SshExecResponse>;

    fn ssh_keygen<'a>(
        &'a mut self,
        algorithm: &'a str,
        comment: &'a str,
    ) -> HostFuture<'a, SshKeygenResult>;

    fn notify(&mut self, _title: &str, _body: &str) {}
}

/// Shared [`refmd_git_sync::Host`] implementation delegating storage and
/// network calls to a platform [`GitSyncTransport`].
pub struct AppGitHost<T: GitSyncTransport>(pub T);

impl<T: GitSyncTransport> Host for AppGitHost<T> {
    fn documents<'a>(
        &'a mut self,
        workspace: Option<&'a str>,
    ) -> HostFuture<'a, Vec<DocumentInfo>> {
        let params = match workspace {
            Some(ws) => json!({ "workspace": ws }),
            None => json!({}),
        };
        Box::pin(async move {
            let value = self.0.engine_call("documents.list", params).await?;
            serde_json::from_value(value).map_err(|e| GitError::Host(e.to_string()))
        })
    }

    fn document_text<'a>(&'a mut self, document: &'a str) -> HostFuture<'a, String> {
        let params = json!({ "document": document });
        Box::pin(async move {
            let value = self.0.engine_call("document.get", params).await?;
            Ok(value["text"].as_str().unwrap_or_default().to_owned())
        })
    }

    fn folders<'a>(&'a mut self, workspace: &'a str) -> HostFuture<'a, Option<Vec<FolderInfo>>> {
        let params = json!({ "workspace": workspace });
        Box::pin(async move {
            match self.0.engine_call("folders.list", params).await {
                Ok(value) => serde_json::from_value(value)
                    .map(Some)
                    .map_err(|e| GitError::Host(e.to_string())),
                Err(GitError::Unsupported(_)) => Ok(None),
                Err(err) => Err(err),
            }
        })
    }

    fn create_folder<'a>(
        &'a mut self,
        workspace: &'a str,
        parent: Option<&'a str>,
        title: &'a str,
    ) -> HostFuture<'a, String> {
        let params = json!({
            "workspace": workspace,
            "title": title,
            "parent": parent,
        });
        Box::pin(async move {
            let value = self.0.engine_call("folder.create", params).await?;
            value["folder"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| GitError::Host("folder.create missing folder id".into()))
        })
    }

    fn create_document<'a>(
        &'a mut self,
        workspace: &'a str,
        parent: Option<&'a str>,
        title: &'a str,
        text: &'a str,
    ) -> HostFuture<'a, String> {
        let params = json!({
            "workspace": workspace,
            "title": title,
            "parent": parent,
            "text": text,
        });
        Box::pin(async move {
            let value = self.0.engine_call("document.create", params).await?;
            value["document"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| GitError::Host("document.create missing document id".into()))
        })
    }

    fn edit_document<'a>(
        &'a mut self,
        document: &'a str,
        start: usize,
        end: usize,
        insert: &'a str,
    ) -> HostFuture<'a, ()> {
        let params = json!({
            "document": document,
            "start": start,
            "end": end,
            "insert": insert,
        });
        Box::pin(async move {
            let _ = self.0.engine_call("document.edit", params).await?;
            Ok(())
        })
    }

    fn data_get<'a>(&'a mut self, workspace: &'a str) -> HostFuture<'a, Value> {
        let params = json!({ "place": { "workspace": workspace } });
        Box::pin(async move { self.0.engine_call("data.get", params).await })
    }

    fn data_set<'a>(&'a mut self, workspace: &'a str, value: &'a Value) -> HostFuture<'a, ()> {
        let params = json!({
            "place": { "workspace": workspace },
            "value": value,
        });
        Box::pin(async move {
            let _ = self.0.engine_call("data.set", params).await?;
            Ok(())
        })
    }

    fn fetch<'a>(&'a mut self, request: &'a HttpRequest) -> HostFuture<'a, HttpResponse> {
        self.0.fetch(request)
    }

    fn ssh_exec<'a>(&'a mut self, request: &'a SshExecRequest) -> HostFuture<'a, SshExecResponse> {
        self.0.ssh_exec(request)
    }

    fn ssh_keygen<'a>(
        &'a mut self,
        algorithm: &'a str,
        comment: &'a str,
    ) -> HostFuture<'a, SshKeygenResult> {
        self.0.ssh_keygen(algorithm, comment)
    }

    fn credential<'a>(&'a mut self, name: &'a str) -> HostFuture<'a, Option<String>> {
        let params = json!({ "name": name });
        Box::pin(async move {
            let value = self.0.engine_call("credentials.get", params).await?;
            Ok(value.as_str().map(str::to_owned))
        })
    }

    fn set_credential<'a>(
        &'a mut self,
        name: &'a str,
        value: Option<&'a str>,
    ) -> HostFuture<'a, ()> {
        let params = json!({ "name": name, "value": value });
        Box::pin(async move {
            let _ = self.0.engine_call("credentials.set", params).await?;
            Ok(())
        })
    }

    fn notify<'a>(&'a mut self, title: &'a str, body: &'a str) -> HostFuture<'a, ()> {
        self.0.notify(title, body);
        Box::pin(async { Ok(()) })
    }

    fn now(&mut self) -> Option<i64> {
        Some(now_secs())
    }

    fn time_offset_minutes(&mut self) -> i64 {
        crate::shared::plugins::template::local_offset_minutes(now_secs().saturating_mul(1000))
    }
}

fn now_secs() -> i64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }
    #[cfg(target_arch = "wasm32")]
    {
        (js_sys::Date::now() / 1000.0) as i64
    }
}

/// Formats a Unix timestamp (seconds) as `YYYY-MM-DD HH:MM` in local time.
fn format_timestamp(unix_secs: i64, tz_offset_minutes: i64) -> String {
    let local = unix_secs.saturating_add(tz_offset_minutes.saturating_mul(60));
    let days = local.div_euclid(86_400);
    let secs_of_day = local.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let (year, m, d) = refmd_model::civil_from_days(days);
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{minute:02}")
}

/// Triggers an immediate Git synchronization for the active workspace from the
/// command palette or ribbon.
pub fn run_quick_sync<B: Hooks>(
    workbench: &mut Workbench<B>,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    if !workbench.features.git_sync || workbench.is_guest() {
        return;
    }
    let Some(workspace) = workbench.workspace else {
        notify(window, tr("git_sync.open_workspace_hint"), cx);
        return;
    };
    let Some(mut host) = workbench.backend.git_sync_host(workspace) else {
        notify(window, tr("git_sync.unavailable"), cx);
        return;
    };
    let ws_id = workspace.encode();
    notify(window, tr("git_sync.syncing"), cx);
    cx.spawn_in(window, async move |this, cx| {
        let settings = Settings::default();
        let outcome = synchronize(host.as_mut(), &settings, &ws_id).await;
        let _ = this.update_in(cx, |_, window, cx| match outcome {
            Ok(done) => notify(window, done.summary(), cx),
            Err(GitError::NotConfigured) => {
                notify(window, tr("git_sync.state_unconfigured"), cx);
            }
            Err(err) => notify(window, err.to_string(), cx),
        });
    })
    .detach();
}

#[derive(Clone, Debug)]
struct PendingHostKey {
    algorithm: String,
    fingerprint: String,
    well_known_host: Option<String>,
}

struct LoadedState {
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

async fn load_workspace_state(
    host: &mut dyn Host,
    workspace: &str,
) -> Result<LoadedState, GitError> {
    let raw = host.data_get(workspace).await?;
    let data: Data = serde_json::from_value(raw).unwrap_or_default();
    let configured = data.config.is_some();
    let config = data.config.clone().unwrap_or_else(|| Config {
        branch: "main".into(),
        ..Config::default()
    });
    let tz_offset_minutes = host.time_offset_minutes();
    let inspection = inspect_workspace(host, Some(&config), &data.state, workspace).await;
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
    let tracked_count = inspection.tracked_count;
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
        pending_changes: inspection.changes,
        conflicts: inspection.conflicts,
        history: data.state.history,
        tz_offset_minutes,
    })
}

/// Native GPUI configuration & sync view mounted under Settings → Features → Git sync.
pub struct GitSyncSettingsView<B: Hooks> {
    workbench: WeakEntity<Workbench<B>>,
    workspace: Option<ItemId>,
    url: Entity<InputState>,
    branch: Entity<InputState>,
    repo_folder: String,
    selection: TargetSelection,
    username: Entity<InputState>,
    secret: Entity<InputState>,
    host_key_fingerprint: Entity<InputState>,
    commit_message: Entity<InputState>,
    configured: bool,
    has_secret: bool,
    ssh_public_key: Option<String>,
    pending_host_key: Option<PendingHostKey>,
    commit_short: Option<String>,
    last_synced: Option<String>,
    tracked_count: usize,
    excluded_count: usize,
    pending_changes: Vec<PendingChange>,
    conflicts: Vec<ConflictDoc>,
    history: Vec<HistoryEntry>,
    tz_offset_minutes: i64,
    status: Option<(String, bool)>,
    busy: bool,
    loaded: bool,
    last_sync_revision: u64,
    inputs_dirty: bool,
    applying_inputs: bool,
    _subs: Vec<Subscription>,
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

    fn reload_with_host(
        &mut self,
        ws: ItemId,
        mut host: Box<dyn Host>,
        populate_inputs: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ws_id = ws.encode();
        cx.spawn_in(window, async move |this, cx| {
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

    fn host(&self, cx: &App) -> Option<(ItemId, Box<dyn Host>)> {
        let ws = self.workspace?;
        let wb = self.workbench.upgrade()?;
        let host = wb.read(cx).backend.git_sync_host(ws)?;
        Some((ws, host))
    }

    fn is_ssh(&self, cx: &App) -> bool {
        let url = self.url.read(cx).value().to_string();
        let user = self.username.read(cx).value().to_string();
        matches!(
            parse_remote_target(&url, Some(&user)),
            Ok(RemoteTarget::Ssh(_))
        ) || url.trim_start().starts_with("ssh://")
            || url.trim_start().starts_with("git@")
    }

    fn current_config(&self, cx: &App) -> Result<Config, String> {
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

    fn target_tree(&self, cx: &App) -> TargetTree {
        let Some(ws) = self.workspace else {
            return TargetTree::default();
        };
        let Some(wb) = self.workbench.upgrade() else {
            return TargetTree::default();
        };
        TargetTree::from_documents(ws, &wb.read(cx).documents)
    }

    fn open_target_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn apply_target_selection(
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
        } else {
            let draft_config = Config {
                included_documents: self.selection.included_documents.clone(),
                included_folders: self.selection.included_folders.clone(),
                ..Config::default()
            };
            cx.notify();
            cx.spawn_in(window, async move |this, cx| {
                let data: Data = host
                    .data_get(&ws_id)
                    .await
                    .ok()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                let inspection =
                    inspect_workspace(host.as_mut(), Some(&draft_config), &data.state, &ws_id)
                        .await;
                let _ = this.update_in(cx, |this, _, cx| {
                    this.tracked_count = inspection.tracked_count;
                    this.pending_changes = inspection.changes;
                    this.conflicts = inspection.conflicts;
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn apply_loaded(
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
        let mut data: Data = host
            .data_get(ws_id)
            .await
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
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

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn test_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn run_sync(&mut self, mode: SyncMode, window: &mut Window, cx: &mut Context<Self>) {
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

    fn generate_ssh_key(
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

    fn trust_pending_host_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn resolve_conflict(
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

    fn forget_secret(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn reexport_excluded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                let mut data: Data =
                    serde_json::from_value(host.data_get(&ws_id).await?).unwrap_or_default();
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

    fn open_doc(&self, doc_id: &str, window: &mut Window, cx: &mut Context<Self>) {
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

fn field_row(label: impl Into<SharedString>, input: Entity<InputState>, cx: &App) -> AnyElement {
    v_flex()
        .gap_1()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().muted_foreground)
                .child(label.into()),
        )
        .child(Input::new(&input).small())
        .into_any_element()
}

impl<B: Hooks> Render for GitSyncSettingsView<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        if self.workspace.is_none() {
            return div()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(tr("git_sync.open_workspace_hint"))
                .into_any_element();
        }

        let is_ssh = self.is_ssh(cx);
        let state_badge = if !self.conflicts.is_empty() {
            (tr("git_sync.state_conflicts"), theme.danger)
        } else if self.configured && self.commit_short.is_some() {
            (tr("git_sync.state_connected"), theme.success)
        } else if self.configured {
            (tr("git_sync.state_configured"), theme.accent_foreground)
        } else {
            (tr("git_sync.state_unconfigured"), theme.muted_foreground)
        };

        let mut root = v_flex().gap_4().child(
            v_flex()
                .gap_1()
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(tr("git_sync.title")),
                        )
                        .child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded(rems(0.375))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .bg(theme.secondary)
                                .text_color(state_badge.1)
                                .child(state_badge.0),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(tr("git_sync.intro")),
                ),
        );

        // Status banner
        if let Some((msg, is_error)) = &self.status {
            root = root.child(
                div()
                    .px_3()
                    .py_2()
                    .rounded(rems(0.375))
                    .border_1()
                    .border_color(if *is_error {
                        theme.danger
                    } else {
                        theme.border
                    })
                    .bg(if *is_error {
                        theme.danger.opacity(0.08)
                    } else {
                        theme.secondary
                    })
                    .text_xs()
                    .text_color(if *is_error {
                        theme.danger
                    } else {
                        theme.foreground
                    })
                    .child(msg.clone()),
            );
        }

        // Summary metrics bar
        if self.configured {
            let mut summary = h_flex()
                .flex_wrap()
                .gap_4()
                .text_xs()
                .text_color(theme.muted_foreground);
            if let Some(commit) = &self.commit_short {
                summary = summary.child(format!("HEAD {commit}"));
            }
            if let Some(last) = &self.last_synced {
                summary = summary.child(format!("{}: {last}", tr("git_sync.last_synced")));
            }
            summary = summary
                .child(format!(
                    "{}: {}",
                    tr("git_sync.tracked"),
                    self.tracked_count
                ))
                .child(format!(
                    "{}: {}",
                    tr("git_sync.pending"),
                    self.pending_changes.len()
                ));
            if self.excluded_count > 0 {
                summary = summary.child(format!(
                    "{}: {}",
                    tr("git_sync.excluded"),
                    self.excluded_count
                ));
            }
            root = root.child(summary);
        }

        // Quick sync controls
        root = root.child(
            v_flex()
                .gap_2()
                .child(field_row(
                    tr("git_sync.commit_message"),
                    self.commit_message.clone(),
                    cx,
                ))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Button::new("git-sync-now")
                                .primary()
                                .small()
                                .disabled(self.busy)
                                .label(tr("git_sync.sync_now"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.run_sync(SyncMode::Both, window, cx)
                                })),
                        )
                        .child(
                            Button::new("git-sync-pull")
                                .outline()
                                .small()
                                .disabled(self.busy)
                                .label(tr("git_sync.pull_only"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.run_sync(SyncMode::PullOnly, window, cx)
                                })),
                        )
                        .child(
                            Button::new("git-sync-push")
                                .outline()
                                .small()
                                .disabled(self.busy)
                                .label(tr("git_sync.push_only"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.run_sync(SyncMode::PushOnly, window, cx)
                                })),
                        )
                        .child(
                            Button::new("git-sync-test")
                                .ghost()
                                .small()
                                .disabled(self.busy)
                                .label(tr("git_sync.test_connection"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.test_connection(window, cx)
                                })),
                        ),
                ),
        );

        // TOFU pending SSH host key approval
        if let Some(pending) = &self.pending_host_key {
            let mut card = v_flex()
                .gap_2()
                .p_3()
                .rounded(rems(0.5))
                .border_1()
                .border_color(theme.warning)
                .bg(theme.warning.opacity(0.08))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr("git_sync.host_verify_title")),
                )
                .child(
                    div()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .child(format!("{} {}", pending.algorithm, pending.fingerprint)),
                );
            if let Some(host_label) = &pending.well_known_host {
                card = card.child(
                    div()
                        .text_xs()
                        .text_color(theme.success)
                        .child(format!("{}: {host_label}", tr("git_sync.host_well_known"))),
                );
            }
            card = card.child(
                Button::new("git-trust-host")
                    .primary()
                    .small()
                    .disabled(self.busy)
                    .label(tr("git_sync.trust_host"))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.trust_pending_host_key(window, cx)),
                    ),
            );
            root = root.child(card);
        }

        // Unresolved conflicts
        if !self.conflicts.is_empty() {
            let mut list = v_flex()
                .gap_2()
                .p_3()
                .rounded(rems(0.5))
                .border_1()
                .border_color(theme.danger)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.danger)
                        .child(tr("git_sync.section_conflicts")),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(tr("git_sync.conflicts_hint")),
                );
            for (idx, conflict) in self.conflicts.iter().enumerate() {
                let doc_ours = conflict.document.clone();
                let title_ours = conflict.title.clone();
                let doc_theirs = conflict.document.clone();
                let title_theirs = conflict.title.clone();
                let doc_open = conflict.document.clone();
                list = list.child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .child(conflict.path.clone()),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new(("git-ours", idx))
                                        .outline()
                                        .xsmall()
                                        .disabled(self.busy)
                                        .label(tr("git_sync.keep_refmd"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.resolve_conflict(
                                                doc_ours.clone(),
                                                title_ours.clone(),
                                                ConflictSide::Ours,
                                                window,
                                                cx,
                                            )
                                        })),
                                )
                                .child(
                                    Button::new(("git-theirs", idx))
                                        .outline()
                                        .xsmall()
                                        .disabled(self.busy)
                                        .label(tr("git_sync.keep_git"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.resolve_conflict(
                                                doc_theirs.clone(),
                                                title_theirs.clone(),
                                                ConflictSide::Theirs,
                                                window,
                                                cx,
                                            )
                                        })),
                                )
                                .child(
                                    Button::new(("git-open-conflict", idx))
                                        .ghost()
                                        .xsmall()
                                        .label(tr("git_sync.open_note"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_doc(&doc_open, window, cx)
                                        })),
                                ),
                        ),
                );
            }
            root = root.child(list);
        }

        // Repository settings form
        let secret_label = if is_ssh {
            if self.has_secret {
                tr("git_sync.ssh_key_kept")
            } else {
                tr("git_sync.ssh_key")
            }
        } else if self.has_secret {
            tr("git_sync.secret_kept")
        } else {
            tr("git_sync.secret")
        };
        let username_label = if is_ssh {
            tr("git_sync.ssh_username")
        } else {
            tr("git_sync.username")
        };

        let target_summary = self.target_tree(cx).summary(&self.selection);

        let mut repo_section = v_flex()
            .gap_3()
            .pt_3()
            .border_t_1()
            .border_color(theme.border)
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(tr("git_sync.section_repo")),
            )
            .child(field_row(tr("git_sync.url"), self.url.clone(), cx))
            .child(field_row(tr("git_sync.branch"), self.branch.clone(), cx))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child(tr("git_sync.targets")),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_2p5()
                            .py_1p5()
                            .rounded(rems(0.375))
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(theme.foreground)
                                    .child(target_summary),
                            )
                            .child(
                                Button::new("git-choose-targets")
                                    .outline()
                                    .xsmall()
                                    .disabled(self.busy)
                                    .icon(tree_button_icon())
                                    .label(tr("git_sync.choose_targets"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_target_picker(window, cx)
                                    })),
                            ),
                    ),
            )
            .child(field_row(username_label, self.username.clone(), cx))
            .child(field_row(secret_label, self.secret.clone(), cx));

        if is_ssh {
            repo_section = repo_section
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Button::new("git-keygen-p384")
                                .outline()
                                .small()
                                .disabled(self.busy)
                                .label(tr("git_sync.ssh_keygen_p384"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.generate_ssh_key("p384", window, cx)
                                })),
                        )
                        .child(
                            Button::new("git-keygen-ed25519")
                                .ghost()
                                .small()
                                .disabled(self.busy)
                                .label(tr("git_sync.ssh_keygen_ed25519"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.generate_ssh_key("ed25519", window, cx)
                                })),
                        ),
                )
                .when_some(self.ssh_public_key.clone(), |section, pubkey| {
                    let pubkey_copy = pubkey.clone();
                    section.child(
                        v_flex()
                            .gap_1()
                            .p_2()
                            .rounded(rems(0.375))
                            .bg(theme.secondary)
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(tr("git_sync.ssh_pubkey_title")),
                                    )
                                    .child(
                                        Button::new("git-copy-pubkey")
                                            .ghost()
                                            .xsmall()
                                            .label(tr("git_sync.copy"))
                                            .on_click(move |_, window, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    pubkey_copy.clone(),
                                                ));
                                                notify(window, tr("git_sync.copied"), cx);
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(theme.mono_font_family.clone())
                                    .child(pubkey),
                            ),
                    )
                })
                .child(field_row(
                    tr("git_sync.host_key_fp"),
                    self.host_key_fingerprint.clone(),
                    cx,
                ));
        }

        let mut footer_buttons = h_flex().flex_wrap().gap_2().child(
            Button::new("git-save")
                .primary()
                .small()
                .disabled(self.busy)
                .label(tr("git_sync.save"))
                .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
        );
        if self.has_secret {
            footer_buttons = footer_buttons.child(
                Button::new("git-forget")
                    .ghost()
                    .small()
                    .disabled(self.busy)
                    .label(tr("git_sync.forget"))
                    .on_click(cx.listener(|this, _, window, cx| this.forget_secret(window, cx))),
            );
        }
        if self.excluded_count > 0 {
            footer_buttons = footer_buttons.child(
                Button::new("git-reexport")
                    .ghost()
                    .small()
                    .disabled(self.busy)
                    .label(tr("git_sync.include"))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.reexport_excluded(window, cx)),
                    ),
            );
        }
        repo_section = repo_section.child(footer_buttons);
        root = root.child(repo_section);

        // Pending local changes
        if !self.pending_changes.is_empty() {
            let mut changes = v_flex()
                .gap_1()
                .pt_3()
                .border_t_1()
                .border_color(theme.border)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr("git_sync.section_changes")),
                );
            for (idx, ch) in self
                .pending_changes
                .iter()
                .take(MAX_SHOWN_CHANGES)
                .enumerate()
            {
                let doc_opt = ch.document.clone();
                changes = changes.child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .text_xs()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(format!("[{}] {}", ch.kind, ch.path)),
                        )
                        .when_some(doc_opt, |row, doc_id| {
                            row.child(
                                Button::new(("git-open-change", idx))
                                    .ghost()
                                    .xsmall()
                                    .label(tr("git_sync.open_note"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_doc(&doc_id, window, cx)
                                    })),
                            )
                        }),
                );
            }
            root = root.child(changes);
        }

        // Recent commit history
        if !self.history.is_empty() {
            let mut history = v_flex()
                .gap_1()
                .pt_3()
                .border_t_1()
                .border_color(theme.border)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr("git_sync.section_history")),
                );
            for entry in self.history.iter().take(MAX_SHOWN_HISTORY) {
                let short: String = entry.commit.chars().take(7).collect();
                let when = if entry.time > 0 {
                    format_timestamp(entry.time, self.tz_offset_minutes)
                } else {
                    String::new()
                };
                history = history.child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .child(
                            div()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .child(short),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(entry.subject.clone()),
                        )
                        .child(div().text_color(theme.muted_foreground).child(when)),
                );
            }
            root = root.child(history);
        }

        root.into_any_element()
    }
}
