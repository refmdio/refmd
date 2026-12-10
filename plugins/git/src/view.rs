//! The Git synchronization panel and configuration view (docs/plugins.md,
//! section 5; docs/plugins/git.md, "Configuration").

use serde_json::{Value, json};

use crate::GitError;
use crate::config::{Config, Data, Settings, credential_name};
use crate::host::Host;
use crate::protocol::Remote;

/// The identifier of the configuration dialog view.
pub const VIEW: &str = "git.configure";
/// The identifier of the right sidebar panel view.
pub const PANEL_VIEW: &str = "git.panel";

const MAX_SHOWN_FILES: usize = 12;

/// The values and sync status shown in the Git panel / dialog.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Form {
    pub workspace: String,
    pub url: String,
    pub branch: String,
    pub folder: String,
    pub username: String,
    /// A new secret; empty keeps the stored one.
    pub secret: String,
    pub has_secret: bool,
    pub configured: bool,
    pub commit_short: Option<String>,
    pub tracked_count: usize,
    pub excluded_count: usize,
    pub tracked_files: Vec<String>,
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
            .or_else(|| settings.workspaces.get(workspace).cloned())
            .unwrap_or_else(|| Config {
                branch: "main".into(),
                ..Config::default()
            });
        let commit_short = data
            .state
            .commit
            .as_deref()
            .map(|c| c.chars().take(7).collect());
        let tracked_count = data.state.files.len();
        let excluded_count = data.state.excluded.len();
        let tracked_files = data
            .state
            .files
            .keys()
            .take(MAX_SHOWN_FILES)
            .cloned()
            .collect();
        Ok(Self {
            workspace: workspace.to_owned(),
            url: config.url,
            branch: config.branch,
            folder: config.folder,
            username: config.username.unwrap_or_default(),
            secret: String::new(),
            has_secret: host.credential(&credential_name(workspace))?.is_some(),
            configured,
            commit_short,
            tracked_count,
            excluded_count,
            tracked_files,
            status: None,
            status_error: false,
        })
    }

    /// Refreshes sync state summary (HEAD commit, tracked/excluded counts) from storage.
    pub fn refresh_state(&mut self, host: &mut dyn Host) {
        if let Ok(raw) = host.data_get(&self.workspace)
            && let Ok(data) = serde_json::from_value::<Data>(raw)
        {
            self.configured = data.config.is_some();
            self.commit_short = data
                .state
                .commit
                .as_deref()
                .map(|c| c.chars().take(7).collect());
            self.tracked_count = data.state.files.len();
            self.excluded_count = data.state.excluded.len();
            self.tracked_files = data
                .state
                .files
                .keys()
                .take(MAX_SHOWN_FILES)
                .cloned()
                .collect();
        }
    }

    /// Records a value typed into a control.
    pub fn set(&mut self, control: &str, value: &Value) {
        let text = value.as_str().unwrap_or_default().to_owned();
        match control {
            "url" => self.url = text,
            "branch" => self.branch = text,
            "folder" => self.folder = text,
            "username" => self.username = text,
            "secret" => self.secret = text,
            _ => {}
        }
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
            self.secret.clear();
            self.has_secret = true;
        }
        self.url = config.url.clone();
        self.branch = config.branch.clone();
        self.folder = config.folder.clone();
        self.configured = true;
        self.refresh_state(host);
        Ok(config)
    }

    /// Tests connectivity to the configured remote repository without modifying
    /// any documents or pushing commits.
    pub fn test_connection(&self, host: &mut dyn Host, japanese: bool) -> Result<String, String> {
        let config = Config {
            url: self.url.clone(),
            branch: self.branch.clone(),
            folder: self.folder.clone(),
            username: Some(self.username.clone()),
        }
        .validated()?;
        let secret = if !self.secret.is_empty() {
            Some(self.secret.clone())
        } else {
            host.credential(&credential_name(&self.workspace))
                .map_err(|e| e.to_string())?
        };
        let mut remote = Remote::new(&config.url, config.auth(secret));
        let (tip, _) = remote
            .branch(host, &config.branch)
            .map_err(|e| e.to_string())?;
        Ok(match tip {
            Some(oid) => {
                let short: String = oid.to_hex().chars().take(7).collect();
                if japanese {
                    format!("接続成功（ブランチ {} : {}）", config.branch, short)
                } else {
                    format!("Connected (branch {} at {}).", config.branch, short)
                }
            }
            None => {
                if japanese {
                    format!(
                        "接続成功（ブランチ {} は初回同期時に作成されます）",
                        config.branch
                    )
                } else {
                    format!(
                        "Connected (branch {} will be created on first sync).",
                        config.branch
                    )
                }
            }
        })
    }

    /// Deletes the stored secret.
    pub fn forget_secret(&mut self, host: &mut dyn Host) -> Result<(), GitError> {
        host.set_credential(&credential_name(&self.workspace), None)?;
        self.has_secret = false;
        Ok(())
    }

    /// The panel/dialog as a view answer (docs/plugins.md, section 5.1).
    pub fn view(&self) -> Value {
        let origin = Config {
            url: self.url.clone(),
            branch: self.branch.clone(),
            folder: self.folder.clone(),
            username: None,
        }
        .validated()
        .ok()
        .map(|config| config.origin());
        json!({ "template": "configure", "data": {
            "url": self.url,
            "branch": self.branch,
            "folder": self.folder,
            "username": self.username,
            "has_secret": self.has_secret,
            "configured": self.configured,
            "connected": self.configured && self.commit_short.is_some(),
            "commit_short": self.commit_short,
            "tracked_count": self.tracked_count,
            "excluded_count": self.excluded_count,
            "tracked_files": self.tracked_files,
            "origin": origin,
            "status": self.status,
            "status_error": self.status_error,
        } })
    }
}
