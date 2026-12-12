//! The Git synchronization panel and configuration view (docs/plugins.md,
//! section 5; docs/plugins/git.md, "Configuration").

use serde_json::{Value, json};

use crate::GitError;
use crate::config::{
    Config, Data, HistoryEntry, Settings, credential_name, parse_remote_target,
    ssh_pubkey_credential_name,
};
use crate::host::Host;
use crate::protocol::Remote;
use crate::sync::{ConflictDoc, PendingChange, inspect_workspace};

/// The identifier of the configuration dialog view.
pub const VIEW: &str = "git.configure";
/// The identifier of the right sidebar panel view.
pub const PANEL_VIEW: &str = "git.panel";

const MAX_SHOWN_FILES: usize = 12;
const MAX_SHOWN_CHANGES: usize = 20;
const MAX_SHOWN_HISTORY: usize = 10;

/// An SSH host key presented during connection that awaits user TOFU approval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingHostKey {
    pub algorithm: String,
    pub fingerprint: String,
    pub well_known_host: Option<String>,
}

/// The values and sync status shown in the Git panel / dialog.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Form {
    pub workspace: String,
    pub url: String,
    pub branch: String,
    pub folder: String,
    pub username: String,
    /// A new secret (PAT or OpenSSH private key); empty keeps the stored one.
    pub secret: String,
    /// Optional custom commit message for the next Sync / Push.
    pub commit_message: String,
    pub has_secret: bool,
    /// Generated SSH public key stored on this device for copy-paste to GitHub/GitLab.
    pub ssh_public_key: Option<String>,
    /// Pinned SSH server host key fingerprint (`SHA256:...`).
    pub host_key_fingerprint: String,
    /// Pending untrusted SSH host key returned by the latest connection attempt.
    pub pending_host_key: Option<PendingHostKey>,
    pub configured: bool,
    pub commit_short: Option<String>,
    pub last_synced_label: Option<String>,
    pub tracked_count: usize,
    pub excluded_count: usize,
    pub tracked_files: Vec<String>,
    pub pending_changes: Vec<PendingChange>,
    pub conflicts: Vec<ConflictDoc>,
    pub history: Vec<HistoryEntry>,
    pub tz_offset_minutes: i64,
    pub status: Option<String>,
    pub status_error: bool,
}

impl Form {
    /// Loads the view for `workspace`, filled from its configuration and sync state.
    pub fn load(
        host: &mut dyn Host,
        settings: &Settings,
        workspace: &str,
    ) -> Result<Self, GitError> {
        let data: Data = serde_json::from_value(host.data_get(workspace)?).unwrap_or_default();
        let configured = data.config.is_some() || settings.workspaces.contains_key(workspace);
        let config = data
            .config
            .clone()
            .or_else(|| settings.workspaces.get(workspace).cloned())
            .unwrap_or_else(|| Config {
                branch: "main".into(),
                ..Config::default()
            });
        let tz_offset_minutes = host.time_offset_minutes();
        let inspection = inspect_workspace(host, &data.state, workspace);
        let commit_short = data
            .state
            .commit
            .as_deref()
            .map(|c| c.chars().take(7).collect());
        let last_synced_label = data
            .state
            .synced_at
            .or((data.state.time > 0).then_some(data.state.time))
            .map(|ts| format_timestamp(ts, tz_offset_minutes));
        let tracked_count = data.state.files.len();
        let excluded_count = data.state.excluded.len();
        let tracked_files = data
            .state
            .files
            .keys()
            .take(MAX_SHOWN_FILES)
            .cloned()
            .collect();
        let ssh_public_key = host
            .credential(&ssh_pubkey_credential_name(workspace))
            .ok()
            .flatten()
            .filter(|s| !s.trim().is_empty());
        Ok(Self {
            workspace: workspace.to_owned(),
            url: config.url,
            branch: config.branch,
            folder: config.folder,
            username: config.username.unwrap_or_default(),
            secret: String::new(),
            commit_message: String::new(),
            has_secret: host.credential(&credential_name(workspace))?.is_some(),
            ssh_public_key,
            host_key_fingerprint: config.host_key_fingerprint.unwrap_or_default(),
            pending_host_key: None,
            configured,
            commit_short,
            last_synced_label,
            tracked_count,
            excluded_count,
            tracked_files,
            pending_changes: inspection.changes,
            conflicts: inspection.conflicts,
            history: data.state.history,
            tz_offset_minutes,
            status: None,
            status_error: false,
        })
    }

    /// Refreshes sync state summary, pending local changes, conflicts, and history.
    pub fn refresh_state(&mut self, host: &mut dyn Host) {
        if let Ok(raw) = host.data_get(&self.workspace)
            && let Ok(data) = serde_json::from_value::<Data>(raw)
        {
            self.tz_offset_minutes = host.time_offset_minutes();
            let inspection = inspect_workspace(host, &data.state, &self.workspace);
            self.configured = data.config.is_some();
            self.commit_short = data
                .state
                .commit
                .as_deref()
                .map(|c| c.chars().take(7).collect());
            self.last_synced_label = data
                .state
                .synced_at
                .or((data.state.time > 0).then_some(data.state.time))
                .map(|ts| format_timestamp(ts, self.tz_offset_minutes));
            self.tracked_count = data.state.files.len();
            self.excluded_count = data.state.excluded.len();
            self.tracked_files = data
                .state
                .files
                .keys()
                .take(MAX_SHOWN_FILES)
                .cloned()
                .collect();
            self.pending_changes = inspection.changes;
            self.conflicts = inspection.conflicts;
            self.history = data.state.history;
        }
    }

    /// Records a value typed into a control.
    pub fn set(&mut self, control: &str, value: &Value) {
        let text = value.as_str().unwrap_or_default().to_owned();
        match control {
            "url" => {
                if self.url != text {
                    self.pending_host_key = None;
                }
                self.url = text;
            }
            "branch" => self.branch = text,
            "folder" => self.folder = text,
            "username" => self.username = text,
            "secret" => self.secret = text,
            "host_key_fingerprint" => self.host_key_fingerprint = text,
            "commit_message" => self.commit_message = text,
            _ => {}
        }
    }

    /// Whether the currently entered URL uses SSH transport.
    pub fn is_ssh(&self) -> bool {
        matches!(
            parse_remote_target(&self.url, Some(&self.username)),
            Ok(crate::config::RemoteTarget::Ssh(_))
        ) || self.url.trim_start().starts_with("ssh://")
            || self.url.trim_start().starts_with("git@")
    }

    /// Saves the configuration in the workspace's plugin data and the secret
    /// on the device. Changing the repository, branch, or folder starts
    /// synchronization afresh.
    pub fn save(&mut self, host: &mut dyn Host) -> Result<Config, String> {
        let config = Config {
            url: self.url.clone(),
            branch: self.branch.clone(),
            folder: self.folder.clone(),
            username: Some(self.username.clone()),
            host_key_fingerprint: Some(self.host_key_fingerprint.clone()),
        }
        .validated()?;
        let mut data: Data = host
            .data_get(&self.workspace)
            .ok()
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or_default();
        let same_target = data.config.as_ref().is_some_and(|old| {
            old.url == config.url && old.branch == config.branch && old.folder == config.folder
        });
        if !same_target {
            data.state = Default::default();
        }
        data.config = Some(config.clone());
        host.data_set(&self.workspace, &serde_json::to_value(&data).expect("JSON"))
            .map_err(|error| error.to_string())?;
        if !self.secret.is_empty() {
            host.set_credential(&credential_name(&self.workspace), Some(&self.secret))
                .map_err(|error| error.to_string())?;
            let _ = host.set_credential(&ssh_pubkey_credential_name(&self.workspace), None);
            self.ssh_public_key = None;
            self.secret.clear();
            self.has_secret = true;
        }
        self.url = config.url.clone();
        self.branch = config.branch.clone();
        self.folder = config.folder.clone();
        self.host_key_fingerprint = config.host_key_fingerprint.clone().unwrap_or_default();
        self.configured = true;
        self.refresh_state(host);
        Ok(config)
    }

    /// Generates a new SSH keypair on this device (`p384` default per OpenSSH
    /// Dec 2026, or `ed25519` compatibility), saves the private key in the
    /// device credential store, and stores the public key for display.
    pub fn generate_ssh_key(
        &mut self,
        host: &mut dyn Host,
        algorithm: &str,
    ) -> Result<(String, String), String> {
        let generated = host
            .ssh_keygen(algorithm, "refmd")
            .map_err(|e| e.to_string())?;
        host.set_credential(
            &credential_name(&self.workspace),
            Some(&generated.private_key),
        )
        .map_err(|e| e.to_string())?;
        host.set_credential(
            &ssh_pubkey_credential_name(&self.workspace),
            Some(&generated.public_key),
        )
        .map_err(|e| e.to_string())?;
        self.secret.clear();
        self.has_secret = true;
        self.ssh_public_key = Some(generated.public_key);
        Ok((generated.algorithm, generated.fingerprint))
    }

    /// Pins the pending SSH host key fingerprint into the workspace config.
    pub fn trust_pending_host_key(&mut self, host: &mut dyn Host) -> Result<String, String> {
        let pending = self
            .pending_host_key
            .take()
            .ok_or_else(|| "No pending SSH host key to trust".to_owned())?;
        self.host_key_fingerprint = pending.fingerprint.clone();
        self.save(host)?;
        Ok(pending.fingerprint)
    }

    /// Tests connectivity to the configured remote repository without modifying
    /// any documents or pushing commits.
    pub fn test_connection(
        &mut self,
        host: &mut dyn Host,
        language: &str,
    ) -> Result<String, String> {
        let config = Config {
            url: self.url.clone(),
            branch: self.branch.clone(),
            folder: self.folder.clone(),
            username: Some(self.username.clone()),
            host_key_fingerprint: Some(self.host_key_fingerprint.clone()),
        }
        .validated()?;
        let secret = if !self.secret.is_empty() {
            Some(self.secret.clone())
        } else {
            host.credential(&credential_name(&self.workspace))
                .map_err(|e| e.to_string())?
        };
        let mut remote = Remote::from_config(&config, secret).map_err(|e| e.to_string())?;
        match remote.branch(host, &config.branch) {
            Ok((tip, _)) => {
                self.pending_host_key = None;
                Ok(match tip {
                    Some(oid) => {
                        let short: String = oid.to_hex().chars().take(7).collect();
                        crate::locale::t_with(
                            language,
                            "status-connected-at",
                            &[("branch", &config.branch), ("commit", &short)],
                        )
                    }
                    None => crate::locale::t_with(
                        language,
                        "status-connected-new-branch",
                        &[("branch", &config.branch)],
                    ),
                })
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
                self.pending_host_key = Some(PendingHostKey {
                    algorithm,
                    fingerprint,
                    well_known_host,
                });
                Err(msg)
            }
            Err(e) => Err(e.to_string()),
        }
    }

    /// Deletes the stored secret (PAT or SSH private key) and cached public key.
    pub fn forget_secret(&mut self, host: &mut dyn Host) -> Result<(), GitError> {
        host.set_credential(&credential_name(&self.workspace), None)?;
        let _ = host.set_credential(&ssh_pubkey_credential_name(&self.workspace), None);
        self.has_secret = false;
        self.ssh_public_key = None;
        Ok(())
    }

    /// The panel/dialog as a view answer (docs/plugins.md, section 5.1).
    pub fn view(&self) -> Value {
        let origin = Config {
            url: self.url.clone(),
            branch: self.branch.clone(),
            folder: self.folder.clone(),
            username: Some(self.username.clone()),
            host_key_fingerprint: None,
        }
        .validated()
        .ok()
        .map(|config| config.origin());
        let pending = self.pending_host_key.as_ref();
        let conflicts_view: Vec<Value> = self
            .conflicts
            .iter()
            .enumerate()
            .map(|(i, c)| {
                json!({
                    "index": i,
                    "title": c.title,
                    "path": c.path,
                    "ours_id": format!("resolve-ours-{i}"),
                    "theirs_id": format!("resolve-theirs-{i}"),
                    "open_id": format!("open-conflict-{i}"),
                })
            })
            .collect();
        let changes_view: Vec<Value> = self
            .pending_changes
            .iter()
            .take(MAX_SHOWN_CHANGES)
            .enumerate()
            .map(|(i, ch)| {
                json!({
                    "kind": ch.kind,
                    "path": ch.path,
                    "title": ch.title,
                    "open_id": ch.document.as_ref().map(|_| format!("open-change-{i}")),
                })
            })
            .collect();
        let history_view: Vec<Value> = self
            .history
            .iter()
            .take(MAX_SHOWN_HISTORY)
            .map(|entry| {
                let short: String = entry.commit.chars().take(7).collect();
                let when = if entry.time > 0 {
                    format_timestamp(entry.time, self.tz_offset_minutes)
                } else {
                    String::new()
                };
                json!({
                    "short": short,
                    "subject": entry.subject,
                    "author": entry.author,
                    "when": when,
                })
            })
            .collect();

        json!({ "template": "configure", "data": {
            "url": self.url,
            "branch": self.branch,
            "folder": self.folder,
            "username": self.username,
            "commit_message": self.commit_message,
            "is_ssh": self.is_ssh(),
            "has_secret": self.has_secret,
            "ssh_public_key": self.ssh_public_key,
            "host_key_fingerprint": self.host_key_fingerprint,
            "pending_host_fp": pending.map(|p| p.fingerprint.as_str()),
            "pending_host_alg": pending.map(|p| p.algorithm.as_str()),
            "pending_well_known": pending.and_then(|p| p.well_known_host.as_deref()),
            "configured": self.configured,
            "connected": self.configured && self.commit_short.is_some(),
            "commit_short": self.commit_short,
            "last_synced": self.last_synced_label,
            "tracked_count": self.tracked_count,
            "pending_count": self.pending_changes.len(),
            "conflict_count": self.conflicts.len(),
            "excluded_count": self.excluded_count,
            "conflicts": conflicts_view,
            "pending_changes": changes_view,
            "history": history_view,
            "tracked_files": self.tracked_files,
            "origin": origin,
            "status": self.status,
            "status_error": self.status_error,
        } })
    }
}

/// Formats a Unix timestamp (seconds) as `YYYY-MM-DD HH:MM` in the client's
/// local offset (Howard Hinnant's civil-from-days algorithm, zero deps).
fn format_timestamp(unix_secs: i64, tz_offset_minutes: i64) -> String {
    let local = unix_secs.saturating_add(tz_offset_minutes.saturating_mul(60));
    let days = local.div_euclid(86_400);
    let secs_of_day = local.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{minute:02}")
}
