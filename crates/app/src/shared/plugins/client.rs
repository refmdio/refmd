//! The host functions the client's interface performs for plugins
//! (docs/plugins.md, section 2.4): `view.update`, `workspace.tabs`,
//! `commands.list`, `commands.run`, `settings.get`, and `settings.set`.
//! Plugins call them while the interface is busy elsewhere, from their own
//! threads on the desktop and from the page between their requests on the
//! web. The interface keeps what they read current here, and performs what
//! they ask for as soon as it is woken.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use refmd_plugins::PluginError;
use serde_json::{Value, json};

use crate::shared::commands::Command;

/// A tab the interface shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownTab {
    /// The pane, by a name that stays while the client runs.
    pub pane: String,
    /// The document, as plugins name it, its workspace, and its type.
    pub document: Option<(String, String, String)>,
    /// Or a plugin's own view: the plugin and the view.
    pub view: Option<(String, String)>,
    pub title: String,
    pub active: bool,
}

/// Live progress reported by a running plugin request (`progress.set`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginProgress {
    pub label: String,
    pub current: Option<u64>,
    pub total: Option<u64>,
}

impl PluginProgress {
    /// Formats the progress indicator label for the floating pill / status strip.
    pub fn display_label(&self) -> String {
        match (self.current, self.total) {
            (Some(current), Some(total)) if total > 0 => {
                format!("{} ({current}/{total})", self.label)
            }
            _ => self.label.clone(),
        }
    }
}

/// What a plugin asked the interface to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Asked {
    /// Updates of one of its views shown (section 5.9).
    Update { instance: String, updates: Value },
    /// A view-scoped short-period or one-shot timer (`None` cancels `id`).
    Timer {
        instance: String,
        id: String,
        spec: Option<(u64, bool)>,
    },
    /// Ephemeral `view.presence` state (`None` clears / departs).
    ViewPresence {
        instance: String,
        state: Option<String>,
    },
    /// A command of the client's, in answer to the user.
    Run { command: Command },
    /// Its settings on the device, to keep.
    Settings { plugin: String, value: Value },
    /// Live progress reported during a long-running operation, or `None` to clear.
    Progress {
        plugin: String,
        progress: Option<PluginProgress>,
    },
}

/// What the client knows of the plugin calling.
pub struct Caller<'a> {
    pub plugin: &'a str,
    /// Its document types.
    pub types: &'a [String],
    /// The workspaces the user chose for it, as plugins name them.
    pub workspaces: &'a BTreeSet<String>,
    /// The documents and workspace given in the request.
    pub context: &'a BTreeSet<String>,
    /// Whether `documents:read` is granted.
    pub reads: bool,
}

impl Caller<'_> {
    /// Whether the plugin may read a document of `workspace` and `kind`.
    fn may_read(&self, document: &str, workspace: &str, kind: &str) -> bool {
        let own = refmd_engine_kind(kind).is_some_and(|(plugin, id)| {
            plugin == self.plugin && self.types.iter().any(|t| t == id)
        });
        self.context.contains(document)
            || (self.reads && self.workspaces.contains(workspace))
            || (own && self.context.contains(workspace))
    }
}

/// The plugin and type of a plugin-defined document type, `plugin/type`.
fn refmd_engine_kind(kind: &str) -> Option<(&str, &str)> {
    let (plugin, id) = kind.split_once('/')?;
    (!plugin.is_empty() && !id.is_empty() && !id.contains('/')).then_some((plugin, id))
}

/// Maximum number of queued `view.update` calls retained before draining.
const MAX_QUEUED_UPDATES: usize = 64;
/// Maximum number of concurrent `view.timer` entries per open view instance.
pub const MAX_TIMERS_PER_VIEW: usize = 16;

struct ActiveStream {
    plugin: String,
    instance: Option<String>,
    cancel: Arc<dyn Fn() + Send + Sync>,
}

#[derive(Default)]
struct State {
    tabs: Vec<ShownTab>,
    /// The views shown, by instance, with their plugins.
    views: BTreeMap<String, String>,
    /// Active timer IDs per view instance for synchronous quota enforcement.
    view_timers: BTreeMap<String, BTreeSet<String>>,
    /// Active `network.stream` sessions keyed by stream ID.
    streams: BTreeMap<String, ActiveStream>,
    next_stream_id: u64,
    /// Each plugin's settings on the device.
    settings: BTreeMap<String, Value>,
    /// Plugins that currently have an active progress pill.
    active_progress: BTreeSet<String>,
    asked: Vec<Asked>,
}

/// What the interface shares with plugins' host functions.
#[derive(Clone)]
pub struct ClientCalls {
    state: Arc<Mutex<State>>,
    wake: UnboundedSender<()>,
    woken: Arc<Mutex<Option<UnboundedReceiver<()>>>>,
}

impl Default for ClientCalls {
    fn default() -> Self {
        let (wake, woken) = unbounded();
        Self {
            state: Arc::default(),
            wake,
            woken: Arc::new(Mutex::new(Some(woken))),
        }
    }
}

impl ClientCalls {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// What wakes the interface when a plugin asks something of it, once.
    pub fn take_woken(&self) -> Option<UnboundedReceiver<()>> {
        self.woken
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    fn ask(&self, asked: Asked) {
        self.state().asked.push(asked);
        let _ = self.wake.unbounded_send(());
    }

    /// What plugins asked since the last call.
    pub fn take_asked(&self) -> Vec<Asked> {
        std::mem::take(&mut self.state().asked)
    }

    /// The tabs the interface shows now.
    pub fn set_tabs(&self, tabs: Vec<ShownTab>) {
        let mut state = self.state();
        if state.tabs != tabs {
            state.tabs = tabs;
        }
    }

    /// A view instance of `plugin` shown, or gone with `None` (which also
    /// cancels any active timers and `network.stream` sessions bound to it).
    pub fn set_view(&self, instance: &str, plugin: Option<&str>) {
        let cancels: Vec<Arc<dyn Fn() + Send + Sync>> = {
            let mut state = self.state();
            match plugin {
                Some(plugin) => {
                    state.views.insert(instance.to_owned(), plugin.to_owned());
                    Vec::new()
                }
                None => {
                    state.views.remove(instance);
                    state.view_timers.remove(instance);
                    let doomed: Vec<String> = state
                        .streams
                        .iter()
                        .filter(|(_, entry)| entry.instance.as_deref() == Some(instance))
                        .map(|(id, _)| id.clone())
                        .collect();
                    doomed
                        .into_iter()
                        .filter_map(|id| state.streams.remove(&id).map(|e| e.cancel))
                        .collect()
                }
            }
        };
        for cancel in cancels {
            cancel();
        }
    }

    /// Marks a one-shot `view.timer` as completed so its slot in
    /// [`MAX_TIMERS_PER_VIEW`] is freed.
    pub fn clear_view_timer(&self, instance: &str, id: &str) {
        let mut state = self.state();
        if let Some(set) = state.view_timers.get_mut(instance) {
            set.remove(id);
        }
    }

    /// Registers a new `network.stream` for `plugin` (optionally bound to
    /// `instance`), enforcing [`refmd_plugins::stream::MAX_STREAMS_PER_PLUGIN`]
    /// and view ownership synchronously before any socket opens.
    pub fn register_stream(
        &self,
        plugin: &str,
        instance: Option<&str>,
        cancel: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<String, PluginError> {
        let mut state = self.state();
        if let Some(inst) = instance
            && state.views.get(inst).map(String::as_str) != Some(plugin)
        {
            return Err(PluginError::denied(
                "the instance is not a view of the plugin's that is shown",
            ));
        }
        let active_for_plugin = state
            .streams
            .values()
            .filter(|entry| entry.plugin == plugin)
            .count();
        if active_for_plugin >= refmd_plugins::stream::MAX_STREAMS_PER_PLUGIN {
            return Err(PluginError::limit("too many active network streams"));
        }
        state.next_stream_id = state.next_stream_id.wrapping_add(1);
        let id = format!("stream-{}", state.next_stream_id);
        state.streams.insert(
            id.clone(),
            ActiveStream {
                plugin: plugin.to_owned(),
                instance: instance.map(str::to_owned),
                cancel,
            },
        );
        Ok(id)
    }

    /// Cancels an active `network.stream` if it belongs to `plugin`. Idempotent
    /// when `stream_id` has already finished.
    pub fn cancel_stream(&self, plugin: &str, stream_id: &str) -> bool {
        let cancel = {
            let mut state = self.state();
            if state
                .streams
                .get(stream_id)
                .is_some_and(|entry| entry.plugin == plugin)
            {
                state.streams.remove(stream_id).map(|entry| entry.cancel)
            } else {
                None
            }
        };
        if let Some(cancel) = cancel {
            cancel();
            true
        } else {
            false
        }
    }

    /// Removes a completed `network.stream` from the active quota table.
    pub fn finish_stream(&self, stream_id: &str) {
        self.state().streams.remove(stream_id);
    }

    /// Cancels every active `network.stream` owned by `plugin` (invoked when a
    /// plugin is disabled, replaced, uninstalled, or terminated).
    pub fn cancel_plugin_streams(&self, plugin: &str) {
        let cancels: Vec<Arc<dyn Fn() + Send + Sync>> = {
            let mut state = self.state();
            let doomed: Vec<String> = state
                .streams
                .iter()
                .filter(|(_, entry)| entry.plugin == plugin)
                .map(|(id, _)| id.clone())
                .collect();
            doomed
                .into_iter()
                .filter_map(|id| state.streams.remove(&id).map(|e| e.cancel))
                .collect()
        };
        for cancel in cancels {
            cancel();
        }
    }

    /// Enqueues view `updates` returned directly from a view-bound
    /// `network.chunk` callback and wakes the workbench.
    pub fn push_view_updates(&self, plugin: &str, instance: &str, updates: Value) {
        let Some(arr) = updates.as_array() else {
            return;
        };
        if arr.is_empty() || arr.len() > refmd_plugins::dispatch::MAX_VIEW_UPDATES_PER_CALL {
            return;
        }
        let mut state = self.state();
        if state.views.get(instance).map(String::as_str) != Some(plugin) {
            return;
        }
        let queued = state
            .asked
            .iter()
            .filter(|item| matches!(item, Asked::Update { .. }))
            .count();
        if queued >= MAX_QUEUED_UPDATES {
            return;
        }
        state.asked.push(Asked::Update {
            instance: instance.to_owned(),
            updates,
        });
        drop(state);
        let _ = self.wake.unbounded_send(());
    }

    /// Wakes the workbench after an asynchronous plugin callback (such as
    /// `network.chunk` or `network.end`) wrote to the engine.
    pub fn wake_interface(&self) {
        let _ = self.wake.unbounded_send(());
    }

    /// A plugin's settings on the device, as the interface knows them.
    pub fn set_settings(&self, plugin: &str, value: Value) {
        self.state().settings.insert(plugin.to_owned(), value);
    }

    /// Clears any floating progress indicator left by `plugin` once its
    /// request finishes (including on error or timeout). No-op when `plugin`
    /// never reported progress.
    pub fn clear_progress(&self, plugin: &str) {
        let mut state = self.state();
        if !state.active_progress.remove(plugin) {
            return;
        }
        state.asked.retain(|asked| {
            !matches!(asked, Asked::Progress { plugin: existing, .. } if existing == plugin)
        });
        state.asked.push(Asked::Progress {
            plugin: plugin.to_owned(),
            progress: None,
        });
        drop(state);
        let _ = self.wake.unbounded_send(());
    }

    /// Performs a host function for `caller`, after the dispatcher checked
    /// its grants and that `commands.run` answers the user.
    pub fn call(
        &self,
        caller: &Caller,
        method: &str,
        params: &Value,
    ) -> Result<Value, PluginError> {
        match method {
            "view.update" => {
                let instance = params["instance"].as_str().unwrap_or_default();
                let mut state = self.state();
                if state.views.get(instance).map(String::as_str) != Some(caller.plugin) {
                    return Err(PluginError::denied(
                        "the instance is not a view of the plugin's that is shown",
                    ));
                }
                let Some(updates) = params["updates"].as_array() else {
                    return Err(PluginError::invalid("updates is an array"));
                };
                if updates.len() > refmd_plugins::dispatch::MAX_VIEW_UPDATES_PER_CALL {
                    return Err(PluginError::limit("too many view updates in one call"));
                }
                let queued_updates = state
                    .asked
                    .iter()
                    .filter(|item| matches!(item, Asked::Update { .. }))
                    .count();
                if queued_updates >= MAX_QUEUED_UPDATES {
                    return Err(PluginError::limit("too many pending view updates"));
                }
                state.asked.push(Asked::Update {
                    instance: instance.to_owned(),
                    updates: params["updates"].clone(),
                });
                drop(state);
                let _ = self.wake.unbounded_send(());
                Ok(Value::Null)
            }
            "view.timer" => {
                let instance = params["instance"].as_str().unwrap_or_default();
                let id = params["id"].as_str().unwrap_or_default();
                if id.is_empty() || id.len() > 64 || id.chars().any(char::is_control) {
                    return Err(PluginError::invalid(
                        "timer id must be 1..=64 non-control characters",
                    ));
                }
                let mut state = self.state();
                if state.views.get(instance).map(String::as_str) != Some(caller.plugin) {
                    return Err(PluginError::new(
                        "not_found",
                        "the instance is not a view of the plugin's that is shown",
                    ));
                }
                let spec = match params.get("delay_ms") {
                    Some(Value::Null) => {
                        if let Some(set) = state.view_timers.get_mut(instance) {
                            set.remove(id);
                        }
                        None
                    }
                    Some(val) if val.as_u64().is_some() => {
                        let ms = val.as_u64().unwrap();
                        let repeat = params
                            .get("repeat")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let min_ms = if repeat { 50 } else { 16 };
                        if !(min_ms..=3_600_000).contains(&ms) {
                            return Err(PluginError::invalid(format!(
                                "delay_ms must be between {min_ms} and 3600000"
                            )));
                        }
                        let set = state.view_timers.entry(instance.to_owned()).or_default();
                        if !set.contains(id) && set.len() >= MAX_TIMERS_PER_VIEW {
                            return Err(PluginError::limit("too many active timers on this view"));
                        }
                        set.insert(id.to_owned());
                        Some((ms, repeat))
                    }
                    _ => {
                        return Err(PluginError::invalid("delay_ms must be an integer or null"));
                    }
                };
                state.asked.retain(|item| {
                    !matches!(
                        item,
                        Asked::Timer {
                            instance: ex_inst,
                            id: ex_id,
                            ..
                        } if ex_inst == instance && ex_id == id
                    )
                });
                state.asked.push(Asked::Timer {
                    instance: instance.to_owned(),
                    id: id.to_owned(),
                    spec,
                });
                drop(state);
                let _ = self.wake.unbounded_send(());
                Ok(json!({}))
            }
            "view.presence" => {
                let instance = params["instance"].as_str().unwrap_or_default();
                let Some(raw_state) = params.get("state") else {
                    return Err(PluginError::invalid(
                        "state is required (JSON value or null)",
                    ));
                };
                let serialized = if raw_state.is_null() {
                    None
                } else {
                    let text = serde_json::to_string(raw_state)
                        .map_err(|err| PluginError::invalid(err.to_string()))?;
                    if text.len() > refmd_plugins::dispatch::MAX_VIEW_PRESENCE_BYTES {
                        return Err(PluginError::limit("view.presence state exceeds 4096 bytes"));
                    }
                    Some(text)
                };
                let mut state = self.state();
                if state.views.get(instance).map(String::as_str) != Some(caller.plugin) {
                    return Err(PluginError::new(
                        "not_found",
                        "the instance is not a view of the plugin's that is shown",
                    ));
                }
                state.asked.retain(|item| {
                    !matches!(
                        item,
                        Asked::ViewPresence {
                            instance: ex_inst,
                            ..
                        } if ex_inst == instance
                    )
                });
                state.asked.push(Asked::ViewPresence {
                    instance: instance.to_owned(),
                    state: serialized,
                });
                drop(state);
                let _ = self.wake.unbounded_send(());
                Ok(json!({}))
            }
            "workspace.tabs" => {
                let state = self.state();
                let tabs: Vec<Value> = state
                    .tabs
                    .iter()
                    .filter_map(|tab| {
                        let document = match (&tab.document, &tab.view) {
                            (Some((document, workspace, kind)), _) => {
                                if !caller.may_read(document, workspace, kind) {
                                    return None;
                                }
                                Some(document.clone())
                            }
                            (None, Some((plugin, _))) if plugin == caller.plugin => None,
                            _ => return None,
                        };
                        Some(json!({
                            "pane": tab.pane,
                            "document": document,
                            "view": tab.view.as_ref().map(|(_, view)| view.clone()),
                            "title": tab.title,
                            "active": tab.active,
                        }))
                    })
                    .collect();
                Ok(Value::Array(tabs))
            }
            "commands.list" => Ok(Value::Array(
                Command::ALL
                    .into_iter()
                    .map(|command| json!({ "command": command.id(), "title": command.title() }))
                    .collect(),
            )),
            "commands.run" => {
                let id = params["command"].as_str().unwrap_or_default();
                let command = Command::from_id(id)
                    .ok_or_else(|| PluginError::new("not_found", format!("no command {id}")))?;
                self.ask(Asked::Run { command });
                Ok(Value::Null)
            }
            "settings.get" => Ok(self
                .state()
                .settings
                .get(caller.plugin)
                .cloned()
                .unwrap_or(Value::Null)),
            "settings.set" => {
                let value = params["value"].clone();
                if value.to_string().len() > 1024 * 1024 {
                    return Err(PluginError::limit("settings larger than 1 MiB"));
                }
                self.set_settings(caller.plugin, value.clone());
                self.ask(Asked::Settings {
                    plugin: caller.plugin.to_owned(),
                    value,
                });
                Ok(Value::Null)
            }
            "progress.set" => {
                let raw_label = params["label"]
                    .as_str()
                    .map(|text| {
                        text.split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .chars()
                            .take(160)
                            .collect::<String>()
                    })
                    .unwrap_or_default();
                let progress = (!raw_label.is_empty()).then(|| PluginProgress {
                    label: raw_label,
                    current: params["current"].as_u64(),
                    total: params["total"].as_u64(),
                });
                let mut state = self.state();
                if progress.is_some() {
                    state.active_progress.insert(caller.plugin.to_owned());
                } else {
                    state.active_progress.remove(caller.plugin);
                }
                state.asked.retain(|asked| {
                    !matches!(
                        asked,
                        Asked::Progress { plugin, .. } if plugin == caller.plugin
                    )
                });
                state.asked.push(Asked::Progress {
                    plugin: caller.plugin.to_owned(),
                    progress,
                });
                drop(state);
                let _ = self.wake.unbounded_send(());
                Ok(Value::Null)
            }
            other => Err(PluginError::new(
                "not_found",
                format!("unknown method {other}"),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use futures::StreamExt as _;
    use serde_json::json;

    use super::{Asked, Caller, ClientCalls, PluginProgress, ShownTab};
    use crate::shared::commands::Command;

    fn tab(document: &str, workspace: &str, kind: &str, active: bool) -> ShownTab {
        ShownTab {
            pane: "1".into(),
            document: Some((document.into(), workspace.into(), kind.into())),
            view: None,
            title: document.into(),
            active,
        }
    }

    #[test]
    fn plugins_see_the_tabs_they_may_read_and_ask_the_interface() {
        let calls = ClientCalls::default();
        let mut woken = calls.take_woken().unwrap();
        calls.set_tabs(vec![
            tab("w1.a", "w1", "markdown", true),
            tab("w2.b", "w2", "markdown", false),
            tab("w2.c", "w2", "org.example.board/board", false),
            ShownTab {
                pane: "1".into(),
                document: None,
                view: Some(("org.example.board".into(), "dashboard".into())),
                title: "Dashboard".into(),
                active: false,
            },
            ShownTab {
                pane: "1".into(),
                document: None,
                view: Some(("org.other".into(), "x".into())),
                title: "Other".into(),
                active: false,
            },
        ]);
        let workspaces = BTreeSet::from(["w1".to_owned()]);
        let context = BTreeSet::from(["w2".to_owned()]);
        let types = vec!["board".to_owned()];
        let caller = Caller {
            plugin: "org.example.board",
            types: &types,
            workspaces: &workspaces,
            context: &context,
            reads: true,
        };
        let tabs = calls.call(&caller, "workspace.tabs", &json!({})).unwrap();
        let titles: Vec<&str> = tabs
            .as_array()
            .unwrap()
            .iter()
            .map(|tab| tab["title"].as_str().unwrap())
            .collect();
        // The chosen workspace's document, its own type in the workspace
        // given, and its own view.
        assert_eq!(titles, ["w1.a", "w2.c", "Dashboard"]);
        assert_eq!(tabs[2]["view"], "dashboard");

        // Updates only of its own views shown.
        calls.set_view("7", Some("org.example.board"));
        calls.set_view("8", Some("org.other"));
        assert!(
            calls
                .call(
                    &caller,
                    "view.update",
                    &json!({ "instance": "7", "updates": [] })
                )
                .is_ok()
        );
        assert_eq!(
            calls
                .call(
                    &caller,
                    "view.update",
                    &json!({ "instance": "8", "updates": [] })
                )
                .unwrap_err()
                .code,
            "denied"
        );
        calls
            .call(&caller, "commands.run", &json!({ "command": "new_tab" }))
            .unwrap();
        assert_eq!(
            calls
                .call(
                    &caller,
                    "commands.run",
                    &json!({ "command": "format_disk" })
                )
                .unwrap_err()
                .code,
            "not_found"
        );
        calls
            .call(&caller, "settings.set", &json!({ "value": { "zoom": 2 } }))
            .unwrap();
        assert_eq!(
            calls.call(&caller, "settings.get", &json!({})).unwrap(),
            json!({ "zoom": 2 })
        );
        assert_eq!(
            calls.take_asked(),
            vec![
                Asked::Update {
                    instance: "7".into(),
                    updates: json!([]),
                },
                Asked::Run {
                    command: Command::NewTab,
                },
                Asked::Settings {
                    plugin: "org.example.board".into(),
                    value: json!({ "zoom": 2 }),
                },
            ]
        );
        assert!(futures::executor::block_on(woken.next()).is_some());
        let listed = calls.call(&caller, "commands.list", &json!({})).unwrap();
        assert!(
            listed
                .as_array()
                .unwrap()
                .iter()
                .any(|command| command["command"] == "new_tab")
        );

        // `progress.set` coalesces per plugin and `clear_progress` clears it.
        calls
            .call(
                &caller,
                "progress.set",
                &json!({ "label": "Outline: syncing", "current": 1, "total": 5 }),
            )
            .unwrap();
        calls
            .call(
                &caller,
                "progress.set",
                &json!({ "label": "Outline: syncing", "current": 2, "total": 5 }),
            )
            .unwrap();
        assert_eq!(
            calls.take_asked(),
            vec![Asked::Progress {
                plugin: "org.example.board".into(),
                progress: Some(PluginProgress {
                    label: "Outline: syncing".into(),
                    current: Some(2),
                    total: Some(5),
                }),
            }]
        );
        calls.clear_progress("org.example.board");
        assert_eq!(
            calls.take_asked(),
            vec![Asked::Progress {
                plugin: "org.example.board".into(),
                progress: None,
            }]
        );
        // Subsequent clear when no progress is active is a no-op.
        calls.clear_progress("org.example.board");
        assert!(calls.take_asked().is_empty());
    }

    #[test]
    fn view_timers_and_streams_enforce_quotas_ownership_and_auto_cancel_on_view_close() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = ClientCalls::default();
        calls.set_view("10", Some("org.example.board"));
        calls.set_view("20", Some("org.other"));

        let workspaces = BTreeSet::new();
        let context = BTreeSet::new();
        let types = Vec::new();
        let caller = Caller {
            plugin: "org.example.board",
            types: &types,
            workspaces: &workspaces,
            context: &context,
            reads: false,
        };

        // Cannot schedule a timer on another plugin's view or a closed view.
        assert_eq!(
            calls
                .call(
                    &caller,
                    "view.timer",
                    &json!({ "instance": "20", "id": "tick", "delay_ms": 50, "repeat": true })
                )
                .unwrap_err()
                .code,
            "not_found"
        );

        // Schedule up to MAX_TIMERS_PER_VIEW (16) distinct timers; 17th hits `limit`,
        // while overwriting an existing timer ID succeeds and null cancels free slots.
        for i in 0..super::MAX_TIMERS_PER_VIEW {
            calls
                .call(
                    &caller,
                    "view.timer",
                    &json!({ "instance": "10", "id": format!("t{i}"), "delay_ms": 20 }),
                )
                .unwrap();
        }
        assert_eq!(
            calls
                .call(
                    &caller,
                    "view.timer",
                    &json!({ "instance": "10", "id": "overflow", "delay_ms": 20 })
                )
                .unwrap_err()
                .code,
            "limit"
        );
        // Replacing an existing ID does not consume an extra slot.
        calls
            .call(
                &caller,
                "view.timer",
                &json!({ "instance": "10", "id": "t0", "delay_ms": 100, "repeat": true }),
            )
            .unwrap();
        // Cancelling frees a slot.
        calls
            .call(
                &caller,
                "view.timer",
                &json!({ "instance": "10", "id": "t0", "delay_ms": null }),
            )
            .unwrap();
        calls
            .call(
                &caller,
                "view.timer",
                &json!({ "instance": "10", "id": "reused", "delay_ms": 20 }),
            )
            .unwrap();

        // Stream quota (4 per plugin), cross-plugin isolation, and automatic
        // cancellation on view close & plugin stop.
        let cancelled_count = Arc::new(AtomicUsize::new(0));
        let mk_cancel = || {
            let c = cancelled_count.clone();
            Arc::new(move || {
                c.fetch_add(1, Ordering::SeqCst);
            }) as Arc<dyn Fn() + Send + Sync>
        };

        assert_eq!(
            calls
                .register_stream("org.example.board", Some("20"), mk_cancel())
                .unwrap_err()
                .code,
            "denied"
        );
        let s1 = calls
            .register_stream("org.example.board", Some("10"), mk_cancel())
            .unwrap();
        let s2 = calls
            .register_stream("org.example.board", Some("10"), mk_cancel())
            .unwrap();
        let s3 = calls
            .register_stream("org.example.board", None, mk_cancel())
            .unwrap();
        let s4 = calls
            .register_stream("org.example.board", None, mk_cancel())
            .unwrap();
        assert_eq!(
            calls
                .register_stream("org.example.board", None, mk_cancel())
                .unwrap_err()
                .code,
            "limit"
        );
        // Another plugin cannot cancel `s1`.
        assert!(!calls.cancel_stream("org.other", &s1));
        assert_eq!(cancelled_count.load(Ordering::SeqCst), 0);

        // Closing view "10" automatically cancels `s1` and `s2` (bound to "10")
        // while leaving `s3` and `s4` running.
        calls.set_view("10", None);
        assert_eq!(cancelled_count.load(Ordering::SeqCst), 2);
        assert!(!calls.cancel_stream("org.example.board", &s2));

        // Explicit cancel of `s3` and plugin stop for `s4`.
        assert!(calls.cancel_stream("org.example.board", &s3));
        assert_eq!(cancelled_count.load(Ordering::SeqCst), 3);
        calls.cancel_plugin_streams("org.example.board");
        assert_eq!(cancelled_count.load(Ordering::SeqCst), 4);
        calls.finish_stream(&s4);

        // `view.presence` enforces view ownership, 4 KiB state cap, and coalescing.
        calls.set_view("30", Some("org.example.board"));
        assert_eq!(
            calls
                .call(
                    &caller,
                    "view.presence",
                    &json!({ "instance": "99", "state": { "x": 1 } }),
                )
                .unwrap_err()
                .code,
            "not_found"
        );
        assert_eq!(
            calls
                .call(
                    &caller,
                    "view.presence",
                    &json!({ "instance": "30", "state": { "pad": "z".repeat(4096) } }),
                )
                .unwrap_err()
                .code,
            "limit"
        );
        let _ = calls.take_asked();
        calls
            .call(
                &caller,
                "view.presence",
                &json!({ "instance": "30", "state": { "x": 1 } }),
            )
            .unwrap();
        calls
            .call(
                &caller,
                "view.presence",
                &json!({ "instance": "30", "state": { "x": 2 } }),
            )
            .unwrap();
        let asked = calls.take_asked();
        assert_eq!(
            asked,
            vec![Asked::ViewPresence {
                instance: "30".into(),
                state: Some(r#"{"x":2}"#.into()),
            }]
        );
    }
}
