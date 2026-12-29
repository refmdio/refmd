//! The desktop's answers to the shared panels for members, share links,
//! devices, and the trash: from its engine at once, and from the server's
//! HTTP API on a background thread.

use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock, mpsc};

use futures::future::ready;
use refmd_engine::session::api::Invited as EngineInvited;
use refmd_engine::{Id, Intent, Permission, Permissions};
use refmd_protocol::account::ScopeEntry;

use super::backend::{Backend, describe, now};
use crate::shared::comments::{Author, Comment, CommentThread, Comments};
use crate::shared::history::{DocumentVersion, History, Versions};
use crate::shared::manage::{
    DeviceItem, EnrollmentAccess, Invited, LinkItem, LinkSettings, Links, Manage, MemberItem,
    Members, PendingInvitationItem, Retention, RoleItem, ShareLevel, WRONG_RECOVERY_KEY,
    WorkspaceSettings,
};
use crate::shared::{DocumentItem, ItemId, Reply};
use refmd_model::DayRange;

fn answer<T: 'static>(result: Result<T, String>) -> Reply<T> {
    Box::pin(ready(result))
}

/// Shared Tokio I/O runtime handle for server HTTP API requests so concurrent
/// panel queries multiplex on one persistent reactor without spawning an OS
/// thread + fresh Tokio runtime per call.
fn http_runtime() -> &'static tokio::runtime::Handle {
    static HANDLE: OnceLock<tokio::runtime::Handle> = OnceLock::new();
    HANDLE.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("refmd-manage-http".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("build desktop manage HTTP runtime");
                let _ = tx.send(rt.handle().clone());
                rt.block_on(std::future::pending::<()>());
            })
            .expect("spawn desktop manage HTTP runtime");
        rx.recv().expect("receive desktop manage HTTP handle")
    })
}

/// Runs an async server request directly on the shared HTTP runtime (never
/// entering `run_blocking`, so there is zero nested-runtime panic).
fn in_async<T, F>(future: F) -> Reply<T>
where
    T: Send + 'static,
    F: Future<Output = Result<T, String>> + Send + 'static,
{
    #[cfg(feature = "perf-harness")]
    let guard = crate::perf::track::begin_async();
    let (sender, receiver) = futures::channel::oneshot::channel();
    http_runtime().spawn(async move {
        let _ = sender.send(future.await);
    });
    Box::pin(async move {
        #[cfg(feature = "perf-harness")]
        let _guard = guard;
        receiver
            .await
            .unwrap_or_else(|_| Err("The request stopped.".to_owned()))
    })
}

type BlockingJob = Box<dyn FnOnce() + Send + 'static>;

/// Shared plain-OS-thread pool (outside any Tokio runtime context) for
/// synchronous work or helpers such as `Inviter::invite` that call
/// `refmd_engine::session::run_blocking` internally.
fn dispatch_blocking(job: BlockingJob) {
    static POOL: OnceLock<Arc<Mutex<mpsc::Sender<BlockingJob>>>> = OnceLock::new();
    let sender = POOL.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<BlockingJob>();
        let shared_rx = Arc::new(Mutex::new(rx));
        for idx in 0..2 {
            let rx = Arc::clone(&shared_rx);
            std::thread::Builder::new()
                .name(format!("refmd-manage-worker-{idx}"))
                .spawn(move || {
                    loop {
                        let task = rx
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .recv();
                        match task {
                            Ok(job) => job(),
                            Err(_) => break,
                        }
                    }
                })
                .expect("spawn desktop manage worker");
        }
        Arc::new(Mutex::new(tx))
    });
    let sent = sender
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .send(job);
    if let Err(mpsc::SendError(job)) = sent {
        std::thread::spawn(job);
    }
}

/// Runs synchronous `work` on a persistent background OS worker thread outside
/// Tokio.
fn in_background<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Reply<T> {
    #[cfg(feature = "perf-harness")]
    let guard = crate::perf::track::begin_async();
    let (sender, receiver) = futures::channel::oneshot::channel();
    dispatch_blocking(Box::new(move || {
        let _ = sender.send(work());
    }));
    Box::pin(async move {
        #[cfg(feature = "perf-harness")]
        let _guard = guard;
        receiver
            .await
            .unwrap_or_else(|_| Err("The request stopped.".to_owned()))
    })
}

fn engine_level(level: ShareLevel) -> refmd_engine::ShareLevel {
    match level {
        ShareLevel::View => refmd_engine::ShareLevel::View,
        ShareLevel::Comment => refmd_engine::ShareLevel::Comment,
        ShareLevel::Edit => refmd_engine::ShareLevel::Edit,
    }
}

fn shared_level(level: refmd_engine::ShareLevel) -> ShareLevel {
    match level {
        refmd_engine::ShareLevel::View => ShareLevel::View,
        refmd_engine::ShareLevel::Comment => ShareLevel::Comment,
        refmd_engine::ShareLevel::Edit => ShareLevel::Edit,
    }
}

impl Backend {
    /// Runs a change of the engine and tells the session about it.
    fn change(
        &self,
        change: impl FnOnce(&mut refmd_engine::Engine) -> Result<(), refmd_engine::Error>,
    ) -> Reply<()> {
        let result = change(&mut self.engine()).map_err(|error| describe(&error));
        if result.is_ok() {
            self.changed();
        }
        answer(result)
    }

    fn has_permission(&self, workspace: ItemId, permission: Permission) -> bool {
        self.engine()
            .permissions(workspace.into())
            .is_some_and(|permissions| permissions.contains(permission))
    }
}

/// What an invitation found, now that the engine holds the account's log: an
/// account that is not a member yet is added at once, trusted on first use
/// (threat model, N8).
fn invited(
    engine: &std::sync::Arc<std::sync::Mutex<refmd_engine::Engine>>,
    workspace: Id,
    email: &str,
    role: Id,
    found: EngineInvited,
) -> Result<Invited, String> {
    let mut engine = engine
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Ok(match found {
        EngineInvited::Account(account) => {
            let member = engine
                .members(workspace)
                .unwrap_or_default()
                .iter()
                .any(|member| member.account == account);
            if member {
                Invited::AlreadyMember
            } else {
                let identity_changed = engine.other_account_for_email(email, account).is_some();
                engine
                    .add_member_by_address(workspace, account, email.trim(), role, now())
                    .map_err(|error| describe(&error))?;
                Invited::Added {
                    account: account.into(),
                    identity_changed,
                }
            }
        }
        EngineInvited::Pending => Invited::Pending,
    })
}

impl Manage for Backend {
    fn send_platform_notification(&self, title: &str, body: &str) {
        crate::desktop::notifications::send_os_notification(title, body);
    }

    fn members(&self, workspace: ItemId) -> Reply<Members> {
        let engine = self.engine();
        let workspace = Id::from(workspace);
        // Who added a member is shown unless it was this account.
        let own = engine.account().ok().flatten();
        let members = engine
            .members(workspace)
            .unwrap_or_default()
            .into_iter()
            .map(|member| MemberItem {
                account: member.account.into(),
                role: member.role.into(),
                role_name: member.role_name,
                owner: member.owner,
                you: member.you,
                email: engine.member_email(member.account),
                name: engine.member_display_name(member.account),
                added_by: engine
                    .attested_address(member.account)
                    .filter(|attested| Some(attested.added_by) != own)
                    .and_then(|attested| engine.person_name(attested.added_by)),
                safety_number: (!member.you)
                    .then(|| engine.safety_number(member.account))
                    .flatten(),
                verified: engine.identity_verified(member.account),
                home_server: member.home_server,
            })
            .collect();
        let roles = engine
            .roles(workspace)
            .unwrap_or_default()
            .into_iter()
            .map(|(role, name, perms)| RoleItem {
                role: role.into(),
                name,
                permissions: perms.bits(),
            })
            .collect();
        let permissions = engine.permissions(workspace);
        let has = |permission| permissions.is_some_and(|p: Permissions| p.contains(permission));
        answer(Ok(Members {
            members,
            roles,
            can_manage: has(Permission::ManageMembers),
            can_manage_roles: has(Permission::ManageRoles),
            can_configure: has(Permission::ManageWorkspace),
            is_owner: engine.is_owner(workspace),
            can_delete_workspace: engine.can_delete_workspace(workspace),
            is_last_owner: engine.is_last_owner(workspace),
        }))
    }

    fn invite(&self, workspace: ItemId, email: String, role: ItemId) -> Reply<Invited> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let (workspace, role) = (Id::from(workspace), Id::from(role));
        let Some(inviter) = self.inviter() else {
            return crate::shared::backend::unsupported();
        };
        let engine = self.shared_engine();
        match inviter {
            // A directory of known accounts answers at once.
            #[cfg(any(test, feature = "perf-harness"))]
            super::backend::Inviter::Directory(_) => {
                let found = inviter.invite(&email, workspace, role);
                // Without a server, the invitation is held here, as the
                // server would hold it.
                if let Ok(EngineInvited::Pending) = found {
                    let signed = self
                        .engine()
                        .sign_invitation(workspace, &email, role, now());
                    match signed {
                        Ok(invitation) => self.held_invitations().borrow_mut().push((
                            email.trim().to_lowercase(),
                            invitation,
                            false,
                        )),
                        Err(error) => return answer(Err(describe(&error))),
                    }
                }
                let result =
                    found.and_then(|found| invited(&engine, workspace, &email, role, found));
                self.changed();
                answer(result)
            }
            super::backend::Inviter::Api(_) => {
                let waker = self.waker();
                let lookup = {
                    let email = email.clone();
                    in_background(move || inviter.invite(&email, workspace, role))
                };
                Box::pin(async move {
                    let found = lookup.await?;
                    let result = invited(&engine, workspace, &email, role, found);
                    if let Some(wake) = waker {
                        wake();
                    }
                    result
                })
            }
        }
    }

    fn pending_invitations(&self, workspace: ItemId) -> Reply<Vec<PendingInvitationItem>> {
        let workspace = Id::from(workspace);
        let engine = self.shared_engine();
        let items = move |pending: Vec<refmd_engine::PendingInvitation>| {
            let engine = engine
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            pending
                .into_iter()
                .map(|pending| PendingInvitationItem {
                    inviter: pending
                        .inviter
                        .and_then(|account| engine.person_name(account)),
                    email: pending.email,
                    role_name: pending.role_name,
                    created: pending.created,
                    lapsed: pending.lapsed,
                    accepted: pending.accepted,
                })
                .collect()
        };
        let Some(inviter) = self.inviter() else {
            return crate::shared::backend::unsupported();
        };
        match inviter {
            #[cfg(any(test, feature = "perf-harness"))]
            super::backend::Inviter::Directory(_) => {
                let held = self.held_invitations().borrow().clone();
                let pending = self.engine().pending_invitations(workspace, &held, now());
                answer(Ok(items(pending)))
            }
            super::backend::Inviter::Api(api) => {
                let listed = in_async(async move {
                    api.pending_invitations(workspace)
                        .await
                        .map_err(|error| error.to_string())
                });
                Box::pin(async move { Ok(items(listed.await?)) })
            }
        }
    }

    fn cancel_invitation(&self, workspace: ItemId, email: String) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        self.change(|engine| engine.queue_dismissal(workspace.into(), &email))
    }

    fn set_identity_verified(&self, account: ItemId, verified: bool) -> Reply<()> {
        answer(
            self.engine()
                .set_identity_verified(account.into(), verified)
                .map_err(|error| describe(&error)),
        )
    }

    fn change_member_role(&self, workspace: ItemId, account: ItemId, role: ItemId) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let intent = Intent::ChangeMemberRole {
            account: account.into(),
            role: role.into(),
        };
        self.change(|engine| engine.change_members(workspace.into(), intent, now()))
    }

    fn remove_member(&self, workspace: ItemId, account: ItemId) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let intent = Intent::RemoveMember {
            account: account.into(),
        };
        self.change(|engine| engine.change_members(workspace.into(), intent, now()))
    }

    fn delete_workspace(&self, workspace: ItemId) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        self.change(|engine| engine.delete_workspace(workspace.into(), now()))
    }

    fn promote_to_owner(&self, workspace: ItemId, account: ItemId) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        self.change(|engine| engine.promote_to_owner(workspace.into(), account.into(), now()))
    }

    fn transfer_ownership(
        &self,
        workspace: ItemId,
        account: ItemId,
        demote_to: ItemId,
    ) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        self.change(|engine| {
            engine.transfer_ownership(workspace.into(), account.into(), demote_to.into(), now())
        })
    }

    fn define_role(&self, workspace: ItemId, name: String, permissions: u16) -> Reply<ItemId> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let perms = match Permissions::from_bits(permissions) {
            Ok(p) => p,
            Err(_) => return answer(Err("Invalid permissions".into())),
        };
        let result = self
            .engine()
            .define_role(workspace.into(), &name, perms, now())
            .map(ItemId::from)
            .map_err(|error| describe(&error));
        if result.is_ok() {
            self.changed();
        }
        answer(result)
    }

    fn change_role(
        &self,
        workspace: ItemId,
        role: ItemId,
        name: String,
        permissions: u16,
    ) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let perms = match Permissions::from_bits(permissions) {
            Ok(p) => p,
            Err(_) => return answer(Err("Invalid permissions".into())),
        };
        self.change(|engine| engine.change_role(workspace.into(), role.into(), &name, perms, now()))
    }

    fn delete_role(&self, workspace: ItemId, role: ItemId) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        self.change(|engine| engine.delete_role(workspace.into(), role.into(), now()))
    }

    fn workspace_settings(&self, workspace: ItemId) -> Reply<Option<WorkspaceSettings>> {
        let settings = self
            .engine()
            .workspace_settings(workspace.into())
            .map(|settings| WorkspaceSettings {
                name: settings.name,
                trash_days: settings.trash_days,
                history_days: settings.history_days,
            });
        answer(Ok(settings))
    }

    fn retention(&self) -> Reply<Retention> {
        let retention = self.engine().retention();
        let range = |bounds: refmd_engine::DayBounds| DayRange {
            min: bounds.min,
            max: bounds.max,
        };
        answer(Ok(Retention {
            trash_days: range(retention.trash_days),
            history_days: range(retention.history_days),
        }))
    }

    fn save_workspace_settings(&self, workspace: ItemId, settings: WorkspaceSettings) -> Reply<()> {
        let settings = refmd_engine::WorkspaceSettingsSummary {
            name: settings.name,
            trash_days: settings.trash_days,
            history_days: settings.history_days,
        };
        self.change(|engine| engine.change_workspace_settings(workspace.into(), &settings, now()))
    }

    fn share_links(&self, workspace: ItemId) -> Reply<Links> {
        let engine = self.engine();
        let links = engine
            .share_links(workspace.into())
            .unwrap_or_default()
            .into_iter()
            .map(|link| LinkItem {
                link: link.link.into(),
                resource: link.resource.into(),
                level: shared_level(link.level),
                expires: link.expires,
                guest_limit: link.guest_limit,
                invitee_name: link.invitee_name,
                has_secret: link.has_secret,
            })
            .collect();
        answer(Ok(Links {
            links,
            can_share: engine.can_share(workspace.into()),
        }))
    }

    fn create_share_link_with(
        &self,
        workspace: ItemId,
        resource: ItemId,
        level: ShareLevel,
        settings: LinkSettings,
    ) -> Reply<(ItemId, Option<String>)> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let password = settings.password;
        let options = refmd_engine::LinkOptions {
            expires: settings.expires,
            guest_limit: settings.guest_limit,
            invitee_name: settings.invitee_name,
        };
        let created = {
            let mut engine = self.engine();
            engine
                .create_share_link_with(
                    workspace.into(),
                    resource.into(),
                    engine_level(level),
                    options,
                    now(),
                )
                .and_then(|link| {
                    let url = engine
                        .share_link_url(workspace.into(), link, self.label())?
                        .map(|url| url.to_string());
                    Ok((ItemId::from(link), url))
                })
                .map_err(|error| describe(&error))
        };
        let (link, url) = match created {
            Ok(pair) => {
                self.changed();
                pair
            }
            Err(error) => return answer(Err(error)),
        };
        match (url, password.filter(|pw| !pw.is_empty())) {
            (Some(url_text), Some(pw)) => in_background(move || {
                let wrapped = refmd_engine::wrap_share_link_password(&url_text, Some(&pw))
                    .map_err(|error| describe(&error))?;
                Ok((link, Some(wrapped)))
            }),
            (url, _) => answer(Ok((link, url))),
        }
    }

    fn share_link_url(&self, workspace: ItemId, link: ItemId) -> Reply<Option<String>> {
        let url = self
            .engine()
            .share_link_url(workspace.into(), link.into(), self.label())
            .map(|url| url.map(|url| url.to_string()))
            .map_err(|error| describe(&error));
        answer(url)
    }

    fn revoke_share_link(&self, workspace: ItemId, link: ItemId) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        self.change(|engine| engine.revoke_share_link(workspace.into(), link.into(), now()))
    }

    fn change_share_link(
        &self,
        workspace: ItemId,
        link: ItemId,
        expires: Option<u64>,
        guest_limit: Option<u32>,
    ) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        self.change(|engine| {
            engine.change_share_link(workspace.into(), link.into(), expires, guest_limit, now())
        })
    }

    fn can_publish(&self, workspace: ItemId, resource: ItemId) -> Reply<bool> {
        let document = self
            .engine()
            .documents(workspace.into())
            .unwrap_or_default()
            .into_iter()
            .any(|item| {
                item.resource == Id::from(resource)
                    && item.kind != refmd_engine::document::KIND_FOLDER
            });
        answer(Ok(document
            && self.api().is_some()
            && self.has_permission(workspace, Permission::Publish)))
    }

    fn publication_draft(
        &self,
        workspace: ItemId,
        resource: ItemId,
    ) -> Reply<crate::shared::manage::PublicationDraft> {
        answer(
            self.engine()
                .publication_draft(workspace.into(), resource.into())
                .map(|draft| crate::shared::manage::PublicationDraft {
                    title: draft.title,
                    markdown: draft.markdown,
                })
                .map_err(|error| error.to_string()),
        )
    }

    fn publish(
        &self,
        workspace: ItemId,
        resource: ItemId,
        publish: crate::shared::manage::Publish,
    ) -> Reply<String> {
        let Some(api) = self.api() else {
            return answer(Err(crate::i18n::tr("share.sign_in_to_publish").to_string()));
        };
        in_async(async move {
            let text = refmd_engine::publication::PublicationDraft {
                title: publish.title,
                markdown: publish.markdown,
            };
            let options = refmd_engine::session::api::PublishOptions {
                listed: publish.listed,
                language: Some(publish.language).filter(|tag| !tag.is_empty()),
                theme: publish.theme,
            };
            api.publish_text(workspace.into(), resource.into(), &text, &options)
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn publication(
        &self,
        workspace: ItemId,
        resource: ItemId,
    ) -> Reply<Option<crate::shared::manage::PublicationState>> {
        let Some(api) = self.api() else {
            return answer(Ok(None));
        };
        in_async(async move {
            api.publication(workspace.into(), resource.into())
                .await
                .map(|state| {
                    state.map(|state| crate::shared::manage::PublicationState {
                        url: state.url,
                        listed: state.listed,
                    })
                })
                .map_err(|error| error.to_string())
        })
    }

    fn withdraw_publication(&self, workspace: ItemId, resource: ItemId) -> Reply<()> {
        let Some(api) = self.api() else {
            return answer(Err(crate::i18n::tr("share.sign_in_to_withdraw").to_string()));
        };
        in_async(async move {
            api.withdraw(workspace.into(), resource.into())
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn devices(&self) -> Reply<Vec<DeviceItem>> {
        let devices = self
            .engine()
            .devices()
            .map(|devices| {
                devices
                    .into_iter()
                    .map(|device| DeviceItem {
                        device: device.device.into(),
                        full: device.full,
                        revoked: device.revoked,
                        this_device: device.this_device,
                        scope: device.scope.into_iter().map(ItemId::from).collect(),
                        edit: device.edit,
                        name: device.name.clone(),
                    })
                    .collect()
            })
            .map_err(|error| describe(&error));
        answer(devices)
    }

    fn approve_enrollment(
        &self,
        request: String,
        emoji: [u8; 7],
        access: EnrollmentAccess,
    ) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let Some(request) = decode_hash(&request) else {
            return answer(Err("invalid request".to_owned()));
        };
        let access = match access {
            EnrollmentAccess::Full => refmd_engine::DeviceAccess::Full,
            EnrollmentAccess::Limited { workspaces, edit } => {
                refmd_engine::DeviceAccess::Limited(limited_scope(workspaces, edit))
            }
        };
        self.change(move |engine| engine.approve_enrollment(request, &emoji, access, now()))
    }

    fn deny_enrollment(&self, request: String) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let Some(request) = decode_hash(&request) else {
            return answer(Err("invalid request".to_owned()));
        };
        self.change(move |engine| engine.deny_enrollment(request, now()))
    }

    fn change_device_workspaces(
        &self,
        device: ItemId,
        workspaces: Vec<ItemId>,
        edit: bool,
    ) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let scope = limited_scope(workspaces, edit);
        self.change(move |engine| engine.change_restricted_scope(device.into(), scope, now()))
    }

    fn remove_device(&self, device: ItemId, recovery_key: Option<String>) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let result = self
            .engine()
            .revoke_device(device.into(), recovery_key.as_deref(), now());
        match result {
            Ok(()) => {
                self.changed();
                answer(Ok(()))
            }
            Err(refmd_engine::Error::Refused("recovery key")) => {
                answer(Err(WRONG_RECOVERY_KEY.to_owned()))
            }
            Err(error) => answer(Err(describe(&error))),
        }
    }

    fn display_name(&self) -> Reply<Option<String>> {
        answer(
            self.engine()
                .own_display_name()
                .map_err(|error| describe(&error)),
        )
    }

    fn set_display_name(&self, name: String) -> Reply<()> {
        self.change(move |engine| engine.set_display_name(&name, now()))
    }

    fn skipped_objects(&self) -> Reply<u64> {
        answer(
            self.engine()
                .skipped_objects()
                .map_err(|error| describe(&error)),
        )
    }

    fn can_sign_out_everywhere(&self) -> bool {
        self.api().is_some()
    }

    fn sign_out_everywhere(&self) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let Some(api) = self.api() else {
            return answer(Err("Sign in first.".to_owned()));
        };
        in_async(async move {
            api.sign_out_everywhere()
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn auth_methods(&self) -> Reply<Option<crate::shared::manage::AuthMethods>> {
        let Some(api) = self.api() else {
            return answer(Ok(None));
        };
        if self.require_connection().is_err() {
            return answer(Ok(None));
        }
        in_async(async move {
            api.auth_methods()
                .await
                .map(Some)
                .map_err(|error| error.to_string())
        })
    }

    fn set_password(
        &self,
        current_password: Option<String>,
        reset_code: Option<String>,
        password: String,
        password_confirmation: String,
    ) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let Some(api) = self.api() else {
            return answer(Err("Sign in first.".to_owned()));
        };
        in_async(async move {
            api.set_password(
                current_password.as_deref(),
                reset_code.as_deref(),
                &password,
                &password_confirmation,
            )
            .await
            .map_err(|error| error.to_string())
        })
    }

    fn request_password_reset_code(&self) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let Some(api) = self.api() else {
            return answer(Err("Sign in first.".to_owned()));
        };
        in_async(async move {
            api.request_password_reset_code()
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn remove_password(&self) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let Some(api) = self.api() else {
            return answer(Err("Sign in first.".to_owned()));
        };
        in_async(async move {
            api.remove_password()
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn rename_passkey(&self, id: String, label: String) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let Some(api) = self.api() else {
            return answer(Err("Sign in first.".to_owned()));
        };
        in_async(async move {
            api.rename_passkey(&id, &label)
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn delete_passkey(&self, id: String) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let Some(api) = self.api() else {
            return answer(Err("Sign in first.".to_owned()));
        };
        in_async(async move {
            api.delete_passkey(&id)
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn unlink_provider(&self, provider: String) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let Some(api) = self.api() else {
            return answer(Err("Sign in first.".to_owned()));
        };
        in_async(async move {
            api.unlink_provider(&provider)
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn link_provider_url(&self, provider: &str) -> Option<String> {
        let origin = self.server_origin()?;
        Some(format!(
            "{}/account/link/{provider}",
            origin.trim_end_matches('/')
        ))
    }

    fn request_email_change(&self, email: String) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let Some(api) = self.api() else {
            return answer(Err("Sign in first.".to_owned()));
        };
        in_async(async move {
            api.request_email_change(&email)
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn confirm_email_change(
        &self,
        email: String,
        code: String,
        current_password: Option<String>,
    ) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let Some(api) = self.api() else {
            return answer(Err("Sign in first.".to_owned()));
        };
        in_async(async move {
            api.confirm_email_change(&email, &code, current_password.as_deref())
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn account_deletion_preview(&self) -> Reply<crate::shared::manage::AccountDeletionPreview> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let Some(api) = self.api() else {
            return answer(Err("Sign in first.".to_owned()));
        };
        in_async(async move {
            api.deletion_preview()
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn send_delete_account_code(&self) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let Some(api) = self.api() else {
            return answer(Err("Sign in first.".to_owned()));
        };
        in_async(async move {
            api.send_delete_account_code()
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn delete_account(&self, password: Option<String>, code: Option<String>) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let Some(api) = self.api() else {
            return answer(Err("Sign in first.".to_owned()));
        };
        in_async(async move {
            api.delete_account(password.as_deref(), code.as_deref())
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn account_usage(&self) -> Reply<Option<crate::shared::manage::AccountUsage>> {
        let Some(api) = self.api() else {
            return answer(Ok(None));
        };
        if self.require_connection().is_err() {
            return answer(Ok(None));
        }
        in_async(async move {
            api.account_usage()
                .await
                .map(Some)
                .map_err(|error| error.to_string())
        })
    }

    fn sessions(&self) -> Reply<Vec<crate::shared::manage::SessionItem>> {
        let Some(api) = self.api() else {
            return answer(Ok(Vec::new()));
        };
        if self.require_connection().is_err() {
            return answer(Ok(Vec::new()));
        }
        in_async(async move { api.sessions().await.map_err(|error| error.to_string()) })
    }

    fn revoke_session(&self, kind: String, id: String) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let Some(api) = self.api() else {
            return answer(Err("Sign in first.".to_owned()));
        };
        in_async(async move {
            api.revoke_session(&kind, &id)
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn received_invitations(&self) -> Reply<Vec<crate::shared::manage::ReceivedInvitationItem>> {
        let Some(api) = self.api() else {
            return answer(Ok(Vec::new()));
        };
        if self.require_connection().is_err() {
            return answer(Ok(Vec::new()));
        }
        in_async(async move {
            api.received_invitations()
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn decline_invitation(&self, id: String) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let Some(api) = self.api() else {
            return answer(Err("Sign in first.".to_owned()));
        };
        in_async(async move {
            api.decline_invitation(&id)
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn account_handle(&self) -> Reply<crate::shared::manage::FederatedHandleInfo> {
        let Some(api) = self.api() else {
            return answer(Ok(crate::shared::manage::FederatedHandleInfo::default()));
        };
        if self.require_connection().is_err() {
            return answer(Ok(crate::shared::manage::FederatedHandleInfo::default()));
        }
        in_async(async move {
            api.account_handle()
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn claim_handle(&self, localpart: String) -> Reply<String> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let Some(api) = self.api() else {
            return answer(Err("Sign in first.".to_owned()));
        };
        let waker = self.waker();
        let fut = in_async(async move {
            api.claim_handle(&localpart)
                .await
                .map_err(|error| error.to_string())
        });
        Box::pin(async move {
            let res = fut.await;
            if res.is_ok()
                && let Some(wake) = waker
            {
                wake();
            }
            res
        })
    }

    fn federated_invites(&self) -> Reply<Vec<crate::shared::manage::FederatedInviteItem>> {
        let Some(api) = self.api() else {
            return answer(Ok(Vec::new()));
        };
        if self.require_connection().is_err() {
            return answer(Ok(Vec::new()));
        }
        in_async(async move {
            api.list_federated_invites()
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn accept_federated_invite(&self, id: String, invite: String) -> Reply<ItemId> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let Some(api) = self.api() else {
            return answer(Err("Sign in first.".to_owned()));
        };
        let waker = self.waker();
        let fut = in_async(async move {
            api.accept_federated_invite_b64(&id, &invite)
                .await
                .map(ItemId::from)
                .map_err(|error| error.to_string())
        });
        Box::pin(async move {
            let res = fut.await;
            if res.is_ok()
                && let Some(wake) = waker
            {
                wake();
            }
            res
        })
    }

    fn decline_federated_invite(&self, id: String) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let Some(api) = self.api() else {
            return answer(Err("Sign in first.".to_owned()));
        };
        in_async(async move {
            api.decline_federated_invite(&id)
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn resend_invitation(&self, workspace: ItemId, email: String) -> Reply<()> {
        if let Err(error) = self.require_connection() {
            return answer(Err(error));
        }
        let Some(api) = self.api() else {
            return answer(Err("Sign in first.".to_owned()));
        };
        in_async(async move {
            api.resend_invitation(workspace.into(), &email)
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn workspace_publications(
        &self,
        workspace: ItemId,
    ) -> Reply<Vec<crate::shared::manage::WorkspacePublicationItem>> {
        let Some(api) = self.api() else {
            return answer(Ok(Vec::new()));
        };
        if self.require_connection().is_err() {
            return answer(Ok(Vec::new()));
        }
        in_async(async move {
            api.workspace_publications(workspace.into())
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn workspace_attachments(
        &self,
        workspace: ItemId,
    ) -> Reply<Vec<crate::shared::manage::WorkspaceAttachmentItem>> {
        let result = self
            .engine()
            .workspace_attachments(workspace.into())
            .map(|items| {
                items
                    .into_iter()
                    .map(|item| crate::shared::manage::WorkspaceAttachmentItem {
                        resource: refmd_model::encode_id(&item.resource.0),
                        document_title: item.document_title,
                        attachment: refmd_model::encode_id(&item.attachment.0),
                        path: item.path,
                        chunks: item.chunks,
                        size: item.size,
                    })
                    .collect()
            })
            .map_err(|error| describe(&error));
        answer(result)
    }

    fn delete_attachment(
        &self,
        workspace: ItemId,
        resource: ItemId,
        attachment: ItemId,
    ) -> Reply<()> {
        self.change(|engine| {
            engine
                .delete_attachment(workspace.into(), resource.into(), attachment.into(), now())
                .map(|_| ())
        })
    }

    fn gc_attachment_cache(&self, workspace: ItemId) -> Reply<u64> {
        let result = self
            .engine()
            .gc_attachment_cache(workspace.into())
            .map_err(|error| describe(&error));
        answer(result)
    }

    fn trashed(&self, workspace: ItemId) -> Reply<Vec<DocumentItem>> {
        let items = self
            .engine()
            .trashed_documents(workspace.into())
            .map(|documents| {
                documents
                    .into_iter()
                    .map(|summary| DocumentItem {
                        resource: summary.resource.into(),
                        title: summary.title,
                        kind: summary.kind,
                        parent: summary.parent.map(Into::into),
                        trashed: summary.trashed,
                    })
                    .collect()
            })
            .map_err(|error| describe(&error));
        answer(items)
    }

    fn can_purge(&self, workspace: ItemId) -> Reply<bool> {
        answer(Ok(self.has_permission(workspace, Permission::Purge)))
    }

    fn purge(&self, workspace: ItemId, resource: ItemId) -> Reply<()> {
        self.change(|engine| engine.purge_document(workspace.into(), resource.into()))
    }

    fn empty_trash(&self, workspace: ItemId) -> Reply<()> {
        self.change(|engine| engine.empty_trash(workspace.into()).map(|_| ()))
    }

    fn notifications(&self) -> Reply<Vec<refmd_model::NotificationItem>> {
        use refmd_engine::NotificationKind;

        let engine = self.engine();
        let own = engine.account().ok().flatten();
        let result = engine
            .notifications()
            .map(|items| {
                items
                    .into_iter()
                    .map(|item| {
                        let kind = match item.kind {
                            NotificationKind::Mention => "mention",
                            NotificationKind::Reply => "reply",
                            NotificationKind::Share => "share",
                            NotificationKind::DeviceAdded => "device_added",
                            NotificationKind::DeviceRemoved => "device_removed",
                            NotificationKind::KeysReplaced => "keys_replaced",
                            NotificationKind::RemovedFromWorkspace => "removed_from_workspace",
                            NotificationKind::WorkspaceDeleted => "workspace_deleted",
                        }
                        .to_owned();
                        let is_own = item.account.is_some() && item.account == own;
                        let who = item.account.map(|account| {
                            engine.person_name(account).unwrap_or_else(|| {
                                let short = crate::shared::text::short_id(&account.0);
                                crate::i18n::tr_with("common.account_named", &[("short", &short)])
                                    .to_string()
                            })
                        });
                        let subject = match (item.workspace, item.resource) {
                            (Some(ws), Some(res)) if res == ws => engine
                                .workspace_name(ws)
                                .unwrap_or_else(|| item.excerpt.clone()),
                            (Some(ws), Some(res)) => engine
                                .documents(ws)
                                .ok()
                                .and_then(|docs| docs.into_iter().find(|d| d.resource == res))
                                .map(|d| crate::shared::text::display_title(&d.title))
                                .unwrap_or_default(),
                            _ => String::new(),
                        };
                        refmd_model::NotificationItem {
                            id: item.id,
                            kind,
                            workspace: item.workspace.map(|w| refmd_model::encode_id(&w.0)),
                            resource: item.resource.map(|r| refmd_model::encode_id(&r.0)),
                            has_comment: item.comment.is_some(),
                            who,
                            is_own,
                            subject,
                            excerpt: item.excerpt,
                            at: item.at,
                            read: item.read,
                        }
                    })
                    .collect()
            })
            .map_err(|error| describe(&error));
        answer(result)
    }

    fn mark_notifications_read(&self, ids: Vec<String>) -> Reply<()> {
        let result = self
            .engine()
            .mark_notifications_read(&ids)
            .map_err(|error| describe(&error));
        answer(result)
    }
}

fn comment_items(
    engine: &refmd_engine::Engine,
    threads: Vec<refmd_engine::CommentThread>,
) -> Vec<CommentThread> {
    threads
        .into_iter()
        .map(|thread| CommentThread {
            thread: thread.thread.into(),
            resolved: thread.resolved,
            range: thread.range,
            comments: thread
                .comments
                .into_iter()
                .map(|comment| Comment {
                    comment: comment.comment.into(),
                    author: match comment.author {
                        Some(account) => Author::Account {
                            account: account.into(),
                            name: engine.person_name(account),
                        },
                        None => Author::Guest { name: None },
                    },
                    text: comment.text,
                    created: comment.created,
                    edited: comment.edited,
                    deleted: comment.deleted,
                    mine: comment.mine,
                    pending: comment.pending,
                })
                .collect(),
        })
        .collect()
}

impl Comments for Backend {
    fn comments(&self, workspace: ItemId, resource: ItemId) -> Reply<Vec<CommentThread>> {
        let engine = self.engine();
        let threads = engine
            .comments(workspace.into(), resource.into())
            .map(|threads| comment_items(&engine, threads))
            .map_err(|error| describe(&error));
        answer(threads)
    }

    fn post_comment(
        &self,
        workspace: ItemId,
        resource: ItemId,
        thread: Option<ItemId>,
        range: Option<std::ops::Range<usize>>,
        text: String,
    ) -> Reply<()> {
        self.change(|engine| {
            engine
                .post_comment(
                    workspace.into(),
                    resource.into(),
                    thread.map(Into::into),
                    range,
                    &text,
                    now(),
                )
                .map(|_| ())
        })
    }

    fn edit_comment(
        &self,
        workspace: ItemId,
        resource: ItemId,
        comment: ItemId,
        text: String,
    ) -> Reply<()> {
        self.change(|engine| {
            engine.edit_comment(
                workspace.into(),
                resource.into(),
                comment.into(),
                &text,
                now(),
            )
        })
    }

    fn delete_comment(&self, workspace: ItemId, resource: ItemId, comment: ItemId) -> Reply<()> {
        self.change(|engine| {
            engine.delete_comment(workspace.into(), resource.into(), comment.into(), now())
        })
    }

    fn resolve_thread(
        &self,
        workspace: ItemId,
        resource: ItemId,
        thread: ItemId,
        resolved: bool,
    ) -> Reply<()> {
        self.change(|engine| {
            engine.resolve_thread(
                workspace.into(),
                resource.into(),
                thread.into(),
                resolved,
                now(),
            )
        })
    }
}

fn engine_version(version: DocumentVersion) -> refmd_engine::DocumentVersion {
    refmd_engine::DocumentVersion {
        peer: version.peer,
        counter: version.counter,
        at: version.at,
        author: version.author.map(Into::into),
        mine: version.mine,
        own_account: version.own_account,
    }
}

impl History for Backend {
    fn versions(&self, workspace: ItemId, resource: ItemId) -> Reply<Versions> {
        let engine = self.engine();
        let versions = engine
            .document_versions(workspace.into(), resource.into())
            .map(|versions| Versions {
                versions: versions
                    .into_iter()
                    .map(|version| {
                        let email = version
                            .author
                            .and_then(|account| engine.person_name(account));
                        (
                            DocumentVersion {
                                peer: version.peer,
                                counter: version.counter,
                                at: version.at,
                                author: version.author.map(Into::into),
                                mine: version.mine,
                                own_account: version.own_account,
                            },
                            email,
                        )
                    })
                    .collect(),
                can_edit: engine
                    .permissions(workspace.into())
                    .is_some_and(|permissions| permissions.contains(Permission::Edit)),
            })
            .map_err(|error| describe(&error));
        answer(versions)
    }

    fn version_text(
        &self,
        workspace: ItemId,
        resource: ItemId,
        version: DocumentVersion,
    ) -> Reply<Option<String>> {
        let text = self
            .engine()
            .document_text_at(workspace.into(), resource.into(), &engine_version(version))
            .map_err(|error| describe(&error));
        answer(text)
    }

    fn restore_version(
        &self,
        workspace: ItemId,
        resource: ItemId,
        version: DocumentVersion,
    ) -> Reply<()> {
        self.change(|engine| {
            engine
                .restore_version(
                    workspace.into(),
                    resource.into(),
                    &engine_version(version),
                    now(),
                )
                .map(|_| ())
        })
    }
}

fn limited_scope(workspaces: Vec<ItemId>, edit: bool) -> Vec<ScopeEntry> {
    let mut permissions = vec![Permission::Comment];
    if edit {
        permissions.push(Permission::Edit);
    }
    let permissions = Permissions::of(&permissions);
    workspaces
        .into_iter()
        .map(|workspace| ScopeEntry {
            workspace: workspace.into(),
            resource: None,
            permissions,
        })
        .collect()
}

/// A request's hash from its base64url text.
fn decode_hash(text: &str) -> Option<refmd_protocol::wire::Hash> {
    use base64ct::{Base64UrlUnpadded, Encoding};
    Base64UrlUnpadded::decode_vec(text)
        .ok()?
        .try_into()
        .ok()
        .map(refmd_protocol::wire::Hash)
}
