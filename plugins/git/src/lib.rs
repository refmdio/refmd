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
use crate::view::{Form, PANEL_VIEW, VIEW};

refmd_plugin_sdk::manifest!(include_str!("../manifest.json"));

refmd_plugin_sdk::locales! {
    "en" => include_str!("../locales/en.json"),
    "ja" => include_str!("../locales/ja.json"),
}

refmd_plugin_sdk::templates! {
    "configure" => include_str!("../templates/configure.html"),
    "message" => include_str!("../templates/message.html"),
}

refmd_plugin_sdk::style!(include_str!("../style.css"));

refmd_plugin_sdk::plugin!(crate::GitPlugin);

/// The plugin's in-memory state.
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
struct ViewOpen {
    view: String,
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    language: Option<String>,
}

#[derive(Deserialize)]
struct ViewEvent {
    view: String,
    #[serde(default)]
    workspace: Option<String>,
    event: Event,
}

/// What the user did in the panel or dialog (docs/plugins.md, section 5.4).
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
        let result = self.handle_with(&mut ClientHost, method, request);
        if let Err(err) = &result {
            refmd_plugin_sdk::log!("[git] {method} failed ({}): {}", err.code, err.message);
        }
        result
    }
}

impl GitPlugin {
    fn active_workspace(&self, host: &mut dyn Host, explicit: Option<&str>) -> Option<String> {
        if let Some(ws) = explicit.filter(|s| !s.is_empty()) {
            return Some(ws.to_owned());
        }
        if let Some(form) = &self.form
            && !form.workspace.is_empty()
        {
            return Some(form.workspace.clone());
        }
        host.documents(None)
            .ok()
            .and_then(|docs| docs.into_iter().next().map(|d| d.workspace))
    }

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
            "view.open" | "view.theme" => {
                let open: ViewOpen = params(request)?;
                if let Some(language) = open.language {
                    self.language = language;
                }
                if open.view != PANEL_VIEW && open.view != VIEW {
                    return Err(Error::new("not_found", open.view));
                }
                let Some(workspace) = self.active_workspace(host, open.workspace.as_deref()) else {
                    let msg = locale::t(&self.language, "open-workspace-hint");
                    return Ok(self.message_view(&msg));
                };
                let form = Form::load(host, &self.settings, &workspace).map_err(failed)?;
                let view = form.view();
                self.form = Some(form);
                Ok(view)
            }
            "view.event" => {
                let event: ViewEvent = params(request)?;
                if event.view != VIEW && event.view != PANEL_VIEW {
                    return Err(Error::new("not_found", event.view));
                }
                let mut form = match self.form.take() {
                    Some(form) => form,
                    None => {
                        let workspace = self
                            .active_workspace(host, event.workspace.as_deref())
                            .ok_or_else(|| Error::invalid("open a workspace first"))?;
                        Form::load(host, &self.settings, &workspace).map_err(failed)?
                    }
                };
                let language = self.language.clone();
                // The fields as the user left them, then what was pressed.
                for (field, value) in &event.event.fields {
                    form.set(field, value);
                }
                let event = event.event;
                form.status_error = false;
                match event.target.as_str() {
                    // The form submitted, by Save or Enter in a field.
                    "save" | "git-form" => match form.save(host) {
                        Ok(_) => {
                            form.status = Some(locale::t(&language, "status-saved"));
                        }
                        Err(message) => {
                            form.status = Some(message);
                            form.status_error = true;
                        }
                    },
                    "test" => match form.test_connection(host, &language) {
                        Ok(message) => form.status = Some(message),
                        Err(message) => {
                            form.status = Some(message);
                            form.status_error = true;
                        }
                    },
                    "sync" | "pull" | "push" => {
                        let mode = match event.target.as_str() {
                            "pull" => sync::SyncMode::PullOnly,
                            "push" => sync::SyncMode::PushOnly,
                            _ => sync::SyncMode::Both,
                        };
                        match form.save(host) {
                            Ok(_) => {
                                let opts = sync::SyncOptions {
                                    mode,
                                    commit_message: (!form.commit_message.trim().is_empty())
                                        .then(|| form.commit_message.trim().to_owned()),
                                };
                                match sync::synchronize_with(
                                    host,
                                    &self.settings,
                                    &form.workspace,
                                    opts,
                                ) {
                                    Ok(outcome) => {
                                        form.pending_host_key = None;
                                        if outcome.pushed.is_some() {
                                            form.commit_message.clear();
                                        }
                                        form.refresh_state(host);
                                        form.status = Some(outcome.summary());
                                        form.status_error = !outcome.conflicts.is_empty()
                                            || outcome.push_held_for_conflicts;
                                    }
                                    Err(GitError::UntrustedHostKey {
                                        algorithm,
                                        fingerprint,
                                        well_known_host,
                                    }) => {
                                        form.status = Some(
                                            GitError::UntrustedHostKey {
                                                algorithm: algorithm.clone(),
                                                fingerprint: fingerprint.clone(),
                                                well_known_host: well_known_host.clone(),
                                            }
                                            .to_string(),
                                        );
                                        form.pending_host_key = Some(crate::view::PendingHostKey {
                                            algorithm,
                                            fingerprint,
                                            well_known_host,
                                        });
                                        form.status_error = true;
                                    }
                                    Err(error) => {
                                        form.status = Some(error.to_string());
                                        form.status_error = true;
                                    }
                                }
                            }
                            Err(message) => {
                                form.status = Some(message);
                                form.status_error = true;
                            }
                        }
                    }
                    "keygen-p384" => match form.generate_ssh_key(host, "p384") {
                        Ok((alg, fp)) => {
                            form.status = Some(locale::t_with(
                                &language,
                                "status-ssh-key-generated",
                                &[("algorithm", &alg), ("fingerprint", &fp)],
                            ));
                        }
                        Err(message) => {
                            form.status = Some(message);
                            form.status_error = true;
                        }
                    },
                    "keygen-ed25519" => match form.generate_ssh_key(host, "ed25519") {
                        Ok((alg, fp)) => {
                            form.status = Some(locale::t_with(
                                &language,
                                "status-ssh-key-generated",
                                &[("algorithm", &alg), ("fingerprint", &fp)],
                            ));
                        }
                        Err(message) => {
                            form.status = Some(message);
                            form.status_error = true;
                        }
                    },
                    "trust-host" => match form.trust_pending_host_key(host) {
                        Ok(fp) => {
                            form.status = Some(locale::t_with(
                                &language,
                                "status-host-trusted",
                                &[("fingerprint", &fp)],
                            ));
                        }
                        Err(message) => {
                            form.status = Some(message);
                            form.status_error = true;
                        }
                    },
                    target
                        if target.starts_with("resolve-ours-")
                            || target.starts_with("resolve-theirs-") =>
                    {
                        let (side, idx_str) = if let Some(s) = target.strip_prefix("resolve-ours-")
                        {
                            (merge::ConflictSide::Ours, s)
                        } else {
                            (
                                merge::ConflictSide::Theirs,
                                target.strip_prefix("resolve-theirs-").unwrap_or(""),
                            )
                        };
                        if let Ok(idx) = idx_str.parse::<usize>()
                            && let Some(conflict) = form.conflicts.get(idx).cloned()
                        {
                            match sync::resolve_document_conflict(host, &conflict.document, side) {
                                Ok(_) => {
                                    form.refresh_state(host);
                                    let chosen = match side {
                                        merge::ConflictSide::Ours => "RefMD",
                                        merge::ConflictSide::Theirs => "Git",
                                    };
                                    form.status = Some(locale::t_with(
                                        &language,
                                        "status-conflict-resolved",
                                        &[("title", &conflict.title), ("side", chosen)],
                                    ));
                                }
                                Err(err) => {
                                    form.status = Some(err.to_string());
                                    form.status_error = true;
                                }
                            }
                        }
                    }
                    target if target.starts_with("open-conflict-") => {
                        if let Some(idx) = target
                            .strip_prefix("open-conflict-")
                            .and_then(|s| s.parse::<usize>().ok())
                            && let Some(conflict) = form.conflicts.get(idx)
                        {
                            let _ = host.open_document(&conflict.document);
                        }
                    }
                    target if target.starts_with("open-change-") => {
                        if let Some(idx) = target
                            .strip_prefix("open-change-")
                            .and_then(|s| s.parse::<usize>().ok())
                            && let Some(change) = form.pending_changes.get(idx)
                            && let Some(doc_id) = &change.document
                        {
                            let _ = host.open_document(doc_id);
                        }
                    }
                    "forget" => {
                        form.forget_secret(host).map_err(failed)?;
                        form.status = Some(locale::t(&language, "status-secret-deleted"));
                    }
                    "include" => {
                        let mut data: Data =
                            serde_json::from_value(host.data_get(&form.workspace).map_err(failed)?)
                                .unwrap_or_default();
                        let count = data.state.excluded.len();
                        data.state.excluded.clear();
                        host.data_set(&form.workspace, &serde_json::to_value(&data).expect("JSON"))
                            .map_err(failed)?;
                        form.refresh_state(host);
                        form.status = Some(locale::t_count(&language, "status-reexported", count));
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
