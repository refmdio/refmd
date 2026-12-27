//! The client engine: synchronization with the server, local storage, key
//! storage, and collaborative documents, built on `refmd-protocol`.
//!
//! The GPUI application and the command-line client use this crate.

mod account;
mod core;
pub mod document;
pub(crate) mod federation;
#[cfg(any(test, feature = "fuzzing"))]
pub mod fuzz;
#[cfg(not(target_arch = "wasm32"))]
pub mod session;
pub mod store;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
pub mod transfer;
#[cfg(any(target_arch = "wasm32", test))]
pub mod web;
mod workspace;

// Re-export public submodules at the crate root to preserve the public API.
pub use account::preferences;
pub use core::outbox;
#[cfg(not(target_arch = "wasm32"))]
pub use session::client;
pub use store::keystore;
#[cfg(all(feature = "platform-keys", not(target_arch = "wasm32")))]
pub use store::platform_keys;
pub use workspace::{guest, members, plugin_host, plugins, presence, publication};

// Internal crate-root module aliases so intra-crate `crate::<module>` paths resolve cleanly.
pub(crate) use account::{enrollment, invitations, notifications};
pub(crate) use core as engine;
pub(crate) use core::{api_client, channel_wire, counters, starter, sync_driver};
pub(crate) use document::{
    attachments, comments, forks, history, names, queries, references, tree,
};
pub(crate) use store::snapshots;
pub(crate) use workspace::{links, secrets, settings};

pub use attachments::MAX_ATTACHMENT;
pub use comments::{Comment, CommentThread};
pub use core::{Changes, Engine};
pub use enrollment::{
    DeviceAccess, DeviceSummary, Enrolling, EnrollmentEmoji, EnrollmentPrompt, browser_description,
    native_description,
};
pub use federation::{FederatedInviteParams, FederationWarning, InviteTarget};
pub use forks::{Evidence as ForkEvidence, Fork};
pub use history::DocumentVersion;
pub use invitations::{AcceptedInvitation, PendingInvitation};
pub use links::{LinkOptions, LinkSummary, wrap_share_link_password};
pub use members::{Intent, MemberSummary, Rebuilt};
pub use notifications::{NotificationItem, NotificationKind};
pub use queries::{DocumentSummary, SearchHit, WorkspaceSummary};
pub use refmd_model::civil_from_days;
pub use refmd_model::theme_package;
pub use refmd_protocol::authorization::ShareLevel;
pub use refmd_protocol::authorization::{Permission, Permissions};
pub use refmd_protocol::wire::Id;
pub use settings::{DayBounds, Retention, WorkspaceSettingsSummary};
pub use tree::ServerRequest;

/// Encodes a 16-byte protocol identifier as unpadded base64url.
pub(crate) fn encode_id(id: &Id) -> String {
    refmd_model::encode_id(&id.0)
}

/// Decodes an unpadded base64url string into a 16-byte protocol identifier.
pub(crate) fn decode_id(text: &str) -> Option<Id> {
    refmd_model::decode_id(text).map(Id)
}

/// An account or a workspace (sync, section 3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    Account(Id),
    Workspace(Id),
}

impl Scope {
    /// The kind and identifier as stored in the database.
    pub fn key(self) -> (i64, [u8; 16]) {
        match self {
            Self::Account(id) => (0, id.0),
            Self::Workspace(id) => (1, id.0),
        }
    }
}

/// A failure of the engine.
#[derive(Debug)]
pub enum Error {
    /// An account already exists on this device.
    AccountExists,
    /// No account exists on this device yet.
    NoAccount,
    /// The workspace, resource, or key is not available on this device.
    NoWorkspace,
    Store(store::StoreError),
    Protocol(refmd_protocol::wire::Error),
    Suite(refmd_protocol::suite::Error),
    /// A structure this client built failed its own checks.
    Internal(&'static str),
    /// The latest verified state does not permit the change, for this
    /// reason (sync, section 6).
    Refused(&'static str),
}

impl ::core::fmt::Display for Error {
    fn fmt(&self, formatter: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
        match self {
            Self::AccountExists => formatter.write_str("an account already exists on this device"),
            Self::NoAccount => formatter.write_str("no account exists on this device"),
            Self::NoWorkspace => {
                formatter.write_str("the workspace, resource, or key is not available")
            }
            Self::Store(error) => write!(formatter, "{error}"),
            Self::Protocol(error) => write!(formatter, "{error}"),
            Self::Suite(error) => write!(formatter, "{error}"),
            Self::Internal(what) => write!(formatter, "internal error: {what}"),
            Self::Refused(reason) => write!(formatter, "the change is not permitted ({reason})"),
        }
    }
}

impl std::error::Error for Error {}

impl From<store::StoreError> for Error {
    fn from(error: store::StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(store::StoreError::Sqlite(error))
    }
}

impl From<refmd_protocol::wire::Error> for Error {
    fn from(error: refmd_protocol::wire::Error) -> Self {
        Self::Protocol(error)
    }
}

impl From<refmd_protocol::suite::Error> for Error {
    fn from(error: refmd_protocol::suite::Error) -> Self {
        Self::Suite(error)
    }
}
