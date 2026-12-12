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

/// The error of a recovery key that does not open the account's backup, or
/// is not a recovery key at all.
pub const WRONG_RECOVERY_KEY: &str = "wrong recovery key";

/// Encodes bytes in unpadded base64url, as the server's JSON carries them.
pub fn encode_bytes(bytes: &[u8]) -> String {
    Base64UrlUnpadded::encode_string(bytes)
}

/// Decodes unpadded base64url.
pub fn decode_bytes(text: &str) -> Option<Vec<u8>> {
    Base64UrlUnpadded::decode_vec(text).ok()
}

/// Civil `(year, month, day)` in the proleptic Gregorian calendar from days
/// since `1970-01-01` (Howard Hinnant's algorithm).
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month as u32, day as u32)
}

/// Days since `1970-01-01` from civil `(year, month, day)` in the proleptic
/// Gregorian calendar (Howard Hinnant's algorithm).
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let month = i64::from(month);
    let day = i64::from(day);
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// A file name safe on every platform, matching the engine's export sanitizer.
pub fn sanitize_export_name(title: &str) -> String {
    sanitize_file_name(title, "Export")
}

/// Sanitizes `title` into a cross-platform file name, avoiding control
/// characters, path separators, trailing dots/spaces, and Windows reserved
/// device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`),
/// inserting `_` before any extension on reserved names.
pub fn sanitize_file_name(title: &str, fallback: &str) -> String {
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let mut name: String = title
        .chars()
        .map(|character| match character {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            character if character.is_control() => '_',
            character => character,
        })
        .collect();
    while name.ends_with(['.', ' ']) {
        name.pop();
    }
    let name = name.trim_start().to_owned();
    if name.is_empty() {
        return fallback.to_owned();
    }
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    if RESERVED
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
    {
        let end = name.find('.').unwrap_or(name.len());
        return format!("{}_{}", &name[..end], &name[end..]);
    }
    name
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
    /// device, with the user's display name, an initial personal workspace,
    /// and the recovery key already copied or downloaded by the user, and
    /// opens its session.
    CreateAccount {
        display_name: String,
        default_workspace: String,
        recovery_key: String,
        #[serde(default)]
        language: Option<String>,
    },
    /// Starts over with a new account for the signed-in user, who lost every
    /// device and the recovery key, from a browser waiting to be added; the
    /// answer is [`Reply::AccountCreated`].
    ResetAccount {
        display_name: String,
        default_workspace: String,
        #[serde(default)]
        language: Option<String>,
    },
    /// Starts over with a new cryptographic identity from an enrolled full
    /// browser; the answer is [`Reply::AccountCreated`].
    ResetEnrolledAccount {
        display_name: String,
        default_workspace: String,
        #[serde(default)]
        language: Option<String>,
    },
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
    /// Signs out and removes this browser's local database and keys for the
    /// active account.
    SignOut,
    /// Stops the active account's session while keeping its encrypted database
    /// and keys on this browser so the user can switch back without re-enrolling.
    SwitchAccount,

    // The document tree and the trash.
    /// Moves a document or folder beneath `parent`, or to the top level.
    MoveDocument {
        workspace: String,
        resource: String,
        parent: Option<String>,
    },
    TrashDocument {
        workspace: String,
        resource: String,
    },
    RestoreDocument {
        workspace: String,
        resource: String,
    },
    /// Deletes a document in the trash for every member.
    PurgeDocument {
        workspace: String,
        resource: String,
    },
    /// The documents and folders in the trash, answered with
    /// [`Reply::Documents`].
    TrashedDocuments {
        workspace: String,
    },
    /// Whether this account may permanently delete items from the trash,
    /// answered with [`Reply::CanPublish`].
    CanPurge {
        workspace: String,
    },
    /// The forks detected and not dismissed, answered with [`Reply::Forks`].
    Forks,
    /// Dismisses a fork, trusting the history the server shows now.
    DismissFork {
        scope: ForkScope,
    },
    /// A document's tags, answered with [`Reply::Tags`].
    DocumentTags {
        workspace: String,
        resource: String,
    },
    /// Replaces a document's tags.
    SetDocumentTags {
        workspace: String,
        resource: String,
        tags: Vec<String>,
    },
    /// The tags used in a workspace, answered with [`Reply::Tags`].
    WorkspaceTags {
        workspace: String,
    },
    /// The documents that link to a document, answered with
    /// [`Reply::Documents`].
    Backlinks {
        workspace: String,
        resource: String,
    },
    /// The audit log of a workspace, for members holding `view_audit`.
    AuditLog {
        workspace: String,
    },
    /// Imports files the user picked, Markdown and the files it embeds,
    /// beneath a folder or at the top level, answered with
    /// [`Reply::Imported`].
    ImportFiles {
        workspace: String,
        parent: Option<String>,
        files: Vec<TransferFile>,
    },
    /// Exports a folder, a document, or with no root the whole workspace,
    /// answered with [`Reply::Exported`].
    ExportTree {
        workspace: String,
        root: Option<String>,
    },

    // Members and invitations (sync, section 11.3).
    /// The members and roles of a workspace.
    Members {
        workspace: String,
    },
    /// Adds the account of an email address with `role`, or invites an
    /// address without one; a device of a member who may add members adds its
    /// account once it exists.
    Invite {
        workspace: String,
        email: String,
        role: String,
    },
    ChangeMemberRole {
        workspace: String,
        account: String,
        role: String,
    },
    RemoveMember {
        workspace: String,
        account: String,
    },
    DeleteWorkspace {
        workspace: String,
    },
    PromoteToOwner {
        workspace: String,
        account: String,
    },
    TransferOwnership {
        workspace: String,
        account: String,
        demote_to: String,
    },
    DefineRole {
        workspace: String,
        name: String,
        permissions: u16,
    },
    ChangeRole {
        workspace: String,
        role: String,
        name: String,
        permissions: u16,
    },
    DeleteRole {
        workspace: String,
        role: String,
    },
    /// How many invitations wait for this account to be added.
    WaitingInvitations,
    /// The invitations the server holds for a workspace.
    PendingInvitations {
        workspace: String,
    },
    /// Asks the server to forget an invitation.
    CancelInvitation {
        workspace: String,
        email: String,
    },
    /// Marks an account as verified on this device, after the user compared
    /// its safety number, or removes the mark.
    SetIdentityVerified {
        account: String,
        verified: bool,
    },

    // Devices (key hierarchy, sections 2.5 and 2.7).
    /// Adds this browser to the signed-in user's account, created on another
    /// device, and opens its session; the worker reports the progress with
    /// [`WorkerMessage::Enrollment`].
    AddThisDevice,
    /// Certifies this browser with the account's recovery key.
    RestoreWithRecoveryKey {
        key: String,
    },
    Devices,
    /// Asks again to add this browser to the account, after a request was
    /// denied or expired.
    RequestEnrollment,
    /// Approves the request to join the account with hash `request`, whose
    /// prompt showed `emoji`: as a full device, or, with `workspaces`, with
    /// limited access to them, to comment and, if `edit`, to change
    /// documents.
    ApproveEnrollment {
        request: String,
        emoji: Vec<u8>,
        workspaces: Option<Vec<String>>,
        edit: bool,
    },
    /// Denies the request to join the account with hash `request`.
    DenyEnrollment {
        request: String,
    },

    // Share links (sync, section 8).
    ShareLinks {
        workspace: String,
    },
    CreateShareLink {
        workspace: String,
        resource: String,
        level: ShareLevel,
        /// Milliseconds since the Unix epoch.
        expires: Option<u64>,
        /// How many guests may join through it.
        guest_limit: Option<u32>,
        /// A guest invitation: the name of its one guest, which members read.
        invitee_name: Option<String>,
    },
    /// The URL of a link whose secret this browser holds.
    ShareLinkUrl {
        workspace: String,
        link: String,
    },
    RevokeShareLink {
        workspace: String,
        link: String,
    },
    ChangeShareLink {
        workspace: String,
        link: String,
        expires: Option<u64>,
        guest_limit: Option<u32>,
    },

    // Guests of share links (sync, section 9). While a link is open, the
    // document requests read and change what it shares.
    /// Opens the share link of this URL as its guest, registering the first
    /// time, and answers with [`Reply::Guest`].
    OpenLink {
        url: String,
    },
    /// The open link's state, answered with [`Reply::Guest`].
    GuestInfo,
    /// Publishes the guest's display name to the people the link is shared
    /// with.
    SetDisplayName {
        name: String,
    },
    /// The comment threads of a shared document, answered with
    /// [`Reply::Comments`].
    GuestComments {
        resource: String,
    },
    /// Posts a comment as the guest: a new thread on a range of characters,
    /// or on the whole document with none, or a reply to `thread`.
    GuestComment {
        resource: String,
        thread: Option<String>,
        range: Option<std::ops::Range<u64>>,
        text: String,
    },
    /// Replaces the text of the guest's own comment.
    GuestEditComment {
        resource: String,
        comment: String,
        text: String,
    },
    /// Deletes the guest's own comment.
    GuestDeleteComment {
        resource: String,
        comment: String,
    },
    /// Resolves a thread as the guest, or reopens it.
    GuestResolveThread {
        resource: String,
        thread: String,
        resolved: bool,
    },

    // Device settings of the interface, such as its layout and shortcuts.
    Setting {
        name: String,
    },
    SetSetting {
        name: String,
        value: String,
    },

    // Presence (sync, section 10): others' carets arrive as
    // [`WorkerMessage::Presence`]; these requests are answered with
    // [`Reply::Done`].
    OpenPresence {
        workspace: String,
        resource: String,
    },
    /// This browser's selection, as character offsets of the text.
    SendPresence {
        workspace: String,
        resource: String,
        anchor: u64,
        head: u64,
    },
    ClosePresence {
        workspace: String,
        resource: String,
    },

    // A workspace's settings and the retention periods the server accepts.
    WorkspaceSettings {
        workspace: String,
    },
    SaveWorkspaceSettings {
        workspace: String,
        settings: WorkspaceSettings,
    },
    Retention,

    // Publishing a document as a plaintext web page.
    CanPublish {
        workspace: String,
        resource: String,
    },
    /// The title and Markdown of a document to publish, with attached
    /// images inlined; answered with [`Reply::PublicationDraft`].
    PublicationDraft {
        workspace: String,
        resource: String,
    },
    /// Publishes `markdown` under `title`, or the document as it is when
    /// they are absent; answered with [`Reply::Url`].
    Publish {
        workspace: String,
        resource: String,
        title: Option<String>,
        markdown: Option<String>,
        /// Whether search engines may list the page.
        listed: bool,
        /// The publisher's interface language, as a BCP 47 tag.
        language: Option<String>,
        /// Theme tokens (JSON) for the published page.
        #[serde(default)]
        theme: Option<String>,
    },
    /// The document's publication, if any; answered with
    /// [`Reply::Publication`].
    PublicationStatus {
        workspace: String,
        resource: String,
    },
    WithdrawPublication {
        workspace: String,
        resource: String,
    },

    /// Certifies a device with limited access again for these workspaces,
    /// to comment and, if `edit`, to change documents.
    ChangeDeviceWorkspaces {
        device: String,
        workspaces: Vec<String>,
        edit: bool,
    },
    /// Removes a device of the account. A full device needs the recovery
    /// key; a wrong one is refused with [`WRONG_RECOVERY_KEY`].
    RemoveDevice {
        device: String,
        recovery_key: Option<String>,
    },
    /// How many objects from the server this browser skipped for their
    /// unknown type, answered with [`Reply::SkippedObjects`].
    SkippedObjects,
    /// Removes this browser's data and key of an account whose data cannot
    /// be read ([`Start::Incompatible`]), answered with [`Reply::Done`].
    RemoveLocalData {
        account: String,
    },
    /// Signs out every device of the account.
    SignOutEverywhere,
    /// Returns the signed-in user's configured and available sign-in methods,
    /// answered with [`Reply::AuthMethods`].
    AuthMethods,
    /// Sets or changes the signed-in user's password, answered with [`Reply::Done`].
    SetPassword {
        current_password: Option<String>,
        #[serde(default)]
        reset_code: Option<String>,
        password: String,
        password_confirmation: String,
    },
    /// Emails a password reset code to the signed-in user.
    RequestPasswordResetCode,
    /// Removes the signed-in user's password when another method remains.
    RemovePassword,
    /// Renames a registered passkey.
    RenamePasskey {
        id: String,
        label: String,
    },
    /// Deletes a registered passkey.
    DeletePasskey {
        id: String,
    },
    /// Unlinks an external OIDC/GitHub provider from the user's account.
    UnlinkProvider {
        provider: String,
    },
    /// Requests an email address change verification code to `email`.
    RequestEmailChange {
        email: String,
    },
    /// Confirms an email address change using the emailed code.
    ConfirmEmailChange {
        email: String,
        code: String,
        current_password: Option<String>,
    },
    /// Storage usage and quota limits for the account and its workspaces.
    AccountUsage,
    /// Active browser sessions and authorized OAuth grants.
    Sessions,
    /// Revokes one browser session or OAuth client grant.
    RevokeSession {
        kind: String,
        id: String,
    },
    /// Workspace invitations received by the signed-in user's email address.
    ReceivedInvitations,
    /// Declines a received workspace invitation.
    DeclineInvitation {
        id: String,
    },
    /// Re-sends the invitation email for a held workspace invitation.
    ResendInvitation {
        workspace: String,
        email: String,
    },
    /// Lists every active publication in a workspace.
    WorkspacePublications {
        workspace: String,
    },
    /// Lists notifications for the signed-in account, newest first.
    Notifications,
    /// Marks the named notifications as read.
    MarkNotificationsRead {
        ids: Vec<String>,
    },
    /// Lists every attachment referenced in a workspace.
    WorkspaceAttachments {
        workspace: String,
    },
    /// Previews personal and blocking shared workspaces before deleting the
    /// account, answered with [`Reply::AccountDeletionPreview`].
    AccountDeletionPreview,
    /// Emails a one-time verification code for account deletion.
    SendDeleteAccountCode,
    /// Permanently deletes the signed-in user's account after re-authentication.
    DeleteAccount {
        password: Option<String>,
        code: Option<String>,
    },
    /// The name this account publishes to its workspaces, answered with
    /// [`Reply::MemberDisplayName`].
    MemberDisplayName,
    /// Sets the name this account publishes to its workspaces.
    SetMemberDisplayName {
        name: String,
    },
    /// The comment threads of a document, answered with
    /// [`Reply::MemberComments`].
    DocumentComments {
        workspace: String,
        resource: String,
    },
    /// Posts a comment: a new thread on a range of characters, or on the
    /// whole document with none, or a reply to `thread`.
    PostComment {
        workspace: String,
        resource: String,
        thread: Option<String>,
        range: Option<std::ops::Range<u64>>,
        text: String,
    },
    /// Replaces the text of one's own comment.
    EditComment {
        workspace: String,
        resource: String,
        comment: String,
        text: String,
    },
    DeleteComment {
        workspace: String,
        resource: String,
        comment: String,
    },
    /// Resolves a thread, or reopens it.
    ResolveThread {
        workspace: String,
        resource: String,
        thread: String,
        resolved: bool,
    },
    /// The versions of a document, answered with [`Reply::Versions`].
    Versions {
        workspace: String,
        resource: String,
    },
    /// The text of a document at a version, answered with
    /// [`Reply::VersionText`].
    VersionText {
        workspace: String,
        resource: String,
        version: Version,
    },
    /// Restores a version of a document as a new change.
    RestoreVersion {
        workspace: String,
        resource: String,
        version: Version,
    },
    /// Attaches a file to a document, answered with [`Reply::Created`] and
    /// the attachment's identifier. Its encrypted chunks are uploaded when
    /// the browser is connected.
    Attach {
        workspace: String,
        resource: String,
        /// The preferred file name (e.g. `photo.png`).
        name: String,
        /// The file's contents, in base64.
        data: String,
    },
    /// The relative attachment paths (`attachments/<name>`) mapped to their
    /// attachment identifiers for a document.
    DocumentAttachments {
        workspace: String,
        resource: String,
    },
    /// An attachment's contents, downloaded first if this browser lacks
    /// them; answered with [`Reply::Attachment`].
    Attachment {
        workspace: String,
        attachment: String,
    },
    /// What this browser holds of an attachment, without downloading it;
    /// answered with [`Reply::AttachmentStatus`].
    AttachmentStatus {
        workspace: String,
        attachment: String,
    },
    /// The page's view of the browser's network, sent when the page starts
    /// and as it goes online or offline, since a worker may not hear of it
    /// itself; answered with [`Reply::Done`].
    Network {
        online: bool,
    },
    /// The installed plugins this browser records, answered with
    /// [`Reply::PluginState`].
    PluginState,
    /// Records the installed plugins (`plugins`) or a module
    /// (`plugin-module.{hash}`) in this browser's device settings; `None`
    /// removes it. Values are in base64.
    SetPluginSetting {
        name: String,
        value: Option<String>,
    },
    /// Deletes a plugin's secrets in this browser.
    DeletePluginSecrets {
        plugin: String,
    },
    /// The shared plugin enablement JSON stored in a workspace's encrypted
    /// plugin data; answered with [`Reply::Setting`].
    WorkspacePlugins {
        workspace: String,
    },
    /// Updates the shared plugin enablement JSON stored in a workspace's
    /// encrypted plugin data; answered with [`Reply::Done`].
    SetWorkspacePlugins {
        workspace: String,
        value: String,
    },
    /// A plugin's host function that uses the engine (docs/plugins.md,
    /// section 2.4), after the plugin's grants were checked; answered with
    /// [`Reply::PluginHost`].
    PluginHost {
        plugin: String,
        /// The identifiers of the plugin's document types.
        types: Vec<String>,
        /// The workspaces whose documents the user lets the plugin use.
        workspaces: Vec<String>,
        /// Whether `documents:read` and `documents:write` are granted.
        #[serde(default)]
        reads: bool,
        #[serde(default)]
        writes: bool,
        /// The documents given to the plugin in the request.
        context: Vec<String>,
        method: String,
        /// The parameters, as JSON.
        params: String,
    },
}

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
#[serde(tag = "invited", rename_all = "snake_case")]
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
#[serde(tag = "step", rename_all = "snake_case")]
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
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Start {
    /// The browser has no session with the server.
    SignedOut,
    /// The user has no account yet; this browser can create it.
    NeedsAccount { recovery_key: String },
    /// The user's account was created on another device, which must add this
    /// browser.
    OtherDevice,
    /// The session is open. Unless `enrolled`, this browser waits to be
    /// added to the account ([`WorkerMessage::Enrollment`]).
    Open { account: String, enrolled: bool },
    /// Another tab of this browser has the store open.
    OpenElsewhere,
    /// This browser's data of the account was written by an incompatible
    /// version of RefMD; [`Call::RemoveLocalData`] removes it.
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
#[serde(tag = "kind", rename_all = "snake_case")]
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

/// A search result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hit {
    pub workspace: String,
    pub resource: String,
    pub title: String,
}

/// A file of an import or an export: its path by segments, and its bytes
/// in base64.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferFile {
    pub path: Vec<String>,
    pub data: String,
}

impl TransferFile {
    pub fn new(path: Vec<String>, bytes: &[u8]) -> Self {
        Self {
            path,
            data: base64ct::Base64::encode_string(bytes),
        }
    }

    /// The file's bytes, if its data is valid base64.
    pub fn bytes(&self) -> Option<Vec<u8>> {
        base64ct::Base64::decode_vec(&self.data).ok()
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

/// The answer to a request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum Reply {
    Started {
        start: Start,
    },
    /// Objects skipped for their unknown type ([`Call::SkippedObjects`]).
    SkippedObjects {
        count: u64,
    },
    /// The account was created; the recovery key is shown once.
    AccountCreated {
        account: String,
        recovery_key: String,
        #[serde(default)]
        welcome_document: Option<String>,
    },
    Workspaces {
        workspaces: Vec<Workspace>,
    },
    Documents {
        documents: Vec<Document>,
    },
    Text {
        text: String,
        /// The document is being fetched because this browser does not hold
        /// it yet; it is reported as changed when it arrives.
        pending: bool,
    },
    Hits {
        hits: Vec<Hit>,
        /// How many changed documents still wait to be indexed; until none
        /// do, searches may miss some of them.
        unindexed: u64,
    },
    /// A workspace or document was created.
    Created {
        id: String,
    },
    /// The name this account publishes, if any.
    MemberDisplayName {
        name: Option<String>,
    },
    Done,
    Forks {
        forks: Vec<Fork>,
    },
    Members {
        members: Vec<Member>,
        roles: Vec<Role>,
        /// Whether this account may add, change, and remove members.
        can_manage: bool,
        /// Whether this account may define, edit, and delete roles.
        #[serde(default)]
        can_manage_roles: bool,
        /// Whether this account may change the workspace's settings.
        can_configure: bool,
        /// Whether this account holds the Owner role in the workspace.
        #[serde(default)]
        is_owner: bool,
        /// Whether this device may delete the workspace or assign/transfer Owner.
        #[serde(default)]
        can_delete_workspace: bool,
        /// Whether this account is the sole owner of the workspace.
        #[serde(default)]
        is_last_owner: bool,
    },
    RoleCreated {
        role: String,
    },
    AuditLog {
        log: AuditLog,
    },
    Tags {
        tags: Vec<String>,
    },
    Imported {
        documents: u32,
        folders: u32,
        attachments: u32,
        /// Paths left out, with the reason.
        skipped: Vec<(String, String)>,
    },
    Exported {
        files: Vec<TransferFile>,
        /// Documents of other types, which are left out.
        skipped: u32,
        /// Attachments not yet on this device.
        missing_attachments: u32,
    },
    Invited {
        invited: Invited,
    },
    PendingInvitations {
        invitations: Vec<PendingInvitation>,
    },
    WaitingInvitations {
        count: u32,
    },
    Devices {
        devices: Vec<Device>,
    },
    AuthMethods {
        methods: AuthMethods,
    },
    AccountDeletionPreview {
        preview: AccountDeletionPreview,
    },
    AccountUsage {
        usage: AccountUsage,
    },
    Sessions {
        sessions: Vec<SessionItem>,
    },
    ReceivedInvitations {
        invitations: Vec<ReceivedInvitationItem>,
    },
    WorkspacePublications {
        publications: Vec<WorkspacePublicationItem>,
    },
    Notifications {
        items: Vec<NotificationItem>,
    },
    WorkspaceAttachments {
        attachments: Vec<WorkspaceAttachmentItem>,
    },
    Links {
        links: Vec<Link>,
        /// Whether this account may create share links in the workspace.
        can_share: bool,
    },
    /// A share link was created; its URL is set if this browser can show it.
    LinkCreated {
        id: String,
        url: Option<String>,
    },
    Url {
        url: Option<String>,
    },
    PublicationDraft {
        title: String,
        markdown: String,
    },
    /// A publication's address and whether search engines may list it, or
    /// no address when the document isn't published.
    Publication {
        url: Option<String>,
        listed: bool,
    },
    Guest {
        guest: Guest,
    },
    Setting {
        value: Option<String>,
    },
    Comments {
        threads: Vec<GuestThread>,
    },
    WorkspaceSettings {
        settings: Option<WorkspaceSettings>,
    },
    Retention {
        retention: Retention,
    },
    Allowed {
        allowed: bool,
    },
    MemberComments {
        threads: Vec<MemberThread>,
    },
    Versions {
        /// Newest first.
        versions: Vec<Version>,
        /// Whether this account may restore one.
        can_edit: bool,
    },
    VersionText {
        /// `None` if the version can't be rebuilt.
        text: Option<String>,
    },
    Attachment {
        /// The contents in base64, or `None` if they can't be had now.
        data: Option<String>,
    },
    Attached {
        id: String,
        path: String,
    },
    DocumentAttachments {
        entries: Vec<(String, String)>,
    },
    AttachmentStatus {
        /// `None` if the attachment's manifest isn't in this browser.
        status: Option<AttachmentStatus>,
    },
    PluginState {
        /// The record of the installed plugins, in base64.
        records: Option<String>,
        /// The modules the record names: hash and module in base64.
        modules: Vec<(String, String)>,
    },
    PluginHost {
        /// The plugin's response, as JSON: `{"result"}` or `{"error":
        /// {"code", "message"}}`.
        response: String,
        /// Whether the plugin changed documents or data.
        wrote: bool,
        /// Text inserted in a document given in the request: the document
        /// and the byte offset after it.
        insertion: Option<(String, u64)>,
        /// What the plugin opened, as JSON: `{"document" or "view",
        /// "place"}`.
        opening: Option<String>,
    },
}

/// The settings of a workspace that its members change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

/// The retention periods the server accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retention {
    pub trash_days: DayRange,
    pub history_days: DayRange,
}

/// The connection state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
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
        #[serde(default)]
        account_messages: bool,
    },
    /// The server refused a local change with this reason.
    Rejected {
        reason: String,
    },
    /// The progress of adding this browser to the account.
    Enrollment {
        progress: Enrolling,
    },
    /// On a full device: the requests to join the account that the user may
    /// approve now.
    EnrollmentPrompts {
        prompts: Vec<EnrollmentPrompt>,
    },
    /// How many full devices of the account are connected.
    DevicesOnline {
        full: u32,
    },
    /// An invited address created an account, which a member confirms
    /// before it is added.
    InvitationAccepted {
        invitation: Invitation,
    },
    /// Something the user should know, such as a server change that this
    /// browser undid.
    Warning {
        message: String,
    },
    /// Every scope has caught up since the connection started.
    CaughtUp,
    /// Another person's caret and selection in an open document, as
    /// character offsets of its text.
    Presence {
        workspace: String,
        resource: String,
        device: String,
        sender: PresenceSender,
        anchor: u64,
        head: u64,
    },
}

/// Who sent a presence message; the page names the person in the
/// interface's language.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "sender", rename_all = "snake_case")]
pub enum PresenceSender {
    /// Another device of this browser's own account.
    OwnDevice,
    /// Another member, with the email address this browser knows, if any.
    Member {
        account: String,
        email: Option<String>,
    },
    /// A guest, with the display name the guest published, if any.
    Guest { name: Option<String> },
    /// A member as a guest sees it, with the name it calls itself.
    StatedMember { account: String, name: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A browser whose data cannot be read is told so at start, and removes
    /// the data by naming its account.
    #[test]
    fn incompatible_data_is_reported_and_removed_by_account() {
        let start = Start::Incompatible {
            account: "AAAA".into(),
        };
        let text = serde_json::to_string(&start).unwrap();
        assert_eq!(text, r#"{"state":"incompatible","account":"AAAA"}"#);
        assert_eq!(serde_json::from_str::<Start>(&text).unwrap(), start);
        let call = Call::RemoveLocalData {
            account: "AAAA".into(),
        };
        let text = serde_json::to_string(&call).unwrap();
        assert_eq!(serde_json::from_str::<Call>(&text).unwrap(), call);
    }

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
                    enrolled: true,
                },
            }),
        };
        let text = serde_json::to_string(&message).unwrap();
        assert_eq!(
            serde_json::from_str::<WorkerMessage>(&text).unwrap(),
            message
        );
    }

    #[test]
    fn sharing_and_enrollment_messages_round_trip() {
        let calls = [
            Call::CreateShareLink {
                workspace: encode_id(&[1; 16]),
                resource: encode_id(&[2; 16]),
                level: ShareLevel::Comment,
                expires: Some(1_700_000_000_000),
                guest_limit: Some(3),
                invitee_name: Some("Ada".into()),
            },
            Call::SetIdentityVerified {
                account: encode_id(&[3; 16]),
                verified: true,
            },
            Call::RestoreWithRecoveryKey {
                key: "ABCD-EFGH".into(),
            },
            Call::MoveDocument {
                workspace: encode_id(&[1; 16]),
                resource: encode_id(&[2; 16]),
                parent: None,
            },
        ];
        for call in calls {
            let request = Request { id: 1, call };
            let text = serde_json::to_string(&request).unwrap();
            assert_eq!(serde_json::from_str::<Request>(&text).unwrap(), request);
        }
        let messages = [
            WorkerMessage::Enrollment {
                progress: Enrolling::Compare {
                    emoji: vec![0, 1, 2, 3, 4, 5, 63],
                },
            },
            WorkerMessage::Response {
                id: 2,
                result: Ok(Reply::Invited {
                    invited: Invited::Added {
                        account: encode_id(&[3; 16]),
                        identity_changed: false,
                    },
                }),
            },
            WorkerMessage::CaughtUp,
        ];
        for message in messages {
            let text = serde_json::to_string(&message).unwrap();
            assert_eq!(
                serde_json::from_str::<WorkerMessage>(&text).unwrap(),
                message
            );
        }
    }
}
