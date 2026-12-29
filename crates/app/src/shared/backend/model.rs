//! What the shared user interface shows, independent of the engine.

/// The identifier of a workspace, document, or folder.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct ItemId(pub [u8; 16]);

impl ItemId {
    /// The base64url form used in messages and URLs.
    pub fn encode(&self) -> String {
        refmd_model::encode_id(&self.0)
    }

    pub fn decode(text: &str) -> Option<Self> {
        refmd_model::decode_id(text).map(Self)
    }
}

/// A workspace of the account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceItem {
    pub workspace: ItemId,
    pub name: Option<String>,
    /// Created on this device and not yet stored by the server.
    pub pending: bool,
    /// Whether this device may change its documents; otherwise they are
    /// read only here.
    pub can_edit: bool,
    /// Whether this workspace has no other members besides this account.
    pub personal: bool,
    /// Bitmask of [`refmd_model::Permission`] granted to this account in
    /// the workspace.
    pub permissions: u16,
    /// Whether another account holds the Owner role in this workspace.
    pub owned_by_other: bool,
    /// Display name or attested email of an owner other than this account,
    /// when known on this device.
    pub owner_name: Option<String>,
}

impl WorkspaceItem {
    /// Whether this account holds `permission` in the workspace.
    pub fn has_permission(&self, permission: refmd_model::Permission) -> bool {
        (self.permissions & permission.bit()) != 0
    }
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
        self.kind == refmd_model::KIND_FOLDER
    }
}

/// A search hit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchItem {
    pub workspace: ItemId,
    pub resource: ItemId,
    pub title: String,
    pub snippet: Option<String>,
    pub line: Option<usize>,
}

/// Ephemeral plugin `view.presence` state update from another peer viewing the
/// same `(workspace, resource, plugin, view)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewPresenceUpdate {
    pub plugin: String,
    pub view: String,
    /// Voluntary display name only (never raw email addresses).
    pub peer_name: Option<String>,
    /// Serialized JSON state, or `None` on departure.
    pub state: Option<String>,
}

/// Another person's caret and selection in an open document (or ephemeral
/// plugin `view.presence`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresenceUpdate {
    pub workspace: ItemId,
    pub resource: ItemId,
    /// The device that sent it.
    pub device: String,
    /// Whose caret it is.
    pub person: Person,
    /// Character offsets in the document's text.
    pub anchor: usize,
    pub head: usize,
    /// Present when this frame carries ephemeral plugin `view.presence`.
    pub view_presence: Option<ViewPresenceUpdate>,
}

/// Whose caret another one is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Person {
    /// The user, on another of their devices.
    OwnDevice,
    /// Another member, with the email address this device knows, if any.
    Member {
        account: ItemId,
        email: Option<String>,
    },
    /// A guest, with the display name the guest published, if any.
    Guest { name: Option<String> },
    /// A member as a guest sees it, with the name the member calls itself.
    StatedMember { account: ItemId, name: String },
}

impl Person {
    /// What to call the person, in the interface's language: an address or
    /// a name the device knows, else a description.
    pub fn name(&self) -> String {
        let known = |text: &Option<String>| {
            text.as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        match self {
            Self::OwnDevice => crate::i18n::tr("presence.own_device").to_string(),
            Self::Member { account, email } => known(email).unwrap_or_else(|| {
                // The start of the account's identifier tells members apart.
                let short = crate::shared::text::short_id(&account.0);
                crate::i18n::tr_with("presence.member", &[("id", &short)]).to_string()
            }),
            Self::Guest { name } => {
                known(name).unwrap_or_else(|| crate::i18n::tr("presence.guest").to_string())
            }
            Self::StatedMember { name, .. } => {
                crate::i18n::tr_with("presence.member_named", &[("name", name)]).to_string()
            }
        }
    }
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
    /// This device was revoked from another device.
    Revoked,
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
    /// An invited address created an account, which this device added to the
    /// workspace.
    InvitationAccepted {
        email: String,
        account: ItemId,
        workspace: ItemId,
    },
    /// The server refused a change.
    Rejected(String),
    /// On a full device: the requests to join the account that the user may
    /// approve now; empty when none is open (sync, section 11.2).
    EnrollmentPrompts(Vec<EnrollmentPromptItem>),
    /// Initial catch-up sync completed across the account and all joined
    /// workspaces.
    CaughtUp,
}

/// A request to join the account, shown on a full device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrollmentPromptItem {
    /// The request's hash, base64url without padding.
    pub request: String,
    /// How the new device describes itself, which nothing verifies.
    pub description: String,
    /// When the server stored the request.
    pub stored: u64,
    /// Indices into the emoji list.
    pub emoji: [u8; 7],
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
