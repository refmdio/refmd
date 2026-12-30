//! Request/reply/event RPC envelope between the browser UI and engine worker.

use serde::{Deserialize, Serialize};

use crate::dto::*;

/// A request of the user interface, answered by a [`Response`] with the same
/// `id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: u32,
    pub call: Call,
}

/// What the user interface asks the engine to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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
    /// Queues permanent deletion for every item currently in `workspace`'s trash.
    EmptyTrash {
        workspace: String,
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
    /// Active federation warnings across workspaces, answered with
    /// [`Reply::FederationWarnings`].
    FederationWarnings,
    /// Dismisses a persisted federation warning for a workspace.
    DismissFederationWarning {
        workspace: String,
        warning_kind: String,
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
        /// Optional password to encrypt the link fragment secret before returning.
        #[serde(default)]
        password: Option<String>,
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
    /// Decrypts a password-protected share link URL (`#p.…`) and returns the
    /// unwrapped URL in [`Reply::Url`].
    UnlockLink {
        url: String,
        password: String,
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
    /// Ephemeral plugin view presence scoped to `(workspace, resource, plugin, view)`.
    SendViewPresence {
        workspace: String,
        resource: String,
        plugin: String,
        view: String,
        /// Serialized JSON state (`<= 4 KiB`), or `None` on departure.
        state: Option<String>,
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
    /// Federated handle status for the signed-in account.
    AccountHandle,
    /// Checks whether a federated handle localpart is available on this server.
    CheckHandleAvailable {
        localpart: String,
    },
    /// Claims or updates the signed-in account's federated handle localpart.
    ClaimHandle {
        localpart: String,
    },
    /// Pending Stage-1 federated workspace invitations addressed to this account.
    FederatedInvites,
    /// Accepts a Stage-1 federated workspace invitation by signing AcceptInvite.
    AcceptFederatedInvite {
        id: String,
        invite: String,
    },
    /// Declines a pending Stage-1 federated workspace invitation locally.
    DeclineFederatedInvite {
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
    /// Detaches an attachment from a document and cleans unreferenced local chunks.
    DeleteAttachment {
        workspace: String,
        resource: String,
        attachment: String,
    },
    /// Garbage-collects unreferenced local attachment chunks in a workspace.
    GcAttachmentCache {
        workspace: String,
    },
    /// Returns the link graph of a workspace, answered with [`Reply::WorkspaceGraph`].
    WorkspaceGraph {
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
        /// Whether `documents:read`, `documents:write`, and `comments:write` are granted.
        #[serde(default)]
        reads: bool,
        #[serde(default)]
        writes: bool,
        #[serde(default)]
        writes_comments: bool,
        /// Whether the request comes from a plugin running in personal scope
        /// (enforces `Permission::PersonalPlugins` per workspace).
        #[serde(default)]
        personal: bool,
        /// The documents given to the plugin in the request.
        context: Vec<String>,
        method: String,
        /// The parameters, as JSON.
        params: String,
    },
}

/// The answer to a request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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
    FederationWarnings {
        warnings: Vec<FederationWarning>,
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
    AccountHandle {
        info: FederatedHandleInfo,
    },
    HandleAvailable {
        available: bool,
    },
    HandleClaimed {
        full_handle: String,
    },
    FederatedInvites {
        invites: Vec<FederatedInviteItem>,
    },
    FederatedInviteAccepted {
        workspace: String,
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
    AttachmentCacheCleared {
        reclaimed_bytes: u64,
    },
    WorkspaceGraph {
        nodes: Vec<GraphNode>,
        edges: Vec<(String, String)>,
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
        /// Raw attachment bytes sent over binary wire IPC, or `None` if unavailable.
        data: Option<Vec<u8>>,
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

/// High-level user-facing startup step reported while opening notes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpeningStep {
    /// Confirming session / preparing access before local workspaces load.
    CheckingSignIn,
    /// Loading account & workspaces from local storage.
    LoadingWorkspaces,
    /// Finalizing and opening notes into the workbench.
    OpeningNotes,
}

/// A message of the worker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerMessage {
    /// The worker is listening for requests.
    Ready,
    Response {
        id: u32,
        result: Result<Reply, String>,
    },
    /// User-facing startup step and optional determinate percentage (`0..=100`)
    /// while opening notes at startup.
    OpeningProgress {
        step: OpeningStep,
        #[serde(default)]
        percent: Option<u8>,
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
    /// character offsets of its text (or ephemeral plugin `view.presence`).
    Presence {
        workspace: String,
        resource: String,
        device: String,
        sender: PresenceSender,
        anchor: u64,
        head: u64,
        #[serde(default)]
        view_presence: Option<ViewPresenceWire>,
    },
}

/// Ephemeral plugin `view.presence` payload relayed over `PresenceV2`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewPresenceWire {
    pub plugin: String,
    pub view: String,
    /// Voluntary display name only (never raw email addresses).
    pub peer_name: Option<String>,
    /// Serialized JSON state (`None` on departure).
    pub state: Option<String>,
}

/// Who sent a presence message; the page names the person in the
/// interface's language.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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

/// Multi-tab `BroadcastChannel` bus envelope shared between the leader engine
/// worker and browser tabs. Variant order is part of the `postcard` binary
/// wire contract; variants 0 and 1 must match [`IncomingBusMessage`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BusMessage {
    LeaderHere {
        leader: String,
    },
    TabHere {
        tab: String,
    },
    Event {
        message: WorkerMessage,
    },
    EventExcept {
        exclude: String,
        message: WorkerMessage,
    },
}

/// Minimal prefix of [`BusMessage`] (variants 0 and 1 only) deserialized by
/// the store worker on the shared bus so the worker binary does not link
/// [`WorkerMessage`] / [`Reply`] deserialization.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub enum IncomingBusMessage {
    LeaderHere { leader: String },
    TabHere { tab: String },
}

/// Per-tab `BroadcastChannel` envelope sent from the leader engine worker to a
/// single connected tab.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TabMessage {
    Connected { leader: String, status: Status },
    Response { message: WorkerMessage },
}
