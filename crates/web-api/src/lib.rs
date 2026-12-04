//! The messages between the web client's user interface, on the page's main
//! thread, and its engine in a dedicated worker (docs/storage.md, section 3),
//! and helpers both sides share. Messages are JSON text; identifiers are 16
//! bytes encoded as base64url without padding.

use base64ct::{Base64UrlUnpadded, Encoding};
use serde::{Deserialize, Serialize};

/// The type of a Markdown document.
pub const KIND_MARKDOWN: &str = "markdown";
/// The type of a folder.
pub const KIND_FOLDER: &str = "folder";

/// Encodes a 16-byte identifier for a message.
pub fn encode_id(id: &[u8; 16]) -> String {
    Base64UrlUnpadded::encode_string(id)
}

/// Decodes an identifier of a message.
pub fn decode_id(text: &str) -> Option<[u8; 16]> {
    Base64UrlUnpadded::decode_vec(text).ok()?.try_into().ok()
}

/// The span that turns `old` into `new`: the byte offset where they start to
/// differ, the number of bytes of `old` to remove there, and the text to
/// insert. Offsets fall on character boundaries.
pub fn splice<'a>(old: &str, new: &'a str) -> Option<(usize, usize, &'a str)> {
    if old == new {
        return None;
    }
    let mut prefix = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(prefix) || !new.is_char_boundary(prefix) {
        prefix -= 1;
    }
    let mut suffix = old[prefix..]
        .bytes()
        .rev()
        .zip(new[prefix..].bytes().rev())
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix) {
        suffix -= 1;
    }
    Some((
        prefix,
        old.len() - suffix - prefix,
        &new[prefix..new.len() - suffix],
    ))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_round_trip() {
        let id = [0xfb; 16];
        assert_eq!(encode_id(&id), "-_v7-_v7-_v7-_v7-_v7-w");
        assert_eq!(decode_id(&encode_id(&id)), Some(id));
        assert_eq!(decode_id("short"), None);
    }

    #[test]
    fn splices_change_only_the_differing_span() {
        assert_eq!(splice("abc", "abc"), None);
        assert_eq!(splice("abc", "abXc"), Some((2, 0, "X")));
        assert_eq!(splice("hello world", "hello"), Some((5, 6, "")));
        assert_eq!(splice("wörld", "würld"), Some((1, 2, "ü")));
    }

    #[test]
    fn messages_round_trip_as_json() {
        let request = Request {
            id: 3,
            call: Call::SetText {
                workspace: encode_id(&[1; 16]),
                resource: encode_id(&[2; 16]),
                text: "# Title".into(),
            },
        };
        let text = serde_json::to_string(&request).unwrap();
        assert_eq!(serde_json::from_str::<Request>(&text).unwrap(), request);
        let message = WorkerMessage::Response {
            id: 3,
            result: Ok(Reply::Started {
                start: Start::Open {
                    account: encode_id(&[1; 16]),
                },
            }),
        };
        let text = serde_json::to_string(&message).unwrap();
        assert_eq!(
            serde_json::from_str::<WorkerMessage>(&text).unwrap(),
            message
        );
    }
}
