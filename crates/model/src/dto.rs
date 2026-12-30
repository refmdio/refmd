//! Data transfer types shared between the engine, worker, and UI.

use serde::{Deserialize, Serialize};

/// What a browser holds of an attachment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentStatus {
    /// The chunks the signed manifest names.
    pub chunks: u32,
    /// The chunks this browser holds.
    pub held: u32,
    /// The size of the contents, once every chunk is here.
    pub size: Option<u64>,
}

/// A comment as a member sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberComment {
    pub id: String,
    /// The account that wrote it, or `None` for a guest.
    pub author: Option<String>,
    /// The address the author was added with, if this browser knows it.
    pub author_email: Option<String>,
    pub text: String,
    /// When it was written, in milliseconds by its author's clock, and last
    /// edited.
    pub created: u64,
    pub edited: Option<u64>,
    pub deleted: bool,
    pub mine: bool,
    pub pending: bool,
}

/// A thread of comments as a member sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberThread {
    pub id: String,
    pub comments: Vec<MemberComment>,
    pub resolved: bool,
    /// The characters the thread comments on: empty where all of them were
    /// deleted, `None` for the whole document.
    pub range: Option<std::ops::Range<u64>>,
}

/// A version of a document: a change, named by its CRDT peer and last
/// operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    pub peer: u64,
    pub counter: i32,
    /// When the change was made, in milliseconds, if its author recorded it.
    pub at: Option<u64>,
    /// The account that made it, when its device is known.
    pub author: Option<String>,
    /// The author's address, if this browser knows it.
    pub author_email: Option<String>,
    /// Whether this browser made it.
    pub mine: bool,
    /// Whether this account made it, in this browser or on another of its
    /// devices.
    pub own_account: bool,
}

/// A comment as a guest sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestComment {
    pub id: String,
    /// Another guest's display name; members' names are not shown to guests.
    pub guest_name: Option<String>,
    pub member: bool,
    pub text: String,
    /// When it was written, in milliseconds by its author's clock, and last
    /// edited.
    pub created: u64,
    pub edited: Option<u64>,
    pub deleted: bool,
    pub mine: bool,
    pub pending: bool,
}

/// A thread of comments as a guest sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestThread {
    pub id: String,
    pub comments: Vec<GuestComment>,
    pub resolved: bool,
    /// The characters the thread comments on: empty where all of them were
    /// deleted, `None` for the whole document.
    pub range: Option<std::ops::Range<u64>>,
}

/// The guest of an open share link.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guest {
    pub workspace: String,
    pub link: String,
    /// The shared document or folder, once the link's state has arrived.
    pub resource: Option<String>,
    pub level: ShareLevel,
    pub display_name: Option<String>,
    /// The display names of the guests the shared resources are open to.
    pub names: Vec<String>,
    pub revoked: bool,
    /// Whether the guest may comment.
    pub can_comment: bool,
}

/// What a share link lets its holder do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShareLevel {
    View,
    Comment,
    Edit,
}

/// A member of a workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub account: String,
    pub role: String,
    pub role_name: String,
    pub owner: bool,
    /// Whether this is the account of this browser.
    pub you: bool,
    /// The address the member was added with, if this device knows it.
    pub email: Option<String>,
    /// The name the member published, if any.
    pub name: Option<String>,
    /// Who attested the address, by name.
    pub added_by: Option<String>,
    /// The code the user can compare with the member, once both account logs
    /// are verified.
    pub safety_number: Option<String>,
    /// Whether the user marked the member as verified on this device, for its
    /// current identity key.
    pub verified: bool,
    /// Verified home server of this member (when known from federation/v2 state).
    #[serde(default)]
    pub home_server: Option<String>,
}

/// A role of a workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Role {
    pub id: String,
    pub name: String,
    /// Bitmask of `refmd_protocol::authorization::Permission` flags.
    #[serde(default)]
    pub permissions: u16,
}

/// An invited address that created an account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invitation {
    pub email: String,
    pub account: String,
    pub workspace: String,
    /// The code the user can compare with the added person, once both
    /// account logs are verified.
    pub safety_number: Option<String>,
}

/// An invitation the server holds, as checked by the worker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingInvitation {
    pub email: String,
    pub role: String,
    pub role_name: String,
    /// The account that signed it, once its log is verified.
    pub inviter: Option<String>,
    /// The address the inviter was added with, if this device knows it.
    pub inviter_email: Option<String>,
    /// When it was signed, in milliseconds since 1970.
    pub created: u64,
    /// Whether it expired or its inviter may no longer give the role.
    pub lapsed: bool,
    /// Whether the address has an account now.
    pub accepted: bool,
}

/// The result of inviting an email address.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Invited {
    /// The address belongs to this account, which was added.
    Added {
        account: String,
        /// Whether this device knew the address as another account's, as after
        /// an account reset (threat model, C3).
        identity_changed: bool,
    },
    /// The address already belongs to a member.
    AlreadyMember,
    /// The server holds the invitation and emails the address; the account
    /// is added once it exists.
    Pending,
}

/// A device of the account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub full: bool,
    pub revoked: bool,
    pub this_device: bool,
    /// For a device with limited access, its workspaces, and whether it may
    /// edit in them.
    pub scope: Vec<String>,
    pub edit: bool,
    /// How the device described itself when it asked to join.
    pub name: Option<String>,
}

/// The progress of adding this browser to an account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Enrolling {
    /// This browser has not asked to be added.
    NotRequested,
    /// The request is sent; no full device of the account has answered.
    Waiting,
    /// This browser and the full devices show these emoji, as indices into
    /// the list of the wire format; waiting for approval on a full device.
    Compare {
        emoji: Vec<u8>,
    },
    /// A full device denied the request.
    Declined,
    /// The request was not approved within ten minutes.
    Expired,
    Enrolled,
}

/// A request to join the account, shown on a full device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentPrompt {
    pub request: String,
    pub device: String,
    /// How the new device describes itself, which nothing verifies.
    pub description: String,
    /// When the server stored the request.
    pub stored: u64,
    pub emoji: Vec<u8>,
}

/// A registered WebAuthn passkey.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasskeyInfo {
    pub id: String,
    pub label: Option<String>,
    pub inserted_at: String,
    pub last_used_at: Option<String>,
}

/// Metadata for one server-enabled OpenID Connect identity provider.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OidcProviderInfo {
    /// Identity strategy identifier (`"oidc"` or `"oidc:<slug>"`).
    pub id: String,
    /// Auth/link route slug (`"oidc"` or `"<slug>"`).
    pub slug: String,
    /// Optional human-readable display name.
    pub name: Option<String>,
}

/// The signed-in user's configured and server-enabled sign-in methods.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthMethods {
    pub email: String,
    pub has_password: bool,
    pub passkey_count: u32,
    #[serde(default)]
    pub passkeys: Vec<PasskeyInfo>,
    pub methods: Vec<String>,
    #[serde(default)]
    pub linked_providers: Vec<String>,
    pub oidc_provider: Option<String>,
    #[serde(default)]
    pub oidc_providers: Vec<OidcProviderInfo>,
}

/// Preview of workspaces affected when deleting the user's account.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountDeletionPreview {
    pub email: String,
    pub has_password: bool,
    pub personal_workspaces: Vec<String>,
    pub blocking_shared_workspaces: Vec<String>,
    pub shared_workspaces: Vec<String>,
}

/// Storage usage for one workspace.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceUsageItem {
    pub workspace: String,
    pub bytes_used: u64,
    pub attributed_to_you: bool,
}

/// Storage usage and quota limits for the signed-in account.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountUsage {
    pub account_bytes_used: u64,
    pub account_bytes_limit: Option<u64>,
    pub workspace_bytes_limit: Option<u64>,
    pub max_attachment_bytes: Option<u64>,
    #[serde(default)]
    pub workspaces: Vec<WorkspaceUsageItem>,
}

/// An active browser session or authorized OAuth client grant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionItem {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub created_at: Option<String>,
    pub last_used_at: Option<String>,
    pub expires_at: Option<String>,
}

/// A workspace invitation addressed to the signed-in user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceivedInvitationItem {
    pub id: String,
    pub workspace: String,
    pub inserted_at: String,
    pub accepted: bool,
}

/// Federated handle status returned by `GET /api/account/handle`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederatedHandleInfo {
    pub handle: Option<String>,
    pub server_name: String,
    pub full_handle: Option<String>,
    pub federation_enabled: bool,
}

/// A pending Stage-1 federated workspace invitation returned by
/// `GET /api/federated-invites`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederatedInviteItem {
    pub id: String,
    pub invite_hash: String,
    pub workspace: String,
    pub inviter_account: String,
    pub inviter_server: String,
    pub role: String,
    pub invite: String,
    pub expires_at: String,
    pub received_at: String,
    /// Decrypted workspace name preview (filled locally by the client engine
    /// from the HPKE preview ciphertext, never sent by the server).
    #[serde(default)]
    pub preview_name: Option<String>,
}

/// One attachment referenced by a document in a workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceAttachmentItem {
    pub resource: String,
    pub document_title: String,
    pub attachment: String,
    pub path: String,
    pub chunks: u32,
    pub size: Option<u64>,
}

/// One notification item resolved for the web UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationItem {
    pub id: String,
    pub kind: String,
    pub workspace: Option<String>,
    pub resource: Option<String>,
    #[serde(default)]
    pub has_comment: bool,
    pub who: Option<String>,
    pub is_own: bool,
    pub subject: String,
    pub excerpt: String,
    pub at: u64,
    pub read: bool,
}

/// One active publication in a workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspacePublicationItem {
    pub resource: String,
    pub slug: String,
    pub url: String,
    pub title: String,
    pub listed: bool,
    pub updated_at: String,
}

/// An active share link.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub id: String,
    pub resource: String,
    pub level: ShareLevel,
    pub expires: Option<u64>,
    /// How many guests may join through it.
    pub guest_limit: Option<u32>,
    /// For a guest invitation, the name its creator gave the guest.
    pub invitee_name: Option<String>,
    pub creator: String,
    /// Whether this browser holds the link's secret, and so can show its URL.
    pub has_secret: bool,
}

/// The state of the signed-in user in this browser.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Start {
    /// The browser has no session with the server.
    SignedOut,
    /// The user has no account yet; this browser can create it.
    NeedsAccount {
        recovery_key: String,
        #[serde(default)]
        federation_enabled: bool,
        #[serde(default)]
        server_name: String,
    },
    /// The user's account was created on another device, which must add this
    /// browser.
    OtherDevice,
    /// The session is open. Unless `enrolled`, this browser waits to be
    /// added to the account (signaled by the worker's `Enrollment` message).
    Open { account: String, enrolled: bool },
    /// Another tab of this browser has the store open.
    OpenElsewhere,
    /// This browser's data of the account was written by an incompatible
    /// version of RefMD; the worker's `RemoveLocalData` call removes it.
    Incompatible { account: String },
}

/// A workspace for display.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: String,
    pub name: Option<String>,
    /// The workspace waits to be stored by the server.
    pub pending: bool,
    /// Whether this browser may change its documents.
    pub can_edit: bool,
    /// Whether this workspace has no other members besides this account.
    #[serde(default)]
    pub personal: bool,
    /// Bitmask of [`crate::Permission`] granted to this account in the workspace.
    #[serde(default)]
    pub permissions: u16,
    /// Whether another account holds the Owner role in this workspace.
    #[serde(default)]
    pub owned_by_other: bool,
    /// Display name or attested email of an owner other than this account,
    /// when known.
    #[serde(default)]
    pub owner_name: Option<String>,
}

/// A document or folder for display.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Document {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub parent: Option<String>,
    /// When it was moved to the trash, in milliseconds since the Unix epoch,
    /// if it is there.
    pub trashed: Option<u64>,
}

/// A fork the engine detected (threat model, C4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fork {
    pub scope: ForkScope,
    pub evidence: ForkEvidence,
    /// The position in the history the evidence concerns, if any.
    pub sequence: u64,
}

/// Where a fork was detected.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForkScope {
    Workspace { id: String },
    Account { id: String, own: bool },
}

/// What the server served that shows a fork.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForkEvidence {
    SecondEntry,
    OtherHistory,
    ConflictingObject,
    SecondRecord,
}

/// A persisted federation security warning for a workspace (for example,
/// stale-branch / eclipse edits predating a member removal or device
/// revocation).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationWarning {
    pub workspace: String,
    pub warning_kind: String,
    pub detail: String,
    pub recorded_at: u64,
}

/// A search result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hit {
    pub workspace: String,
    pub resource: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

/// One node in a workspace link graph.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphNode {
    pub resource: String,
    pub title: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// A file of an import or an export: its path by segments, and its bytes
/// in base64.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferFile {
    pub path: Vec<String>,
    pub data: Vec<u8>,
}

impl TransferFile {
    pub fn new(path: Vec<String>, bytes: &[u8]) -> Self {
        Self {
            path,
            data: bytes.to_vec(),
        }
    }

    pub fn from_vec(path: Vec<String>, data: Vec<u8>) -> Self {
        Self { path, data }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.data
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.data
    }
}

/// The audit log of a workspace (requirement F-ACCT-5), newest first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditLog {
    /// Whether this device may read the log: it is a full device of a member
    /// holding `view_audit`. Otherwise the log is empty.
    pub permitted: bool,
    pub rows: Vec<AuditRow>,
    /// Reported entries this device cannot open.
    pub unreadable: u32,
}

/// An item of an audit log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditRow {
    /// Milliseconds since the Unix epoch.
    pub at: u64,
    pub action: AuditKind,
    /// The account that acted, or `None` for a guest.
    pub actor: Option<String>,
    /// The actor's email address, if this device knows it.
    pub actor_name: Option<String>,
    /// The member the action concerns, for changes of members.
    pub subject: Option<String>,
    pub subject_name: Option<String>,
    /// The role a member was given, or the role changed.
    pub role_name: Option<String>,
    pub resource: Option<String>,
    /// The resource's title as this device knows or last knew it.
    pub title: Option<String>,
    /// Whether the server verified the item; others are reported by clients.
    pub verified: bool,
    /// For reported items: whether the actor held the permission.
    pub permitted: bool,
}

/// What an audit log item describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditKind {
    Created,
    Moved,
    Renamed,
    Trashed,
    Restored,
    Purged,
    Published,
    Withdrew,
    RestoredVersion,
    CreatedWorkspace,
    AddedMember,
    ChangedMemberRole,
    RemovedMember,
    DefinedRole,
    ChangedRole,
    DeletedRole,
    CreatedShareLink,
    ChangedShareLink,
    RevokedShareLink,
    ReplacedKeys,
    RecordedAuditKey,
    ChangedSettings,
    DeletedWorkspace,
    AddedDevice,
    RemovedDevice,
    ReplacedIdentityKey,
}

/// The settings of a workspace that its members change.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSettings {
    pub name: String,
    pub trash_days: u32,
    pub history_days: u32,
}

/// The days a retention period may last on the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DayRange {
    pub min: u32,
    pub max: u32,
}

impl DayRange {
    pub fn contains(&self, days: u32) -> bool {
        (self.min..=self.max).contains(&days)
    }
}

/// The retention periods the server accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retention {
    pub trash_days: DayRange,
    pub history_days: DayRange,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            trash_days: DayRange { min: 1, max: 3650 },
            history_days: DayRange { min: 1, max: 3650 },
        }
    }
}

/// The connection state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Connecting,
    Online,
    Offline {
        reason: String,
    },
    SignedOut,
    /// This device was revoked from another device and must wipe local data.
    Revoked,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn member_serde_defaults_missing_home_server_and_round_trips() {
        let legacy_json = r#"{
            "account": "acc-1",
            "name": "Ada",
            "email": "ada@example.com",
            "role": "role-editor",
            "role_name": "Editor",
            "owner": false,
            "you": false,
            "added_by": "Alice",
            "safety_number": null,
            "verified": true
        }"#;
        let legacy: Member = serde_json::from_str(legacy_json).expect("legacy member JSON");
        assert_eq!(legacy.home_server, None);
        assert_eq!(legacy.email.as_deref(), Some("ada@example.com"));

        let federated = Member {
            home_server: Some("notes.example.org".into()),
            ..legacy
        };
        let encoded = serde_json::to_string(&federated).expect("serialize member");
        let decoded: Member = serde_json::from_str(&encoded).expect("deserialize member");
        assert_eq!(decoded.home_server.as_deref(), Some("notes.example.org"));
        assert_eq!(decoded, federated);
    }
}
