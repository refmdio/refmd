//! Wire-level Phoenix channel types, sync retry constants, and payload helpers
//! shared by both the native (`client`, `session::sync`) and web worker
//! (`web::channel`, `web::session`) synchronization stacks.

use std::time::Duration;

use base64ct::{Base64UrlUnpadded, Encoding as _};
use phoenix_channel_runtime::{Payload, ReplyStatus};
use refmd_protocol::sync::{AnyObject, ObjectBatch};
use refmd_protocol::wire::{Id, decode, encode};
use serde_json::json;

use crate::{Changes, Engine, Error, Scope};

/// Rejection reasons after which the same submission may be accepted later
/// (`docs/sync.md`, section 6).
pub const RETRYABLE: [&str; 3] = ["pending", "quota", "rate_limited"];

/// The rejection of an authorization entry that no longer follows the last
/// entry: the change is built again once the engine has caught up.
pub const CONFLICT: &str = "conflict";

/// Delays between attempts to connect.
pub const RETRY_DELAYS: [Duration; 6] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(60),
];

/// Protocol capabilities advertised by this client on workspace join.
pub const CLIENT_CAPABILITIES: [&str; 3] = ["dag_v2", "federation_v1", "presence_v2"];

/// A failure of the connection.
#[derive(Debug)]
pub enum ClientError {
    Connection(String),
    Engine(Error),
    /// The server refused to let this account join the scope.
    Forbidden,
    /// The workspace requires a newer client version (`upgrade_required`).
    UpgradeRequired,
}

impl core::fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Connection(error) => write!(formatter, "connection: {error}"),
            Self::Engine(error) => write!(formatter, "{error}"),
            Self::Forbidden => formatter.write_str("forbidden"),
            Self::UpgradeRequired => formatter.write_str("client upgrade required"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<Error> for ClientError {
    fn from(error: Error) -> Self {
        Self::Engine(error)
    }
}

impl From<phoenix_channel_client::ClientError> for ClientError {
    fn from(error: phoenix_channel_client::ClientError) -> Self {
        Self::Connection(error.to_string())
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl From<phoenix_channel_runtime_native::NativeRuntimeError> for ClientError {
    fn from(error: phoenix_channel_runtime_native::NativeRuntimeError) -> Self {
        Self::Connection(error.to_string())
    }
}

/// The outcome of sending one queued submission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sent {
    /// Stored at these positions.
    Stored(Vec<u64>),
    /// Rejected with the server's reason; the submission stays queued.
    Rejected(String),
}

/// Something that happened in a joined scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScopeEvent {
    /// Objects were stored and evaluated.
    Ingested(Changes),
    /// The scope has caught up with the server.
    CaughtUp,
    /// The scope channel disconnected or errored and will rejoin from its cursor.
    Reconnecting,
    /// The account's workspaces, from the account channel (`docs/sync.md`, section 4.2).
    Workspaces(Vec<Id>),
    /// Account log records of a workspace's principals were added.
    AccountRecords(Changes),
    /// The server closed the channel, for example after a removal.
    Closed,
    /// The server's trash marks of the workspace, as `(resource, account)` (`docs/sync.md`, section 8.4).
    TrashState(Vec<(Id, Id)>),
    /// An invited email address belongs to an account now (`docs/sync.md`, section 11.3).
    InvitationAccepted {
        email: String,
        account: Id,
        workspace: Id,
        invitation: Option<refmd_protocol::sync::Invitation>,
    },
    /// A request to join the account expired (`docs/sync.md`, section 11.2).
    EnrollmentExpired,
    /// How many full devices of the account are connected (`docs/sync.md`, section 11.2).
    DevicesOnline(u32),
    /// How many invitations wait for this account to be added (`docs/sync.md`, section 11.3).
    InvitationsWaiting(u32),
    /// A federated Stage-1 workspace invitation arrived for this account.
    FederatedInviteReceived(Id),
}

/// Adds the account records of a batch to `engine`.
pub fn add_records(engine: &mut Engine, batch: &ObjectBatch) -> Result<Changes, Error> {
    let mut changes = Changes::default();
    for stored in &batch.objects {
        if let Ok(AnyObject::AccountRecord(record)) = stored.object.parse() {
            let account = record.tbs.account;
            let before = engine.account_log(&account).map(|log| log.sequence());
            engine.add_account_record(account, &record)?;
            if engine.account_log(&account).map(|log| log.sequence()) != before {
                changes.accounts.insert(account);
            }
        }
    }
    Ok(changes)
}

/// The workspaces of a `{"workspaces": [...]}` object.
pub fn workspace_list(value: &serde_json::Value) -> Vec<Id> {
    value["workspaces"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|item| item.as_str().and_then(decode_id))
                .collect()
        })
        .unwrap_or_default()
}

/// Decodes an unpadded base64url 16-byte identifier.
pub fn decode_id(text: &str) -> Option<Id> {
    crate::decode_id(text)
}

/// Encodes bytes as unpadded base64url.
pub fn base64url(bytes: &[u8]) -> String {
    refmd_model::encode_bytes(bytes)
}

/// The channel topic of a scope.
pub fn topic(scope: Scope) -> String {
    let (prefix, id) = match scope {
        Scope::Account(id) => ("account", id),
        Scope::Workspace(id) => ("workspace", id),
    };
    format!("{prefix}:{}", base64url(&id.0))
}

/// The presence channel topic of a document (`resource:{workspace}:{resource}`).
pub fn resource_topic(workspace: Id, resource: Id) -> String {
    format!(
        "resource:{}:{}",
        crate::encode_id(&workspace),
        crate::encode_id(&resource)
    )
}

/// Parses `POST /api/guests/link` JSON into `(ShareLevel, Option<u64>)`.
pub fn parse_link_info(json: &serde_json::Value) -> Option<(crate::ShareLevel, Option<u64>)> {
    let level = match json["level"].as_str()? {
        "view" => crate::ShareLevel::View,
        "comment" => crate::ShareLevel::Comment,
        "edit" => crate::ShareLevel::Edit,
        _ => return None,
    };
    Some((level, json["expires"].as_u64()))
}

/// Builds the JSON body for `POST /api/guests` (guest registration/renewal).
pub fn register_guest_body(
    workspace: Id,
    link: Id,
    access_token: &[u8; 32],
    certificate: &[u8],
    renewal: &[u8],
) -> serde_json::Value {
    let mut body = guest_body(workspace, link, access_token);
    body["certificate"] = base64url(certificate).into();
    body["renewal"] = base64url(renewal).into();
    body
}

/// Extracts raw binary bytes from a channel payload.
pub fn binary(payload: &Payload) -> Option<&[u8]> {
    match payload {
        Payload::Binary(bytes) => Some(bytes),
        _ => None,
    }
}

/// Extracts raw binary bytes from a channel reply payload.
pub fn reply_binary(payload: &Payload) -> Option<&[u8]> {
    match payload {
        Payload::Binary(bytes) => Some(bytes),
        Payload::Reply { response, .. } => reply_binary(response),
        Payload::Json(_) => None,
    }
}

/// Extracts JSON value from a channel or reply payload.
pub fn json_payload(payload: &Payload) -> Option<serde_json::Value> {
    match payload {
        Payload::Json(value) => Some(value.clone()),
        Payload::Reply { response, .. } => json_payload(response),
        Payload::Binary(_) => None,
    }
}

/// Parses a `trash_state` channel event payload into `(resource, by)` pairs.
pub fn parse_trash_state(payload: &Payload) -> Option<Vec<(Id, Id)>> {
    let value = json_payload(payload)?;
    let marks = value["trashed"]
        .as_array()
        .map(|marks| {
            marks
                .iter()
                .filter_map(|mark| {
                    Some((
                        decode_id(mark["resource"].as_str()?)?,
                        decode_id(mark["by"].as_str()?)?,
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    Some(marks)
}

/// Parses a `devices_online` channel event payload.
pub fn parse_devices_online(payload: &Payload) -> Option<u32> {
    let full = json_payload(payload)?.get("full")?.as_u64()?;
    Some(u32::try_from(full).unwrap_or(u32::MAX))
}

/// Parses an `invitations_waiting` channel event payload.
pub fn parse_invitations_waiting(payload: &Payload) -> Option<u32> {
    let count = json_payload(payload)?.get("count")?.as_u64()?;
    u32::try_from(count).ok()
}

/// Parses an `invitation_accepted` channel event payload.
pub fn parse_invitation_accepted(payload: &Payload) -> Option<ScopeEvent> {
    let value = json_payload(payload)?;
    let email = value["email"].as_str()?.to_owned();
    let account = value["account"].as_str().and_then(decode_id)?;
    let workspace = value["workspace"].as_str().and_then(decode_id)?;
    let invitation = value["invitation"]
        .as_str()
        .and_then(|text| decode(&Base64UrlUnpadded::decode_vec(text).ok()?).ok());
    Some(ScopeEvent::InvitationAccepted {
        email,
        account,
        workspace,
        invitation,
    })
}

/// Parses a `federated_invite_received` channel event payload.
pub fn parse_federated_invite_received(payload: &Payload) -> Option<Id> {
    json_payload(payload)?
        .get("workspace")?
        .as_str()
        .and_then(decode_id)
}

/// Secondary server-pushed event names subscribed on every scope channel join
/// alongside `"objects"`, shared identically by Native and Web clients.
pub const SCOPE_PUSH_EVENTS: [&str; 9] = [
    "workspaces",
    "account_records",
    "trash_state",
    "enrollment_expired",
    "devices_online",
    "invitation_accepted",
    "invitations_waiting",
    "federated_invite_received",
    "removed",
];

/// Builds the JSON join payload for an account or workspace scope channel.
///
/// The account channel counts full devices connected for enrollment waiting
/// (`docs/sync.md`, section 11.2), and marks replaced accounts with `"reset"`
/// until bound on the server (section 11.1).
pub fn scope_join_payload(scope: Scope, cursor: u64, full: bool, reset: bool) -> serde_json::Value {
    match scope {
        Scope::Account(_) if reset => json!({
            "after": cursor,
            "full": full,
            "reset": true,
            "capabilities": CLIENT_CAPABILITIES,
        }),
        Scope::Account(_) => json!({
            "after": cursor,
            "full": full,
            "capabilities": CLIENT_CAPABILITIES,
        }),
        Scope::Workspace(_) => json!({
            "after": cursor,
            "capabilities": CLIENT_CAPABILITIES,
        }),
    }
}

/// Classifies a rejected scope channel join response, handling `"upgrade_required"`
/// and signed workspace removal refusals (`docs/sync.md`, section 4.1).
pub fn handle_join_rejection(
    scope: Scope,
    response: &Payload,
    on_refusal: impl FnOnce(Id, &serde_json::Value) -> Option<Changes>,
) -> (Option<ScopeEvent>, ClientError) {
    if let Scope::Workspace(workspace) = scope
        && let Some(refusal) = json_payload(response)
    {
        if refusal["reason"].as_str() == Some("upgrade_required") {
            return (None, ClientError::UpgradeRequired);
        }
        if let Some(changes) = on_refusal(workspace, &refusal)
            && !changes.is_empty()
        {
            return (Some(ScopeEvent::Ingested(changes)), ClientError::Forbidden);
        }
    }
    (None, ClientError::Forbidden)
}

/// Decodes one secondary server-pushed scope channel event (`SCOPE_PUSH_EVENTS`)
/// into a [`ScopeEvent`].
pub fn decode_scope_push(
    event_name: &str,
    payload: &Payload,
    on_records: impl FnOnce(&ObjectBatch) -> Result<Changes, Error>,
) -> Option<ScopeEvent> {
    match event_name {
        "workspaces" => json_payload(payload).map(|v| ScopeEvent::Workspaces(workspace_list(&v))),
        "account_records" => {
            let batch = binary(payload).and_then(|bytes| decode::<ObjectBatch>(bytes).ok())?;
            on_records(&batch).ok().map(ScopeEvent::AccountRecords)
        }
        "trash_state" => parse_trash_state(payload).map(ScopeEvent::TrashState),
        "enrollment_expired" => Some(ScopeEvent::EnrollmentExpired),
        "devices_online" => parse_devices_online(payload).map(ScopeEvent::DevicesOnline),
        "invitation_accepted" => parse_invitation_accepted(payload),
        "invitations_waiting" => {
            parse_invitations_waiting(payload).map(ScopeEvent::InvitationsWaiting)
        }
        "federated_invite_received" => {
            parse_federated_invite_received(payload).map(ScopeEvent::FederatedInviteReceived)
        }
        "removed" => Some(ScopeEvent::Closed),
        _ => None,
    }
}

/// Parsed server capabilities and limits from `GET /api/server`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerInfo {
    pub retention: crate::Retention,
    pub attachment_bytes: Option<u64>,
    pub dag_v2: bool,
    pub federation_enabled: bool,
    pub server_name: Option<String>,
}

/// Parses `GET /api/server` JSON into [`ServerInfo`].
pub fn parse_server_info(json: &serde_json::Value) -> ServerInfo {
    let bounds = |value: &serde_json::Value, fallback: crate::DayBounds| {
        let field = |name: &str, default: u32| {
            value[name]
                .as_u64()
                .and_then(|days| u32::try_from(days).ok())
                .unwrap_or(default)
        };
        crate::DayBounds {
            min: field("min", fallback.min),
            max: field("max", fallback.max),
            default: field("default", fallback.default),
        }
    };
    let fallback = crate::Retention::default();
    let retention = crate::Retention {
        trash_days: bounds(&json["retention"]["trash_days"], fallback.trash_days),
        history_days: bounds(&json["retention"]["history_days"], fallback.history_days),
    };
    let attachment_bytes = json["limits"]["attachment_bytes"].as_u64();
    let dag_v2 = json["capabilities"]
        .as_array()
        .is_some_and(|caps| caps.iter().any(|c| c.as_str() == Some("dag_v2")));
    let federation_enabled = json["federation_enabled"].as_bool().unwrap_or(false);
    let server_name = json["server_name"].as_str().map(str::to_owned);
    ServerInfo {
        retention,
        attachment_bytes,
        dag_v2,
        federation_enabled,
        server_name,
    }
}

/// Parses `GET /api/account/auth` JSON into [`refmd_model::AuthMethods`].
pub fn parse_auth_methods(json: &serde_json::Value) -> refmd_model::AuthMethods {
    let passkeys = json["passkeys"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|v| {
                    Some(refmd_model::PasskeyInfo {
                        id: v["id"].as_str()?.to_owned(),
                        label: v["label"].as_str().map(str::to_owned),
                        inserted_at: v["inserted_at"].as_str().unwrap_or_default().to_owned(),
                        last_used_at: v["last_used_at"].as_str().map(str::to_owned),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let linked_providers = json["linked_providers"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    refmd_model::AuthMethods {
        email: json["email"].as_str().unwrap_or_default().to_owned(),
        has_password: json["has_password"].as_bool().unwrap_or(false),
        passkey_count: json["passkey_count"].as_u64().unwrap_or(0) as u32,
        passkeys,
        methods: json["methods"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        linked_providers,
        oidc_provider: json["oidc_provider"].as_str().map(str::to_owned),
        oidc_providers: json["oidc_providers"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| {
                        Some(refmd_model::OidcProviderInfo {
                            id: v["id"].as_str()?.to_owned(),
                            slug: v["slug"].as_str()?.to_owned(),
                            name: v["name"].as_str().map(str::to_owned),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// Shared JSON request body for `/api/guests/*` endpoints.
pub fn guest_body(workspace: Id, link: Id, access_token: &[u8; 32]) -> serde_json::Value {
    json!({
        "workspace": base64url(&workspace.0),
        "link": base64url(&link.0),
        "access_token": base64url(access_token),
    })
}

/// Maps a `/api/guests/*` HTTP error response to a user-facing message.
pub fn format_link_error(status: u16, json: Option<&serde_json::Value>) -> String {
    let reason = json
        .and_then(|json| json["error"].as_str())
        .unwrap_or_default();
    match reason {
        "revoked" => "This link was turned off by the people who shared it.".to_owned(),
        "expired" => "This link has expired.".to_owned(),
        "full" => "This link has been opened by as many people as it allows.".to_owned(),
        "registered" => "This guest's access to the link can't be renewed.".to_owned(),
        "not_found" => "This link doesn't exist, or it was copied incompletely.".to_owned(),
        _ => format!("The server answered with status {status}."),
    }
}

/// Minimal async RPC surface shared by `NativeChannel` and web `Channel`.
pub trait ChannelRpc {
    fn rpc(
        &self,
        event: &str,
        payload: Payload,
    ) -> impl std::future::Future<Output = Result<phoenix_channel_client::Reply, ClientError>>;
}

#[cfg(not(target_arch = "wasm32"))]
impl ChannelRpc for phoenix_channel_runtime_native::NativeChannel {
    async fn rpc(
        &self,
        event: &str,
        payload: Payload,
    ) -> Result<phoenix_channel_client::Reply, ClientError> {
        Ok(self.call(event, payload).await?)
    }
}

#[cfg(target_arch = "wasm32")]
impl ChannelRpc for phoenix_channel_client::Channel {
    async fn rpc(
        &self,
        event: &str,
        payload: Payload,
    ) -> Result<phoenix_channel_client::Reply, ClientError> {
        Ok(self.call(event.to_owned(), payload).await?)
    }
}

fn reply_reason(reply: &phoenix_channel_client::Reply) -> String {
    reply
        .deserialize::<serde_json::Value>()
        .ok()
        .and_then(|value| {
            value
                .get("reason")
                .and_then(|reason| reason.as_str().map(str::to_owned))
        })
        .unwrap_or_else(|| "invalid".to_owned())
}

/// Sends the queued submissions of a joined scope in order.
pub async fn flush_channel<C: ChannelRpc>(
    channel: &C,
    scope: Scope,
    mut with_engine: impl FnMut(
        &mut dyn FnMut(&mut Engine) -> Result<(), Error>,
    ) -> Result<(), ClientError>,
) -> Result<Vec<Sent>, ClientError> {
    let mut queued = Vec::new();
    with_engine(&mut |engine| {
        queued = engine.sendable(scope)?;
        Ok(())
    })?;
    let mut results = Vec::new();
    for item in queued {
        let reply = channel
            .rpc("submit", Payload::Binary(encode(&item.submission)))
            .await?;
        match reply.status {
            ReplyStatus::Ok => {
                let positions = reply
                    .deserialize::<serde_json::Value>()
                    .ok()
                    .and_then(|value| value.get("positions").cloned())
                    .and_then(|value| serde_json::from_value::<Vec<u64>>(value).ok())
                    .unwrap_or_default();
                with_engine(&mut |engine| {
                    engine.acknowledge(&item, &positions)?;
                    Ok(())
                })?;
                results.push(Sent::Stored(positions));
            }
            ReplyStatus::Error => {
                results.push(Sent::Rejected(reply_reason(&reply)));
                // Later submissions may depend on this one.
                break;
            }
        }
    }
    Ok(results)
}

/// Requests the account records of `account` from sequence number `from` on.
pub async fn request_account_records_on<C: ChannelRpc>(
    channel: &C,
    account: Id,
    from: u64,
    mut with_engine: impl FnMut(
        &mut dyn FnMut(&mut Engine) -> Result<Changes, Error>,
    ) -> Result<Changes, ClientError>,
) -> Result<Changes, ClientError> {
    let mut request = account.0.to_vec();
    request.extend_from_slice(&from.to_be_bytes());
    let reply = channel
        .rpc("account_records", Payload::Binary(request))
        .await?;
    if reply.status != ReplyStatus::Ok {
        return Err(ClientError::Forbidden);
    }
    let Some(batch) =
        reply_binary(&reply.response).and_then(|bytes| decode::<ObjectBatch>(bytes).ok())
    else {
        return Err(ClientError::Forbidden);
    };
    with_engine(&mut |engine| add_records(engine, &batch))
}

/// Fetches the stored objects of one resource of a joined workspace, a page at
/// a time, without advancing the scope's cursor.
pub async fn fetch_resource_on<C: ChannelRpc>(
    channel: &C,
    scope: Scope,
    resource: Id,
    mut with_engine: impl FnMut(
        &mut dyn FnMut(&mut Engine) -> Result<Changes, Error>,
    ) -> Result<Changes, ClientError>,
) -> Result<Changes, ClientError> {
    let Scope::Workspace(workspace) = scope else {
        return Ok(Changes::default());
    };
    let mut changes = Changes::default();
    let mut after = 0;
    loop {
        let request = refmd_protocol::sync::ResourceObjectsRequest { resource, after };
        let reply = channel
            .rpc("resource", Payload::Binary(encode(&request)))
            .await?;
        if reply.status != ReplyStatus::Ok {
            return Err(ClientError::Forbidden);
        }
        let Some(batch) =
            reply_binary(&reply.response).and_then(|bytes| decode::<ObjectBatch>(bytes).ok())
        else {
            return Err(ClientError::Forbidden);
        };
        let last = batch.objects.iter().map(|stored| stored.position).max();
        changes.extend(with_engine(&mut |engine| {
            engine.take_in_resource(workspace, &batch.objects)
        })?);
        match last {
            Some(last) if !batch.caught_up && last > after => after = last,
            _ => return Ok(changes),
        }
    }
}

/// Sends a signed `ServerRequest` event (`trash`, `restore`, `purge`).
pub async fn resource_request_on<C: ChannelRpc>(
    channel: &C,
    event: &str,
    request: &refmd_protocol::sync::ServerRequest,
) -> Result<Result<(), String>, ClientError> {
    let reply = channel.rpc(event, Payload::Binary(encode(request))).await?;
    if reply.status == ReplyStatus::Ok {
        return Ok(Ok(()));
    }
    Ok(Err(reply_reason(&reply)))
}

/// Dismisses an accepted invitation on the account channel.
pub async fn dismiss_invitation_on<C: ChannelRpc>(
    channel: &C,
    email: &str,
    workspace: Id,
) -> Result<(), ClientError> {
    channel
        .rpc(
            "dismiss_invitation",
            Payload::Json(json!({ "email": email, "workspace": base64url(&workspace.0) })),
        )
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_join_payload_includes_capabilities_for_account_and_workspace() {
        let id = Id([7; 16]);
        let expected_caps = json!(CLIENT_CAPABILITIES);

        let account = scope_join_payload(Scope::Account(id), 12, false, false);
        assert_eq!(account["after"], 12);
        assert_eq!(account["full"], false);
        assert!(account.get("reset").is_none());
        assert_eq!(account["capabilities"], expected_caps);

        let reset = scope_join_payload(Scope::Account(id), 0, true, true);
        assert_eq!(reset["after"], 0);
        assert_eq!(reset["full"], true);
        assert_eq!(reset["reset"], true);
        assert_eq!(reset["capabilities"], expected_caps);

        let workspace = scope_join_payload(Scope::Workspace(id), 42, false, false);
        assert_eq!(workspace["after"], 42);
        assert_eq!(workspace["capabilities"], expected_caps);
    }
}
