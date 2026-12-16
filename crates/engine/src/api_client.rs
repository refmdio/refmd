//! Platform-agnostic RefMD HTTP API client shared by both the native session
//! (`session::api`) and the browser Web Worker (`web::http` / `web::handlers`).
//!
//! Each platform supplies a small [`ApiTransport`] implementation carrying its
//! authentication mechanism (OAuth Bearer tokens on native, session cookies on
//! web); every endpoint path, request body, response decoder, and status check
//! lives here once.

use base64ct::{Base64, Base64Unpadded, Base64UrlUnpadded, Encoding as _};
use refmd_model::{
    AccountDeletionPreview, AccountUsage, AuthMethods, ReceivedInvitationItem, SessionItem,
    WorkspacePublicationItem,
};
use refmd_protocol::sync::{Invitation, ObjectBatch, ServerRequest};
use refmd_protocol::wire::{Id, decode, encode};

use crate::{decode_id, encode_id};

/// A raw HTTP response returned by an [`ApiTransport`].
pub struct RawResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

impl RawResponse {
    pub fn json(&self) -> Option<serde_json::Value> {
        serde_json::from_slice(&self.body).ok()
    }
}

/// Failure of a shared API request before platform-specific formatting.
#[derive(Debug)]
pub enum ApiError<E> {
    Transport(E),
    Server(u16),
    /// Structured `{"error": "<code>"}` returned by the server.
    Code(String),
    /// Publication refusal with a formatted reason.
    Publication(String),
}

impl<E: core::fmt::Display> ApiError<E> {
    /// Formats an action error for UI display (`Code` passes through verbatim;
    /// transport/status errors use `status_error`).
    pub fn into_ui_error(self, status_error: impl FnOnce(u16) -> String) -> String {
        match self {
            Self::Transport(err) => err.to_string(),
            Self::Server(status) => status_error(status),
            Self::Code(code) | Self::Publication(code) => code,
        }
    }
}

/// Platform HTTP transport (native TLS+Bearer or browser `fetch`+cookie).
#[allow(async_fn_in_trait)]
pub trait ApiTransport {
    type Error;

    async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<(&str, &[u8])>,
    ) -> Result<RawResponse, Self::Error>;
}

/// Relative path of an encrypted workspace attachment chunk.
pub fn chunk_path(workspace: Id, attachment: Id, index: u32) -> String {
    format!(
        "/api/workspaces/{}/attachments/{}/chunks/{index}",
        encode_id(&workspace),
        encode_id(&attachment)
    )
}

/// Relative path of an encrypted guest attachment chunk.
pub fn guest_chunk_path(workspace: Id, attachment: Id, index: u32) -> String {
    format!(
        "/api/guests/workspaces/{}/attachments/{}/chunks/{index}",
        encode_id(&workspace),
        encode_id(&attachment)
    )
}

/// Serialized JSON body for `POST /api/invitations`.
pub fn invitation_body(invitation: &Invitation) -> serde_json::Value {
    serde_json::json!({
        "workspace": encode_id(&invitation.tbs.workspace),
        "invitation": Base64UrlUnpadded::encode_string(&encode(invitation)),
    })
}

/// Extracts the server's reason string from a failed publication response.
pub fn publication_error_reason(response: &RawResponse) -> String {
    response
        .json()
        .and_then(|json| json["error"].as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("status {}", response.status))
}

async fn send_json<T: ApiTransport>(
    transport: &T,
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
) -> Result<RawResponse, ApiError<T::Error>> {
    let encoded = body.map(|v| v.to_string());
    let payload = encoded
        .as_deref()
        .map(|s| ("application/json", s.as_bytes()));
    transport
        .request(method, path, payload)
        .await
        .map_err(ApiError::Transport)
}

/// Executes a JSON action endpoint expecting a 2xx status, extracting a
/// structured `{"error": "<code>"}` on failure.
pub async fn json_action<T: ApiTransport>(
    transport: &T,
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
) -> Result<(), ApiError<T::Error>> {
    let response = send_json(transport, method, path, body).await?;
    if (200..300).contains(&response.status) {
        return Ok(());
    }
    if let Some(code) = response
        .json()
        .and_then(|json| json["error"].as_str().map(str::to_owned))
    {
        return Err(ApiError::Code(code));
    }
    Err(ApiError::Server(response.status))
}

async fn get_json<T: ApiTransport, R: serde::de::DeserializeOwned>(
    transport: &T,
    path: &str,
    field: Option<&str>,
) -> Result<R, ApiError<T::Error>> {
    let response = send_json(transport, "GET", path, None).await?;
    if response.status != 200 {
        return Err(ApiError::Server(response.status));
    }
    match field {
        None => {
            serde_json::from_slice(&response.body).map_err(|_| ApiError::Server(response.status))
        }
        Some(key) => {
            let json: serde_json::Value = serde_json::from_slice(&response.body)
                .map_err(|_| ApiError::Server(response.status))?;
            serde_json::from_value(json[key].clone()).map_err(|_| ApiError::Server(response.status))
        }
    }
}

pub async fn sign_out_everywhere<T: ApiTransport>(transport: &T) -> Result<(), ApiError<T::Error>> {
    let response = send_json(transport, "POST", "/api/sign-out-everywhere", None).await?;
    if (200..300).contains(&response.status) {
        Ok(())
    } else {
        Err(ApiError::Server(response.status))
    }
}

pub async fn auth_methods<T: ApiTransport>(
    transport: &T,
) -> Result<AuthMethods, ApiError<T::Error>> {
    let response = send_json(transport, "GET", "/api/account/auth", None).await?;
    let json = response
        .json()
        .filter(|_| response.status == 200)
        .ok_or(ApiError::Server(response.status))?;
    Ok(crate::channel_wire::parse_auth_methods(&json))
}

pub async fn set_password<T: ApiTransport>(
    transport: &T,
    current_password: Option<&str>,
    reset_code: Option<&str>,
    password: &str,
    password_confirmation: &str,
) -> Result<(), ApiError<T::Error>> {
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
    json_action(transport, "POST", "/api/account/password", Some(&body)).await
}

pub async fn request_password_reset_code<T: ApiTransport>(
    transport: &T,
) -> Result<(), ApiError<T::Error>> {
    json_action(transport, "POST", "/api/account/password/reset/code", None).await
}

pub async fn remove_password<T: ApiTransport>(transport: &T) -> Result<(), ApiError<T::Error>> {
    json_action(transport, "DELETE", "/api/account/password", None).await
}

pub async fn rename_passkey<T: ApiTransport>(
    transport: &T,
    id: &str,
    label: &str,
) -> Result<(), ApiError<T::Error>> {
    let body = serde_json::json!({ "label": label });
    json_action(
        transport,
        "PATCH",
        &format!("/api/account/passkeys/{id}"),
        Some(&body),
    )
    .await
}

pub async fn delete_passkey<T: ApiTransport>(
    transport: &T,
    id: &str,
) -> Result<(), ApiError<T::Error>> {
    json_action(
        transport,
        "DELETE",
        &format!("/api/account/passkeys/{id}"),
        None,
    )
    .await
}

pub async fn unlink_provider<T: ApiTransport>(
    transport: &T,
    provider: &str,
) -> Result<(), ApiError<T::Error>> {
    json_action(
        transport,
        "DELETE",
        &format!("/api/account/identities/{provider}"),
        None,
    )
    .await
}

pub async fn request_email_change<T: ApiTransport>(
    transport: &T,
    email: &str,
) -> Result<(), ApiError<T::Error>> {
    let body = serde_json::json!({ "email": email });
    json_action(transport, "POST", "/api/account/email/request", Some(&body)).await
}

pub async fn confirm_email_change<T: ApiTransport>(
    transport: &T,
    email: &str,
    code: &str,
    current_password: Option<&str>,
) -> Result<(), ApiError<T::Error>> {
    let mut body = serde_json::json!({ "email": email, "code": code });
    if let Some(pw) = current_password {
        body["current_password"] = serde_json::Value::String(pw.to_owned());
    }
    json_action(transport, "POST", "/api/account/email/confirm", Some(&body)).await
}

pub async fn deletion_preview<T: ApiTransport>(
    transport: &T,
) -> Result<AccountDeletionPreview, ApiError<T::Error>> {
    get_json(transport, "/api/account/deletion-preview", None).await
}

pub async fn send_delete_account_code<T: ApiTransport>(
    transport: &T,
) -> Result<(), ApiError<T::Error>> {
    json_action(transport, "POST", "/api/account/delete/code", None).await
}

pub async fn delete_account<T: ApiTransport>(
    transport: &T,
    password: Option<&str>,
    code: Option<&str>,
) -> Result<(), ApiError<T::Error>> {
    let mut body = serde_json::json!({});
    if let Some(password) = password {
        body["password"] = serde_json::Value::String(password.to_owned());
    }
    if let Some(code) = code {
        body["code"] = serde_json::Value::String(code.to_owned());
    }
    json_action(transport, "POST", "/api/account/delete", Some(&body)).await
}

pub async fn account_usage<T: ApiTransport>(
    transport: &T,
) -> Result<AccountUsage, ApiError<T::Error>> {
    get_json(transport, "/api/account/usage", None).await
}

pub async fn sessions<T: ApiTransport>(
    transport: &T,
) -> Result<Vec<SessionItem>, ApiError<T::Error>> {
    get_json(transport, "/api/account/sessions", Some("sessions")).await
}

pub async fn revoke_session<T: ApiTransport>(
    transport: &T,
    kind: &str,
    id: &str,
) -> Result<(), ApiError<T::Error>> {
    json_action(
        transport,
        "DELETE",
        &format!("/api/account/sessions/{kind}/{id}"),
        None,
    )
    .await
}

pub async fn received_invitations<T: ApiTransport>(
    transport: &T,
) -> Result<Vec<ReceivedInvitationItem>, ApiError<T::Error>> {
    get_json(transport, "/api/account/invitations", Some("invitations")).await
}

pub async fn decline_invitation<T: ApiTransport>(
    transport: &T,
    id: &str,
) -> Result<(), ApiError<T::Error>> {
    json_action(
        transport,
        "POST",
        &format!("/api/account/invitations/{id}/decline"),
        None,
    )
    .await
}

pub async fn resend_invitation<T: ApiTransport>(
    transport: &T,
    workspace: Id,
    email: &str,
) -> Result<(), ApiError<T::Error>> {
    let body = serde_json::json!({
        "workspace": encode_id(&workspace),
        "email": email,
    });
    json_action(transport, "POST", "/api/invitations/resend", Some(&body)).await
}

pub async fn workspace_publications<T: ApiTransport>(
    transport: &T,
    workspace: Id,
) -> Result<Vec<WorkspacePublicationItem>, ApiError<T::Error>> {
    let ws = encode_id(&workspace);
    get_json(
        transport,
        &format!("/api/workspaces/{ws}/publications"),
        Some("publications"),
    )
    .await
}

/// Submits a signed publication request and returns the published URL.
pub async fn publish_signed<T: ApiTransport>(
    transport: &T,
    request: &ServerRequest,
    title: &str,
    markdown: &str,
    listed: bool,
    language: Option<&str>,
    theme: Option<&serde_json::Value>,
) -> Result<String, ApiError<T::Error>> {
    let body = serde_json::json!({
        "request": Base64::encode_string(&encode(request)),
        "title": title,
        "markdown": markdown,
        "listed": listed,
        "language": language,
        "theme": theme,
    });
    let response = send_json(transport, "POST", "/api/publications", Some(&body)).await?;
    if response.status != 200 && response.status != 201 {
        return Err(ApiError::Publication(publication_error_reason(&response)));
    }
    response
        .json()
        .and_then(|json| json["url"].as_str().map(str::to_owned))
        .ok_or(ApiError::Server(response.status))
}

/// Queries the server for a document's current publication `(url, listed)`.
pub async fn publication_status<T: ApiTransport>(
    transport: &T,
    workspace: Id,
    resource: Id,
) -> Result<Option<(String, bool)>, ApiError<T::Error>> {
    let body = serde_json::json!({
        "workspace": encode_id(&workspace),
        "resource": encode_id(&resource),
    });
    let response = send_json(transport, "POST", "/api/publications/status", Some(&body)).await?;
    match response.status {
        200 => {
            let json = response.json().ok_or(ApiError::Server(response.status))?;
            let Some(url) = json["url"].as_str().map(str::to_owned) else {
                return Ok(None);
            };
            let listed = json["listed"].as_bool().unwrap_or(false);
            Ok(Some((url, listed)))
        }
        404 => Ok(None),
        _ => Err(ApiError::Publication(publication_error_reason(&response))),
    }
}

/// Submits a signed withdrawal request for a document's publication.
pub async fn withdraw_signed<T: ApiTransport>(
    transport: &T,
    request: &ServerRequest,
) -> Result<(), ApiError<T::Error>> {
    let body = serde_json::json!({
        "request": Base64::encode_string(&encode(request)),
    });
    let response = send_json(transport, "POST", "/api/publications/withdraw", Some(&body)).await?;
    if (200..300).contains(&response.status) {
        Ok(())
    } else {
        Err(ApiError::Publication(publication_error_reason(&response)))
    }
}

/// Submits a signed workspace invitation for an email address without an account.
pub async fn submit_invitation<T: ApiTransport>(
    transport: &T,
    invitation: &Invitation,
) -> Result<(), ApiError<T::Error>> {
    let body = invitation_body(invitation);
    let response = send_json(transport, "POST", "/api/invitations", Some(&body)).await?;
    if (200..300).contains(&response.status) {
        Ok(())
    } else {
        Err(ApiError::Server(response.status))
    }
}

/// Fetches server-held invitations for `workspace` as `(email, signed_invitation, accepted)`.
pub async fn held_invitations<T: ApiTransport>(
    transport: &T,
    workspace: Id,
) -> Result<Vec<(String, Invitation, bool)>, ApiError<T::Error>> {
    let response = send_json(
        transport,
        "GET",
        &format!("/api/invitations?workspace={}", encode_id(&workspace)),
        None,
    )
    .await?;
    let json = response
        .json()
        .filter(|_| response.status == 200)
        .ok_or(ApiError::Server(response.status))?;
    Ok(json["invitations"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let bytes = Base64UrlUnpadded::decode_vec(item["invitation"].as_str()?).ok()?;
                    Some((
                        item["email"].as_str()?.to_owned(),
                        decode(&bytes).ok()?,
                        item["accepted"].as_bool().unwrap_or(false),
                    ))
                })
                .collect()
        })
        .unwrap_or_default())
}

/// Looks up an account and its raw account-log batch using a pre-encoded query
/// path (`/api/accounts?email=...&workspace=...`).
pub async fn lookup_account_path<T: ApiTransport>(
    transport: &T,
    path_and_query: &str,
) -> Result<Option<(Id, ObjectBatch)>, ApiError<T::Error>> {
    let response = send_json(transport, "GET", path_and_query, None).await?;
    if response.status == 404 {
        return Ok(None);
    }
    let status = response.status;
    let json = response
        .json()
        .filter(|_| status == 200)
        .ok_or(ApiError::Server(status))?;
    let account = json["account"]
        .as_str()
        .and_then(decode_id)
        .ok_or(ApiError::Server(status))?;
    let log = json["log"].as_str().unwrap_or("");
    let bytes = Base64::decode_vec(log)
        .or_else(|_| Base64Unpadded::decode_vec(log))
        .map_err(|_| ApiError::Server(status))?;
    let batch = decode(&bytes).map_err(|_| ApiError::Server(status))?;
    Ok(Some((account, batch)))
}

mod federation_endpoints {
    use super::*;

    pub use refmd_model::{FederatedHandleInfo as HandleInfo, FederatedInviteItem};

    /// Fetches the current user's handle status from `GET /api/account/handle`.
    pub async fn account_handle<T: ApiTransport>(
        transport: &T,
    ) -> Result<HandleInfo, ApiError<T::Error>> {
        get_json(transport, "/api/account/handle", None).await
    }

    /// Checks whether `localpart` is available on the signed-in server via
    /// `GET /api/account/handle/available?handle=<localpart>`.
    pub async fn check_handle_available<T: ApiTransport>(
        transport: &T,
        localpart: &str,
    ) -> Result<bool, ApiError<T::Error>> {
        let path = format!(
            "/api/account/handle/available?handle={}",
            percent_encode_query_value(localpart)
        );
        let response = send_json(transport, "GET", &path, None).await?;
        if response.status == 200 {
            return response
                .json()
                .and_then(|j| j["available"].as_bool())
                .ok_or(ApiError::Server(response.status));
        }
        if let Some(code) = response
            .json()
            .and_then(|j| j["error"].as_str().map(str::to_owned))
        {
            return Err(ApiError::Code(code));
        }
        Err(ApiError::Server(response.status))
    }

    /// Claims or updates the current user's handle via `POST /api/account/handle`.
    pub async fn claim_handle<T: ApiTransport>(
        transport: &T,
        localpart: &str,
    ) -> Result<String, ApiError<T::Error>> {
        let body = serde_json::json!({ "handle": localpart });
        let response = send_json(transport, "POST", "/api/account/handle", Some(&body)).await?;
        if response.status == 200 {
            return response
                .json()
                .and_then(|j| j["full_handle"].as_str().map(str::to_owned))
                .ok_or(ApiError::Server(response.status));
        }
        if let Some(code) = response
            .json()
            .and_then(|j| j["error"].as_str().map(str::to_owned))
        {
            return Err(ApiError::Code(code));
        }
        Err(ApiError::Server(response.status))
    }

    /// Percent-encodes a query parameter value per RFC 3986 (works on both native and `wasm32`).
    fn percent_encode_query_value(input: &str) -> String {
        let mut out = String::with_capacity(input.len() * 2);
        for byte in input.bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
                out.push(byte as char);
            } else {
                use core::fmt::Write as _;
                let _ = write!(&mut out, "%{byte:02X}");
            }
        }
        out
    }

    /// Resolves a federated handle (`@localpart:server_name`) for `workspace`.
    pub async fn lookup_account_by_handle<T: ApiTransport>(
        transport: &T,
        handle: &str,
        workspace: Id,
    ) -> Result<Option<(Id, String, ObjectBatch)>, ApiError<T::Error>> {
        let encoded_handle = percent_encode_query_value(handle);
        let path = format!(
            "/api/accounts?handle={encoded_handle}&workspace={}",
            encode_id(&workspace)
        );
        let response = send_json(transport, "GET", &path, None).await?;
        if response.status == 404 {
            return Ok(None);
        }
        let status = response.status;
        let json = response
            .json()
            .filter(|_| status == 200)
            .ok_or(ApiError::Server(status))?;
        let account = json["account"]
            .as_str()
            .and_then(decode_id)
            .ok_or(ApiError::Server(status))?;
        let home_server = json["home_server"]
            .as_str()
            .ok_or(ApiError::Server(status))?
            .to_owned();
        let log = json["log"].as_str().unwrap_or("");
        let bytes = Base64::decode_vec(log)
            .or_else(|_| Base64Unpadded::decode_vec(log))
            .map_err(|_| ApiError::Server(status))?;
        let batch = decode(&bytes).map_err(|_| ApiError::Server(status))?;
        Ok(Some((account, home_server, batch)))
    }

    /// Lists pending Stage-1 federated invitations for the signed-in user.
    pub async fn list_federated_invites<T: ApiTransport>(
        transport: &T,
    ) -> Result<Vec<FederatedInviteItem>, ApiError<T::Error>> {
        get_json(transport, "/api/federated-invites", Some("invites")).await
    }

    /// Sends a Stage-1 signed `FederatedInvite` via `POST /api/federated-invites`.
    pub async fn send_federated_invite<T: ApiTransport>(
        transport: &T,
        workspace: Id,
        invitee_server: &str,
        raw_invite: &[u8],
    ) -> Result<(), ApiError<T::Error>> {
        let body = serde_json::json!({
            "workspace": encode_id(&workspace),
            "invitee_server": invitee_server,
            "invite": Base64::encode_string(raw_invite),
        });
        json_action(transport, "POST", "/api/federated-invites", Some(&body)).await
    }

    /// Accepts a Stage-1 federated invite by submitting a signed `AcceptInvite` entry.
    pub async fn accept_federated_invite<T: ApiTransport>(
        transport: &T,
        invite_id: &str,
        accept_entry_bytes: &[u8],
    ) -> Result<Id, ApiError<T::Error>> {
        let body = serde_json::json!({
            "accept_entry": Base64::encode_string(accept_entry_bytes),
        });
        let path = format!(
            "/api/federated-invites/{}/accept",
            percent_encode_query_value(invite_id)
        );
        let response = send_json(transport, "POST", &path, Some(&body)).await?;
        if response.status == 200 {
            return response
                .json()
                .and_then(|j| j["workspace"].as_str().and_then(decode_id))
                .ok_or(ApiError::Server(response.status));
        }
        if let Some(code) = response
            .json()
            .and_then(|j| j["error"].as_str().map(str::to_owned))
        {
            return Err(ApiError::Code(code));
        }
        Err(ApiError::Server(response.status))
    }

    /// Declines a pending federated invite locally via `POST /api/federated-invites/:id/decline`.
    pub async fn decline_federated_invite<T: ApiTransport>(
        transport: &T,
        invite_id: &str,
    ) -> Result<(), ApiError<T::Error>> {
        let path = format!(
            "/api/federated-invites/{}/decline",
            percent_encode_query_value(invite_id)
        );
        json_action(transport, "POST", &path, None).await
    }
}

pub use federation_endpoints::*;
