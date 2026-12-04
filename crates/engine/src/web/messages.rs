//! Messages between the web client's user interface, on the page's main
//! thread, and the engine in its dedicated worker (docs/storage.md, section
//! 3). Messages are JSON text; identifiers are base64url without padding.

use base64ct::{Base64UrlUnpadded, Encoding};
use serde::{Deserialize, Serialize};

use crate::Id;

/// Encodes an identifier for a message.
pub fn encode_id(id: &Id) -> String {
    Base64UrlUnpadded::encode_string(&id.0)
}

/// Decodes an identifier of a message.
pub fn decode_id(text: &str) -> Option<Id> {
    Some(Id(Base64UrlUnpadded::decode_vec(text)
        .ok()?
        .try_into()
        .ok()?))
}

/// A request of the user interface, answered by a [`Response`] with the same
/// `id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: u32,
    pub call: Call,
}

/// What the user interface asks the engine to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "call", rename_all = "snake_case")]
pub enum Call {
    /// Opens the session of the signed-in user, if this browser holds its
    /// account.
    Start,
    /// Creates the signed-in user's account in this browser, as its first
    /// device, and opens its session.
    CreateAccount,
    Workspaces,
    Documents {
        workspace: String,
    },
    DocumentText {
        workspace: String,
        resource: String,
    },
    Search {
        query: String,
    },
    CreateWorkspace {
        name: String,
    },
    CreateDocument {
        workspace: String,
        title: String,
        kind: String,
        parent: Option<String>,
    },
    SetText {
        workspace: String,
        resource: String,
        text: String,
    },
    Rename {
        workspace: String,
        resource: String,
        title: String,
    },
    /// Deletes this browser's data of the account (docs/storage.md, section
    /// 7).
    SignOut,
    /// Asks the tab that has the store open to release it, then starts.
    TakeOver,
}

/// The state of the signed-in user in this browser.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Start {
    /// The browser has no session with the server.
    SignedOut,
    /// The user has no account yet; this browser can create it.
    NeedsAccount,
    /// The user's account was created on another device, which must add this
    /// browser.
    OtherDevice,
    /// The session is open.
    Open { account: String },
    /// Another tab of this browser has the store open.
    OpenElsewhere,
}

/// A workspace for display.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: String,
    pub name: Option<String>,
    /// The workspace waits to be stored by the server.
    pub pending: bool,
}

/// A document or folder for display.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Document {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub parent: Option<String>,
}

/// A search result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hit {
    pub workspace: String,
    pub resource: String,
    pub title: String,
}

/// The answer to a request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum Reply {
    Started {
        start: Start,
    },
    /// The account was created; the recovery key is shown once.
    AccountCreated {
        account: String,
        recovery_key: String,
    },
    Workspaces {
        workspaces: Vec<Workspace>,
    },
    Documents {
        documents: Vec<Document>,
    },
    Text {
        text: String,
    },
    Hits {
        hits: Vec<Hit>,
    },
    /// A workspace or document was created.
    Created {
        id: String,
    },
    Done,
}

/// The connection state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Status {
    Connecting,
    Online,
    Offline { reason: String },
    SignedOut,
}

/// A message of the worker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkerMessage {
    /// The worker is listening for requests.
    Ready,
    Response {
        id: u32,
        result: Result<Reply, String>,
    },
    Status {
        status: Status,
    },
    /// The local state changed.
    Changed {
        workspaces: Vec<String>,
        documents: Vec<(String, String)>,
        accounts: Vec<String>,
    },
    /// The server refused a local change with this reason.
    Rejected {
        reason: String,
    },
    /// Another tab took the store over; this worker has stopped.
    Released,
}

impl WorkerMessage {
    /// The message for a set of changes.
    pub fn changed(changes: &crate::Changes) -> Self {
        Self::Changed {
            workspaces: changes.workspaces.iter().map(encode_id).collect(),
            documents: changes
                .documents
                .iter()
                .map(|(workspace, resource)| (encode_id(workspace), encode_id(resource)))
                .collect(),
            accounts: changes.accounts.iter().map(encode_id).collect(),
        }
    }
}
