//! Platform-agnostic synchronization handlers shared by the native session
//! (`session::sync`) and the browser worker session (`web::session`).
//!
//! Each platform supplies a small [`SyncHost`] bridging its engine lock
//! (`Mutex` vs `RefCell`), Phoenix channel client, and HTTP transport. All
//! protocol-level sync logic — flushing outboxes, handling scope events,
//! settling invitations, uploading chunks, fetching missing accounts, and
//! reconciling trash — lives here once.

use std::collections::{BTreeMap, BTreeSet};

use refmd_protocol::sync::ServerRequest;
use refmd_protocol::wire::Id;

use crate::channel_wire::{CONFLICT, RETRYABLE, ScopeEvent, Sent};
use crate::{
    AcceptedInvitation, Changes, Engine, EnrollmentPrompt, Error, Scope, encode_id, outbox,
};

/// Platform bridge for the shared synchronization driver.
#[allow(async_fn_in_trait)]
pub(crate) trait SyncHost {
    type Channel;
    type Error: From<Error> + From<rusqlite::Error>;

    fn account(&self) -> Id;
    fn now(&self) -> u64;
    fn device_noun(&self) -> &'static str;

    fn with_engine<R>(
        &self,
        body: impl FnOnce(&mut Engine) -> Result<R, Error>,
    ) -> Result<R, Self::Error>;

    fn pending_fetches(&self) -> Result<Vec<(Id, Id)>, Self::Error>;
    fn finish_fetch(&self, workspace: Id, resource: Id) -> Result<(), Self::Error>;

    fn emit_changed(&self, changes: Changes);
    fn emit_rejected(&self, reason: String);
    fn emit_warning(&self, warning: String);
    fn emit_enrollment_prompts(&self, prompts: Vec<EnrollmentPrompt>);
    fn emit_devices_online(&self, full: u32);
    fn emit_invitation_accepted(&self, invitation: AcceptedInvitation);

    async fn join_scope(&self, scope: Scope) -> Result<Self::Channel, ()>;
    async fn leave_scope(&self, channel: Self::Channel);
    async fn flush_channel(&self, channel: &Self::Channel) -> Result<Vec<Sent>, Self::Error>;
    async fn fetch_resource(&self, channel: &Self::Channel, resource: Id) -> Result<Changes, ()>;
    async fn resource_request(
        &self,
        channel: &Self::Channel,
        event: &str,
        signed: &ServerRequest,
    ) -> Result<Result<(), String>, Self::Error>;
    async fn dismiss_invitation(
        &self,
        channel: &Self::Channel,
        email: &str,
        workspace: Id,
    ) -> Result<(), ()>;
    async fn request_account_records(
        &self,
        channel: &Self::Channel,
        account: Id,
        from: u64,
    ) -> Result<Changes, ()>;
    async fn lookup_account(&self, email: &str, workspace: Id) -> Result<Option<Id>, Self::Error>;
    async fn upload_chunk(
        &self,
        workspace: Id,
        attachment: Id,
        index: u32,
        bytes: &[u8],
    ) -> Result<(), Self::Error>;
    async fn download_chunk(
        &self,
        workspace: Id,
        attachment: Id,
        index: u32,
    ) -> Result<Vec<u8>, Self::Error>;
}

/// On a full device: answers new requests to join the account at once, and
/// shows the requests the user may approve (sync, section 11.2).
pub(crate) async fn enrollment_prompts<H: SyncHost>(
    host: &H,
    joined: &BTreeMap<Scope, H::Channel>,
) -> Result<(), H::Error> {
    if !host.with_engine(|engine| engine.is_full_device())? {
        return Ok(());
    }
    if host.with_engine(|engine| engine.answer_enrollment_requests(host.now()))? {
        flush_scope(host, joined, Scope::Account(host.account())).await?;
    }
    let prompts = host.with_engine(|engine| engine.enrollment_prompts(host.now()))?;
    host.emit_enrollment_prompts(prompts);
    Ok(())
}

/// Fetches the documents opened before the catch-up reached them, one
/// resource request at a time (sync, section 4.3).
pub(crate) async fn fetch_opened<H: SyncHost>(
    host: &H,
    joined: &BTreeMap<Scope, H::Channel>,
) -> Result<(), H::Error> {
    // Each stays requested, and shown as loading, until its fetch succeeds.
    let requested = host.pending_fetches()?;
    for (workspace, resource) in requested {
        let held = host.with_engine(|engine| engine.holds_document(workspace, resource))?;
        if held {
            host.finish_fetch(workspace, resource)?;
            let mut changes = Changes::default();
            changes.documents.insert((workspace, resource));
            host.emit_changed(changes);
            continue;
        }
        let Some(channel) = joined.get(&Scope::Workspace(workspace)) else {
            continue;
        };
        if let Ok(mut changes) = host.fetch_resource(channel, resource).await {
            host.finish_fetch(workspace, resource)?;
            changes.documents.insert((workspace, resource));
            host.emit_changed(changes);
        }
    }
    Ok(())
}

/// Joins a workspace scope when not already joined and permitted by scope.
pub(crate) async fn join_workspace<H: SyncHost>(
    host: &H,
    joined: &mut BTreeMap<Scope, H::Channel>,
    workspace: Id,
) {
    let scope = Scope::Workspace(workspace);
    if joined.contains_key(&scope) {
        return;
    }
    let works_in = host
        .with_engine(|engine| Ok(engine.works_in(workspace)))
        .unwrap_or(false);
    if !works_in {
        return;
    }
    match host.join_scope(scope).await {
        Ok(channel) => {
            joined.insert(scope, channel);
        }
        Err(()) => {
            // The account is not a member, or the workspace was deleted.
            host.emit_changed(Changes {
                workspaces: BTreeSet::from([workspace]),
                ..Changes::default()
            });
        }
    }
}

/// Sends pending attachment chunks for already-synced workspaces first so
/// manifests and chunks reach the server alongside document updates, then
/// flushes outboxes, settled invitations, any remaining chunks (e.g. for newly
/// created workspaces), and requests about resources.
pub(crate) async fn flush_all<H: SyncHost>(
    host: &H,
    joined: &mut BTreeMap<Scope, H::Channel>,
) -> Result<(), H::Error> {
    // Upload chunks for workspaces that already exist on the server before
    // flushing document updates, so attachment chunks and manifests are ready
    // as soon as collaborators receive the Markdown link.
    upload_chunks(host, joined, true).await?;
    let scopes = host.with_engine(|engine| engine.scopes_with_outbox())?;
    for scope in scopes {
        if let Scope::Workspace(workspace) = scope {
            join_workspace(host, joined, workspace).await;
        }
        flush_scope(host, joined, scope).await?;
    }
    flush_dismissals(host, joined).await?;
    upload_chunks(host, joined, false).await?;
    // Requests about resources follow the changes they describe.
    let requests = host.with_engine(|engine| engine.pending_requests())?;
    let mut index = 0;
    while index < requests.len() {
        let request = &requests[index];
        let scope = Scope::Workspace(request.workspace);
        if host.with_engine(|engine| engine.has_outbox(scope))? {
            index += 1;
            continue;
        }
        let Some(channel) = joined.get(&scope) else {
            index += 1;
            continue;
        };

        // Batch consecutive non-folder `"purge"` requests for the same
        // workspace and send them concurrently. Folders are sent solo so
        // child-before-parent ordering is strictly preserved.
        if request.event == "purge" {
            const PURGE_CONCURRENCY: usize = 16;
            let workspace = request.workspace;
            let end = host.with_engine(|engine| {
                if engine.is_folder_resource(workspace, request.resource) {
                    return Ok(index + 1);
                }
                let mut end = index + 1;
                while end < requests.len()
                    && end - index < PURGE_CONCURRENCY
                    && requests[end].event == "purge"
                    && requests[end].workspace == workspace
                    && !engine.is_folder_resource(workspace, requests[end].resource)
                {
                    end += 1;
                }
                Ok(end)
            })?;
            let batch = &requests[index..end];
            let signed_batch = host.with_engine(|engine| {
                let mut signed = Vec::with_capacity(batch.len());
                let ts = host.now();
                for req in batch {
                    let Some(operation) = req.operation() else {
                        continue;
                    };
                    let s = engine.sign_server_request(
                        req.workspace,
                        req.resource,
                        operation,
                        None,
                        ts,
                    )?;
                    signed.push((req.id, req.resource, s));
                }
                Ok(signed)
            })?;
            let results = futures::future::join_all(signed_batch.iter().map(
                |(req_id, resource, signed)| async move {
                    let res = host.resource_request(channel, "purge", signed).await;
                    (*req_id, *resource, res)
                },
            ))
            .await;

            let mut purged_ids = Vec::new();
            let mut remove_ids = Vec::new();
            let mut rejected = Vec::new();
            let mut transport_err = None;
            for (req_id, resource, outcome) in results {
                match outcome {
                    Err(err) => {
                        if transport_err.is_none() {
                            transport_err = Some(err);
                        }
                    }
                    Ok(Err(reason)) if reason == "pending" => {}
                    Ok(Err(reason)) => {
                        remove_ids.push(req_id);
                        rejected.push(format!("the server refused to purge a document ({reason})"));
                    }
                    Ok(Ok(())) => {
                        remove_ids.push(req_id);
                        purged_ids.push(resource);
                    }
                }
            }
            if !remove_ids.is_empty() || !purged_ids.is_empty() {
                let ts = host.now();
                host.with_engine(|engine| {
                    for &req_id in &remove_ids {
                        engine.remove_request(req_id)?;
                    }
                    for &resource in &purged_ids {
                        engine.record_audit(
                            workspace,
                            refmd_protocol::content::AuditOperation::Purge,
                            resource,
                            ts,
                        )?;
                    }
                    engine.forget_documents_batch(workspace, &purged_ids)?;
                    Ok(())
                })?;
            }
            for msg in rejected {
                host.emit_rejected(msg);
            }
            if !purged_ids.is_empty() {
                host.emit_changed(Changes {
                    workspaces: BTreeSet::from([workspace]),
                    ..Changes::default()
                });
            }
            if let Some(err) = transport_err {
                return Err(err);
            }
            index = end;
            continue;
        }

        let Some(operation) = request.operation() else {
            host.with_engine(|engine| engine.remove_request(request.id))?;
            index += 1;
            continue;
        };
        // A fresh signature for every attempt: the server accepts each
        // request once, within minutes of its time (wire format, 8.8).
        let signed = host.with_engine(|engine| {
            engine.sign_server_request(
                request.workspace,
                request.resource,
                operation,
                None,
                host.now(),
            )
        })?;
        match host
            .resource_request(channel, &request.event, &signed)
            .await?
        {
            // The state the request refers to is not stored yet; sent again
            // later.
            Err(reason) if reason == "pending" => {}
            Err(reason) => {
                host.with_engine(|engine| engine.remove_request(request.id))?;
                host.emit_rejected(format!(
                    "the server refused to {} a document ({reason})",
                    request.event
                ));
            }
            Ok(()) => {
                host.with_engine(|engine| {
                    engine.remove_request(request.id)?;
                    Ok(())
                })?;
            }
        }
        index += 1;
    }
    finish_pending_legacy_migrations(host, joined).await?;
    Ok(())
}

/// Rebuilds stale workspace entries, flushes a scope's outbox, and handles
/// permanent vs retryable rejections.
pub(crate) async fn flush_scope<H: SyncHost>(
    host: &H,
    joined: &BTreeMap<Scope, H::Channel>,
    scope: Scope,
) -> Result<(), H::Error> {
    let Some(channel) = joined.get(&scope) else {
        return Ok(());
    };
    if let Scope::Workspace(workspace) = scope {
        let rebuilt = host.with_engine(|engine| engine.rebuild_stale(workspace, host.now()))?;
        for result in rebuilt {
            if let crate::Rebuilt::Dropped(reason) = result {
                host.emit_rejected(reason);
            }
        }
    }
    let sent = host.flush_channel(channel).await?;
    if let Some(Sent::Rejected(reason)) = sent.last() {
        if reason == CONFLICT {
            // Kept; built again after the entries that took its place arrive.
            return Ok(());
        }
        if !RETRYABLE.contains(&reason.as_str()) {
            // A change the server will never accept would block every later
            // one; remove the exact head item that `flush_channel` attempted
            // (ordered by `engine.sendable(scope)` tier, not raw outbox ID).
            host.with_engine(|engine| {
                if let Some(first) = engine.sendable(scope)?.first() {
                    outbox::remove(engine.store().connection(), first.id)?;
                }
                Ok(())
            })?;
        }
        host.emit_rejected(reason.clone());
    }
    Ok(())
}

/// Processes a single event delivered by a joined scope channel.
pub(crate) async fn handle<H: SyncHost>(
    host: &H,
    joined: &mut BTreeMap<Scope, H::Channel>,
    scope: Scope,
    event: ScopeEvent,
) -> Result<(), H::Error> {
    match event {
        ScopeEvent::Ingested(mut changes) => {
            // Workspaces this device lost are deleted; their channels are
            // left (storage, section 7).
            for workspace in &changes.removed {
                if let Some(channel) = joined.remove(&Scope::Workspace(*workspace)) {
                    host.leave_scope(channel).await;
                }
            }
            let lost = matches!(scope, Scope::Workspace(workspace) if changes.removed.contains(&workspace));
            // Another device removed a device and sent this one new keys.
            if matches!(scope, Scope::Account(_))
                && (changes.account_messages || !changes.accounts.is_empty())
                && host.with_engine(|engine| engine.receive_rotated_secrets())?
            {
                changes.accounts.insert(host.account());
            }
            // Keys for this account's restricted devices, delivered by a full
            // device and taken by the restricted device; a restricted device
            // can check them only once it has the workspace's records.
            if host.with_engine(|engine| engine.receive_scoped_keys(&mut changes))? {
                changes.accounts.insert(host.account());
            }
            // A restricted device certified again for more workspaces joins
            // them.
            if matches!(scope, Scope::Account(_)) && !changes.accounts.is_empty() {
                let scope_workspaces =
                    host.with_engine(|engine| Ok(engine.scope_workspaces().unwrap_or_default()))?;
                for workspace in scope_workspaces {
                    join_workspace(host, joined, workspace).await;
                }
            }
            if changes.is_live_doc_only(scope, lost) {
                host.emit_changed(changes.clone());
                if let Scope::Workspace(workspace) = scope {
                    host.with_engine(|engine| engine.wrap_uncovered(workspace, host.now()))?;
                    if host.with_engine(|engine| engine.has_outbox(scope))? {
                        flush_scope(host, joined, scope).await?;
                    }
                }
                return Ok(());
            }
            if let Scope::Workspace(workspace) = scope
                && !lost
            {
                changes.extend(fetch_missing_accounts(host, joined, workspace).await?);
                host.with_engine(|engine| engine.maintain_workspace(workspace, host.now()))?;
                // A change refused for a conflict can be built again now.
                if host.with_engine(|engine| engine.has_outbox(scope))? {
                    flush_scope(host, joined, scope).await?;
                }
                finish_pending_legacy_migrations(host, joined).await?;
            }
            // New keys, or a restricted device another device certified.
            if host.with_engine(|engine| engine.deliver_scoped_keys(host.now()))? {
                flush_scope(host, joined, Scope::Account(host.account())).await?;
            }
            if matches!(scope, Scope::Account(_)) {
                enrollment_prompts(host, joined).await?;
            }
            host.emit_changed(changes);
        }
        ScopeEvent::CaughtUp => {
            if let Scope::Workspace(workspace) = scope {
                let changes = refresh_principals(host, joined, workspace).await?;
                host.emit_changed(changes);
                migrate_workspace_if_needed(host, joined, workspace).await?;
                finish_pending_legacy_migrations(host, joined).await?;
            } else {
                enrollment_prompts(host, joined).await?;
                if host.with_engine(|engine| engine.backfill_synced_preferences())? {
                    flush_scope(host, joined, Scope::Account(host.account())).await?;
                }
            }
        }
        ScopeEvent::Reconnecting => {}
        ScopeEvent::EnrollmentExpired => enrollment_prompts(host, joined).await?,
        ScopeEvent::DevicesOnline(full) => host.emit_devices_online(full),
        ScopeEvent::Workspaces(list) => {
            for workspace in list {
                join_workspace(host, joined, workspace).await;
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
            host.with_engine(|engine| {
                for workspace in workspaces {
                    changes.extend(engine.retry_pending(workspace)?);
                }
                Ok(())
            })?;
            host.emit_changed(changes);
        }
        ScopeEvent::InvitationAccepted {
            email,
            account,
            workspace,
            invitation,
        } => {
            if let Some(invitation) =
                accepted_invitation(host, &email, account, workspace, invitation).await?
            {
                host.emit_invitation_accepted(invitation);
                flush_all(host, joined).await?;
            }
            flush_dismissals(host, joined).await?;
        }
        ScopeEvent::InvitationsWaiting(count) => {
            if host.with_engine(|engine| engine.set_waiting_invitations(count))? {
                host.emit_changed(Changes {
                    account_messages: true,
                    ..Changes::default()
                });
            }
        }
        ScopeEvent::TrashState(marks) => {
            if let Scope::Workspace(workspace) = scope {
                let restored =
                    host.with_engine(|engine| engine.reconcile_trash(workspace, &marks))?;
                for (resource, by) in restored {
                    let (title, name) = host.with_engine(|engine| {
                        let title = engine
                            .all_documents(workspace)?
                            .into_iter()
                            .find(|document| document.resource == resource)
                            .map(|document| document.title)
                            .unwrap_or_default();
                        let name = engine
                            .person_name(by)
                            .unwrap_or_else(|| format!("the account {}", encode_id(&by)));
                        Ok((title, name))
                    })?;
                    let noun = host.device_noun();
                    host.emit_warning(format!(
                        "The server marked “{title}” as in the trash without a signed change; \
                         this {noun} restored it. The server names {name} as having done it."
                    ));
                }
                flush_all(host, joined).await?;
            }
        }
        ScopeEvent::FederatedInviteReceived(workspace) => {
            host.emit_changed(Changes {
                workspaces: BTreeSet::from([workspace]),
                account_messages: true,
                ..Changes::default()
            });
        }
        ScopeEvent::Closed => {
            if let Scope::Workspace(workspace) = scope {
                if let Some(channel) = joined.remove(&scope) {
                    host.leave_scope(channel).await;
                }
                host.emit_changed(Changes {
                    workspaces: BTreeSet::from([workspace]),
                    ..Changes::default()
                });
            }
        }
    }
    Ok(())
}

/// Acts on an invitation whose address belongs to an account now (sync, section 11.3).
async fn accepted_invitation<H: SyncHost>(
    host: &H,
    email: &str,
    account: Id,
    workspace: Id,
    invitation: Option<refmd_protocol::sync::Invitation>,
) -> Result<Option<AcceptedInvitation>, H::Error> {
    use crate::invitations::InvitationAction;
    let Some(invitation) = invitation else {
        return Ok(None);
    };
    let action = host.with_engine(|engine| {
        Ok(engine.invitation_action(workspace, email, account, &invitation, host.now()))
    })?;
    let role = match action {
        InvitationAction::Add { role } => role,
        InvitationAction::Done | InvitationAction::Drop => {
            host.with_engine(|engine| engine.queue_dismissal(workspace, email))?;
            return Ok(None);
        }
        InvitationAction::Leave => return Ok(None),
    };
    if host.lookup_account(email, workspace).await? != Some(account) {
        return Ok(None);
    }
    let invitation = AcceptedInvitation {
        email: email.trim().to_lowercase(),
        account,
        workspace,
    };
    let added = host.with_engine(|engine| engine.add_invited(&invitation, role, host.now()));
    Ok(added.ok().map(|()| invitation))
}

/// Uploads the chunks of new attachments, then sends their manifests.
///
/// When `only_synced_workspaces` is `true`, only chunks belonging to workspaces
/// that already exist on the server (`cursor > 0`) are uploaded and manifests
/// are left in the outbox for the caller's immediately following outbox flush.
async fn upload_chunks<H: SyncHost>(
    host: &H,
    joined: &mut BTreeMap<Scope, H::Channel>,
    only_synced_workspaces: bool,
) -> Result<(), H::Error> {
    let chunks = host.with_engine(|engine| {
        let pending = engine.pending_chunks()?;
        if !only_synced_workspaces {
            return Ok(pending);
        }
        let mut ready = Vec::with_capacity(pending.len());
        for chunk in pending {
            if engine.cursor(Scope::Workspace(chunk.workspace))? > 0 {
                ready.push(chunk);
            }
        }
        Ok(ready)
    })?;
    if chunks.is_empty() {
        return Ok(());
    }
    let mut manifests = BTreeSet::new();
    for chunk in chunks {
        // Leave remaining chunks pending on transient HTTP errors instead of
        // aborting flush_all and tearing down the live WebSocket session.
        if host
            .upload_chunk(chunk.workspace, chunk.attachment, chunk.index, &chunk.bytes)
            .await
            .is_err()
        {
            break;
        }
        host.with_engine(|engine| {
            engine.chunk_uploaded(chunk.workspace, chunk.attachment, chunk.index, host.now())
        })?;
        manifests.insert(chunk.workspace);
    }
    if !only_synced_workspaces {
        for workspace in manifests {
            join_workspace(host, joined, workspace).await;
            flush_scope(host, joined, Scope::Workspace(workspace)).await?;
        }
    }
    Ok(())
}

/// Sends the dismissals of settled invitations on the account channel.
async fn flush_dismissals<H: SyncHost>(
    host: &H,
    joined: &BTreeMap<Scope, H::Channel>,
) -> Result<(), H::Error> {
    let Some(channel) = joined.get(&Scope::Account(host.account())) else {
        return Ok(());
    };
    let dismissals = host.with_engine(|engine| engine.pending_dismissals())?;
    for (workspace, email) in dismissals {
        if host
            .dismiss_invitation(channel, &email, workspace)
            .await
            .is_ok()
        {
            host.with_engine(|engine| engine.dismissed(workspace, &email))?;
        }
    }
    Ok(())
}

/// Requests the logs of accounts that a workspace's entries name and this
/// device does not hold, then evaluates waiting objects again.
async fn fetch_missing_accounts<H: SyncHost>(
    host: &H,
    joined: &BTreeMap<Scope, H::Channel>,
    workspace: Id,
) -> Result<Changes, H::Error> {
    let Some(channel) = joined.get(&Scope::Workspace(workspace)) else {
        return Ok(Changes::default());
    };
    let missing = host.with_engine(|engine| engine.missing_accounts(workspace))?;
    let mut changes = Changes::default();
    for account in missing {
        if let Ok(fetched) = host.request_account_records(channel, account, 0).await {
            changes.extend(fetched);
        }
    }
    changes.extend(host.with_engine(|engine| engine.retry_pending(workspace))?);
    Ok(changes)
}

/// Brings the logs of a workspace's principals up to date after catching up,
/// since records added while this device was away are not pushed again.
async fn refresh_principals<H: SyncHost>(
    host: &H,
    joined: &BTreeMap<Scope, H::Channel>,
    workspace: Id,
) -> Result<Changes, H::Error> {
    let mut changes = fetch_missing_accounts(host, joined, workspace).await?;
    let Some(channel) = joined.get(&Scope::Workspace(workspace)) else {
        return Ok(changes);
    };
    let counts = host.with_engine(|engine| Ok(engine.principal_record_counts(workspace)))?;
    for (account, count) in counts {
        if account == host.account() {
            continue;
        }
        if let Ok(fetched) = host.request_account_records(channel, account, count).await {
            changes.extend(fetched);
        }
    }
    changes.extend(host.with_engine(|engine| engine.retry_pending(workspace))?);
    Ok(changes)
}

/// Prefetches any missing documents and attachment chunks of a legacy
/// workspace, then starts Phase 1 of its pure-v2 rebuild migration and flushes
/// the newly created pure-v2 workspace.
async fn migrate_workspace_if_needed<H: SyncHost>(
    host: &H,
    joined: &mut BTreeMap<Scope, H::Channel>,
    workspace: Id,
) -> Result<(), H::Error> {
    if !host.with_engine(|engine| engine.needs_legacy_migration(workspace))? {
        return Ok(());
    }
    let already_started = host.with_engine(|engine| {
        Ok(engine
            .pending_legacy_migrations()?
            .into_iter()
            .any(|(old_ws, _)| old_ws == workspace))
    })?;
    if !already_started {
        let missing_docs =
            host.with_engine(|engine| engine.missing_migration_documents(workspace))?;
        if !missing_docs.is_empty() {
            let Some(channel) = joined.get(&Scope::Workspace(workspace)) else {
                return Ok(());
            };
            for resource in missing_docs {
                if host.fetch_resource(channel, resource).await.is_err() {
                    return Ok(());
                }
            }
        }
        let missing_chunks =
            host.with_engine(|engine| engine.missing_migration_attachments(workspace))?;
        for (attachment, index) in missing_chunks {
            let Ok(bytes) = host.download_chunk(workspace, attachment, index).await else {
                return Ok(());
            };
            host.with_engine(|engine| {
                engine.store_downloaded_chunk(workspace, attachment, index, &bytes, host.now())
            })?;
        }
    }
    let Some(new_ws) =
        host.with_engine(|engine| engine.start_legacy_migration(workspace, host.now()))?
    else {
        return Ok(());
    };
    join_workspace(host, joined, new_ws).await;
    flush_all(host, joined).await?;
    host.emit_changed(Changes {
        workspaces: BTreeSet::from([new_ws]),
        ..Changes::default()
    });
    Ok(())
}

/// Completes Phase 2 for any in-progress pure-v2 rebuild migration whose new
/// workspace has finished syncing and uploading all chunks: deletes the old
/// workspace and flushes its deletion entry.
async fn finish_pending_legacy_migrations<H: SyncHost>(
    host: &H,
    joined: &mut BTreeMap<Scope, H::Channel>,
) -> Result<(), H::Error> {
    let pending = host.with_engine(|engine| engine.pending_legacy_migrations())?;
    for (old_ws, _new_ws) in pending {
        if host
            .with_engine(|engine| engine.finish_legacy_migration_if_synced(old_ws, host.now()))?
        {
            join_workspace(host, joined, old_ws).await;
            flush_scope(host, joined, Scope::Workspace(old_ws)).await?;
            host.emit_changed(Changes {
                workspaces: BTreeSet::from([old_ws]),
                ..Changes::default()
            });
        }
    }
    Ok(())
}
