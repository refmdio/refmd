//! Requests to the server's HTTP API on behalf of a signed-in session
//! (sync, section 11.3): looking up an account by email address, and
//! inviting an address that has no account yet.

use std::sync::{Arc, Mutex};

use base64ct::{Base64, Base64Unpadded, Encoding};
use refmd_protocol::sync::{AnyObject, ObjectBatch};
use refmd_protocol::wire::{Id, decode};

use super::SessionError;
use super::auth::{AuthError, Credentials, Server, decode_id, encode_id};
use super::http;
use crate::{Engine, Error};

/// The retention periods and attachment size limit a server accepts, from
/// `GET /api/server` (sync, section 2.2), which needs no authentication.
pub async fn server_info(server: &Server) -> Result<(crate::Retention, Option<u64>), SessionError> {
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
    Ok(server_info(server).await?.0)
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

pub use refmd_web_api::AuthMethods;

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

fn publication_error(response: &http::Response) -> SessionError {
    let reason = response
        .json()
        .and_then(|json| json["error"].as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("status {}", response.status));
    SessionError::Connection(format!("the server refused the publication ({reason})"))
}

fn chunk_path(workspace: Id, attachment: Id, index: u32) -> String {
    format!(
        "/api/workspaces/{}/attachments/{}/chunks/{index}",
        encode_id(&workspace),
        encode_id(&attachment)
    )
}

/// A handle for the server's HTTP API that can move to another thread.
#[derive(Clone)]
pub struct Api {
    server: Server,
    credentials: Arc<Credentials>,
    engine: Arc<Mutex<Engine>>,
}

/// Bytes as base64url without padding, as the API carries them.
fn encode_id_bytes(bytes: &[u8]) -> String {
    base64ct::Base64UrlUnpadded::encode_string(bytes)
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

    async fn request(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<http::Response, SessionError> {
        let token = self.credentials.access_token().await?;
        let authorization = format!("Bearer {}", token.as_str());
        let url = self
            .server
            .url()
            .join(path_and_query)
            .map_err(|error| SessionError::Connection(error.to_string()))?;
        let encoded = body.map(|body| body.to_string());
        let response = http::request(
            method,
            &url,
            &[("Authorization", &authorization)],
            encoded
                .as_deref()
                .map(|body| ("application/json", body.as_bytes())),
        )
        .await
        .map_err(AuthError::from)?;
        if response.status == 401 {
            return Err(SessionError::Auth(AuthError::SignedOut));
        }
        Ok(response)
    }

    /// Ends every session of the account and refuses the tokens issued
    /// before now, which closes the connections of every device, this one
    /// included: the only way to stop a removed device from receiving
    /// ciphertext (threat model, N18). This device must sign in again.
    pub async fn sign_out_everywhere(&self) -> Result<(), SessionError> {
        let response = self
            .request("POST", "/api/sign-out-everywhere", None)
            .await?;
        if (200..300).contains(&response.status) {
            Ok(())
        } else {
            Err(SessionError::Auth(AuthError::Server(response.status)))
        }
    }

    /// Fetches the signed-in user's configured and available sign-in methods.
    pub async fn auth_methods(&self) -> Result<AuthMethods, SessionError> {
        let response = self.request("GET", "/api/account/auth", None).await?;
        if response.status != 200 {
            return Err(SessionError::Auth(AuthError::Server(response.status)));
        }
        let json: serde_json::Value = serde_json::from_slice(&response.body)
            .map_err(|_| SessionError::Auth(AuthError::Server(response.status)))?;
        Ok(crate::channel_wire::parse_auth_methods(&json))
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
        let mut body = serde_json::json!({
            "password": password,
            "password_confirmation": password_confirmation,
        });
        if let Some(current) = current_password {
            body["current_password"] = serde_json::Value::String(current.to_owned());
        }
        if let Some(code) = reset_code {
            body["reset_code"] = serde_json::Value::String(code.to_owned());
        }
        let response = self
            .request("POST", "/api/account/password", Some(&body))
            .await
            .map_err(|error| error.to_string())?;
        if (200..300).contains(&response.status) {
            return Ok(());
        }
        if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&response.body)
            && let Some(code) = json["error"].as_str()
        {
            return Err(code.to_owned());
        }
        Err(SessionError::Auth(AuthError::Server(response.status)).to_string())
    }

    pub async fn request_password_reset_code(&self) -> Result<(), String> {
        self.simple_action("POST", "/api/account/password/reset/code", None)
            .await
    }

    pub async fn remove_password(&self) -> Result<(), String> {
        self.simple_action("DELETE", "/api/account/password", None)
            .await
    }

    pub async fn rename_passkey(&self, id: &str, label: &str) -> Result<(), String> {
        let body = serde_json::json!({ "label": label });
        self.simple_action("PATCH", &format!("/api/account/passkeys/{id}"), Some(&body))
            .await
    }

    pub async fn delete_passkey(&self, id: &str) -> Result<(), String> {
        self.simple_action("DELETE", &format!("/api/account/passkeys/{id}"), None)
            .await
    }

    pub async fn unlink_provider(&self, provider: &str) -> Result<(), String> {
        self.simple_action(
            "DELETE",
            &format!("/api/account/identities/{provider}"),
            None,
        )
        .await
    }

    pub async fn request_email_change(&self, email: &str) -> Result<(), String> {
        let body = serde_json::json!({ "email": email });
        self.simple_action("POST", "/api/account/email/request", Some(&body))
            .await
    }

    pub async fn confirm_email_change(
        &self,
        email: &str,
        code: &str,
        current_password: Option<&str>,
    ) -> Result<(), String> {
        let mut body = serde_json::json!({ "email": email, "code": code });
        if let Some(pw) = current_password {
            body["current_password"] = serde_json::Value::String(pw.to_owned());
        }
        self.simple_action("POST", "/api/account/email/confirm", Some(&body))
            .await
    }

    async fn simple_action(
        &self,
        method: &str,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<(), String> {
        let response = self
            .request(method, path, body)
            .await
            .map_err(|error| error.to_string())?;
        if (200..300).contains(&response.status) {
            return Ok(());
        }
        if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&response.body)
            && let Some(code) = json["error"].as_str()
        {
            return Err(code.to_owned());
        }
        Err(SessionError::Auth(AuthError::Server(response.status)).to_string())
    }

    /// Previews personal and blocking shared workspaces before deleting the account.
    pub async fn deletion_preview(&self) -> Result<refmd_web_api::AccountDeletionPreview, String> {
        let response = self
            .request("GET", "/api/account/deletion-preview", None)
            .await
            .map_err(|error| error.to_string())?;
        if response.status != 200 {
            return Err(SessionError::Auth(AuthError::Server(response.status)).to_string());
        }
        serde_json::from_slice(&response.body)
            .map_err(|_| SessionError::Auth(AuthError::Server(response.status)).to_string())
    }

    /// Emails a one-time confirmation code for account deletion.
    pub async fn send_delete_account_code(&self) -> Result<(), String> {
        let response = self
            .request("POST", "/api/account/delete/code", None)
            .await
            .map_err(|error| error.to_string())?;
        if (200..300).contains(&response.status) {
            return Ok(());
        }
        if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&response.body)
            && let Some(code) = json["error"].as_str()
        {
            return Err(code.to_owned());
        }
        Err(SessionError::Auth(AuthError::Server(response.status)).to_string())
    }

    /// Permanently deletes the signed-in user's account after re-authentication.
    pub async fn delete_account(
        &self,
        password: Option<&str>,
        code: Option<&str>,
    ) -> Result<(), String> {
        let mut body = serde_json::json!({});
        if let Some(password) = password {
            body["password"] = serde_json::Value::String(password.to_owned());
        }
        if let Some(code) = code {
            body["code"] = serde_json::Value::String(code.to_owned());
        }
        let response = self
            .request("POST", "/api/account/delete", Some(&body))
            .await
            .map_err(|error| error.to_string())?;
        if (200..300).contains(&response.status) {
            return Ok(());
        }
        if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&response.body)
            && let Some(code) = json["error"].as_str()
        {
            return Err(code.to_owned());
        }
        Err(SessionError::Auth(AuthError::Server(response.status)).to_string())
    }

    pub async fn account_usage(&self) -> Result<refmd_web_api::AccountUsage, String> {
        let response = self
            .request("GET", "/api/account/usage", None)
            .await
            .map_err(|error| error.to_string())?;
        if response.status != 200 {
            return Err(SessionError::Auth(AuthError::Server(response.status)).to_string());
        }
        serde_json::from_slice(&response.body)
            .map_err(|_| SessionError::Auth(AuthError::Server(response.status)).to_string())
    }

    pub async fn sessions(&self) -> Result<Vec<refmd_web_api::SessionItem>, String> {
        let response = self
            .request("GET", "/api/account/sessions", None)
            .await
            .map_err(|error| error.to_string())?;
        if response.status != 200 {
            return Err(SessionError::Auth(AuthError::Server(response.status)).to_string());
        }
        let json: serde_json::Value = serde_json::from_slice(&response.body)
            .map_err(|_| SessionError::Auth(AuthError::Server(response.status)).to_string())?;
        serde_json::from_value(json["sessions"].clone())
            .map_err(|_| SessionError::Auth(AuthError::Server(response.status)).to_string())
    }

    pub async fn revoke_session(&self, kind: &str, id: &str) -> Result<(), String> {
        self.simple_action(
            "DELETE",
            &format!("/api/account/sessions/{kind}/{id}"),
            None,
        )
        .await
    }

    pub async fn received_invitations(
        &self,
    ) -> Result<Vec<refmd_web_api::ReceivedInvitationItem>, String> {
        let response = self
            .request("GET", "/api/account/invitations", None)
            .await
            .map_err(|error| error.to_string())?;
        if response.status != 200 {
            return Err(SessionError::Auth(AuthError::Server(response.status)).to_string());
        }
        let json: serde_json::Value = serde_json::from_slice(&response.body)
            .map_err(|_| SessionError::Auth(AuthError::Server(response.status)).to_string())?;
        serde_json::from_value(json["invitations"].clone())
            .map_err(|_| SessionError::Auth(AuthError::Server(response.status)).to_string())
    }

    pub async fn decline_invitation(&self, id: &str) -> Result<(), String> {
        self.simple_action(
            "POST",
            &format!("/api/account/invitations/{id}/decline"),
            None,
        )
        .await
    }

    pub async fn resend_invitation(&self, workspace: Id, email: &str) -> Result<(), String> {
        let body = serde_json::json!({
            "workspace": refmd_web_api::encode_id(&workspace.0),
            "email": email,
        });
        self.simple_action("POST", "/api/invitations/resend", Some(&body))
            .await
    }

    pub async fn workspace_publications(
        &self,
        workspace: Id,
    ) -> Result<Vec<refmd_web_api::WorkspacePublicationItem>, String> {
        let ws = refmd_web_api::encode_id(&workspace.0);
        let response = self
            .request("GET", &format!("/api/workspaces/{ws}/publications"), None)
            .await
            .map_err(|error| error.to_string())?;
        if response.status != 200 {
            return Err(SessionError::Auth(AuthError::Server(response.status)).to_string());
        }
        let json: serde_json::Value = serde_json::from_slice(&response.body)
            .map_err(|_| SessionError::Auth(AuthError::Server(response.status)).to_string())?;
        serde_json::from_value(json["publications"].clone())
            .map_err(|_| SessionError::Auth(AuthError::Server(response.status)).to_string())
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
        let body = serde_json::json!({
            "request": Base64::encode_string(&refmd_protocol::wire::encode(&request)),
            "title": publication.title,
            "markdown": publication.markdown,
            "listed": options.listed,
            "language": options.language,
            "theme": options.theme,
        });
        let response = self
            .request("POST", "/api/publications", Some(&body))
            .await?;
        if response.status != 200 && response.status != 201 {
            return Err(publication_error(&response));
        }
        self.record_audit(
            workspace,
            refmd_protocol::content::AuditOperation::Publish,
            resource,
        )?;
        response
            .json()
            .and_then(|json| json["url"].as_str().map(str::to_owned))
            .ok_or(SessionError::Auth(AuthError::Server(response.status)))
    }

    /// The publication of a document, if it is published: its address and
    /// whether search engines may list it.
    pub async fn publication(
        &self,
        workspace: Id,
        resource: Id,
    ) -> Result<Option<PublicationState>, SessionError> {
        let body = serde_json::json!({
            "workspace": encode_id(&workspace),
            "resource": encode_id(&resource),
        });
        let response = self
            .request("POST", "/api/publications/status", Some(&body))
            .await?;
        match response.status {
            200 => Ok(response
                .json()
                .and_then(|json| PublicationState::from_json(&json))),
            404 => Ok(None),
            _ => Err(publication_error(&response)),
        }
    }

    /// Withdraws a document's publication.
    pub async fn withdraw(&self, workspace: Id, resource: Id) -> Result<(), SessionError> {
        let request = self
            .engine
            .lock()
            .map_err(|_| Error::Internal("engine lock"))?
            .withdraw_request(workspace, resource, now())?;
        let body = serde_json::json!({
            "request": Base64::encode_string(&refmd_protocol::wire::encode(&request)),
        });
        let response = self
            .request("POST", "/api/publications/withdraw", Some(&body))
            .await?;
        if (200..300).contains(&response.status) {
            self.record_audit(
                workspace,
                refmd_protocol::content::AuditOperation::Withdraw,
                resource,
            )?;
            Ok(())
        } else {
            Err(publication_error(&response))
        }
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
        let token = self.credentials.access_token().await?;
        let authorization = format!("Bearer {}", token.as_str());
        let url = self
            .server
            .url()
            .join(&chunk_path(workspace, attachment, index))
            .map_err(|error| SessionError::Connection(error.to_string()))?;
        let response = http::request(
            "PUT",
            &url,
            &[("Authorization", &authorization)],
            Some(("application/octet-stream", bytes)),
        )
        .await
        .map_err(AuthError::from)?;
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
        let token = self.credentials.access_token().await?;
        let authorization = format!("Bearer {}", token.as_str());
        let url = self
            .server
            .url()
            .join(&chunk_path(workspace, attachment, index))
            .map_err(|error| SessionError::Connection(error.to_string()))?;
        let mut response = http::request("GET", &url, &[("Authorization", &authorization)], None)
            .await
            .map_err(AuthError::from)?;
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
        let response = self
            .request("GET", &format!("/api/accounts?{query}"), None)
            .await?;
        if response.status == 404 {
            return Ok(None);
        }
        let json = response
            .json()
            .filter(|_| response.status == 200)
            .ok_or(SessionError::Auth(AuthError::Server(response.status)))?;
        let account = json["account"]
            .as_str()
            .and_then(decode_id)
            .ok_or(SessionError::Auth(AuthError::Server(response.status)))?;
        let log = json["log"].as_str().unwrap_or("");
        let bytes = Base64::decode_vec(log)
            .or_else(|_| Base64Unpadded::decode_vec(log))
            .map_err(|_| SessionError::Auth(AuthError::Server(response.status)))?;
        let batch: ObjectBatch = decode(&bytes).map_err(Error::from)?;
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
        let response = self
            .request(
                "GET",
                &format!("/api/invitations?workspace={}", encode_id(&workspace)),
                None,
            )
            .await?;
        let json = response
            .json()
            .filter(|_| response.status == 200)
            .ok_or(SessionError::Auth(AuthError::Server(response.status)))?;
        let held: Vec<(String, refmd_protocol::sync::Invitation, bool)> = json["invitations"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let bytes =
                            base64ct::Base64UrlUnpadded::decode_vec(item["invitation"].as_str()?)
                                .ok()?;
                        Some((
                            item["email"].as_str()?.to_owned(),
                            decode(&bytes).ok()?,
                            item["accepted"].as_bool().unwrap_or(false),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(self
            .engine
            .lock()
            .map_err(|_| Error::Internal("engine lock"))?
            .pending_invitations(workspace, &held, now()))
    }

    /// Invites `email` to a workspace with `role`: looks up its account, or
    /// signs an invitation that the server holds until the address has one
    /// (sync, section 11.3).
    pub async fn invite(
        &self,
        email: &str,
        workspace: Id,
        role: Id,
    ) -> Result<Invited, SessionError> {
        if let Some(account) = self.lookup_account(email, workspace).await? {
            return Ok(Invited::Account(account));
        }
        let invitation = self
            .engine
            .lock()
            .map_err(|_| Error::Internal("engine lock"))?
            .sign_invitation(workspace, email, role, now())?;
        let body = serde_json::json!({
            "workspace": encode_id(&workspace),
            "invitation": encode_id_bytes(&refmd_protocol::wire::encode(&invitation)),
        });
        let response = self
            .request("POST", "/api/invitations", Some(&body))
            .await?;
        if !(200..300).contains(&response.status) {
            return Err(SessionError::Auth(AuthError::Server(response.status)));
        }
        Ok(Invited::Pending)
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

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
            let mut request = vec![0; 16 * 1024];
            let read = socket.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request[..read]).to_string();
            let (status, body) = if request.starts_with("POST /oauth/token") {
                (
                    "200 OK",
                    r#"{"access_token":"access-1","expires_in":900,"refresh_token":"refresh-2"}"#
                        .to_owned(),
                )
            } else if request.starts_with("GET /api/accounts?email=known%40example.com") {
                assert!(request.contains("Authorization: Bearer access-1"));
                (
                    "200 OK",
                    serde_json::json!({"account": encode_id(&account), "log": log}).to_string(),
                )
            } else if request.starts_with("GET /api/accounts") {
                ("404 Not Found", "{}".to_owned())
            } else if request.starts_with("PUT /api/workspaces/") {
                assert!(request.contains("Authorization: Bearer access-1"));
                assert!(request.ends_with("chunk-bytes"));
                ("204 No Content", String::new())
            } else if request.starts_with("GET /api/workspaces/") {
                let response =
                    "HTTP/1.1 302 Found\r\nLocation: /storage/chunk\r\nContent-Length: 0\r\n\r\n";
                socket.write_all(response.as_bytes()).await.unwrap();
                continue;
            } else if request.starts_with("GET /storage/chunk") {
                assert!(
                    !request.contains("Authorization"),
                    "no credential to storage"
                );
                ("200 OK", "stored-bytes".to_owned())
            } else if request.starts_with("POST /api/sign-out-everywhere") {
                assert!(request.contains("Authorization: Bearer access-1"));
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
