//! The configuration dialog (docs/plugins.md, section 5.8; docs/plugins/git.md,
//! "Configuration").

use serde_json::{Value, json};

use crate::GitError;
use crate::config::{Config, Data, Settings, credential_name};
use crate::host::Host;

/// The identifier of the configuration view.
pub const VIEW: &str = "git.configure";

/// The values being edited in the dialog.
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
    pub status: Option<String>,
}

impl Form {
    /// The dialog for `workspace`, filled from its configuration.
    pub fn load(
        host: &mut dyn Host,
        settings: &Settings,
        workspace: &str,
    ) -> Result<Self, GitError> {
        let data: Data = serde_json::from_value(host.data_get(workspace)?).unwrap_or_default();
        let config = data
            .config
            .or_else(|| settings.workspaces.get(workspace).cloned())
            .unwrap_or_else(|| Config {
                branch: "main".into(),
                ..Config::default()
            });
        Ok(Self {
            workspace: workspace.to_owned(),
            url: config.url,
            branch: config.branch,
            folder: config.folder,
            username: config.username.unwrap_or_default(),
            secret: String::new(),
            has_secret: host.credential(&credential_name(workspace))?.is_some(),
            status: None,
        })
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
        Ok(config)
    }

    /// Deletes the stored secret.
    pub fn forget_secret(&mut self, host: &mut dyn Host) -> Result<(), GitError> {
        host.set_credential(&credential_name(&self.workspace), None)?;
        self.has_secret = false;
        Ok(())
    }

    /// The dialog as a view description.
    pub fn view(&self, language: &str) -> Value {
        let ja = language.starts_with("ja");
        let text = |en: &str, japanese: &str| {
            if ja {
                japanese.to_owned()
            } else {
                en.to_owned()
            }
        };
        let secret_label = if self.has_secret {
            text(
                "Token or password (stored; leave empty to keep it)",
                "トークンまたはパスワード（保存済み。空欄のままなら変更しません）",
            )
        } else {
            text("Token or password", "トークンまたはパスワード")
        };
        let mut children = vec![
            json!({ "type": "heading", "text": text("Git synchronization", "Git 同期") }),
            json!({ "type": "text", "text": text(
                "Documents of this workspace are synchronized with a branch of a repository over HTTPS.",
                "このワークスペースの文書を、HTTPS でリポジトリのブランチと同期します。") }),
            json!({ "type": "input", "id": "url", "label": text("Repository URL", "リポジトリの URL"), "value": self.url, "placeholder": "https://example.com/team/notes.git" }),
            json!({ "type": "input", "id": "branch", "label": text("Branch", "ブランチ"), "value": self.branch }),
            json!({ "type": "input", "id": "folder", "label": text("Folder in the repository (optional)", "リポジトリ内のフォルダ（任意）"), "value": self.folder }),
            json!({ "type": "input", "id": "username", "label": text("User name (empty to send the token as a bearer token)", "ユーザー名（空欄ならトークンを Bearer で送ります）"), "value": self.username }),
            json!({ "type": "input", "id": "secret", "label": secret_label, "value": "", "secret": true }),
            json!({ "type": "row", "children": [
                { "type": "button", "id": "save", "label": text("Save", "保存") },
                { "type": "button", "id": "sync", "label": text("Save and synchronize", "保存して同期") },
                { "type": "button", "id": "forget", "label": text("Forget the secret", "保存した秘密を削除") },
                { "type": "button", "id": "include", "label": text("Export documents removed from Git again", "Git から削除された文書を再び書き出す") }
            ] }),
        ];
        if let Ok(config) = (Config {
            url: self.url.clone(),
            branch: self.branch.clone(),
            folder: self.folder.clone(),
            username: None,
        })
        .validated()
        {
            children.push(json!({ "type": "text", "emphasis": "muted", "text": if ja {
                format!("この端末でプラグインに {} へのネットワークアクセスを許可してください。", config.origin())
            } else {
                format!("Grant the plugin network access to {} on this device.", config.origin())
            } }));
        }
        if let Some(status) = &self.status {
            children.push(json!({ "type": "text", "emphasis": "strong", "text": status }));
        }
        json!({ "type": "column", "children": children })
    }
}
