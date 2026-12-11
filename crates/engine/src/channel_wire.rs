//! Wire-level Phoenix channel types, sync retry constants, and payload helpers
//! shared by both the native (`client`, `session::sync`) and web worker
//! (`web::channel`, `web::session`) synchronization stacks.

use std::time::Duration;

use base64ct::{Base64UrlUnpadded, Encoding as _};
use phoenix_channel_runtime::Payload;
use refmd_protocol::sync::{AnyObject, ObjectBatch};
use refmd_protocol::wire::Id;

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

/// A failure of the connection.
#[derive(Debug)]
pub enum ClientError {
    Connection(String),
    Engine(Error),
    /// The server refused to let this account join the scope.
    Forbidden,
}

impl core::fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Connection(error) => write!(formatter, "connection: {error}"),
            Self::Engine(error) => write!(formatter, "{error}"),
            Self::Forbidden => formatter.write_str("forbidden"),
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
    Some(Id(Base64UrlUnpadded::decode_vec(text)
        .ok()?
        .try_into()
        .ok()?))
}

/// Encodes bytes as unpadded base64url.
pub fn base64url(bytes: &[u8]) -> String {
    Base64UrlUnpadded::encode_string(bytes)
}

/// The channel topic of a scope.
pub fn topic(scope: Scope) -> String {
    let (prefix, id) = match scope {
        Scope::Account(id) => ("account", id),
        Scope::Workspace(id) => ("workspace", id),
    };
    format!("{prefix}:{}", base64url(&id.0))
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
