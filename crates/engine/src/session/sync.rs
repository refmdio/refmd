//! The synchronization loop of a session (docs/sync.md, sections 4 to 6).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt;
use phoenix_channel_client::SocketStatus;
use refmd_protocol::wire::Id;
use tokio::sync::{Notify, mpsc};

use super::auth::{AuthError, Credentials, Server};
use super::{SessionError, SessionEvent, SyncStatus};
use crate::channel_wire::RETRY_DELAYS;
use crate::client::{Client, JoinedScope, ScopeEvent, Sent, TokenLoader};
use crate::sync_driver::{self, SyncHost};
use crate::{AcceptedInvitation, Changes, Engine, EnrollmentPrompt, Error, Scope};

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

pub(super) struct Context {
    pub engine: Arc<Mutex<Engine>>,
    pub server: Server,
    pub account: Id,
    pub credentials: Arc<Credentials>,
    pub refresh: Arc<super::RefreshToken>,
    pub wake: Arc<Notify>,
    pub stop: Arc<Notify>,
    pub events: mpsc::UnboundedSender<SessionEvent>,
    pub presence: Arc<crate::presence::PresenceHub>,
    /// Documents opened before the catch-up reached them, to fetch.
    pub fetch: Arc<Mutex<BTreeSet<(Id, Id)>>>,
    /// How this device describes itself in a request to join the account.
    pub description: String,
}

/// Why a connection ended.
enum Exit {
    Stopped,
    /// The account was bound to the user; a new socket token carries it.
    Reconnect,
    /// This device was revoked in the account log.
    Revoked,
}

impl Context {
    fn emit(&self, event: SessionEvent) {
        let _ = self.events.send(event);
    }

    fn status(&self, status: SyncStatus) {
        self.emit(SessionEvent::Status(status));
    }

    fn changed(&self, changes: Changes) {
        for scope in &changes.forks {
            let warning = self.engine().map(|engine| engine.fork_warning(*scope));
            if let Ok(warning) = warning {
                self.emit(SessionEvent::Warning(warning));
            }
        }
        if !changes.is_empty() {
            self.emit(SessionEvent::Changed(changes));
        }
    }

    fn engine(&self) -> Result<std::sync::MutexGuard<'_, Engine>, SessionError> {
        self.engine
            .lock()
            .map_err(|_| SessionError::Engine(Error::Internal("engine lock")))
    }

    /// Stores the latest refresh token again, in case storing it when it
    /// arrived failed.
    pub(super) fn persist_refresh_token(&self) {
        self.refresh.persist();
    }
}

/// Runs until the session stops.
/// How long nothing happens before documents are indexed for search.
const INDEX_IDLE: Duration = Duration::from_secs(1);

pub(super) async fn run(context: Context) {
    if context
        .engine()
        .ok()
        .and_then(|engine| engine.is_this_device_revoked().ok())
        == Some(true)
    {
        context.status(SyncStatus::Revoked);
        context.stop.notified().await;
        return;
    }
    let mut attempt = 0usize;
    loop {
        context.status(SyncStatus::Connecting);
        let result = connection(&context).await;
        if !matches!(result, Err(SessionError::Auth(AuthError::SignedOut))) {
            context.persist_refresh_token();
        }
        match result {
            Ok(Exit::Stopped) => return,
            Ok(Exit::Reconnect) => {
                attempt = 0;
                continue;
            }
            Ok(Exit::Revoked) => {
                context.status(SyncStatus::Revoked);
                context.stop.notified().await;
                return;
            }
            Err(SessionError::Auth(AuthError::SignedOut)) => {
                context.status(SyncStatus::SignedOut);
                context.stop.notified().await;
                return;
            }
            Err(error) => {
                context.status(SyncStatus::Offline(error.to_string()));
                let delay = RETRY_DELAYS[attempt.min(RETRY_DELAYS.len() - 1)];
                attempt += 1;
                tokio::select! {
                    _ = context.stop.notified() => return,
                    _ = context.wake.notified() => {}
                    _ = tokio::time::sleep(delay) => {}
                }
            }
        }
    }
}

/// One connection: joins the account and its workspaces, then sends local
/// changes and processes what the server pushes until the session stops.
async fn connection(context: &Context) -> Result<Exit, SessionError> {
    // The server's retention bounds, for new workspaces and settings; the
    // last known ones serve while the server cannot be reached.
    if let Ok(info) = super::api::server_info(&context.server).await {
        let engine = context.engine()?;
        engine.set_retention(&info.retention)?;
        if let Some(bytes) = info.attachment_bytes {
            engine.set_max_attachment_bytes(bytes)?;
        }
    }
    let first = context.credentials.socket_token().await?;
    let bound = first.account;
    // An account that replaces the user's previous one claims the binding;
    // once the user is bound to it, it is an account like any other.
    let resetting = context.engine()?.account_reset();
    if resetting && bound == Some(context.account) {
        context.engine()?.set_account_reset(false)?;
    }
    if !resetting && bound.is_some_and(|account| account != context.account) {
        return Err(SessionError::OtherDevice(bound.unwrap_or(context.account)));
    }
    let credentials = context.credentials.clone();
    let pending_first = Arc::new(Mutex::new(Some(first.token.to_string())));
    let signed_out = Arc::new(AtomicBool::new(false));
    let signed_out_notify = Arc::new(Notify::new());
    let loader_signed_out = signed_out.clone();
    let loader_notify = signed_out_notify.clone();
    let tokens: TokenLoader = Arc::new(move || {
        let credentials = credentials.clone();
        let first = pending_first.lock().ok().and_then(|mut first| first.take());
        let signed_out = loader_signed_out.clone();
        let notify = loader_notify.clone();
        async move {
            if signed_out.load(Ordering::Acquire) {
                return Err(AuthError::SignedOut.to_string());
            }
            match first {
                Some(token) => Ok(token),
                None => match credentials.socket_token().await {
                    Ok(token) => Ok(token.token.to_string()),
                    Err(AuthError::SignedOut) => {
                        signed_out.store(true, Ordering::Release);
                        notify.notify_waiters();
                        notify.notify_one();
                        Err(AuthError::SignedOut.to_string())
                    }
                    Err(error) => Err(error.to_string()),
                },
            }
        }
        .boxed()
    });
    let client = match Client::connect_with(
        &context.server.socket_url(),
        tokens,
        Some(super::http::server_tls()),
        context.engine.clone(),
    )
    .await
    {
        Ok(client) => client,
        Err(error) => {
            if signed_out.load(Ordering::Acquire) {
                return Err(SessionError::Auth(AuthError::SignedOut));
            }
            return Err(SessionError::Connection(error.to_string()));
        }
    };
    if signed_out.load(Ordering::Acquire) {
        let _ = client.shutdown().await;
        return Err(SessionError::Auth(AuthError::SignedOut));
    }
    let result = tokio::select! {
        result = joined_loop(context, &client, bound != Some(context.account)) => result,
        _ = signed_out_notify.notified() => Err(SessionError::Auth(AuthError::SignedOut)),
    };
    let _ = client.shutdown().await;
    if signed_out.load(Ordering::Acquire) {
        return Err(SessionError::Auth(AuthError::SignedOut));
    }
    result
}

async fn joined_loop(
    context: &Context,
    client: &Client,
    claiming: bool,
) -> Result<Exit, SessionError> {
    let (sender, mut events) = mpsc::unbounded_channel();
    let host = NativeHost {
        context,
        client,
        sender: &sender,
    };
    let mut joined: BTreeMap<Scope, JoinedScope> = BTreeMap::new();
    let account = Scope::Account(context.account);
    let account_channel = client
        .join_with_events(account, sender.clone())
        .await
        .map_err(connection_error)?;
    let listed = account_channel.workspaces();
    joined.insert(account, account_channel);
    sync_driver::flush_scope(&host, &joined, account).await?;
    if claiming {
        // The first stored submission binds the account to the user; only a
        // socket token issued after that carries it.
        let sent = !context.engine()?.has_outbox(account)?;
        return if sent {
            Ok(Exit::Reconnect)
        } else {
            Err(SessionError::Connection(
                "the server did not accept the new account".into(),
            ))
        };
    }
    context.status(SyncStatus::Online);
    if context.engine()?.is_this_device_revoked()? {
        return Ok(Exit::Revoked);
    }
    let enrolled = {
        let engine = context.engine()?;
        engine.is_full_device()? || engine.is_restricted_device()?
    };
    if !enrolled {
        return enroll(&host, &joined, &mut events).await;
    }

    // A restricted device works only in the workspaces of its scope.
    let scope = context.engine()?.scope_workspaces();
    let mut workspaces: BTreeSet<Id> = listed.into_iter().collect();
    workspaces.extend(context.engine()?.known_workspaces()?);
    if let Some(scope) = scope {
        workspaces.retain(|workspace| scope.contains(workspace));
    }
    for workspace in workspaces {
        sync_driver::join_workspace(&host, &mut joined, workspace).await;
    }
    sync_driver::flush_all(&host, &mut joined).await?;

    let mut status = client.status_changes();
    let mut was_connected = true;
    // The scopes that have not caught up since the connection (re)started.
    let mut catching_up: Option<BTreeSet<Scope>> = Some(joined.keys().copied().collect());
    let presence = context.presence.serve(context.engine.clone(), client);
    tokio::pin!(presence);
    let mut presence_done = false;
    // Documents changed since they were indexed for search are indexed a few
    // at a time once nothing happened for a second.
    let mut index_after = INDEX_IDLE;
    loop {
        if catching_up.as_ref().is_some_and(BTreeSet::is_empty) {
            catching_up = None;
            sync_driver::flush_all(&host, &mut joined).await?;
            context.emit(SessionEvent::CaughtUp);
        }
        tokio::select! {
            _ = context.stop.notified() => return Ok(Exit::Stopped),
            () = &mut presence, if !presence_done => presence_done = true,
            _ = context.wake.notified() => {
                sync_driver::flush_all(&host, &mut joined).await?;
                sync_driver::fetch_opened(&host, &joined).await?;
                index_after = INDEX_IDLE;
            }
            Some((scope, event)) = events.recv() => {
                if matches!(scope, Scope::Account(_)) && event == ScopeEvent::Closed {
                    return Err(SessionError::Connection("the connection closed".into()));
                }
                if event == ScopeEvent::Reconnecting {
                    if joined.contains_key(&scope) {
                        catching_up.get_or_insert_with(BTreeSet::new).insert(scope);
                    }
                } else if matches!(event, ScopeEvent::CaughtUp | ScopeEvent::Closed)
                    && let Some(waiting) = catching_up.as_mut()
                {
                    waiting.remove(&scope);
                }
                sync_driver::handle(&host, &mut joined, scope, event).await?;
                if matches!(scope, Scope::Account(_))
                    && context.engine()?.is_this_device_revoked()?
                {
                    return Ok(Exit::Revoked);
                }
                index_after = INDEX_IDLE;
            }
            _ = tokio::time::sleep(index_after) => {
                let more = {
                    let mut engine = context.engine()?;
                    let more = engine.index_in_background()?;
                    if !more {
                        let _ = engine.save_all_workspace_checkpoints();
                    }
                    more
                };
                index_after = if more {
                    // Yields to the loop between batches.
                    Duration::from_millis(1)
                } else {
                    Duration::from_secs(3600)
                };
            }
            changed = status.changed() => {
                let Ok(now) = changed else {
                    return Err(SessionError::Connection("the connection closed".into()));
                };
                match now {
                    SocketStatus::Connected if !was_connected => {
                        was_connected = true;
                        context.status(SyncStatus::Online);
                        sync_driver::flush_all(&host, &mut joined).await?;
                    }
                    SocketStatus::Connected => {}
                    // The socket stopped for good, as when the server ends
                    // the sign-in after "Sign out all devices": the session
                    // starts again, which asks for a socket token and so
                    // learns whether the user was signed out.
                    now if socket_gave_up(&now) => {
                        return Err(SessionError::Connection("the connection closed".into()));
                    }
                    _ => {
                        if was_connected {
                            context.status(SyncStatus::Offline("Reconnecting".into()));
                        }
                        was_connected = false;
                    }
                }
            }
        }
    }
}

/// Whether the socket stopped for good: closed, or disconnected with no
/// attempt to reconnect scheduled.
fn socket_gave_up(status: &SocketStatus) -> bool {
    matches!(status, SocketStatus::Closed | SocketStatus::Disconnected)
}

/// Waits on the account channel until another device adds this one, or the
/// recovery key does, then reconnects to join the account's workspaces.
async fn enroll(
    host: &NativeHost<'_>,
    joined: &BTreeMap<Scope, JoinedScope>,
    events: &mut mpsc::UnboundedReceiver<(Scope, ScopeEvent)>,
) -> Result<Exit, SessionError> {
    let context = host.context;
    let account = Scope::Account(context.account);
    let mut shown = None;
    let mut status = host.client.status_changes();
    loop {
        let progress = {
            let mut engine = context.engine()?;
            match engine.enrollment_progress(now())? {
                // The device asks to be added as soon as it is connected.
                crate::Enrolling::NotRequested => {
                    engine.request_enrollment(&context.description, now())?;
                    engine.enrollment_progress(now())?
                }
                progress => progress,
            }
        };
        sync_driver::flush_scope(host, joined, account).await?;
        if shown.as_ref() != Some(&progress) {
            context.emit(SessionEvent::Enrollment(progress.clone()));
            shown = Some(progress.clone());
        }
        if progress == crate::Enrolling::Enrolled {
            return Ok(Exit::Reconnect);
        }
        tokio::select! {
            _ = context.stop.notified() => return Ok(Exit::Stopped),
            _ = context.wake.notified() => {}
            changed = status.changed() => {
                let Ok(current) = changed else {
                    return Err(SessionError::Connection("the connection closed".into()));
                };
                if socket_gave_up(&current) {
                    return Err(SessionError::Connection("the connection closed".into()));
                }
                match current {
                    SocketStatus::Connected => context.status(SyncStatus::Online),
                    _ => context.status(SyncStatus::Offline("Reconnecting".into())),
                }
            }
            event = events.recv() => match event {
                Some((_, ScopeEvent::Ingested(changes))) => context.changed(changes),
                Some((_, ScopeEvent::DevicesOnline(full))) => context.emit(SessionEvent::DevicesOnline(full)),
                Some((_, ScopeEvent::Closed)) | None => {
                    return Err(SessionError::Connection("the connection closed".into()));
                }
                Some(_) => {}
            },
            // Requests expire; look again from time to time.
            _ = tokio::time::sleep(Duration::from_secs(30)) => {}
        }
    }
}

fn connection_error(error: crate::client::ClientError) -> SessionError {
    SessionError::Connection(error.to_string())
}

struct NativeHost<'a> {
    context: &'a Context,
    client: &'a Client,
    sender: &'a mpsc::UnboundedSender<(Scope, ScopeEvent)>,
}

impl NativeHost<'_> {
    fn api(&self) -> super::api::Api {
        super::api::Api::new(
            self.context.server.clone(),
            self.context.credentials.clone(),
            self.context.engine.clone(),
        )
    }
}

impl SyncHost for NativeHost<'_> {
    type Channel = JoinedScope;
    type Error = SessionError;

    fn account(&self) -> Id {
        self.context.account
    }

    fn now(&self) -> u64 {
        now()
    }

    fn device_noun(&self) -> &'static str {
        "device"
    }

    fn with_engine<R>(
        &self,
        body: impl FnOnce(&mut Engine) -> Result<R, Error>,
    ) -> Result<R, SessionError> {
        let mut engine = self.context.engine()?;
        Ok(body(&mut engine)?)
    }

    fn pending_fetches(&self) -> Result<Vec<(Id, Id)>, SessionError> {
        Ok(self
            .context
            .fetch
            .lock()
            .map_err(|_| Error::Internal("fetch lock"))?
            .iter()
            .copied()
            .collect())
    }

    fn finish_fetch(&self, workspace: Id, resource: Id) -> Result<(), SessionError> {
        self.context
            .fetch
            .lock()
            .map_err(|_| Error::Internal("fetch lock"))?
            .remove(&(workspace, resource));
        Ok(())
    }

    fn emit_changed(&self, changes: Changes) {
        self.context.changed(changes);
    }

    fn emit_rejected(&self, reason: String) {
        self.context.emit(SessionEvent::Rejected(reason));
    }

    fn emit_warning(&self, warning: String) {
        self.context.emit(SessionEvent::Warning(warning));
    }

    fn emit_enrollment_prompts(&self, prompts: Vec<EnrollmentPrompt>) {
        self.context.emit(SessionEvent::EnrollmentPrompts(prompts));
    }

    fn emit_devices_online(&self, full: u32) {
        self.context.emit(SessionEvent::DevicesOnline(full));
    }

    fn emit_invitation_accepted(&self, invitation: AcceptedInvitation) {
        self.context
            .emit(SessionEvent::InvitationAccepted(invitation));
    }

    async fn join_scope(&self, scope: Scope) -> Result<JoinedScope, ()> {
        self.client
            .join_with_events(scope, self.sender.clone())
            .await
            .map_err(|_| ())
    }

    async fn leave_scope(&self, channel: JoinedScope) {
        let _ = self.client.leave(channel).await;
    }

    async fn flush_channel(&self, channel: &JoinedScope) -> Result<Vec<Sent>, SessionError> {
        self.client.flush(channel).await.map_err(connection_error)
    }

    async fn fetch_resource(&self, channel: &JoinedScope, resource: Id) -> Result<Changes, ()> {
        self.client
            .fetch_resource(channel, resource)
            .await
            .map_err(|_| ())
    }

    async fn resource_request(
        &self,
        channel: &JoinedScope,
        event: &str,
        signed: &refmd_protocol::sync::ServerRequest,
    ) -> Result<Result<(), String>, SessionError> {
        self.client
            .resource_request(channel, event, signed)
            .await
            .map_err(connection_error)
    }

    async fn dismiss_invitation(
        &self,
        channel: &JoinedScope,
        email: &str,
        workspace: Id,
    ) -> Result<(), ()> {
        self.client
            .dismiss_invitation(channel, email, workspace)
            .await
            .map_err(|_| ())
    }

    async fn request_account_records(
        &self,
        channel: &JoinedScope,
        account: Id,
        from: u64,
    ) -> Result<Changes, ()> {
        self.client
            .request_account_records(channel, account, from)
            .await
            .map_err(|_| ())
    }

    async fn lookup_account(&self, email: &str, workspace: Id) -> Result<Option<Id>, SessionError> {
        self.api().lookup_account(email, workspace).await
    }

    async fn upload_chunk(
        &self,
        workspace: Id,
        attachment: Id,
        index: u32,
        bytes: &[u8],
    ) -> Result<(), SessionError> {
        self.api()
            .upload_chunk(workspace, attachment, index, bytes)
            .await
    }

    async fn download_chunk(
        &self,
        workspace: Id,
        attachment: Id,
        index: u32,
    ) -> Result<Vec<u8>, SessionError> {
        self.api()
            .download_chunk(workspace, attachment, index)
            .await
    }
}

#[cfg(test)]
mod socket_tests {
    use phoenix_channel_client::SocketStatus;

    use super::socket_gave_up;

    /// A socket that stopped without a retry ends the session, which then
    /// asks for a token and learns of a sign-out; one that is reconnecting
    /// does not.
    #[test]
    fn the_session_ends_when_the_socket_gives_up() {
        assert!(socket_gave_up(&SocketStatus::Closed));
        assert!(socket_gave_up(&SocketStatus::Disconnected));
        assert!(!socket_gave_up(&SocketStatus::WaitingToReconnect));
        assert!(!socket_gave_up(&SocketStatus::Connecting));
        assert!(!socket_gave_up(&SocketStatus::Connected));
    }
}
