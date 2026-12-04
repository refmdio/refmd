//! What the shared user interface shows, independent of the engine.

/// The identifier of a workspace, document, or folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ItemId(pub [u8; 16]);

impl ItemId {
    /// The base64url form used in messages and URLs.
    pub fn encode(&self) -> String {
        refmd_web_api::encode_id(&self.0)
    }

    pub fn decode(text: &str) -> Option<Self> {
        refmd_web_api::decode_id(text).map(Self)
    }
}

/// A workspace of the account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceItem {
    pub workspace: ItemId,
    pub name: Option<String>,
    /// Created on this device and not yet stored by the server.
    pub pending: bool,
}

/// A document or folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentItem {
    pub resource: ItemId,
    pub title: String,
    /// `markdown`, `folder`, or the type of a plugin.
    pub kind: String,
    pub parent: Option<ItemId>,
    /// When it was moved to the trash, if it is there.
    pub trashed: Option<u64>,
}

impl DocumentItem {
    pub fn is_folder(&self) -> bool {
        self.kind == refmd_web_api::KIND_FOLDER
    }
}

/// A search hit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchItem {
    pub workspace: ItemId,
    pub resource: ItemId,
    pub title: String,
}

/// Another person's caret and selection in an open document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresenceUpdate {
    pub workspace: ItemId,
    pub resource: ItemId,
    /// The device that sent it.
    pub device: String,
    /// What to call the person.
    pub name: String,
    /// Character offsets in the document's text.
    pub anchor: usize,
    pub head: usize,
}

/// The state of the connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Connecting,
    Online,
    /// Not connected; the client retries on its own.
    Offline(String),
    /// The sign-in expired.
    SignedOut,
}

/// What the backend reports while the interface is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackendEvent {
    Status(Status),
    /// Workspaces and documents whose state changed.
    Changed {
        workspaces: Vec<ItemId>,
        documents: Vec<(ItemId, ItemId)>,
        /// The account's log or its account-channel messages changed.
        account: bool,
    },
    /// Something the user should know.
    Warning(String),
    /// An invited address created an account; a member confirms its identity
    /// before it is added.
    InvitationAccepted {
        email: String,
        account: ItemId,
        workspace: ItemId,
    },
    /// The server refused a change.
    Rejected(String),
}

#[cfg(test)]
mod tests {
    use super::ItemId;

    #[test]
    fn identifiers_round_trip() {
        let id = ItemId([0xfb; 16]);
        assert_eq!(ItemId::decode(&id.encode()), Some(id));
        assert_eq!(ItemId::decode("not an id"), None);
    }
}
