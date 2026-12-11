//! The synchronization loop of a session (docs/sync.md, sections 4 to 6).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt;
use phoenix_channel_client::SocketStatus;
use refmd_protocol::wire::Id;
use tokio::sync::{Notify, mpsc};

use super::auth::{AuthError, Credentials, Server};
use super::{SessionError, SessionEvent, SyncStatus};
use crate::client::{Client, JoinedScope, ScopeEvent, Sent, TokenLoader};
use crate::{Changes, Engine, Error, Scope, outbox};

/// Delays between attempts to connect.
const RETRY_DELAYS: [Duration; 6] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(60),
];

/// Rejection reasons after which the same submission may be accepted later
/// (sync, section 6): the state it refers to is not stored yet, or storage
/// is freed.
const RETRYABLE: [&str; 3] = ["pending", "quota", "rate_limited"];

/// The rejection of an authorization entry that no longer follows the last
/// entry: the change is built again once the engine has caught up.
const CONFLICT: &str = "conflict";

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
        context.persist_refresh_token();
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
    if let Ok((retention, attachment_bytes)) = super::api::server_info(&context.server).await {
        let engine = context.engine()?;
        engine.set_retention(&retention)?;
        if let Some(bytes) = attachment_bytes {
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
    let tokens: TokenLoader = Arc::new(move || {
        let credentials = credentials.clone();
        let first = pending_first.lock().ok().and_then(|mut first| first.take());
        async move {
            match first {
                Some(token) => Ok(token),
                None => credentials
                    .socket_token()
                    .await
                    .map(|token| token.token.to_string())
                    .map_err(|error| error.to_string()),
            }
        }
        .boxed()
    });
    let client = Client::connect_with(
        &context.server.socket_url(),
        tokens,
        Some(super::http::server_tls()),
        context.engine.clone(),
    )
    .await
    .map_err(|error| SessionError::Connection(error.to_string()))?;
    let result = joined_loop(context, &client, bound != Some(context.account)).await;
    let _ = client.shutdown().await;
    result
}

async fn joined_loop(
    context: &Context,
    client: &Client,
    claiming: bool,
) -> Result<Exit, SessionError> {
    let (sender, mut events) = mpsc::unbounded_channel();
    let mut joined: BTreeMap<Scope, JoinedScope> = BTreeMap::new();
    let account = Scope::Account(context.account);
    let account_channel = client
        .join_with_events(account, sender.clone())
        .await
        .map_err(connection_error)?;
    let listed = account_channel.workspaces();
    joined.insert(account, account_channel);
    flush_scope(context, client, &joined, account).await?;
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
        return enroll(context, client, &joined, &mut events).await;
    }

    // A restricted device works only in the workspaces of its scope.
    let scope = context.engine()?.scope_workspaces();
    let mut workspaces: BTreeSet<Id> = listed.into_iter().collect();
    workspaces.extend(context.engine()?.known_workspaces()?);
    if let Some(scope) = scope {
        workspaces.retain(|workspace| scope.contains(workspace));
    }
    for workspace in workspaces {
        join_workspace(context, client, &mut joined, &sender, workspace).await;
    }
    flush_all(context, client, &mut joined, &sender).await?;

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
            flush_all(context, client, &mut joined, &sender).await?;
            context.emit(SessionEvent::CaughtUp);
        }
        tokio::select! {
            _ = context.stop.notified() => return Ok(Exit::Stopped),
            () = &mut presence, if !presence_done => presence_done = true,
            _ = context.wake.notified() => {
                flush_all(context, client, &mut joined, &sender).await?;
                fetch_opened(context, client, &joined).await?;
                index_after = INDEX_IDLE;
            }
            Some((scope, event)) = events.recv() => {
                if event == ScopeEvent::CaughtUp
                    && let Some(waiting) = catching_up.as_mut()
                {
                    waiting.remove(&scope);
                }
                handle(context, client, &mut joined, &sender, scope, event).await?;
                if matches!(scope, Scope::Account(_))
                    && context.engine()?.is_this_device_revoked()?
                {
                    return Ok(Exit::Revoked);
                }
                index_after = INDEX_IDLE;
            }
            _ = tokio::time::sleep(index_after) => {
                let more = context.engine()?.index_in_background()?;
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
                        catching_up = Some(joined.keys().copied().collect());
                        context.status(SyncStatus::Online);
                        flush_all(context, client, &mut joined, &sender).await?;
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
    context: &Context,
    client: &Client,
    joined: &BTreeMap<Scope, JoinedScope>,
    events: &mut mpsc::UnboundedReceiver<(Scope, ScopeEvent)>,
) -> Result<Exit, SessionError> {
    let account = Scope::Account(context.account);
    let mut shown = None;
    let mut status = client.status_changes();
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
        flush_scope(context, client, joined, account).await?;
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

/// On a full device: answers new requests to join the account at once, and
/// shows the requests the user may approve (sync, section 11.2).
async fn enrollment_prompts(
    context: &Context,
    client: &Client,
    joined: &BTreeMap<Scope, JoinedScope>,
) -> Result<(), SessionError> {
    if !context.engine()?.is_full_device()? {
        return Ok(());
    }
    if context.engine()?.answer_enrollment_requests(now())? {
        flush_scope(context, client, joined, Scope::Account(context.account)).await?;
    }
    let prompts = context.engine()?.enrollment_prompts(now())?;
    context.emit(SessionEvent::EnrollmentPrompts(prompts));
    Ok(())
}

fn connection_error(error: crate::client::ClientError) -> SessionError {
    SessionError::Connection(error.to_string())
}

/// Fetches the documents opened before the catch-up reached them, one
/// resource request at a time (sync, section 4.3).
async fn fetch_opened(
    context: &Context,
    client: &Client,
    joined: &BTreeMap<Scope, JoinedScope>,
) -> Result<(), SessionError> {
    // Each stays requested, and shown as loading, until its fetch ends.
    let requested: Vec<(Id, Id)> = context
        .fetch
        .lock()
        .map_err(|_| Error::Internal("fetch lock"))?
        .iter()
        .copied()
        .collect();
    for (workspace, resource) in requested {
        let mut changes = Changes::default();
        let held = context.engine()?.holds_document(workspace, resource)?;
        if let Some(channel) = joined.get(&Scope::Workspace(workspace))
            && !held
        {
            // A failed request is made again when the document is opened
            // again.
            if let Ok(fetched) = client.fetch_resource(channel, resource).await {
                changes = fetched;
            }
        }
        context
            .fetch
            .lock()
            .map_err(|_| Error::Internal("fetch lock"))?
            .remove(&(workspace, resource));
        changes.documents.insert((workspace, resource));
        context.changed(changes);
    }
    Ok(())
}

async fn join_workspace(
    context: &Context,
    client: &Client,
    joined: &mut BTreeMap<Scope, JoinedScope>,
    sender: &mpsc::UnboundedSender<(Scope, ScopeEvent)>,
    workspace: Id,
) {
    let scope = Scope::Workspace(workspace);
    if joined.contains_key(&scope) {
        return;
    }
    // A restricted device works only in the workspaces of its scope.
    let works_in = context
        .engine()
        .map(|engine| engine.works_in(workspace))
        .unwrap_or(false);
    if !works_in {
        return;
    }
    match client.join_with_events(scope, sender.clone()).await {
        Ok(channel) => {
            joined.insert(scope, channel);
        }
        Err(_) => {
            // The account is not a member, or the workspace was deleted.
            context.changed(Changes {
                workspaces: BTreeSet::from([workspace]),
                ..Changes::default()
            });
        }
    }
}

/// Sends the outbox of every scope that has one, joining scopes first.
async fn flush_all(
    context: &Context,
    client: &Client,
    joined: &mut BTreeMap<Scope, JoinedScope>,
    sender: &mpsc::UnboundedSender<(Scope, ScopeEvent)>,
) -> Result<(), SessionError> {
    let scopes = context.engine()?.scopes_with_outbox()?;
    for scope in scopes {
        if let Scope::Workspace(workspace) = scope {
            join_workspace(context, client, joined, sender, workspace).await;
        }
        flush_scope(context, client, joined, scope).await?;
    }
    flush_dismissals(context, client, joined).await?;
    upload_chunks(context, client, joined).await?;
    // Requests about resources follow the changes they describe.
    let requests = context.engine()?.pending_requests()?;
    for request in requests {
        let scope = Scope::Workspace(request.workspace);
        if context.engine()?.has_outbox(scope)? {
            continue;
        }
        let Some(channel) = joined.get(&scope) else {
            continue;
        };
        let Some(operation) = request.operation() else {
            context.engine()?.remove_request(request.id)?;
            continue;
        };
        // A fresh signature for every attempt: the server accepts each
        // request once, within minutes of its time (wire format, 8.8).
        let signed = context.engine()?.sign_server_request(
            request.workspace,
            request.resource,
            operation,
            None,
            now(),
        )?;
        let reply = client
            .resource_request(channel, &request.event, &signed)
            .await
            .map_err(connection_error)?;
        match reply {
            // The state the request refers to is not stored yet; sent again
            // later.
            Err(reason) if reason == "pending" => continue,
            Err(reason) => {
                context.engine()?.remove_request(request.id)?;
                context.emit(SessionEvent::Rejected(format!(
                    "the server refused to {} a document ({reason})",
                    request.event
                )));
            }
            Ok(()) => {
                let mut engine = context.engine()?;
                engine.remove_request(request.id)?;
                if request.event == "purge" {
                    engine.record_audit(
                        request.workspace,
                        refmd_protocol::content::AuditOperation::Purge,
                        request.resource,
                        now(),
                    )?;
                    engine.forget_document(request.workspace, request.resource)?;
                    drop(engine);
                    context.changed(Changes {
                        workspaces: BTreeSet::from([request.workspace]),
                        ..Changes::default()
                    });
                }
            }
        }
    }
    Ok(())
}

async fn flush_scope(
    context: &Context,
    client: &Client,
    joined: &BTreeMap<Scope, JoinedScope>,
    scope: Scope,
) -> Result<(), SessionError> {
    let Some(channel) = joined.get(&scope) else {
        return Ok(());
    };
    if let Scope::Workspace(workspace) = scope {
        let rebuilt = context.engine()?.rebuild_stale(workspace, now())?;
        for result in rebuilt {
            if let crate::Rebuilt::Dropped(reason) = result {
                context.emit(SessionEvent::Rejected(reason));
            }
        }
    }
    let sent = client.flush(channel).await.map_err(connection_error)?;
    if let Some(Sent::Rejected(reason)) = sent.last() {
        if reason == CONFLICT {
            // Kept; built again after the entries that took its place arrive.
            return Ok(());
        }
        if !RETRYABLE.contains(&reason.as_str()) {
            // A change the server will never accept would block every later
            // one; it is dropped and reported.
            let engine = context.engine()?;
            if let Some(first) = outbox::pending(engine.store().connection(), scope)?.first() {
                outbox::remove(engine.store().connection(), first.id)?;
            }
        }
        context.emit(SessionEvent::Rejected(reason.clone()));
    }
    Ok(())
}

async fn handle(
    context: &Context,
    client: &Client,
    joined: &mut BTreeMap<Scope, JoinedScope>,
    sender: &mpsc::UnboundedSender<(Scope, ScopeEvent)>,
    scope: Scope,
    event: ScopeEvent,
) -> Result<(), SessionError> {
    match event {
        ScopeEvent::Ingested(mut changes) => {
            // Workspaces this device lost are deleted; their channels are
            // left (storage, section 7).
            for workspace in &changes.removed {
                if let Some(channel) = joined.remove(&Scope::Workspace(*workspace)) {
                    let _ = client.leave(channel).await;
                }
            }
            let lost = matches!(scope, Scope::Workspace(workspace) if changes.removed.contains(&workspace));
            // Another device removed a device and sent this one new keys.
            if matches!(scope, Scope::Account(_))
                && (changes.account_messages || !changes.accounts.is_empty())
                && context.engine()?.receive_rotated_secrets()?
            {
                changes.accounts.insert(context.account);
            }
            // Keys for this account's restricted devices, delivered by a full
            // device and taken by the restricted device; a restricted device
            // can check them only once it has the workspace's records.
            if context.engine()?.receive_scoped_keys(&mut changes)? {
                changes.accounts.insert(context.account);
            }
            // A restricted device certified again for more workspaces joins
            // them.
            if matches!(scope, Scope::Account(_)) && !changes.accounts.is_empty() {
                let scope_workspaces = context.engine()?.scope_workspaces().unwrap_or_default();
                for workspace in scope_workspaces {
                    join_workspace(context, client, joined, sender, workspace).await;
                }
            }
            if let Scope::Workspace(workspace) = scope
                && !lost
            {
                changes.extend(fetch_missing_accounts(context, client, joined, workspace).await?);
                // A member's departure leaves a key replacement to the
                // remaining members.
                context.engine()?.replace_pending_keys(workspace, now())?;
                // Members this device added are told once they are members.
                context
                    .engine()?
                    .send_share_notifications(workspace, now())?;
                // This account's name reaches a workspace it joined.
                context.engine()?.publish_display_name(workspace, now())?;
                // Documents that others added to a folder this device shared
                // are wrapped for its links.
                context.engine()?.wrap_uncovered(workspace, now())?;
                // The audit key is recorded, replaced, and delivered.
                context.engine()?.maintain_audit(workspace, now())?;
                // A change refused for a conflict can be built again now.
                if context.engine()?.has_outbox(scope)? {
                    flush_scope(context, client, joined, scope).await?;
                }
            }
            // New keys, or a restricted device another device certified.
            if context.engine()?.deliver_scoped_keys(now())? {
                flush_scope(context, client, joined, Scope::Account(context.account)).await?;
            }
            if matches!(scope, Scope::Account(_)) {
                enrollment_prompts(context, client, joined).await?;
            }
            context.changed(changes);
        }
        ScopeEvent::CaughtUp => {
            if let Scope::Workspace(workspace) = scope {
                let changes = refresh_principals(context, client, joined, workspace).await?;
                context.changed(changes);
            } else {
                enrollment_prompts(context, client, joined).await?;
            }
        }
        ScopeEvent::EnrollmentExpired => enrollment_prompts(context, client, joined).await?,
        ScopeEvent::DevicesOnline(full) => context.emit(SessionEvent::DevicesOnline(full)),
        ScopeEvent::Workspaces(list) => {
            for workspace in list {
                join_workspace(context, client, joined, sender, workspace).await;
            }
        }
        ScopeEvent::AccountRecords(mut changes) => {
            let workspaces: Vec<Id> = joined
                .keys()
                .filter_map(|scope| match scope {
                    Scope::Workspace(workspace) => Some(*workspace),
                    Scope::Account(_) => None,
                })
                .collect();
            let mut engine = context.engine()?;
            for workspace in workspaces {
                changes.extend(engine.retry_pending(workspace)?);
            }
            drop(engine);
            context.changed(changes);
        }
        ScopeEvent::InvitationAccepted {
            email,
            account,
            workspace,
            invitation,
        } => {
            if let Some(invitation) =
                accepted_invitation(context, &email, account, workspace, invitation).await?
            {
                context.emit(SessionEvent::InvitationAccepted(invitation));
                flush_all(context, client, joined, sender).await?;
            }
            flush_dismissals(context, client, joined).await?;
        }
        ScopeEvent::InvitationsWaiting(count) => {
            if context.engine()?.set_waiting_invitations(count)? {
                context.changed(Changes {
                    account_messages: true,
                    ..Changes::default()
                });
            }
        }
        ScopeEvent::TrashState(marks) => {
            if let Scope::Workspace(workspace) = scope {
                let restored = context.engine()?.reconcile_trash(workspace, &marks)?;
                for (resource, by) in restored {
                    let (title, name) = {
                        let engine = context.engine()?;
                        let title = engine
                            .all_documents(workspace)?
                            .into_iter()
                            .find(|document| document.resource == resource)
                            .map(|document| document.title)
                            .unwrap_or_default();
                        let name = engine.person_name(by).unwrap_or_else(|| {
                            format!("the account {}", super::auth::encode_id(&by))
                        });
                        (title, name)
                    };
                    context.emit(SessionEvent::Warning(format!(
                        "The server marked “{title}” as in the trash without a signed change; \
                         this device restored it. The server names {name} as having done it."
                    )));
                }
                flush_all(context, client, joined, sender).await?;
            }
        }
        ScopeEvent::Closed => {
            if let Scope::Workspace(workspace) = scope {
                if let Some(channel) = joined.remove(&scope) {
                    let _ = client.leave(channel).await;
                }
                context.changed(Changes {
                    workspaces: BTreeSet::from([workspace]),
                    ..Changes::default()
                });
            }
        }
    }
    Ok(())
}

/// Acts on an invitation whose address belongs to an account now: adds the
/// account with the signed role if this device may add members, or tells the
/// server the invitation is done (sync, section 11.3). Returns the added
/// invitation.
async fn accepted_invitation(
    context: &Context,
    email: &str,
    account: Id,
    workspace: Id,
    invitation: Option<refmd_protocol::sync::Invitation>,
) -> Result<Option<crate::AcceptedInvitation>, SessionError> {
    use crate::invitations::InvitationAction;
    let Some(invitation) = invitation else {
        return Ok(None);
    };
    let action = context
        .engine()?
        .invitation_action(workspace, email, account, &invitation, now());
    let role = match action {
        InvitationAction::Add { role } => role,
        InvitationAction::Done | InvitationAction::Drop => {
            context.engine()?.queue_dismissal(workspace, email)?;
            return Ok(None);
        }
        InvitationAction::Leave => return Ok(None),
    };
    // The account the server says the address belongs to, with its log,
    // trusted on first use (threat model, N8).
    let api = super::api::Api::new(
        context.server.clone(),
        context.credentials.clone(),
        context.engine.clone(),
    );
    if api.lookup_account(email, workspace).await? != Some(account) {
        return Ok(None);
    }
    let invitation = crate::AcceptedInvitation {
        email: email.trim().to_lowercase(),
        account,
        workspace,
    };
    // If another device added it first, or the state changed, the next
    // report of the invitation settles it.
    let added = context.engine()?.add_invited(&invitation, role, now());
    Ok(added.ok().map(|()| invitation))
}

/// Uploads the chunks of new attachments, then sends their manifests.
async fn upload_chunks(
    context: &Context,
    client: &Client,
    joined: &BTreeMap<Scope, JoinedScope>,
) -> Result<(), SessionError> {
    let chunks = context.engine()?.pending_chunks()?;
    if chunks.is_empty() {
        return Ok(());
    }
    let api = super::api::Api::new(
        context.server.clone(),
        context.credentials.clone(),
        context.engine.clone(),
    );
    let mut manifests = BTreeSet::new();
    for chunk in chunks {
        api.upload_chunk(chunk.workspace, chunk.attachment, chunk.index, &chunk.bytes)
            .await?;
        context
            .engine()?
            .chunk_uploaded(chunk.workspace, chunk.attachment, chunk.index, now())?;
        manifests.insert(chunk.workspace);
    }
    for workspace in manifests {
        flush_scope(context, client, joined, Scope::Workspace(workspace)).await?;
    }
    Ok(())
}

/// Sends the dismissals of settled invitations on the account channel.
async fn flush_dismissals(
    context: &Context,
    client: &Client,
    joined: &BTreeMap<Scope, JoinedScope>,
) -> Result<(), SessionError> {
    let Some(channel) = joined.get(&Scope::Account(context.account)) else {
        return Ok(());
    };
    let dismissals = context.engine()?.pending_dismissals()?;
    for (workspace, email) in dismissals {
        if client
            .dismiss_invitation(channel, &email, workspace)
            .await
            .is_ok()
        {
            context.engine()?.dismissed(workspace, &email)?;
        }
    }
    Ok(())
}

/// Requests the logs of accounts that a workspace's entries name and this
/// device does not hold, then evaluates waiting objects again.
async fn fetch_missing_accounts(
    context: &Context,
    client: &Client,
    joined: &BTreeMap<Scope, JoinedScope>,
    workspace: Id,
) -> Result<Changes, SessionError> {
    let Some(channel) = joined.get(&Scope::Workspace(workspace)) else {
        return Ok(Changes::default());
    };
    let missing = context.engine()?.missing_accounts(workspace)?;
    let mut changes = Changes::default();
    for account in missing {
        if let Ok(fetched) = client.request_account_records(channel, account, 0).await {
            changes.extend(fetched);
        }
    }
    changes.extend(context.engine()?.retry_pending(workspace)?);
    Ok(changes)
}

/// Brings the logs of a workspace's principals up to date after catching up,
/// since records added while this device was away are not pushed again.
async fn refresh_principals(
    context: &Context,
    client: &Client,
    joined: &BTreeMap<Scope, JoinedScope>,
    workspace: Id,
) -> Result<Changes, SessionError> {
    let mut changes = fetch_missing_accounts(context, client, joined, workspace).await?;
    let Some(channel) = joined.get(&Scope::Workspace(workspace)) else {
        return Ok(changes);
    };
    let counts = context.engine()?.principal_record_counts(workspace);
    for (account, count) in counts {
        if account == context.account {
            continue;
        }
        if let Ok(fetched) = client
            .request_account_records(channel, account, count)
            .await
        {
            changes.extend(fetched);
        }
    }
    changes.extend(context.engine()?.retry_pending(workspace)?);
    Ok(changes)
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
