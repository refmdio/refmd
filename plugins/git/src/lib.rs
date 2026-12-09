//! The official Git synchronization plugin (requirement F-EXT-3): synchronizes
//! the Markdown documents of a workspace with a branch of a Git repository over
//! the smart HTTP protocol (docs/plugins/git.md).
//!
//! Git is implemented here in Rust that compiles to `wasm32-unknown-unknown`:
//! reference discovery and fetch over protocol version 2 or the original
//! protocol, packfiles with offset and reference deltas, SHA-1 objects, and
//! push with status reports. HTTP goes through the client's `network.fetch`.

pub mod config;
mod error;
pub mod host;
pub mod merge;
pub mod object;
pub mod pack;
pub mod paths;
pub mod pkt;
pub mod protocol;
pub mod sync;
pub mod tree;
pub mod view;

use std::collections::BTreeSet;

pub use error::GitError;
use refmd_plugin_sdk::{Error, Plugin, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::config::{Data, Settings};
use crate::host::{ClientHost, Host};
use crate::view::{Form, VIEW};

refmd_plugin_sdk::manifest!(
    r#"{"id":"org.refmd.git","name":{"en":"Git","ja":"Git"},"version":"0.1.0","publisher":"RefMD","description":{"en":"Synchronizes the documents of a workspace with a Git repository over HTTPS.","ja":"ワークスペースの文書を HTTPS で Git リポジトリと同期します。"},"format":1,"capabilities":["documents:read","documents:write","credentials","notifications","network:user"],"contributes":{"commands":[{"id":"git.sync","title":{"en":"Git: Synchronize","ja":"Git: 同期"},"icon":"rotate-ccw","ribbon":true},{"id":"git.configure","title":{"en":"Git: Configure synchronization","ja":"Git: 同期を設定"}}],"tasks":[{"id":"sync","interval_minutes":15}]},"messages":{"en":{"title":"Git synchronization","intro":"Documents of this workspace are synchronized with a branch of a repository over HTTPS.","url":"Repository URL","branch":"Branch","folder":"Folder in the repository (optional)","username":"User name (empty to send the token as a bearer token)","secret":"Token or password","secret-kept":"Token or password (stored; leave empty to keep it)","save":"Save","sync":"Save and synchronize","forget":"Forget the secret","include":"Export documents removed from Git again","grant":"Grant the plugin network access on this device to"},"ja":{"title":"Git 同期","intro":"このワークスペースの文書を、HTTPS でリポジトリのブランチと同期します。","url":"リポジトリの URL","branch":"ブランチ","folder":"リポジトリ内のフォルダ（任意）","username":"ユーザー名（空欄ならトークンを Bearer で送ります）","secret":"トークンまたはパスワード","secret-kept":"トークンまたはパスワード（保存済み。空欄のままなら変更しません）","save":"保存","sync":"保存して同期","forget":"保存した秘密を削除","include":"Git から削除された文書を再び書き出す","grant":"この端末でプラグインにネットワークアクセスを許可してください:"}}}"#
);

refmd_plugin_sdk::templates! {
    "configure" => include_str!("../templates/configure.html"),
    "message" => include_str!("../templates/message.html"),
}

refmd_plugin_sdk::style!(include_str!("../style.css"));

refmd_plugin_sdk::plugin!(crate::GitPlugin);

/// The plugin's instance state.
#[derive(Default)]
pub struct GitPlugin {
    settings: Settings,
    language: String,
    form: Option<Form>,
}

#[derive(Deserialize)]
struct Activate {
    #[serde(default)]
    settings: Value,
    #[serde(default)]
    language: Option<String>,
}

#[derive(Deserialize)]
struct CommandRun {
    command: String,
    #[serde(default)]
    workspace: Option<String>,
}

#[derive(Deserialize)]
struct ViewEvent {
    view: String,
    event: Event,
}

/// What the user did in the dialog (docs/plugins.md, section 5.4).
#[derive(Deserialize)]
struct Event {
    target: String,
    #[serde(default)]
    value: Value,
    #[serde(default)]
    fields: serde_json::Map<String, Value>,
}

impl Plugin for GitPlugin {
    fn handle(&mut self, method: &str, request: Value) -> Result<Value, Error> {
        self.handle_with(&mut ClientHost, method, request)
    }
}

impl GitPlugin {
    /// Handles a request with the given host functions.
    pub fn handle_with(
        &mut self,
        host: &mut dyn Host,
        method: &str,
        request: Value,
    ) -> Result<Value, Error> {
        match method {
            "plugin.activate" => {
                let activate: Activate = params(request)?;
                self.settings = serde_json::from_value(activate.settings).unwrap_or_default();
                self.language = activate.language.unwrap_or_default();
                Ok(Value::Null)
            }
            "command.run" => {
                let run: CommandRun = params(request)?;
                let workspace = run
                    .workspace
                    .ok_or_else(|| Error::invalid("open a workspace first"))?;
                match run.command.as_str() {
                    "git.sync" => Ok(self.message_view(&match sync::synchronize(
                        host,
                        &self.settings,
                        &workspace,
                    ) {
                        Ok(outcome) => outcome.summary(),
                        Err(error) => error.to_string(),
                    })),
                    "git.configure" => {
                        let form = Form::load(host, &self.settings, &workspace).map_err(failed)?;
                        let view = form.view();
                        self.form = Some(form);
                        Ok(view)
                    }
                    other => Err(Error::new("not_found", other)),
                }
            }
            "view.event" => {
                let event: ViewEvent = params(request)?;
                if event.view != VIEW {
                    return Err(Error::new("not_found", event.view));
                }
                let mut form = self
                    .form
                    .take()
                    .ok_or_else(|| Error::invalid("the dialog is closed"))?;
                // The fields as the user left them, then what was pressed.
                for (field, value) in &event.event.fields {
                    form.set(field, value);
                }
                let event = event.event;
                match event.target.as_str() {
                    // The form submitted, by Save or Enter in a field.
                    "save" | "git-form" => {
                        form.status = Some(match form.save(host) {
                            Ok(_) => "Saved.".into(),
                            Err(message) => message,
                        });
                    }
                    "sync" => {
                        form.status = Some(match form.save(host) {
                            Ok(_) => match sync::synchronize(host, &self.settings, &form.workspace)
                            {
                                Ok(outcome) => outcome.summary(),
                                Err(error) => error.to_string(),
                            },
                            Err(message) => message,
                        });
                    }
                    "forget" => {
                        form.forget_secret(host).map_err(failed)?;
                        form.status = Some("The secret was deleted from this device.".into());
                    }
                    "include" => {
                        let mut data: Data =
                            serde_json::from_value(host.data_get(&form.workspace).map_err(failed)?)
                                .unwrap_or_default();
                        let count = data.state.excluded.len();
                        data.state.excluded.clear();
                        host.data_set(&form.workspace, &serde_json::to_value(&data).expect("JSON"))
                            .map_err(failed)?;
                        form.status = Some(format!(
                            "{count} documents will be exported again at the next synchronization."
                        ));
                    }
                    // A field left, as `change`.
                    control => form.set(control, &event.value),
                }
                let view = form.view();
                self.form = Some(form);
                Ok(view)
            }
            "task.run" => {
                self.synchronize_all(host);
                Ok(Value::Null)
            }
            other => Err(Error::new("not_found", other)),
        }
    }

    /// Synchronizes every configured workspace the plugin can read, and
    /// notifies the user of failures.
    fn synchronize_all(&mut self, host: &mut dyn Host) {
        let mut workspaces: BTreeSet<String> = self.settings.workspaces.keys().cloned().collect();
        if let Ok(documents) = host.documents(None) {
            workspaces.extend(documents.into_iter().map(|document| document.workspace));
        }
        for workspace in workspaces {
            match sync::synchronize(host, &self.settings, &workspace) {
                Ok(_) | Err(GitError::NotConfigured) => {}
                Err(error) => {
                    let _ = host.notify("Git synchronization failed", &error.to_string());
                }
            }
        }
    }

    fn message_view(&self, message: &str) -> Value {
        json!({ "template": "message", "data": { "message": message } })
    }
}

fn failed(error: GitError) -> Error {
    Error::failed(error.to_string())
}
