//! The messages between the web client's interface and the engine worker,
//! defined in `refmd-web-api` so that the interface does not link the engine,
//! and their conversions from engine types.

pub use refmd_web_api::*;

use crate::{Changes, Id};

// The interface names resource types with the API crate's constants.
const _: () = {
    assert!(same(
        refmd_web_api::KIND_MARKDOWN,
        crate::document::KIND_MARKDOWN
    ));
    assert!(same(
        refmd_web_api::KIND_FOLDER,
        crate::document::KIND_FOLDER
    ));
};

const fn same(left: &str, right: &str) -> bool {
    let (left, right) = (left.as_bytes(), right.as_bytes());
    if left.len() != right.len() {
        return false;
    }
    let mut index = 0;
    while index < left.len() {
        if left[index] != right[index] {
            return false;
        }
        index += 1;
    }
    true
}

/// Encodes an identifier for a message.
pub fn encode_id(id: &Id) -> String {
    refmd_web_api::encode_id(&id.0)
}

/// Decodes an identifier of a message.
pub fn decode_id(text: &str) -> Option<Id> {
    refmd_web_api::decode_id(text).map(Id)
}

/// The message that reports a set of changes.
pub fn changed(changes: &Changes) -> WorkerMessage {
    WorkerMessage::Changed {
        workspaces: changes.workspaces.iter().map(encode_id).collect(),
        documents: changes
            .documents
            .iter()
            .map(|(workspace, resource)| (encode_id(workspace), encode_id(resource)))
            .collect(),
        accounts: changes.accounts.iter().map(encode_id).collect(),
    }
}
