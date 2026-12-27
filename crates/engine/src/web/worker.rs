//! The engine's dedicated worker: it holds the store and the session of the
//! signed-in user and answers the requests of the user interface
//! ([`super::messages`]).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use js_sys::Date;
use serde::Deserialize;
use wasm_bindgen::prelude::*;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::spawn_local;
use web_sys::{DedicatedWorkerGlobalScope, MessageEvent};

use super::http::{self, TokenError};
use super::keys;
use super::messages::{
    self, BusMessage, Call, Document, Hit, IncomingBusMessage, OpeningStep, Reply, Request, Start,
    Status, TabMessage, WorkerMessage, Workspace, decode_id, encode_id,
};
use super::session::{SessionEvent, WebSession};
use super::{guest_worker, handlers, opfs, tabs};
use crate::store::{DatabaseKey, Store, StoreError};
use crate::{Engine, Error, Id};

struct TabConnection {
    channel: JsValue,
    _closure: Closure<dyn FnMut(JsValue)>,
}

#[derive(Deserialize)]
struct ControlMessage {
    #[serde(rename = "__refmd_control")]
    control: String,
}

thread_local! {
    static SESSION: RefCell<Option<WebSession>> = const { RefCell::new(None) };
    static PENDING_SIGN_OUT: RefCell<Option<Id>> = const { RefCell::new(None) };
    static SIGNING_OUT: Cell<bool> = const { Cell::new(false) };
    static STARTING: Cell<bool> = const { Cell::new(false) };
    static LEADER_MODE: Cell<bool> = const { Cell::new(false) };
    static ELECTING: Cell<bool> = const { Cell::new(false) };
    static LEADER_ID: RefCell<Option<String>> = const { RefCell::new(None) };
    static LAST_STATUS: RefCell<Status> = const { RefCell::new(Status::Connecting) };
    static CONNECTED_TABS: RefCell<HashMap<String, TabConnection>> = RefCell::new(HashMap::new());
    static TAB_PRESENCE: RefCell<HashMap<String, HashSet<(Id, Id)>>> = RefCell::new(HashMap::new());
}

struct StartGuard;

impl StartGuard {
    fn acquire() -> Result<Self, String> {
        STARTING.with(|starting| {
            if starting.replace(true) {
                Err("session startup already in progress".to_owned())
            } else {
                Ok(Self)
            }
        })
    }
}

impl Drop for StartGuard {
    fn drop(&mut self) {
        STARTING.with(|starting| starting.set(false));
    }
}

/// The current time in milliseconds since the Unix epoch.
fn now() -> u64 {
    Date::now() as u64
}

fn scope() -> Result<DedicatedWorkerGlobalScope, JsValue> {
    js_sys::global()
        .dyn_into::<DedicatedWorkerGlobalScope>()
        .map_err(JsValue::from)
}

pub(super) fn post(message: &WorkerMessage) {
    if let WorkerMessage::Status { status } = message {
        LAST_STATUS.with(|last| *last.borrow_mut() = status.clone());
    }
    if LEADER_MODE.with(Cell::get) {
        if let Ok(bus) = tabs::bus_channel()
            && let Ok(bytes) = refmd_model::encode_wire(&BusMessage::Event {
                message: message.clone(),
            })
        {
            tabs::post_channel_bytes(&bus, &bytes);
        }
        return;
    }
    if let (Ok(scope), Ok(bytes)) = (scope(), refmd_model::encode_wire(message)) {
        let payload = js_sys::Uint8Array::from(bytes.as_slice());
        let _ = scope.post_message(payload.as_ref());
    }
}

fn post_except(exclude_tab: &str, message: &WorkerMessage) {
    if !LEADER_MODE.with(Cell::get) {
        return;
    }
    if let Ok(bus) = tabs::bus_channel()
        && let Ok(bytes) = refmd_model::encode_wire(&BusMessage::EventExcept {
            exclude: exclude_tab.to_owned(),
            message: message.clone(),
        })
    {
        tabs::post_channel_bytes(&bus, &bytes);
    }
}

fn send_tab_message(channel: &JsValue, message: &TabMessage) {
    if let Ok(bytes) = refmd_model::encode_wire(message) {
        tabs::post_channel_bytes(channel, &bytes);
    }
}

fn current_leader_id() -> String {
    LEADER_ID.with(|id| id.borrow().clone()).unwrap_or_default()
}

fn current_status() -> Status {
    LAST_STATUS.with(|status| status.borrow().clone())
}

fn connect_tab(tab_id: String) {
    if !LEADER_MODE.with(Cell::get) {
        return;
    }
    let leader = current_leader_id();
    let status = current_status();
    let already = CONNECTED_TABS.with(|tabs| {
        tabs.borrow().get(&tab_id).map(|conn| {
            send_tab_message(
                &conn.channel,
                &TabMessage::Connected {
                    leader: leader.clone(),
                    status: status.clone(),
                },
            );
        })
    });
    if already.is_some() {
        return;
    }
    let Ok(channel) = tabs::open_channel(&tabs::tab_channel_name(&tab_id)) else {
        return;
    };
    let reply_channel = channel.clone();
    let rpc_tab = tab_id.clone();
    let Ok(closure) = tabs::on_channel_bytes(&channel, move |bytes| {
        let Ok(request) = refmd_model::decode_wire::<Request>(&bytes) else {
            return;
        };
        let reply_channel = reply_channel.clone();
        let tab = rpc_tab.clone();
        spawn_local(async move {
            let result = answer_for_tab(Some(&tab), request.call).await;
            send_tab_message(
                &reply_channel,
                &TabMessage::Response {
                    message: WorkerMessage::Response {
                        id: request.id,
                        result,
                    },
                },
            );
        });
    }) else {
        tabs::close_channel(&channel);
        return;
    };
    CONNECTED_TABS.with(|tabs| {
        tabs.borrow_mut().insert(
            tab_id.clone(),
            TabConnection {
                channel: channel.clone(),
                _closure: closure,
            },
        );
    });
    let close_tab = tab_id.clone();
    let _ = tabs::watch_tab_close(&tab_id, move || {
        disconnect_tab(&close_tab);
    });
    send_tab_message(&channel, &TabMessage::Connected { leader, status });
}

fn disconnect_tab(tab_id: &str) {
    if let Some(conn) = CONNECTED_TABS.with(|tabs| tabs.borrow_mut().remove(tab_id)) {
        tabs::close_channel(&conn.channel);
    }
    let released = TAB_PRESENCE.with(|presence| {
        let mut map = presence.borrow_mut();
        let Some(docs) = map.remove(tab_id) else {
            return Vec::new();
        };
        docs.into_iter()
            .filter(|doc| !map.values().any(|other| other.contains(doc)))
            .collect::<Vec<_>>()
    });
    for (workspace, resource) in released {
        let _ = with_presence(|presence| presence.close(workspace, resource));
    }
}

async fn run_leader_election() {
    if ELECTING.with(|flag| flag.replace(true)) {
        return;
    }
    if tabs::acquire(true).await.is_err() {
        return;
    }
    let leader_id = Id::random()
        .map(|id| encode_id(&id))
        .unwrap_or_else(|_| format!("leader-{}", now()));
    LEADER_ID.with(|slot| *slot.borrow_mut() = Some(leader_id.clone()));
    LEADER_MODE.with(|flag| flag.set(true));
    if let Ok(bus) = tabs::bus_channel() {
        if let Ok(closure) = tabs::on_channel_bytes(&bus, |bytes| {
            if let Ok(IncomingBusMessage::TabHere { tab }) =
                refmd_model::decode_wire::<IncomingBusMessage>(&bytes)
            {
                connect_tab(tab);
            }
        }) {
            closure.forget();
        }
        if let Ok(announce) =
            refmd_model::encode_wire(&BusMessage::LeaderHere { leader: leader_id })
        {
            tabs::post_channel_bytes(&bus, &announce);
        }
    }
}

/// The database file of an account.
fn database(account: &Id) -> String {
    format!("/{}.db", encode_id(account))
}

/// The name of the database key of an account.
fn key_name(account: &Id) -> String {
    encode_id(account)
}

/// Synchronously tears down the worker's SQLite connections, OPFS access
/// handles, BroadcastChannels, and Web Lock before closing the worker scope.
fn shutdown_worker() {
    SESSION.with(|slot| {
        if let Some(session) = slot.borrow_mut().take() {
            if let Ok(mut engine) = session.engine().try_borrow_mut() {
                let _ = engine.save_all_workspace_checkpoints();
                engine.store_mut().close_for_shutdown();
            }
            session.stop();
            drop(session);
        }
    });
    guest_worker::shutdown();
    opfs::pause();
    CONNECTED_TABS.with(|tabs_map| {
        for (_, conn) in tabs_map.borrow_mut().drain() {
            tabs::close_channel(&conn.channel);
        }
    });
    TAB_PRESENCE.with(|presence| presence.borrow_mut().clear());
    tabs::close_bus();
    tabs::release();
    if let Ok(global) = scope() {
        global.close();
    }
}

/// Reports monotonic `Engine::open_with_progress` percentages to connected
/// tabs while an uncheckpointed store is migrating or replaying.
fn report_opening_progress(percent: u8) {
    let (step, percent) = if percent < 100 {
        (OpeningStep::LoadingWorkspaces, Some(percent))
    } else {
        (OpeningStep::OpeningNotes, Some(100))
    };
    post(&WorkerMessage::OpeningProgress { step, percent });
}

/// Starts answering requests. Call once, from the worker's entry point.
pub fn start() -> Result<(), JsValue> {
    let global = scope()?;
    let handler = Closure::<dyn FnMut(MessageEvent)>::new(|event: MessageEvent| {
        let data = event.data();
        if let Some(text) = data.as_string() {
            if let Ok(ctrl) = serde_json::from_str::<ControlMessage>(&text) {
                match ctrl.control.as_str() {
                    "elect_leader" => {
                        spawn_local(run_leader_election());
                    }
                    "shutdown" => {
                        shutdown_worker();
                    }
                    "cancel_candidate" if !LEADER_MODE.with(Cell::get) => {
                        shutdown_worker();
                    }
                    _ => {}
                }
            }
            return;
        }
        let Ok(array) = data.dyn_into::<js_sys::Uint8Array>() else {
            return;
        };
        let bytes = array.to_vec();
        let Ok(request) = refmd_model::decode_wire::<Request>(&bytes) else {
            return;
        };
        spawn_local(async move {
            let result = answer_for_tab(None, request.call).await;
            post(&WorkerMessage::Response {
                id: request.id,
                result,
            });
        });
    });
    global.set_onmessage(Some(handler.as_ref().unchecked_ref()));
    handler.forget();
    // The session follows the browser's network at once, rather than when
    // its socket times out or its next attempt comes.
    for online in [true, false] {
        let changed = Closure::<dyn FnMut()>::new(move || {
            super::session::set_page_online(online);
            SESSION.with(|session| {
                if let Some(session) = session.borrow().as_ref() {
                    session.network_changed(online);
                }
            });
        });
        if online {
            global.set_ononline(Some(changed.as_ref().unchecked_ref()));
        } else {
            global.set_onoffline(Some(changed.as_ref().unchecked_ref()));
        }
        changed.forget();
    }
    post(&WorkerMessage::Ready);
    Ok(())
}

/// A message for the user about an engine failure, worded as the desktop
/// client words it.
pub(super) fn engine_error(error: Error) -> String {
    match error {
        Error::NoWorkspace => {
            "This workspace isn't ready on this device yet. Wait for it to sync, then try again."
                .to_owned()
        }
        Error::NoAccount => "Create your account first.".to_owned(),
        other => format!("Something went wrong: {other}."),
    }
}

fn id(text: &str) -> Result<Id, String> {
    decode_id(text).ok_or_else(|| "invalid identifier".to_owned())
}

/// The open session's engine.
pub(super) fn shared_engine() -> Result<super::channel::SharedEngine, String> {
    SESSION
        .with(|session| {
            session
                .borrow()
                .as_ref()
                .map(|session| session.engine().clone())
        })
        .ok_or_else(|| "no session is open".to_owned())
}

/// Runs `body` with the open session's engine.
pub(super) fn with_engine<T>(
    body: impl FnOnce(&mut Engine) -> Result<T, Error>,
) -> Result<T, String> {
    SESSION.with(|session| {
        let session = session.borrow();
        let session = session.as_ref().ok_or("no session is open")?;
        let result = body(&mut session.engine().borrow_mut()).map_err(engine_error);
        Ok::<_, String>(result)
    })?
}

/// Runs `body` with the open session's presence.
fn with_presence(body: impl FnOnce(&super::presence::WebPresence)) -> Result<Reply, String> {
    SESSION.with(|session| {
        let session = session.borrow();
        let session = session.as_ref().ok_or("no session is open")?;
        body(session.presence());
        Ok(Reply::Done)
    })
}

/// Tells the session that local changes wait to be sent.
pub(super) fn changed() {
    SESSION.with(|session| {
        if let Some(session) = session.borrow().as_ref() {
            session.changed();
        }
    });
}

#[derive(Default)]
pub(super) struct TabChanges {
    workspaces: Vec<String>,
    documents: Vec<(String, String)>,
    account: bool,
}

impl TabChanges {
    pub(super) fn workspace(&mut self, workspace: impl Into<String>) {
        let workspace = workspace.into();
        if !self.workspaces.contains(&workspace) {
            self.workspaces.push(workspace);
        }
    }

    pub(super) fn document(&mut self, workspace: impl Into<String>, resource: impl Into<String>) {
        let workspace = workspace.into();
        let resource = resource.into();
        self.workspace(workspace.clone());
        let key = (workspace, resource);
        if !self.documents.contains(&key) {
            self.documents.push(key);
        }
    }

    pub(super) fn account(&mut self) {
        self.account = true;
    }
}

fn notify_other_tabs(
    source_tab: Option<&str>,
    workspaces: Vec<String>,
    documents: Vec<(String, String)>,
    account: bool,
) {
    let Some(tab) = source_tab else {
        return;
    };
    let accounts = if account {
        SESSION
            .with(|session| session.borrow().as_ref().map(|s| encode_id(&s.account())))
            .into_iter()
            .collect()
    } else {
        Vec::new()
    };
    if workspaces.is_empty() && documents.is_empty() && accounts.is_empty() {
        return;
    }
    post_except(
        tab,
        &WorkerMessage::Changed {
            workspaces,
            documents,
            accounts,
            account_messages: account,
        },
    );
}

fn needs_active_session(call: &Call) -> bool {
    !matches!(
        call,
        Call::Start
            | Call::CreateAccount { .. }
            | Call::CheckHandleAvailable { .. }
            | Call::RemoveLocalData { .. }
            | Call::ResetAccount { .. }
            | Call::ResetEnrolledAccount { .. }
            | Call::AddThisDevice
            | Call::SignOut
            | Call::SwitchAccount
            | Call::Network { .. }
    )
}

async fn answer_for_tab(source_tab: Option<&str>, call: Call) -> Result<Reply, String> {
    if let Call::Network { online } = call {
        if super::session::set_page_online(online) {
            SESSION.with(|session| {
                if let Some(session) = session.borrow().as_ref() {
                    session.network_changed(online);
                }
            });
        }
        return Ok(Reply::Done);
    }
    // A guest of a share link answers the document requests itself.
    if guest_worker::handles(&call) {
        return guest_worker::answer(call).await;
    }
    // After a leader failover, a follower tab may issue an RPC before
    // `Call::Start` runs on the new leader; open the session automatically
    // unless sign-out or account switch is already tearing down the session.
    if LEADER_MODE.with(Cell::get)
        && !SIGNING_OUT.with(Cell::get)
        && PENDING_SIGN_OUT.with(|slot| slot.borrow().is_none())
        && needs_active_session(&call)
        && SESSION.with(|session| session.borrow().is_none())
    {
        let _ = start_session(false).await;
    }
    match call {
        Call::Start => start_session(false)
            .await
            .map(|start| Reply::Started { start }),
        Call::CreateAccount {
            display_name,
            default_workspace,
            recovery_key,
            language,
        } => create_account(display_name, default_workspace, recovery_key, language).await,
        Call::CheckHandleAvailable { localpart } => {
            crate::api_client::check_handle_available(&http::WebTransport, &localpart)
                .await
                .map(|available| Reply::HandleAvailable { available })
                .map_err(http::map_web_ui_error)
        }
        Call::RemoveLocalData { account } => {
            let account = decode_id(&account).ok_or("invalid account")?;
            remove_local_data(account).await.map(|()| Reply::Done)
        }
        Call::ResetAccount {
            display_name,
            default_workspace,
            language,
        } => reset_account(display_name, default_workspace, language, false).await,
        Call::ResetEnrolledAccount {
            display_name,
            default_workspace,
            language,
        } => reset_account(display_name, default_workspace, language, true).await,
        Call::Workspaces => with_engine(|engine| {
            Ok(Reply::Workspaces {
                workspaces: engine
                    .workspaces()?
                    .into_iter()
                    .map(|workspace| Workspace {
                        id: encode_id(&workspace.workspace),
                        name: workspace.name,
                        pending: workspace.pending,
                        can_edit: workspace.can_edit,
                        personal: workspace.personal,
                        permissions: workspace.permissions,
                        owned_by_other: workspace.owned_by_other,
                        owner_name: workspace.owner_name,
                    })
                    .collect(),
            })
        }),
        Call::Documents { workspace } => {
            let workspace = id(&workspace)?;
            with_engine(|engine| {
                Ok(Reply::Documents {
                    documents: engine
                        .documents(workspace)?
                        .into_iter()
                        .map(|document| Document {
                            id: encode_id(&document.resource),
                            title: document.title,
                            kind: document.kind,
                            parent: document.parent.as_ref().map(encode_id),
                            trashed: document.trashed,
                        })
                        .collect(),
                })
            })
        }
        Call::DocumentText {
            workspace,
            resource,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            // A document the catch-up has not reached yet is fetched; it is
            // reported as changed when it arrives.
            let pending = SESSION.with(|session| {
                session.borrow().as_ref().is_some_and(|session| {
                    session.open_document(workspace, resource);
                    session.document_pending(workspace, resource)
                })
            });
            with_engine(|engine| {
                Ok(Reply::Text {
                    text: engine.document_text(workspace, resource)?,
                    pending,
                })
            })
        }
        Call::Search { query } => with_engine(|engine| {
            Ok(Reply::Hits {
                hits: engine
                    .search(&query)?
                    .into_iter()
                    .map(|hit| Hit {
                        workspace: encode_id(&hit.workspace),
                        resource: encode_id(&hit.resource),
                        title: hit.title,
                        snippet: hit.snippet,
                        line: hit.line,
                    })
                    .collect(),
                unindexed: engine.index_pending_count()?,
            })
        }),
        Call::CreateWorkspace { name } => {
            let workspace = with_engine(|engine| engine.create_workspace(&name, now()))?;
            changed();
            let encoded = encode_id(&workspace);
            notify_other_tabs(source_tab, vec![encoded.clone()], Vec::new(), false);
            Ok(Reply::Created { id: encoded })
        }
        Call::CreateDocument {
            workspace,
            title,
            kind,
            parent,
        } => {
            let ws_encoded = workspace.clone();
            let workspace = id(&workspace)?;
            let parent = parent.as_deref().map(id).transpose()?;
            let resource = with_engine(|engine| {
                engine.create_document(workspace, &title, &kind, parent, now())
            })?;
            changed();
            let res_encoded = encode_id(&resource);
            notify_other_tabs(
                source_tab,
                vec![ws_encoded.clone()],
                vec![(ws_encoded, res_encoded.clone())],
                false,
            );
            Ok(Reply::Created { id: res_encoded })
        }
        Call::SetText {
            workspace,
            resource,
            text,
        } => {
            let (ws_encoded, res_encoded) = (workspace.clone(), resource.clone());
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            if with_engine(|engine| engine.set_document_text(workspace, resource, &text, now()))? {
                changed();
                notify_other_tabs(
                    source_tab,
                    Vec::new(),
                    vec![(ws_encoded, res_encoded)],
                    false,
                );
            }
            Ok(Reply::Done)
        }
        Call::Rename {
            workspace,
            resource,
            title,
        } => {
            let (ws_encoded, res_encoded) = (workspace.clone(), resource.clone());
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            with_engine(|engine| engine.rename_document(workspace, resource, &title, now()))?;
            changed();
            notify_other_tabs(
                source_tab,
                vec![ws_encoded.clone()],
                vec![(ws_encoded, res_encoded)],
                false,
            );
            Ok(Reply::Done)
        }
        Call::SignOut => sign_out().await.map(|()| Reply::Done),
        Call::SwitchAccount => switch_account().await.map(|()| Reply::Done),
        Call::Setting { name } => with_engine(|engine| {
            Ok(Reply::Setting {
                value: engine
                    .device_setting(&format!("ui.{name}"))?
                    .and_then(|bytes| String::from_utf8(bytes).ok()),
            })
        }),
        Call::SetSetting { name, value } => {
            let queued = with_engine(|engine| engine.set_ui_setting(&name, &value, now()))?;
            if queued {
                changed();
                notify_other_tabs(source_tab, Vec::new(), Vec::new(), true);
            }
            Ok(Reply::Done)
        }
        Call::OpenPresence {
            workspace,
            resource,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let should_open = match source_tab {
                Some(tab) => TAB_PRESENCE.with(|presence| {
                    let mut map = presence.borrow_mut();
                    let already_open = map
                        .values()
                        .any(|docs| docs.contains(&(workspace, resource)));
                    map.entry(tab.to_owned())
                        .or_default()
                        .insert((workspace, resource));
                    !already_open
                }),
                None => true,
            };
            if should_open {
                with_presence(|presence| presence.open(workspace, resource))
            } else {
                Ok(Reply::Done)
            }
        }
        Call::SendPresence {
            workspace,
            resource,
            anchor,
            head,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            with_presence(|presence| {
                presence.update(workspace, resource, anchor as usize, head as usize)
            })
        }
        Call::SendViewPresence {
            workspace,
            resource,
            plugin,
            view,
            state,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            with_presence(|presence| {
                presence.send_view_presence(workspace, resource, plugin, view, state)
            })
        }
        Call::ClosePresence {
            workspace,
            resource,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let should_close = match source_tab {
                Some(tab) => TAB_PRESENCE.with(|presence| {
                    let mut map = presence.borrow_mut();
                    if let Some(docs) = map.get_mut(tab) {
                        docs.remove(&(workspace, resource));
                    }
                    !map.values()
                        .any(|docs| docs.contains(&(workspace, resource)))
                }),
                None => true,
            };
            if should_close {
                with_presence(|presence| presence.close(workspace, resource))
            } else {
                Ok(Reply::Done)
            }
        }
        Call::AddThisDevice => add_this_device()
            .await
            .map(|start| Reply::Started { start }),
        other => {
            let mut tab_changes = TabChanges::default();
            let reply = handlers::answer(other, &mut tab_changes).await?;
            notify_other_tabs(
                source_tab,
                tab_changes.workspaces,
                tab_changes.documents,
                tab_changes.account,
            );
            Ok(reply)
        }
    }
}

/// Opens the session of the signed-in user if this browser holds its
/// account. Unless `wait` is set, another tab holding the store is reported
/// instead of waited for.
async fn start_session(wait: bool) -> Result<Start, String> {
    SIGNING_OUT.with(|flag| flag.set(false));
    // If another tab's `Start` is already in progress on this leader, wait for
    // it to finish instead of failing with a concurrent startup error.
    for _ in 0..200 {
        if !STARTING.with(Cell::get) {
            break;
        }
        gloo_timers::future::sleep(std::time::Duration::from_millis(25)).await;
    }
    if let Some(account) =
        SESSION.with(|session| session.borrow().as_ref().map(WebSession::account))
    {
        return Ok(Start::Open {
            account: encode_id(&account),
            enrolled: full_device(),
        });
    }
    let _guard = StartGuard::acquire()?;
    if !tabs::acquire(wait).await? {
        return Ok(Start::OpenElsewhere);
    }
    let ((opfs_res, (remembered, preloaded_key)), token_res) = futures::future::join(
        futures::future::join(opfs::install(), async {
            let last = keys::last()
                .await
                .ok()
                .flatten()
                .and_then(|last| decode_id(&last));
            let preloaded = match last {
                Some(acc) => keys::load(&key_name(&acc))
                    .await
                    .ok()
                    .flatten()
                    .map(|k| (acc, k)),
                None => None,
            };
            (last, preloaded)
        }),
        http::socket_token_for_startup(),
    )
    .await;
    opfs_res?;
    let (account, owner_user, initial_token) = match token_res {
        Ok(token) => match token.account {
            Some(account) => {
                let user = token.user.clone();
                (account, Some(user), Some(token))
            }
            // An account created here whose first submission has not been
            // stored yet is not bound to the user; only open one recorded as
            // belonging to this signed-in user so another user's leftover
            // local data is never opened.
            None => match owned_local_account(&token.user).await? {
                Some(account) => {
                    let user = token.user.clone();
                    (account, Some(user), Some(token))
                }
                None => return needs_account().await,
            },
        },
        Err(TokenError::SignedOut) => return Ok(Start::SignedOut),
        // The server cannot be reached: the account this browser holds opens
        // from its own data and key, and its session reports itself offline
        // and asks the server again once it is reached, ending if the user
        // is signed out (requirement 2.4).
        Err(error) => match super::offline::offline_account(&local_accounts().await?, remembered) {
            Some(account) => (account, None, None),
            None => return Err(error.to_string()),
        },
    };
    let path = database(&account);
    if !opfs::exists(&path) {
        return Ok(Start::OtherDevice);
    }
    let key = match preloaded_key {
        Some((pre_acc, key)) if pre_acc == account => key,
        _ => match keys::load(&key_name(&account))
            .await
            .map_err(|error| error.to_string())?
        {
            Some(key) => key,
            None => return Ok(Start::OtherDevice),
        },
    };
    // Data written by an incompatible version is not opened: the page
    // offers to remove it (storage, section 1).
    let incompatible = || Start::Incompatible {
        account: encode_id(&account),
    };
    post(&WorkerMessage::OpeningProgress {
        step: OpeningStep::LoadingWorkspaces,
        percent: None,
    });
    let store = match Store::open(&PathBuf::from(path), &key) {
        Ok(store) => store,
        Err(StoreError::Incompatible) => return Ok(incompatible()),
        Err(error) => return Err(error.to_string()),
    };
    let engine = match Engine::open_with_progress(store, report_opening_progress) {
        Ok(engine) => engine,
        Err(Error::Store(StoreError::Incompatible)) => return Ok(incompatible()),
        Err(error) => return Err(engine_error(error)),
    };
    if let Some(user) = owner_user {
        let _ = keys::set_owner(&encode_id(&account), &user).await;
    }
    open(engine, account, initial_token);
    Ok(Start::Open {
        account: encode_id(&account),
        enrolled: full_device(),
    })
}

/// Whether the open session's browser is enrolled in its account: a full
/// device, or one with limited access to some workspaces.
fn full_device() -> bool {
    with_engine(|engine| Ok(engine.is_full_device()? || engine.is_restricted_device()?))
        .unwrap_or(false)
}

/// Adds this browser to the signed-in user's account, created on another
/// device: creates its device keys and opens its session, which waits for
/// another device or the recovery key to certify it.
async fn add_this_device() -> Result<Start, String> {
    SIGNING_OUT.with(|flag| flag.set(false));
    let _guard = StartGuard::acquire()?;
    if SESSION.with(|session| session.borrow().is_some()) {
        return start_session(false).await;
    }
    if !tabs::acquire(false).await? {
        return Ok(Start::OpenElsewhere);
    }
    let (opfs_res, token_res) = futures::future::join(opfs::install(), http::socket_token()).await;
    opfs_res?;
    let (account, user, initial_token) = match token_res {
        Ok(token) => match token.account {
            Some(account) => {
                let user = token.user.clone();
                (account, user, Some(token))
            }
            None => return needs_account().await,
        },
        Err(TokenError::SignedOut) => return Ok(Start::SignedOut),
        Err(error) => return Err(error.to_string()),
    };
    if opfs::exists(&database(&account)) {
        return start_session(false).await;
    }
    // The database is written once the device keys exist, as when an account
    // is created.
    let memory = DatabaseKey::generate().map_err(|error| error.to_string())?;
    let mut engine =
        Engine::open(Store::open_in_memory(&memory).map_err(|error| error.to_string())?)
            .map_err(engine_error)?;
    engine.prepare_device(account).map_err(engine_error)?;
    let key = keys::load_or_create(&key_name(&account))
        .await
        .map_err(|error| error.to_string())?;
    opfs::reserve(2).await?;
    let path = PathBuf::from(database(&account));
    engine
        .store()
        .export(&path, &key)
        .map_err(|error| error.to_string())?;
    drop(engine);
    let store = Store::open(&path, &key).map_err(|error| error.to_string())?;
    let engine = Engine::open(store).map_err(engine_error)?;
    let _ = keys::set_owner(&encode_id(&account), &user).await;
    open(engine, account, initial_token);
    Ok(Start::Open {
        account: encode_id(&account),
        enrolled: false,
    })
}

/// Generates a fresh recovery key to show on the one-screen setup before
/// creating the account.
async fn needs_account() -> Result<Start, String> {
    let key = refmd_protocol::account::RecoveryKey::generate()
        .map_err(|error| error.to_string())?
        .to_text();
    let info = http::server_info().await.ok();
    let federation_enabled = info.as_ref().is_some_and(|info| info.federation_enabled);
    let server_name = info
        .and_then(|info| info.server_name)
        .filter(|name| !name.is_empty())
        .unwrap_or_default();
    Ok(Start::NeedsAccount {
        recovery_key: key.to_string(),
        federation_enabled,
        server_name,
    })
}

/// The accounts whose databases this browser holds.
async fn local_accounts() -> Result<Vec<Id>, String> {
    Ok(opfs_names()?
        .iter()
        .filter_map(|name| name.strip_prefix('/')?.strip_suffix(".db"))
        .filter_map(decode_id)
        .collect())
}

/// The single local account recorded as owned by `user`, if any.
async fn owned_local_account(user: &str) -> Result<Option<Id>, String> {
    let mut matched = None;
    for account in local_accounts().await? {
        let encoded = encode_id(&account);
        if keys::owner(&encoded)
            .await
            .map_err(|error| error.to_string())?
            .as_deref()
            == Some(user)
        {
            if matched.is_some() {
                return Ok(None);
            }
            matched = Some(account);
        }
    }
    Ok(matched)
}

fn opfs_names() -> Result<Vec<String>, String> {
    opfs::names()
}

fn open(engine: Engine, account: Id, initial_token: Option<http::SocketToken>) {
    // Remembered for opening without the server; failing to is harmless.
    let name = encode_id(&account);
    spawn_local(async move {
        let _ = keys::remember_last(&name).await;
    });
    let engine = Rc::new(RefCell::new(engine));
    let reporting = Rc::downgrade(&engine);
    let session = WebSession::start(
        engine,
        account,
        initial_token,
        Rc::new(move |event| {
            post(&match event {
                SessionEvent::Status(status) => WorkerMessage::Status { status },
                SessionEvent::Changed(changes) => messages::changed(&changes),
                SessionEvent::Rejected(reason) => WorkerMessage::Rejected { reason },
                SessionEvent::Enrollment(progress) => WorkerMessage::Enrollment {
                    progress: handlers::enrolling(progress),
                },
                SessionEvent::EnrollmentPrompts(prompts) => WorkerMessage::EnrollmentPrompts {
                    prompts: handlers::prompts(prompts),
                },
                SessionEvent::DevicesOnline(full) => WorkerMessage::DevicesOnline { full },
                SessionEvent::InvitationAccepted(accepted) => {
                    let Some(engine) = reporting.upgrade() else {
                        return;
                    };
                    let Ok(engine) = engine.try_borrow() else {
                        return;
                    };
                    WorkerMessage::InvitationAccepted {
                        invitation: handlers::invitation(&engine, &accepted),
                    }
                }
                SessionEvent::Warning(message) => WorkerMessage::Warning { message },
                SessionEvent::CaughtUp => WorkerMessage::CaughtUp,
                SessionEvent::Presence(event) => super::presence::message(event),
            });
        }),
    );
    SESSION.with(|slot| *slot.borrow_mut() = Some(session));
}

/// Creates the user's account in this browser, as its first device.
async fn create_account(
    display_name: String,
    default_workspace: String,
    recovery_key: String,
    language: Option<String>,
) -> Result<Reply, String> {
    SIGNING_OUT.with(|flag| flag.set(false));
    let display_name = display_name.trim().to_owned();
    if display_name.is_empty() {
        return Err("display name is required".into());
    }
    let recovery = refmd_protocol::account::RecoveryKey::from_text(&recovery_key)
        .map_err(|_| "invalid recovery key".to_owned())?;
    if SESSION.with(|session| session.borrow().is_some()) {
        return Err(Error::AccountExists.to_string());
    }
    if !tabs::acquire(false).await? {
        return Err("your notes are open in another tab".into());
    }
    let (opfs_res, token_res) = futures::future::join(opfs::install(), http::socket_token()).await;
    opfs_res?;
    let (user, initial_token) = match token_res {
        Ok(token) if token.account.is_some() => {
            return Err("this user's account was created on another device".into());
        }
        Ok(token) => {
            let user = token.user.clone();
            (user, Some(token))
        }
        Err(error) => return Err(error.to_string()),
    };
    new_account(
        false,
        &user,
        &display_name,
        &default_workspace,
        language.as_deref(),
        Some(recovery),
        initial_token,
    )
    .await
}

/// Starts over with a new account for the signed-in user, who lost every
/// device and the recovery key (key hierarchy, section 2.7): only from a
/// browser waiting to be added, which holds nothing of the previous account.
/// Deletes what the browser prepared for it, creates the new account, and
/// opens its session, which asks the server to bind the user to it.
async fn reset_account(
    display_name: String,
    default_workspace: String,
    language: Option<String>,
    allow_enrolled: bool,
) -> Result<Reply, String> {
    let display_name = display_name.trim().to_owned();
    if display_name.is_empty() {
        return Err("display name is required".into());
    }
    if allow_enrolled {
        let full = with_engine(|engine| engine.is_full_device())?;
        if !full {
            return Err("only a full device can reset the cryptographic identity".into());
        }
    } else {
        let waiting =
            with_engine(|engine| Ok(!engine.is_full_device()? && !engine.is_restricted_device()?))?;
        if !waiting {
            return Err("this browser holds the account".into());
        }
    }
    let user = http::socket_token()
        .await
        .map_err(|error| error.to_string())?
        .user;
    let Some(session) = SESSION.with(|session| session.borrow_mut().take()) else {
        return Err(Error::NoAccount.to_string());
    };
    let previous = stop_session(session, false).await;
    delete_account_files(previous).await?;
    new_account(
        true,
        &user,
        &display_name,
        &default_workspace,
        language.as_deref(),
        None,
        None,
    )
    .await
}

/// Creates an account in this browser and opens its session; `reset` marks
/// it as replacing the user's previous account.
async fn new_account(
    reset: bool,
    user: &str,
    display_name: &str,
    default_workspace: &str,
    language: Option<&str>,
    recovery: Option<refmd_protocol::account::RecoveryKey>,
    initial_token: Option<http::SocketToken>,
) -> Result<Reply, String> {
    // The account's identifier names its database, so the account is created
    // in memory first and then written to its file.
    let memory = DatabaseKey::generate().map_err(|error| error.to_string())?;
    let mut engine =
        Engine::open(Store::open_in_memory(&memory).map_err(|error| error.to_string())?)
            .map_err(engine_error)?;
    let timestamp = now();
    let description = super::session::browser_description();
    let created = match recovery {
        Some(recovery) => engine
            .create_account_with_recovery(&description, recovery, timestamp)
            .map_err(engine_error)?,
        None => engine
            .create_account_named(&description, timestamp)
            .map_err(engine_error)?,
    };
    let workspace_name = default_workspace.trim();
    let workspace_name = if workspace_name.is_empty() {
        "Personal"
    } else {
        workspace_name
    };
    let workspace = engine
        .create_workspace(workspace_name, timestamp)
        .map_err(engine_error)?;
    let welcome =
        crate::starter::seed_starter_documents(&mut engine, workspace, language, timestamp)
            .map_err(engine_error)?;
    engine
        .set_display_name(display_name, timestamp)
        .map_err(engine_error)?;
    if reset {
        engine.set_account_reset(true).map_err(engine_error)?;
    }
    let account = created.account;
    let key = keys::load_or_create(&key_name(&account))
        .await
        .map_err(|error| error.to_string())?;
    opfs::reserve(2).await?;
    let path = PathBuf::from(database(&account));
    engine
        .store()
        .export(&path, &key)
        .map_err(|error| error.to_string())?;
    drop(engine);
    let store = Store::open(&path, &key).map_err(|error| error.to_string())?;
    let engine = Engine::open(store).map_err(engine_error)?;
    keys::set_owner(&encode_id(&account), user)
        .await
        .map_err(|error| error.to_string())?;
    open(engine, account, initial_token);
    Ok(Reply::AccountCreated {
        account: encode_id(&account),
        recovery_key: created.recovery_key.to_string(),
        welcome_document: Some(encode_id(&welcome)),
    })
}

/// Stops `session` and synchronously closes its SQLite connection so its OPFS
/// access handles can be deleted or paused immediately without waiting for
/// background WebSocket tasks to finish unwinding.
async fn stop_session(session: WebSession, save_checkpoints: bool) -> Id {
    let account = session.account();
    if let Ok(mut engine) = session.engine().try_borrow_mut() {
        if save_checkpoints {
            let _ = engine.save_all_workspace_checkpoints();
        }
        engine.store_mut().close_for_shutdown();
    }
    session.stop();
    drop(session);
    gloo_timers::future::TimeoutFuture::new(0).await;
    account
}

/// Deletes this browser's database, key, owner record, and last-account entry
/// for `account`.
async fn delete_account_files(account: Id) -> Result<(), String> {
    opfs::remove(&database(&account))?;
    let encoded = encode_id(&account);
    keys::delete(&key_name(&account))
        .await
        .map_err(|error| error.to_string())?;
    keys::delete_owner(&encoded)
        .await
        .map_err(|error| error.to_string())?;
    keys::clear_last(&encoded)
        .await
        .map_err(|error| error.to_string())
}

/// Deletes this browser's data and key of an account whose data cannot be
/// read, without opening it.
async fn remove_local_data(account: Id) -> Result<(), String> {
    if SESSION.with(|session| session.borrow().as_ref().map(|session| session.account()))
        == Some(account)
    {
        return Err("the account is open".to_owned());
    }
    opfs::install().await?;
    delete_account_files(account).await
}

/// Stops synchronizing and deletes this browser's data and key of the
/// account (docs/storage.md, section 7).
///
/// Retains `"refmd-store"` leadership until the caller shuts down its bridge
/// after clearing the server session cookie so sibling candidate workers cannot
/// fail over and re-open the store with the still-live cookie. If deleting
/// local files fails, keeps `PENDING_SIGN_OUT` so a retry finishes deletion.
async fn sign_out() -> Result<(), String> {
    SIGNING_OUT.with(|flag| flag.set(true));
    let target = match SESSION.with(|session| session.borrow_mut().take()) {
        Some(session) => {
            let account = stop_session(session, false).await;
            PENDING_SIGN_OUT.with(|slot| *slot.borrow_mut() = Some(account));
            Some(account)
        }
        None => PENDING_SIGN_OUT.with(|slot| *slot.borrow()),
    };
    if let Some(account) = target {
        opfs::install().await?;
        delete_account_files(account).await?;
        PENDING_SIGN_OUT.with(|slot| *slot.borrow_mut() = None);
    }
    opfs::pause();
    post(&WorkerMessage::Status {
        status: Status::SignedOut,
    });
    Ok(())
}

/// Stops synchronizing the active account without deleting its encrypted
/// database or keys, so the user can switch to another account and later
/// return without re-enrolling.
///
/// Retains `"refmd-store"` leadership until the caller shuts down its bridge
/// after ending the server cookie session so no sibling tab's candidate worker
/// can fail over and re-bind `keys::remember_last`.
async fn switch_account() -> Result<(), String> {
    SIGNING_OUT.with(|flag| flag.set(true));
    if let Some(session) = SESSION.with(|session| session.borrow_mut().take()) {
        let account = stop_session(session, true).await;
        let encoded = encode_id(&account);
        let _ = keys::clear_last(&encoded).await;
    }
    opfs::pause();
    post(&WorkerMessage::Status {
        status: Status::SignedOut,
    });
    Ok(())
}
