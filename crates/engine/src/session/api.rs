//! Requests to the server's HTTP API on behalf of a signed-in session
//! (sync, section 11.3): looking up an account by email address, and
//! inviting an address that has no account yet.

use std::sync::{Arc, Mutex};

use base64ct::Encoding as _;
use refmd_protocol::sync::AnyObject;
use refmd_protocol::wire::Id;

use super::SessionError;
use super::auth::{AuthError, Credentials, Server, encode_id};
use super::http;
use crate::api_client::{self, ApiError, ApiTransport, RawResponse};
use crate::{Engine, Error};

/// The retention periods, attachment size limit, and capabilities a server
/// accepts, from `GET /api/server` (sync, section 2.2), which needs no
/// authentication.
pub async fn server_info(server: &Server) -> Result<crate::channel_wire::ServerInfo, SessionError> {
    let url = server
        .url()
        .join("/api/server")
        .map_err(|error| SessionError::Connection(error.to_string()))?;
    let response = http::request("GET", &url, &[], None)
        .await
        .map_err(AuthError::from)?;
    let json = response
        .json()
        .filter(|_| response.status == 200)
        .ok_or(SessionError::Auth(AuthError::Server(response.status)))?;
    Ok(crate::channel_wire::parse_server_info(&json))
}

/// The retention periods a server accepts, from `GET /api/server`
/// (sync, section 2.2), which needs no authentication.
#[cfg(test)]
pub async fn server_retention(server: &Server) -> Result<crate::Retention, SessionError> {
    Ok(server_info(server).await?.retention)
}

/// How a document is published.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PublishOptions {
    /// Whether search engines may list the page.
    pub listed: bool,
    /// The publisher's interface language, as a BCP 47 tag, which the page
    /// states.
    pub language: Option<String>,
    /// Validated theme tokens for the published page.
    pub theme: Option<serde_json::Value>,
}

pub use refmd_model::AuthMethods;

/// A document's publication as the server reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicationState {
    pub url: String,
    pub listed: bool,
}

impl PublicationState {
    /// Reads `{"url", "listed"}`.
    pub fn from_json(json: &serde_json::Value) -> Option<Self> {
        Some(Self {
            url: json["url"].as_str()?.to_owned(),
            listed: json["listed"].as_bool().unwrap_or(false),
        })
    }
}

fn map_session_error(error: ApiError<SessionError>) -> SessionError {
    match error {
        ApiError::Transport(err) => err,
        ApiError::Server(status) => SessionError::Auth(AuthError::Server(status)),
        ApiError::Code(code) => SessionError::Connection(code),
        ApiError::Publication(reason) => {
            SessionError::Connection(format!("the server refused the publication ({reason})"))
        }
    }
}

fn map_ui_error(error: ApiError<SessionError>) -> String {
    error.into_ui_error(|status| SessionError::Auth(AuthError::Server(status)).to_string())
}

/// A handle for the server's HTTP API that can move to another thread.
#[derive(Clone)]
pub struct Api {
    server: Server,
    credentials: Arc<Credentials>,
    engine: Arc<Mutex<Engine>>,
}

struct CredentialsTransport(Arc<Credentials>);

impl ApiTransport for CredentialsTransport {
    type Error = SessionError;

    async fn request(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<(&str, &[u8])>,
    ) -> Result<RawResponse, SessionError> {
        let response = self
            .0
            .authorized_request(method, path_and_query, body)
            .await?;
        if response.status == 401 {
            return Err(SessionError::Auth(AuthError::SignedOut));
        }
        Ok(RawResponse {
            status: response.status,
            body: response.body,
        })
    }
}

/// Checks whether a handle localpart is available on the server for a signed-in
/// user (even before an account is created).
pub(super) async fn check_handle_available(
    credentials: Arc<Credentials>,
    localpart: &str,
) -> Result<bool, SessionError> {
    api_client::check_handle_available(&CredentialsTransport(credentials), localpart)
        .await
        .map_err(map_session_error)
}

impl ApiTransport for Api {
    type Error = SessionError;

    async fn request(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<(&str, &[u8])>,
    ) -> Result<RawResponse, SessionError> {
        let response = self
            .credentials
            .authorized_request(method, path_and_query, body)
            .await?;
        if response.status == 401 {
            return Err(SessionError::Auth(AuthError::SignedOut));
        }
        Ok(RawResponse {
            status: response.status,
            body: response.body,
        })
    }
}

/// The current time in milliseconds since the Unix epoch.
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// The result of inviting an email address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Invited {
    /// The address belongs to this account, whose log is now verified here.
    Account(Id),
    /// No account has the address; the server holds the signed invitation
    /// and emails the address, and a device of a member who may add members
    /// adds the account once it exists.
    Pending,
}

impl Api {
    pub(super) fn new(
        server: Server,
        credentials: Arc<Credentials>,
        engine: Arc<Mutex<Engine>>,
    ) -> Self {
        Self {
            server,
            credentials,
            engine,
        }
    }

    /// Ends every session of the account and refuses the tokens issued
    /// before now, which closes the connections of every device, this one
    /// included: the only way to stop a removed device from receiving
    /// ciphertext (threat model, N18). This device must sign in again.
    pub async fn sign_out_everywhere(&self) -> Result<(), SessionError> {
        api_client::sign_out_everywhere(self)
            .await
            .map_err(map_session_error)
    }

    /// Fetches the signed-in user's configured and available sign-in methods.
    pub async fn auth_methods(&self) -> Result<AuthMethods, SessionError> {
        api_client::auth_methods(self)
            .await
            .map_err(map_session_error)
    }

    /// Sets or changes the signed-in user's password (using `current_password`
    /// or an emailed `reset_code`).
    pub async fn set_password(
        &self,
        current_password: Option<&str>,
        reset_code: Option<&str>,
        password: &str,
        password_confirmation: &str,
    ) -> Result<(), String> {
        api_client::set_password(
            self,
            current_password,
            reset_code,
            password,
            password_confirmation,
        )
        .await
        .map_err(map_ui_error)
    }

    pub async fn request_password_reset_code(&self) -> Result<(), String> {
        api_client::request_password_reset_code(self)
            .await
            .map_err(map_ui_error)
    }

    pub async fn remove_password(&self) -> Result<(), String> {
        api_client::remove_password(self)
            .await
            .map_err(map_ui_error)
    }

    pub async fn rename_passkey(&self, id: &str, label: &str) -> Result<(), String> {
        api_client::rename_passkey(self, id, label)
            .await
            .map_err(map_ui_error)
    }

    pub async fn delete_passkey(&self, id: &str) -> Result<(), String> {
        api_client::delete_passkey(self, id)
            .await
            .map_err(map_ui_error)
    }

    pub async fn unlink_provider(&self, provider: &str) -> Result<(), String> {
        api_client::unlink_provider(self, provider)
            .await
            .map_err(map_ui_error)
    }

    pub async fn request_email_change(&self, email: &str) -> Result<(), String> {
        api_client::request_email_change(self, email)
            .await
            .map_err(map_ui_error)
    }

    pub async fn confirm_email_change(
        &self,
        email: &str,
        code: &str,
        current_password: Option<&str>,
    ) -> Result<(), String> {
        api_client::confirm_email_change(self, email, code, current_password)
            .await
            .map_err(map_ui_error)
    }

    /// Previews personal and blocking shared workspaces before deleting the account.
    pub async fn deletion_preview(&self) -> Result<refmd_model::AccountDeletionPreview, String> {
        api_client::deletion_preview(self)
            .await
            .map_err(map_ui_error)
    }

    /// Emails a one-time confirmation code for account deletion.
    pub async fn send_delete_account_code(&self) -> Result<(), String> {
        api_client::send_delete_account_code(self)
            .await
            .map_err(map_ui_error)
    }

    /// Permanently deletes the signed-in user's account after re-authentication.
    pub async fn delete_account(
        &self,
        password: Option<&str>,
        code: Option<&str>,
    ) -> Result<(), String> {
        api_client::delete_account(self, password, code)
            .await
            .map_err(map_ui_error)
    }

    pub async fn account_usage(&self) -> Result<refmd_model::AccountUsage, String> {
        api_client::account_usage(self).await.map_err(map_ui_error)
    }

    pub async fn sessions(&self) -> Result<Vec<refmd_model::SessionItem>, String> {
        api_client::sessions(self).await.map_err(map_ui_error)
    }

    pub async fn revoke_session(&self, kind: &str, id: &str) -> Result<(), String> {
        api_client::revoke_session(self, kind, id)
            .await
            .map_err(map_ui_error)
    }

    pub async fn received_invitations(
        &self,
    ) -> Result<Vec<refmd_model::ReceivedInvitationItem>, String> {
        api_client::received_invitations(self)
            .await
            .map_err(map_ui_error)
    }

    pub async fn decline_invitation(&self, id: &str) -> Result<(), String> {
        api_client::decline_invitation(self, id)
            .await
            .map_err(map_ui_error)
    }

    pub async fn resend_invitation(&self, workspace: Id, email: &str) -> Result<(), String> {
        api_client::resend_invitation(self, workspace, email)
            .await
            .map_err(map_ui_error)
    }

    pub async fn workspace_publications(
        &self,
        workspace: Id,
    ) -> Result<Vec<refmd_model::WorkspacePublicationItem>, String> {
        api_client::workspace_publications(self, workspace)
            .await
            .map_err(map_ui_error)
    }

    /// The draft of a document's publication, for the client to finish.
    pub fn publication_draft(
        &self,
        workspace: Id,
        resource: Id,
    ) -> Result<crate::publication::PublicationDraft, SessionError> {
        Ok(self
            .engine
            .lock()
            .map_err(|_| Error::Internal("engine lock"))?
            .publication_draft(workspace, resource)?)
    }

    /// Publishes a document as it is, without listing it for search engines,
    /// and returns its address.
    pub async fn publish(&self, workspace: Id, resource: Id) -> Result<String, SessionError> {
        let draft = self.publication_draft(workspace, resource)?;
        self.publish_text(workspace, resource, &draft, &PublishOptions::default())
            .await
    }

    /// Publishes the finished text of a document as a web page, signing its
    /// hash, and returns its address.
    pub async fn publish_text(
        &self,
        workspace: Id,
        resource: Id,
        publication: &crate::publication::PublicationDraft,
        options: &PublishOptions,
    ) -> Result<String, SessionError> {
        let request = self
            .engine
            .lock()
            .map_err(|_| Error::Internal("engine lock"))?
            .sign_publication(workspace, resource, &publication.markdown, now())?;
        let url = api_client::publish_signed(
            self,
            &request,
            &publication.title,
            &publication.markdown,
            options.listed,
            options.language.as_deref(),
            options.theme.as_ref(),
        )
        .await
        .map_err(map_session_error)?;
        self.record_audit(
            workspace,
            refmd_protocol::content::AuditOperation::Publish,
            resource,
        )?;
        Ok(url)
    }

    /// The publication of a document, if it is published: its address and
    /// whether search engines may list it.
    pub async fn publication(
        &self,
        workspace: Id,
        resource: Id,
    ) -> Result<Option<PublicationState>, SessionError> {
        api_client::publication_status(self, workspace, resource)
            .await
            .map(|state| state.map(|(url, listed)| PublicationState { url, listed }))
            .map_err(map_session_error)
    }

    /// Withdraws a document's publication.
    pub async fn withdraw(&self, workspace: Id, resource: Id) -> Result<(), SessionError> {
        let request = self
            .engine
            .lock()
            .map_err(|_| Error::Internal("engine lock"))?
            .withdraw_request(workspace, resource, now())?;
        api_client::withdraw_signed(self, &request)
            .await
            .map_err(map_session_error)?;
        self.record_audit(
            workspace,
            refmd_protocol::content::AuditOperation::Withdraw,
            resource,
        )?;
        Ok(())
    }

    /// Records an audit entry about an operation the server performed.
    fn record_audit(
        &self,
        workspace: Id,
        operation: refmd_protocol::content::AuditOperation,
        resource: Id,
    ) -> Result<(), SessionError> {
        self.engine
            .lock()
            .map_err(|_| Error::Internal("engine lock"))?
            .record_audit(workspace, operation, resource, now())?;
        Ok(())
    }

    /// Uploads one encrypted attachment chunk (sync, section 12).
    pub async fn upload_chunk(
        &self,
        workspace: Id,
        attachment: Id,
        index: u32,
        bytes: &[u8],
    ) -> Result<(), SessionError> {
        let path = api_client::chunk_path(workspace, attachment, index);
        let response = self
            .credentials
            .authorized_request("PUT", &path, Some(("application/octet-stream", bytes)))
            .await?;
        match response.status {
            200..=299 => Ok(()),
            401 => Err(SessionError::Auth(AuthError::SignedOut)),
            status => Err(SessionError::Auth(AuthError::Server(status))),
        }
    }

    /// Downloads one encrypted attachment chunk, following a redirect to
    /// object storage without the credential.
    pub async fn download_chunk(
        &self,
        workspace: Id,
        attachment: Id,
        index: u32,
    ) -> Result<Vec<u8>, SessionError> {
        let path = api_client::chunk_path(workspace, attachment, index);
        let url = self
            .server
            .url()
            .join(&path)
            .map_err(|error| SessionError::Connection(error.to_string()))?;
        let mut response = self
            .credentials
            .authorized_request("GET", &path, None)
            .await?;
        if matches!(response.status, 301 | 302 | 303 | 307 | 308)
            && let Some(location) = response.location.clone()
        {
            let target = url
                .join(&location)
                .map_err(|error| SessionError::Connection(error.to_string()))?;
            if target.scheme() != "https" && url.scheme() == "https" {
                return Err(SessionError::Connection("insecure redirect".into()));
            }
            response = http::request("GET", &target, &[], None)
                .await
                .map_err(AuthError::from)?;
        }
        match response.status {
            200 => Ok(response.body),
            401 => Err(SessionError::Auth(AuthError::SignedOut)),
            status => Err(SessionError::Auth(AuthError::Server(status))),
        }
    }

    /// Downloads the chunks of an attachment that the engine lacks.
    pub async fn fetch_attachment(
        &self,
        workspace: Id,
        attachment: Id,
    ) -> Result<(), SessionError> {
        let missing = self
            .engine
            .lock()
            .map_err(|_| Error::Internal("engine lock"))?
            .missing_chunks(workspace, attachment)?;
        for index in missing {
            let bytes = self.download_chunk(workspace, attachment, index).await?;
            let accessed = now();
            self.engine
                .lock()
                .map_err(|_| Error::Internal("engine lock"))?
                .store_downloaded_chunk(workspace, attachment, index, &bytes, accessed)?;
        }
        let engine = self
            .engine
            .lock()
            .map_err(|_| Error::Internal("engine lock"))?;
        engine.touch_attachment(workspace, attachment, now())?;
        // The cache keeps to its limit, never dropping what was just fetched.
        let limit = engine
            .device_setting(crate::attachments::CACHE_LIMIT_SETTING)?
            .and_then(|value| String::from_utf8(value).ok()?.trim().parse::<u64>().ok())
            .unwrap_or(crate::attachments::DEFAULT_CACHE_LIMIT);
        engine.evict_attachments(limit, &[(workspace, attachment)])?;
        Ok(())
    }

    /// Looks up the account of an email address for adding it to
    /// `workspace`, verifies its log, and adds it to the engine. Returns
    /// `None` if no account has the address.
    pub async fn lookup_account(
        &self,
        email: &str,
        workspace: Id,
    ) -> Result<Option<Id>, SessionError> {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("email", email.trim())
            .append_pair("workspace", &encode_id(&workspace))
            .finish();
        let Some((account, batch)) =
            api_client::lookup_account_path(self, &format!("/api/accounts?{query}"))
                .await
                .map_err(map_session_error)?
        else {
            return Ok(None);
        };
        let mut engine = self
            .engine
            .lock()
            .map_err(|_| Error::Internal("engine lock"))?;
        for stored in &batch.objects {
            if let Ok(AnyObject::AccountRecord(record)) = stored.object.parse() {
                engine.add_account_record(account, &record)?;
            }
        }
        if engine.account_log(&account).is_none() {
            return Err(SessionError::Engine(Error::Refused("account log")));
        }
        Ok(Some(account))
    }

    /// The invitations the server holds for a workspace, checked by the
    /// engine (sync, section 11.3).
    pub async fn pending_invitations(
        &self,
        workspace: Id,
    ) -> Result<Vec<crate::PendingInvitation>, SessionError> {
        let held = api_client::held_invitations(self, workspace)
            .await
            .map_err(map_session_error)?;
        Ok(self
            .engine
            .lock()
            .map_err(|_| Error::Internal("engine lock"))?
            .pending_invitations(workspace, &held, now()))
    }

    /// Invites `email` (or a federated `@localpart:server` handle) to a
    /// workspace with `role`: looks up its account, sends a Stage-1 federated
    /// invite for handles, or signs a server-held email invitation (sync,
    /// section 11.3).
    pub async fn invite(
        &self,
        email: &str,
        workspace: Id,
        role: Id,
    ) -> Result<Invited, SessionError> {
        if let Some(crate::federation::InviteTarget::FederatedHandle(handle)) =
            crate::federation::InviteTarget::parse(email)
        {
            let handle_str = handle.to_string();
            let Some((account, home_server)) = self.lookup_handle(&handle_str, workspace).await?
            else {
                return Err(SessionError::Connection("handle not found".into()));
            };
            let raw_invite = {
                let engine = self
                    .engine
                    .lock()
                    .map_err(|_| Error::Internal("engine lock"))?;
                if engine
                    .members(workspace)?
                    .iter()
                    .any(|member| member.account == account)
                {
                    return Ok(Invited::Account(account));
                }
                if !engine
                    .workspace(&workspace)
                    .is_some_and(|view| view.is_v2())
                {
                    return Err(SessionError::Engine(Error::Refused(
                        "workspace must be upgraded before sending federated invites",
                    )));
                }
                let invitee_log = engine
                    .account_log(&account)
                    .ok_or(Error::Refused("account log"))?
                    .clone();
                let auth_ref = engine.workspace_auth_ref_v2(workspace)?;
                let preview = engine.workspace_name(workspace).unwrap_or_default();
                let created = now();
                let expires = created.saturating_add(7 * 24 * 60 * 60 * 1000);
                let invite = engine.create_federated_invite(
                    workspace,
                    account,
                    &invitee_log,
                    Some(&home_server),
                    role,
                    &preview,
                    auth_ref,
                    expires,
                    created,
                )?;
                refmd_protocol::wire::encode(&invite)
            };
            self.send_federated_invite(workspace, &home_server, &raw_invite)
                .await?;
            return Ok(Invited::Pending);
        }
        if let Some(account) = self.lookup_account(email, workspace).await? {
            return Ok(Invited::Account(account));
        }
        let invitation = self
            .engine
            .lock()
            .map_err(|_| Error::Internal("engine lock"))?
            .sign_invitation(workspace, email, role, now())?;
        api_client::submit_invitation(self, &invitation)
            .await
            .map_err(map_session_error)?;
        Ok(Invited::Pending)
    }

    /// Returns the signed-in user's federated handle status (`GET /api/account/handle`).
    pub async fn account_handle(&self) -> Result<api_client::HandleInfo, SessionError> {
        api_client::account_handle(self)
            .await
            .map_err(map_session_error)
    }

    /// Claims a local handle (`POST /api/account/handle`), signs a
    /// `HomeServerRecord` into this account's log on a full device if not
    /// already recorded, and returns `@localpart:server`.
    pub async fn claim_handle(&self, localpart: &str) -> Result<String, SessionError> {
        let full_handle = api_client::claim_handle(self, localpart)
            .await
            .map_err(map_session_error)?;
        if let Some(parsed) = refmd_protocol::federation::FederatedHandle::parse(&full_handle) {
            let mut engine = self
                .engine
                .lock()
                .map_err(|_| Error::Internal("engine lock"))?;
            if engine.is_full_device()?
                && engine.home_server()?.as_deref() != Some(parsed.server_name.as_str())
            {
                engine.set_home_server(&parsed.server_name, now())?;
            }
        }
        Ok(full_handle)
    }

    /// Resolves a federated handle (`@localpart:server_name`) via the homeserver,
    /// verifies its `AccountLog` and cryptographically attested `HomeServerRecord`,
    /// ingests the log into the local engine, and returns `(account_id, home_server)`.
    pub async fn lookup_handle(
        &self,
        handle: &str,
        workspace: Id,
    ) -> Result<Option<(Id, String)>, SessionError> {
        let parsed = refmd_protocol::federation::FederatedHandle::parse(handle)
            .ok_or(SessionError::Engine(Error::Refused("invalid handle")))?;
        let Some((account, home_server, batch)) =
            api_client::lookup_account_by_handle(self, handle, workspace)
                .await
                .map_err(map_session_error)?
        else {
            return Ok(None);
        };
        if !home_server.eq_ignore_ascii_case(&parsed.server_name) {
            return Err(SessionError::Engine(Error::Refused("home server mismatch")));
        }
        let mut engine = self
            .engine
            .lock()
            .map_err(|_| Error::Internal("engine lock"))?;
        for stored in &batch.objects {
            if let Ok(AnyObject::AccountRecord(record)) = stored.object.parse() {
                engine.add_account_record(account, &record)?;
            }
        }
        let Some(log) = engine.account_log(&account) else {
            return Err(SessionError::Engine(Error::Refused("account log")));
        };
        if log.account() != account
            || !log
                .home_server()
                .is_some_and(|hs| hs.eq_ignore_ascii_case(&parsed.server_name))
        {
            return Err(SessionError::Engine(Error::Refused(
                "unverified home server in account log",
            )));
        }
        Ok(Some((account, parsed.server_name)))
    }

    /// Lists pending Stage-1 federated invitations (`GET /api/federated-invites`),
    /// decrypting any HPKE workspace-name previews locally.
    pub async fn list_federated_invites(
        &self,
    ) -> Result<Vec<api_client::FederatedInviteItem>, SessionError> {
        let mut invites = api_client::list_federated_invites(self)
            .await
            .map_err(map_session_error)?;
        if let Ok(engine) = self.engine.lock() {
            for item in &mut invites {
                if let Ok(raw) = base64ct::Base64::decode_vec(&item.invite)
                    && let Ok(parsed) = refmd_protocol::wire::decode::<
                        refmd_protocol::federation::FederatedInvite,
                    >(&raw)
                {
                    item.preview_name = engine.open_federated_invite_preview(&parsed);
                }
            }
        }
        Ok(invites)
    }

    /// Sends a Stage-1 signed `FederatedInvite` via `POST /api/federated-invites`.
    pub async fn send_federated_invite(
        &self,
        workspace: Id,
        invitee_server: &str,
        raw_invite: &[u8],
    ) -> Result<(), SessionError> {
        api_client::send_federated_invite(self, workspace, invitee_server, raw_invite)
            .await
            .map_err(map_session_error)
    }

    /// Accepts a Stage-1 federated invite with a signed `AcceptInvite` entry.
    pub async fn accept_federated_invite(
        &self,
        invite_id: &str,
        accept_entry_bytes: &[u8],
    ) -> Result<Id, SessionError> {
        api_client::accept_federated_invite(self, invite_id, accept_entry_bytes)
            .await
            .map_err(map_session_error)
    }

    /// Decodes a base64 `FederatedInvite`, signs the Stage-2 `AcceptInvite`
    /// entry locally, and submits it to `POST /api/federated-invites/:id/accept`.
    pub async fn accept_federated_invite_b64(
        &self,
        invite_id: &str,
        raw_invite_b64: &str,
    ) -> Result<Id, SessionError> {
        let raw = base64ct::Base64::decode_vec(raw_invite_b64)
            .map_err(|_| SessionError::Connection("invalid invite encoding".into()))?;
        let parsed: refmd_protocol::federation::FederatedInvite =
            refmd_protocol::wire::decode(&raw)
                .map_err(|_| SessionError::Connection("invalid invite payload".into()))?;
        let entry_bytes = {
            let engine = self
                .engine
                .lock()
                .map_err(|_| Error::Internal("engine lock"))?;
            let parents = parsed.tbs.signer.authorization.heads.clone();
            let entry =
                engine.accept_federated_invite_entry(&parsed, parents.clone(), parents, now())?;
            refmd_protocol::wire::encode(&entry)
        };
        self.accept_federated_invite(invite_id, &entry_bytes).await
    }

    /// Declines a pending federated invite locally.
    pub async fn decline_federated_invite(&self, invite_id: &str) -> Result<(), SessionError> {
        api_client::decline_federated_invite(self, invite_id)
            .await
            .map_err(map_session_error)
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use base64ct::{Base64, Encoding};
    use refmd_protocol::sync::ObjectBatch;

    use super::*;
    use crate::session::auth::{DESKTOP_CLIENT, Tokens};
    use crate::store::{DatabaseKey, Store};

    fn engine() -> Engine {
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap()
    }

    /// Answers the token, account lookup, and invitation endpoints.
    async fn api_server(listener: TcpListener, account: Id, log: String) {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 8192];
            let request = loop {
                let read = socket.read(&mut chunk).await.unwrap_or(0);
                buffer.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&buffer).to_string();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                    if body.len() >= length || read == 0 {
                        break text;
                    }
                } else if read == 0 {
                    break text;
                }
            };
            let (status, body) = if request.starts_with("POST /oauth/token") {
                (
                    "200 OK",
                    r#"{"access_token":"access-1","expires_in":900,"refresh_token":"refresh-2"}"#
                        .to_owned(),
                )
            } else if request.starts_with("GET /api/accounts?email=known%40example.com") {
                assert!(request.contains("Authorization: DPoP access-1"));
                assert!(request.contains("DPoP: "));
                (
                    "200 OK",
                    serde_json::json!({"account": encode_id(&account), "log": log}).to_string(),
                )
            } else if request.starts_with("GET /api/accounts") {
                ("404 Not Found", "{}".to_owned())
            } else if request.starts_with("PUT /api/workspaces/") {
                assert!(request.contains("Authorization: DPoP access-1"));
                assert!(request.contains("DPoP: "));
                assert!(request.ends_with("chunk-bytes"));
                ("204 No Content", String::new())
            } else if request.starts_with("GET /api/workspaces/") {
                let response =
                    "HTTP/1.1 302 Found\r\nLocation: /storage/chunk\r\nContent-Length: 0\r\n\r\n";
                socket.write_all(response.as_bytes()).await.unwrap();
                continue;
            } else if request.starts_with("GET /storage/chunk") {
                assert!(
                    !request.contains("Authorization") && !request.contains("DPoP:"),
                    "no credential to storage"
                );
                ("200 OK", "stored-bytes".to_owned())
            } else if request.starts_with("POST /api/sign-out-everywhere") {
                assert!(request.contains("Authorization: DPoP access-1"));
                assert!(request.contains("DPoP: "));
                ("204 No Content", String::new())
            } else if request.starts_with("POST /api/publications/withdraw") {
                assert!(request.contains(r#""request":""#));
                ("204 No Content", String::new())
            } else if request.starts_with("POST /api/publications") {
                assert!(request.contains(r##""markdown":"# Plan""##));
                (
                    "201 Created",
                    r#"{"slug":"plan","url":"https://refmd.example/p/plan"}"#.to_owned(),
                )
            } else if request.starts_with("GET /api/server") {
                (
                    "200 OK",
                    r#"{"protocol":1,"retention":{"trash_days":{"min":2,"max":60,"default":10},"history_days":{"min":3,"max":400,"default":90}}}"#
                        .to_owned(),
                )
            } else if request.starts_with("POST /api/invitations") {
                // The signed invitation names the address.
                let body = request.split("\r\n\r\n").nth(1).unwrap_or("");
                let value: serde_json::Value = serde_json::from_str(body).unwrap();
                let bytes =
                    base64ct::Base64UrlUnpadded::decode_vec(value["invitation"].as_str().unwrap())
                        .unwrap();
                let invitation: refmd_protocol::sync::Invitation =
                    refmd_protocol::wire::decode(&bytes).unwrap();
                assert_eq!(invitation.tbs.email, b"new@example.com");
                // The server finds the workspace's state by the field.
                assert_eq!(
                    value["workspace"].as_str(),
                    Some(encode_id(&invitation.tbs.workspace).as_str())
                );
                ("202 Accepted", "{}".to_owned())
            } else {
                ("400 Bad Request", "{}".to_owned())
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn looks_up_accounts_and_invites_addresses_without_one() {
        let mut bob = engine();
        let created = bob.create_account(1).unwrap();
        let batch = ObjectBatch {
            objects: created
                .submission
                .objects
                .iter()
                .enumerate()
                .map(|(index, object)| refmd_protocol::sync::StoredObject {
                    position: index as u64 + 1,
                    stored: 0,
                    object: object.clone(),
                })
                .collect(),
            caught_up: true,
        };
        let log = Base64::encode_string(&refmd_protocol::wire::encode(&batch));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(api_server(listener, created.account, log));

        let server = Server::parse(&format!("http://127.0.0.1:{port}")).unwrap();
        let credentials = Arc::new(Credentials::new(
            server.clone(),
            DESKTOP_CLIENT,
            Tokens::from_refresh_token("refresh-1"),
            |_| {},
        ));
        let alice = Arc::new(Mutex::new(engine()));
        alice.lock().unwrap().create_account(1).unwrap();
        let api = Api::new(server, credentials, alice.clone());
        let workspace = Id([9; 16]);
        assert_eq!(
            api.invite("known@example.com", workspace, Id([1; 16]))
                .await
                .unwrap(),
            Invited::Account(created.account)
        );
        assert!(
            alice
                .lock()
                .unwrap()
                .account_log(&created.account)
                .is_some()
        );
        api.upload_chunk(workspace, Id([1; 16]), 0, b"chunk-bytes")
            .await
            .unwrap();
        assert_eq!(
            api.download_chunk(workspace, Id([1; 16]), 0).await.unwrap(),
            b"stored-bytes"
        );
        // Publishing signs a request that binds the published text.
        let (workspace, plan) = {
            let mut engine = alice.lock().unwrap();
            let mut server = crate::testing::LocalServer::default();
            server.sync(&mut engine).unwrap();
            let workspace = engine.create_workspace("Notes", 2).unwrap();
            server.sync(&mut engine).unwrap();
            let plan = engine
                .create_document(workspace, "Plan", crate::document::KIND_MARKDOWN, None, 3)
                .unwrap();
            engine
                .set_document_text(workspace, plan, "# Plan", 3)
                .unwrap();
            server.sync(&mut engine).unwrap();
            (workspace, plan)
        };
        assert_eq!(
            api.publish(workspace, plan).await.unwrap(),
            "https://refmd.example/p/plan"
        );
        // An address without an account is invited with a signed invitation.
        let viewer = alice
            .lock()
            .unwrap()
            .roles(workspace)
            .unwrap()
            .into_iter()
            .find(|(_, name, _)| name == "Viewer")
            .unwrap()
            .0;
        assert_eq!(
            api.invite(" New@Example.com", workspace, viewer)
                .await
                .unwrap(),
            Invited::Pending
        );
        api.withdraw(workspace, plan).await.unwrap();
        api.sign_out_everywhere().await.unwrap();
        let retention = server_retention(&api.server).await.unwrap();
        assert_eq!(retention.trash_days.default, 10);
        assert_eq!(retention.history_days.max, 400);
    }
}
